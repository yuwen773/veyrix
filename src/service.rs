use std::ffi::OsString;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::{DateTime, Utc};
use windows_service::service::{
    ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::{define_windows_service, service_dispatcher};

use crate::interlock::{self, GuardianLease};
use crate::net::{DirectHttpClient, HttpTransport};
use crate::policy::{Observation, RecoveryAction, RecoveryPolicy};
use crate::portal::{self, LoginOutcome, PortalState};
use crate::power::PowerGuard;
use crate::probe::{self, ConnectivityKind};
use crate::store::{
    GuardMigrationOutcome, LEGACY_AUTONETGUARD_DATA_DIR, LOG_PRUNE_INTERVAL, StatusSnapshot, Store,
};
use crate::wifi::{NativeWifi, WifiActionResult, WifiBackend, WifiLink, WifiState};

pub const SERVICE_NAME: &str = "Veyrix";
const TICK_INTERVAL: Duration = Duration::from_secs(2);
/// 运行期周期性复查旧服务冲突的间隔（所有主动网络动作前还会额外即时复核）。
const LEGACY_CHECK_INTERVAL: Duration = Duration::from_secs(10);

define_windows_service!(ffi_service_main, windows_service_entry);

pub fn run_windows_service() -> Result<()> {
    service_dispatcher::start(SERVICE_NAME, ffi_service_main)?;
    Ok(())
}

fn windows_service_entry(_args: Vec<OsString>) {
    let store = Store::default_location();
    if let Err(err) = run_service_lifecycle(&store) {
        store.append_log("ERROR", &format!("Veyrix Windows 服务异常退出：{err:#}"));
    }
}

fn run_service_lifecycle(store: &Store) -> Result<()> {
    // 互斥闸门：持有机器级命名互斥量 + 目录独占锁期间才能操作 Wi-Fi；与前台 run 或旧服务并发时拒绝启动。
    let lease = GuardianLease::acquire(store, "Veyrix Windows 服务")?;
    store.append_log(
        "INFO",
        &format!("已取得守护者独占锁：{}", lease.path().display()),
    );

    let (stop_tx, stop_rx) = mpsc::channel::<()>();

    let status_handle =
        service_control_handler::register(SERVICE_NAME, move |control| match control {
            ServiceControl::Stop | ServiceControl::Shutdown => {
                let _ = stop_tx.send(());
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            _ => ServiceControlHandlerResult::NotImplemented,
        })?;

    status_handle.set_service_status(ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: ServiceState::Running,
        controls_accepted: ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
        exit_code: ServiceExitCode::Win32(0),
        checkpoint: 0,
        wait_hint: Duration::default(),
        process_id: None,
    })?;

    store.prune_old_logs();
    store.append_log("INFO", "Veyrix 后台服务已启动。");

    let mut engine = MonitorEngine::new(store.clone(), Box::new(NativeWifi));
    let mut power = PowerGuard::new();
    let mut last_prune = Instant::now();

    loop {
        let tick_start = Instant::now();
        let keep_awake = engine.tick(Instant::now());
        power.update(keep_awake);
        if last_prune.elapsed() >= LOG_PRUNE_INTERVAL {
            store.prune_old_logs();
            last_prune = Instant::now();
        }

        let elapsed = tick_start.elapsed();
        let sleep_dur = TICK_INTERVAL
            .saturating_sub(elapsed)
            .max(Duration::from_millis(200));
        if stop_rx.recv_timeout(sleep_dur).is_ok() {
            break;
        }
    }

    power.update(false);
    store.append_log("INFO", "Veyrix 后台服务正在停止。");

    let _ = status_handle.set_service_status(ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: ServiceState::Stopped,
        controls_accepted: ServiceControlAccept::empty(),
        exit_code: ServiceExitCode::Win32(0),
        checkpoint: 0,
        wait_hint: Duration::default(),
        process_id: None,
    });

    Ok(())
}

/// 前台运行模式（用于本地直接观察输出或无服务调试；按 Ctrl+C 退出）。
pub fn run_foreground(store: Store) -> Result<()> {
    let lease = GuardianLease::acquire(&store, "Veyrix 前台守护")?;
    let stop = Arc::new(AtomicBool::new(false));
    println!(
        "Veyrix 前台守护已启动（按 Ctrl+C 停止），数据目录：{}",
        store.root().display()
    );
    println!("守护者锁：{}", lease.path().display());
    store.prune_old_logs();
    store.append_log("INFO", "Veyrix 前台运行模式已启动。");

    let mut engine = MonitorEngine::new(store.clone(), Box::new(NativeWifi));
    let mut power = PowerGuard::new();
    let mut last_printed = String::new();
    let mut last_prune = Instant::now();

    while !stop.load(Ordering::Relaxed) {
        let tick_start = Instant::now();
        let keep_awake = engine.tick(Instant::now());
        power.update(keep_awake);
        if last_prune.elapsed() >= LOG_PRUNE_INTERVAL {
            store.prune_old_logs();
            last_prune = Instant::now();
        }

        if let Some(snap) = engine.last_snapshot() {
            let line = format!("[{}] {} | {}", snap.state, snap.wifi_state, snap.detail);
            if line != last_printed {
                println!("{line}");
                last_printed = line;
            }
        }

        let sleep_dur = TICK_INTERVAL
            .saturating_sub(tick_start.elapsed())
            .max(Duration::from_millis(200));
        std::thread::sleep(sleep_dur);
    }

    power.update(false);
    Ok(())
}

type LegacyChecker = Box<dyn Fn() -> Option<String> + Send>;

pub struct MonitorEngine {
    store: Store,
    wifi: Box<dyn WifiBackend>,
    policy: RecoveryPolicy,
    http: Option<DirectHttpClient>,
    #[cfg(test)]
    test_http: Option<Box<dyn HttpTransport>>,
    legacy_checker: LegacyChecker,
    last_state_line: String,
    last_recovery_seconds: Option<f64>,
    last_recovery_at: Option<DateTime<Utc>>,
    last_snapshot: Option<StatusSnapshot>,
    last_connectivity: Option<ConnectivityKind>,
    last_legacy_check: Option<Instant>,
    legacy_conflict_reason: Option<String>,
    last_persist_retry: Option<Instant>,
}

impl MonitorEngine {
    pub fn new(store: Store, wifi: Box<dyn WifiBackend>) -> Self {
        // 生产默认目录下若首次启动尚未生成 guard_state.json，保守迁移 AutoNetGuard 的安全状态，
        // 绝不因品牌更名或新建目录而重置暂停/待决/预算。
        if store.is_default_production_location() && !store.guard_state_path().exists() {
            match store.migrate_legacy_guard_state_from(Path::new(LEGACY_AUTONETGUARD_DATA_DIR)) {
                Ok(GuardMigrationOutcome::Migrated(state)) => {
                    store.append_log(
                        "INFO",
                        &format!(
                            "启动时已从 AutoNetGuard 保守迁移安全状态（暂停={}，待决={}，提交次数={}，断线次数={}）。",
                            state.paused_reason.is_some(),
                            state.submission_pending,
                            state.submission_attempts,
                            state.disconnect_attempts
                        ),
                    );
                }
                Ok(GuardMigrationOutcome::BlockedFromCorruptLegacy(reason)) => {
                    store.append_log("ERROR", &reason);
                }
                Ok(GuardMigrationOutcome::NotNeeded | GuardMigrationOutcome::AlreadyUpToDate) => {}
                Err(err) => {
                    store.append_log(
                        "ERROR",
                        &format!("迁移旧版安全状态失败，按失败关闭安全暂停：{err:#}"),
                    );
                    let mut policy = RecoveryPolicy::new(
                        &crate::policy::PersistedGuardState::blocked(format!(
                            "迁移旧版 AutoNetGuard 安全状态失败：{err}"
                        )),
                        Instant::now(),
                    );
                    policy.pause_with_reason(format!("迁移旧版 AutoNetGuard 安全状态失败：{err}"));
                    return Self::with_components(
                        store,
                        wifi,
                        policy,
                        Box::new(interlock::legacy_service_conflict),
                    );
                }
            }
        }

        // 状态文件损坏时失败关闭：丢失暂停标记可能导致重复发送凭据。
        let persisted = store.load_guard_state_or_block();
        if let Some(reason) = &persisted.paused_reason {
            store.append_log("ERROR", reason);
        }
        let policy = RecoveryPolicy::new(&persisted, Instant::now());
        Self::with_components(
            store,
            wifi,
            policy,
            Box::new(interlock::legacy_service_conflict),
        )
    }

    fn with_components(
        store: Store,
        wifi: Box<dyn WifiBackend>,
        policy: RecoveryPolicy,
        legacy_checker: LegacyChecker,
    ) -> Self {
        Self {
            store,
            wifi,
            policy,
            http: None,
            #[cfg(test)]
            test_http: None,
            legacy_checker,
            last_state_line: String::new(),
            last_recovery_seconds: None,
            last_recovery_at: None,
            last_snapshot: None,
            last_connectivity: None,
            last_legacy_check: None,
            legacy_conflict_reason: None,
            last_persist_retry: None,
        }
    }

    pub fn last_snapshot(&self) -> Option<&StatusSnapshot> {
        self.last_snapshot.as_ref()
    }

    /// 执行一轮监测与自愈，返回是否需要保持交流电不休眠。
    pub fn tick(&mut self, now: Instant) -> bool {
        let cfg = match self.store.load_config() {
            Ok(Some(c)) => c,
            Ok(None) => {
                self.publish(StatusSnapshot {
                    updated_at: Utc::now(),
                    state: "等待配置".into(),
                    detail: "请先以管理员运行 veyrix setup 配置主校园 Wi-Fi 与账号密码。".into(),
                    enabled: false,
                    wifi_profile: String::new(),
                    wifi_state: "未配置".into(),
                    direct_online: false,
                    dns_failure: false,
                    connectivity: None,
                    portal_state: "未检测".into(),
                    paused_reason: self.policy.paused_reason.clone(),
                    submission_pending: self.policy.is_submission_pending(),
                    total_attempts: 0,
                    disconnect_attempts: self.policy.disconnect_attempts,
                    last_recovery_seconds: self.last_recovery_seconds,
                    last_recovery_at: self.last_recovery_at,
                });
                return false;
            }
            Err(err) => {
                self.log_if_changed("ERROR", &format!("读取配置失败：{err:#}"));
                self.publish(StatusSnapshot {
                    updated_at: Utc::now(),
                    state: "配置异常".into(),
                    detail: format!("读取配置失败：{err}"),
                    enabled: false,
                    wifi_profile: String::new(),
                    wifi_state: "未知".into(),
                    direct_online: false,
                    dns_failure: self.last_connectivity == Some(ConnectivityKind::DnsFailure),
                    connectivity: self.last_connectivity,
                    portal_state: "未检测".into(),
                    paused_reason: self.policy.paused_reason.clone(),
                    submission_pending: self.policy.is_submission_pending(),
                    total_attempts: self.policy.total_attempts,
                    disconnect_attempts: self.policy.disconnect_attempts,
                    last_recovery_seconds: self.last_recovery_seconds,
                    last_recovery_at: self.last_recovery_at,
                });
                return false;
            }
        };

        // 运行期周期性冲突检测：任一旧服务（AutoNet / AutoNetGuard）启动/过渡/自启或查询失败时停止网络操作。
        if let Some(conflict_reason) = self.check_legacy_conflict_periodic(now) {
            self.publish_conflict(&cfg, conflict_reason);
            return cfg.enabled && cfg.keep_awake_on_ac;
        }

        // 支持外部管理员命令 `veyrix unblock` 解除安全暂停（本地持久化失败安全暂停不在此解除）。
        if let Ok(ext) = self.store.load_guard_state() {
            self.policy.sync_external_unblock(&ext);
        }

        // 单写者协调：消费管理员 `veyrix reconnect` 写入的受限重连请求。
        let manual_reconnect = match self.store.take_reconnect_request() {
            Ok(true) => {
                self.policy.reset_wifi_cooldown();
                self.store
                    .append_log("INFO", "已收到管理员手动重连委托，由守护者统一执行。");
                true
            }
            Ok(false) => false,
            Err(err) => {
                self.store
                    .append_log("WARN", &format!("读取手动重连委托失败：{err:#}"));
                false
            }
        };

        let creds = match self.store.load_credentials() {
            Ok(c) => c,
            Err(err) => {
                self.log_if_changed("ERROR", &format!("读取加密凭据失败：{err:#}"));
                None
            }
        };

        let link = match self.wifi.read_link(&cfg.interface_id, &cfg.wifi_profile) {
            Ok(l) => l,
            Err(err) => {
                self.http = None;
                self.log_if_changed("ERROR", &format!("读取 Wi-Fi 状态失败：{err:#}"));
                self.publish(StatusSnapshot {
                    updated_at: Utc::now(),
                    state: "检测异常".into(),
                    detail: format!("读取 Wi-Fi 失败：{err}"),
                    enabled: cfg.enabled,
                    wifi_profile: cfg.wifi_profile,
                    wifi_state: "读取失败".into(),
                    direct_online: false,
                    dns_failure: self.last_connectivity == Some(ConnectivityKind::DnsFailure),
                    connectivity: self.last_connectivity,
                    portal_state: "未检测".into(),
                    paused_reason: self.policy.paused_reason.clone(),
                    submission_pending: self.policy.is_submission_pending(),
                    total_attempts: self.policy.total_attempts,
                    disconnect_attempts: self.policy.disconnect_attempts,
                    last_recovery_seconds: self.last_recovery_seconds,
                    last_recovery_at: self.last_recovery_at,
                });
                return cfg.enabled && cfg.keep_awake_on_ac;
            }
        };

        let mut direct_online = false;
        let mut connectivity = ConnectivityKind::TransportUnreachable;
        let mut ip_liveness_reachable = None;
        let mut portal_state = PortalState::Unknown;
        let mut portal_transport_unreachable = false;

        if link.state == WifiState::Ready {
            self.ensure_http_client(&link);
            if let Some(http) = self.active_http() {
                let net_check = probe::check_internet(http);
                direct_online = net_check.online;
                connectivity = net_check.connectivity;
                ip_liveness_reachable = net_check.ip_liveness_reachable;
                if direct_online {
                    portal_state = PortalState::LoggedIn;
                } else if !net_check.dns_unresolved {
                    let insp = portal::inspect_status(http, &cfg.portal_origin);
                    portal_state = insp.state;
                    portal_transport_unreachable = insp.transport_unreachable;
                }
            }
        } else {
            self.http = None;
        }

        self.log_connectivity_transition(connectivity);

        let obs = Observation {
            wifi: link.state.clone(),
            direct_online,
            portal: portal_state,
            connectivity,
            ip_liveness_reachable,
            portal_transport_unreachable,
        };
        let policy_cfg = cfg.to_policy_settings(creds.is_some());
        let mut decision = self.policy.decide(&obs, &policy_cfg, now);

        // 若管理员显式请求了 reconnect 且当前尚未触发其他 Wi-Fi 动作，由守护者统一发出一次强制连接/拉回。
        if manual_reconnect && matches!(decision.action, RecoveryAction::None) {
            decision.action = match &link.state {
                WifiState::OtherProfile(other) => RecoveryAction::ReclaimPrimaryWifi {
                    from_profile: other.clone(),
                },
                _ => RecoveryAction::ConnectPrimaryWifi,
            };
            decision.reason = "响应管理员手动重连委托".into();
        }

        if let Some(secs) = decision.recovered_after_secs {
            self.last_recovery_seconds = Some(secs);
            self.last_recovery_at = Some(Utc::now());
            self.store.append_log(
                "INFO",
                &format!("校园网已恢复在线，本次耗时 {secs:.2} 秒。"),
            );
        }

        if decision.persisted_changed {
            self.persist_guard_state();
        }
        // 持久化失败导致的安全暂停：磁盘恢复后每 30 秒重试落盘，落盘成功后才允许正常 unblock。
        if self.policy.has_safety_pause()
            && self
                .last_persist_retry
                .is_none_or(|at| now.saturating_duration_since(at) >= Duration::from_secs(30))
        {
            self.last_persist_retry = Some(now);
            self.persist_guard_state();
        }

        let mut detail = decision.reason.clone();
        match &decision.action {
            RecoveryAction::None => {}
            RecoveryAction::ConnectPrimaryWifi => {
                if let Some(conflict) = self.check_legacy_conflict_now(Instant::now()) {
                    self.publish_conflict(&cfg, conflict);
                    return cfg.enabled && cfg.keep_awake_on_ac;
                }
                self.policy.record_wifi_attempt(Instant::now());
                match self
                    .wifi
                    .connect(&cfg.interface_id, &cfg.wifi_profile, manual_reconnect)
                {
                    Ok(WifiActionResult::Issued) => {
                        detail = format!("已请求连接主校园 Wi-Fi（{}）", cfg.wifi_profile);
                        self.store.append_log("INFO", &detail);
                    }
                    Ok(WifiActionResult::Skipped(why)) => {
                        detail = format!("跳过连接：{why}");
                    }
                    Ok(WifiActionResult::Failed(code)) => {
                        detail = format!("请求连接 Wi-Fi 失败（Win32 错误码 {code}）");
                        self.store.append_log("WARN", &detail);
                    }
                    Err(e) => {
                        detail = format!("请求连接 Wi-Fi 异常：{e}");
                        self.store.append_log("WARN", &detail);
                    }
                }
            }
            RecoveryAction::ReclaimPrimaryWifi { from_profile } => {
                if let Some(conflict) = self.check_legacy_conflict_now(Instant::now()) {
                    self.publish_conflict(&cfg, conflict);
                    return cfg.enabled && cfg.keep_awake_on_ac;
                }
                self.policy.record_wifi_attempt(Instant::now());
                match self
                    .wifi
                    .connect(&cfg.interface_id, &cfg.wifi_profile, true)
                {
                    Ok(WifiActionResult::Issued) => {
                        detail = format!(
                            "已从 {from_profile} 切回主校园 Wi-Fi（{}）",
                            cfg.wifi_profile
                        );
                        self.store.append_log("INFO", &detail);
                    }
                    Ok(WifiActionResult::Skipped(why)) => {
                        detail = format!("跳过切回：{why}");
                    }
                    Ok(WifiActionResult::Failed(code)) => {
                        detail =
                            format!("从 {from_profile} 切回主 Wi-Fi 失败（Win32 错误码 {code}）");
                        self.store.append_log("WARN", &detail);
                    }
                    Err(e) => {
                        detail = format!("从 {from_profile} 切回主 Wi-Fi 异常：{e}");
                        self.store.append_log("WARN", &detail);
                    }
                }
            }
            RecoveryAction::Authenticate => {
                if let Some(conflict) = self.check_legacy_conflict_now(Instant::now()) {
                    self.publish_conflict(&cfg, conflict);
                    return cfg.enabled && cfg.keep_awake_on_ac;
                }
                if let Some(creds) = &creds {
                    let store = self.store.clone();
                    let outcome = self.run_authenticated_login(&store, &cfg.portal_origin, creds);
                    if let Some(outcome) = outcome {
                        if !matches!(outcome, LoginOutcome::PreSubmitAborted(_)) {
                            let need_save =
                                self.policy.record_login_outcome(&outcome, Instant::now());
                            if need_save {
                                self.persist_guard_state();
                            }
                        }
                        detail = outcome.summary();
                        let level = if outcome.is_terminal_pause()
                            || matches!(outcome, LoginOutcome::PreSubmitAborted(_))
                        {
                            "WARN"
                        } else {
                            "INFO"
                        };
                        self.store
                            .append_log(level, &format!("门户认证结果：{detail}"));
                    }
                }
            }
            RecoveryAction::RecheckPortal => {
                if let Some(http) = self.active_http() {
                    let insp = portal::inspect_status(http, &cfg.portal_origin);
                    let need_save = self
                        .policy
                        .record_recheck_result(insp.state, Instant::now());
                    if need_save {
                        self.persist_guard_state();
                    }
                    detail = format!("提交结果未知只读复检：门户状态={}", insp.state.label());
                    self.store.append_log("INFO", &detail);
                }
            }
            RecoveryAction::DisconnectWifi => {
                if let Some(conflict) = self.check_legacy_conflict_now(Instant::now()) {
                    self.publish_conflict(&cfg, conflict);
                    return cfg.enabled && cfg.keep_awake_on_ac;
                }
                if self.policy.record_disconnect_attempt(Instant::now()) {
                    self.persist_guard_state();
                }
                match self.wifi.disconnect(&cfg.interface_id, &cfg.wifi_profile) {
                    Ok(WifiActionResult::Issued) => {
                        detail = format!(
                            "已触发主动断线兜底（第 {}/3 次），下轮将重连主 Wi-Fi",
                            self.policy.disconnect_attempts
                        );
                        self.store.append_log("WARN", &detail);
                    }
                    Ok(WifiActionResult::Skipped(why)) => {
                        detail = format!("跳过主动断线：{why}");
                    }
                    Ok(WifiActionResult::Failed(code)) => {
                        detail = format!("主动断线失败（Win32 错误码 {code}）");
                        self.store.append_log("WARN", &detail);
                    }
                    Err(e) => {
                        detail = format!("主动断线异常：{e}");
                        self.store.append_log("WARN", &detail);
                    }
                }
            }
        }

        let state_label = if direct_online {
            "校园网在线"
        } else if !cfg.enabled {
            "已暂停恢复"
        } else if self.policy.is_paused() {
            "认证已暂停"
        } else if self.policy.is_submission_pending() {
            "提交结果待复检"
        } else if connectivity == ConnectivityKind::DnsFailure {
            "DNS 解析异常"
        } else if connectivity == ConnectivityKind::ConnectivityUnknown {
            "连通性未知(DNS)"
        } else if connectivity == ConnectivityKind::MixedFailure {
            "DNS/传输混合异常"
        } else if connectivity == ConnectivityKind::HttpOrTlsFailure
            && portal_state != PortalState::NeedsLogin
        {
            "HTTP/TLS 异常"
        } else {
            "正在自愈"
        };

        self.log_if_changed(
            "INFO",
            &format!(
                "状态={state_label} | Wi-Fi={} | {detail}",
                link.state.label()
            ),
        );

        self.publish(StatusSnapshot {
            updated_at: Utc::now(),
            state: state_label.into(),
            detail,
            enabled: cfg.enabled,
            wifi_profile: cfg.wifi_profile,
            wifi_state: link.state.label(),
            direct_online,
            dns_failure: connectivity == ConnectivityKind::DnsFailure,
            connectivity: Some(connectivity),
            portal_state: portal_state.label().into(),
            paused_reason: self.policy.paused_reason.clone(),
            submission_pending: self.policy.is_submission_pending(),
            total_attempts: self.policy.total_attempts,
            disconnect_attempts: self.policy.disconnect_attempts,
            last_recovery_seconds: self.last_recovery_seconds,
            last_recovery_at: self.last_recovery_at,
        });

        cfg.enabled && cfg.keep_awake_on_ac
    }

    /// 执行带写前持久化与发包前旧服务即时复核的门户登录。
    fn run_authenticated_login(
        &mut self,
        store: &Store,
        portal_origin: &str,
        creds: &portal::Credentials,
    ) -> Option<LoginOutcome> {
        let http: &dyn HttpTransport = {
            #[cfg(test)]
            if let Some(mock) = &self.test_http {
                mock.as_ref()
            } else if let Some(client) = &self.http {
                client
            } else {
                return None;
            }
            #[cfg(not(test))]
            if let Some(client) = &self.http {
                client
            } else {
                return None;
            }
        };

        let policy = &mut self.policy;
        let legacy_checker = &self.legacy_checker;
        let outcome = portal::login_with_pre_submit(http, portal_origin, creds, || {
            // 发包前最后一次复核旧服务冲突
            if let Some(conflict) = legacy_checker() {
                let msg = format!("发包前检测到旧服务冲突：{conflict}");
                store.append_log("ERROR", &msg);
                return Err(msg);
            }
            // 写前持久化（Write-Ahead）：凭据发出前必须先可靠落盘 submission_pending = true。
            let pre_state = policy.prepare_pending_submission();
            if let Err(err) = store.save_guard_state(&pre_state) {
                let msg = format!("凭据发送前写入守卫状态失败，已安全暂停并中止发包：{err:#}");
                store.append_log("ERROR", &msg);
                policy.pause_with_reason(msg.clone());
                return Err(msg);
            }
            policy.commit_pending_submission(Instant::now());
            Ok(())
        });
        Some(outcome)
    }

    fn persist_guard_state(&mut self) {
        match self
            .store
            .save_guard_state(&self.policy.snapshot_persisted())
        {
            Ok(()) => self.policy.mark_safety_pause_persisted(),
            Err(err) => {
                let msg = format!("写入守卫状态失败，已安全暂停：{err:#}");
                self.store.append_log("ERROR", &msg);
                self.policy.pause_with_reason(msg);
            }
        }
    }

    fn log_connectivity_transition(&mut self, connectivity: ConnectivityKind) {
        if self.last_connectivity == Some(connectivity) {
            return;
        }
        match connectivity {
            ConnectivityKind::DnsFailure => {
                self.store.append_log(
                    "WARN",
                    "DNS 解析故障（无域名 IP 仍可达）：不计入断网判定，不消耗主动断线额度。",
                );
            }
            ConnectivityKind::ConnectivityUnknown => {
                self.store.append_log(
                    "WARN",
                    "DNS 全部失败且无域名 IP 未获响应（连通性未知）：无链路假死独立证据，不消耗主动断线额度。",
                );
            }
            ConnectivityKind::MixedFailure => {
                self.store.append_log(
                    "WARN",
                    "DNS 与传输混合异常：结论不充分，不消耗主动断线额度。",
                );
            }
            ConnectivityKind::Online
                if self
                    .last_connectivity
                    .is_some_and(ConnectivityKind::is_dns_unresolved) =>
            {
                self.store.append_log("INFO", "DNS 与外网连通性已恢复。");
            }
            _ => {}
        }
        self.last_connectivity = Some(connectivity);
    }

    /// 周期性旧服务冲突检测（每 10s 刷新缓存）。
    fn check_legacy_conflict_periodic(&mut self, now: Instant) -> Option<String> {
        let due = self
            .last_legacy_check
            .is_none_or(|at| now.saturating_duration_since(at) >= LEGACY_CHECK_INTERVAL);
        if due {
            return self.check_legacy_conflict_now(now);
        }
        self.legacy_conflict_reason.clone()
    }

    /// 操作前即时旧服务冲突复核（绕过 10s 缓存，直接查询 SCM）。
    fn check_legacy_conflict_now(&mut self, now: Instant) -> Option<String> {
        self.last_legacy_check = Some(now);
        let conflict = (self.legacy_checker)();
        if conflict != self.legacy_conflict_reason {
            self.legacy_conflict_reason = conflict.clone();
            self.http = None;
            if let Some(reason) = &conflict {
                self.store.append_log(
                    "ERROR",
                    &format!("检测到旧服务冲突（{reason}）；为避免两个守护者争抢 Wi-Fi，已停止一切网络操作。"),
                );
            } else {
                self.store
                    .append_log("INFO", "旧版服务冲突已解除，恢复网络操作。");
            }
        }
        self.legacy_conflict_reason.clone()
    }

    fn publish_conflict(&mut self, cfg: &crate::store::Config, reason: String) {
        self.publish(StatusSnapshot {
            updated_at: Utc::now(),
            state: "旧服务冲突".into(),
            detail: format!("检测到{reason}；为避免两个守护者争抢 Wi-Fi，本进程已停止网络操作。"),
            enabled: cfg.enabled,
            wifi_profile: cfg.wifi_profile.clone(),
            wifi_state: "未检测".into(),
            direct_online: false,
            dns_failure: false,
            connectivity: None,
            portal_state: "未检测".into(),
            paused_reason: self.policy.paused_reason.clone(),
            submission_pending: self.policy.is_submission_pending(),
            total_attempts: self.policy.total_attempts,
            disconnect_attempts: self.policy.disconnect_attempts,
            last_recovery_seconds: self.last_recovery_seconds,
            last_recovery_at: self.last_recovery_at,
        });
    }

    fn ensure_http_client(&mut self, link: &WifiLink) {
        #[cfg(test)]
        if self.test_http.is_some() {
            return;
        }
        if self.http.as_ref().is_some_and(|c| c.matches_link(link)) {
            return;
        }
        self.http = DirectHttpClient::from_link(link).ok();
    }

    fn active_http(&self) -> Option<&dyn HttpTransport> {
        #[cfg(test)]
        if let Some(mock) = &self.test_http {
            return Some(mock.as_ref());
        }
        self.http.as_ref().map(|c| c as &dyn HttpTransport)
    }

    fn log_if_changed(&mut self, level: &str, msg: &str) {
        if self.last_state_line != msg {
            self.store.append_log(level, msg);
            self.last_state_line = msg.to_string();
        }
    }

    fn publish(&mut self, snap: StatusSnapshot) {
        let _ = self.store.save_status(&snap);
        self.last_snapshot = Some(snap);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::{HttpResponse, TransportError};
    use crate::portal::{Credentials, PORTAL_ORIGIN};
    use crate::store::Config;
    use std::net::Ipv4Addr;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicU32;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn isolated_store(tag: &str) -> Store {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("veyrix-svc-{tag}-{stamp}"));
        let store = Store::at(&dir);
        store.ensure_dirs().unwrap();
        let cfg = Config {
            enabled: true,
            interface_id: "12345678-9abc-def0-1234-56789abcdef0".into(),
            wifi_profile: "csust-bg".into(),
            reclaim_other_profiles: true,
            ignore_profiles: vec![],
            allow_active_disconnect: true,
            keep_awake_on_ac: true,
            portal_origin: PORTAL_ORIGIN.into(),
        };
        store.save_config(&cfg).unwrap();
        // 直接写入 DPAPI 密文凭据（不收紧目录 ACL，确保非管理员单测可清理临时目录）
        let creds = Credentials {
            username: "20230001".into(),
            password: "secret".into(),
        };
        let plain = serde_json::to_vec(&creds).unwrap();
        let cipher = crate::store::dpapi_protect_local_machine(&plain).unwrap();
        std::fs::write(store.cred_path(), cipher).unwrap();
        store
    }

    struct FakeWifi {
        state: Arc<Mutex<WifiState>>,
        connect_calls: Arc<AtomicU32>,
        disconnect_calls: Arc<AtomicU32>,
    }

    impl WifiBackend for FakeWifi {
        fn read_link(&self, _interface_id: &str, _primary_profile: &str) -> Result<WifiLink> {
            Ok(WifiLink {
                state: self.state.lock().unwrap().clone(),
                address: Some(Ipv4Addr::new(10, 10, 20, 30)),
                if_index: 7,
                dns_servers: vec![Ipv4Addr::new(10, 0, 0, 1)],
            })
        }

        fn connect(
            &self,
            _interface_id: &str,
            _profile: &str,
            _force_reclaim: bool,
        ) -> Result<WifiActionResult> {
            self.connect_calls.fetch_add(1, Ordering::SeqCst);
            Ok(WifiActionResult::Issued)
        }

        fn disconnect(&self, _interface_id: &str, _profile: &str) -> Result<WifiActionResult> {
            self.disconnect_calls.fetch_add(1, Ordering::SeqCst);
            Ok(WifiActionResult::Issued)
        }
    }

    type HttpFn = Box<dyn Fn(&str) -> Result<HttpResponse, TransportError> + Send + Sync>;
    struct FakeHttp(HttpFn);
    impl HttpTransport for FakeHttp {
        fn get(&self, url: &str, _timeout: Duration) -> Result<HttpResponse, TransportError> {
            (self.0)(url)
        }
    }

    fn ok_json(body: &str) -> Result<HttpResponse, TransportError> {
        Ok(HttpResponse {
            status: 200,
            headers: vec![("Content-Type".into(), "application/javascript".into())],
            body: body.as_bytes().to_vec(),
        })
    }

    #[test]
    fn write_ahead_persist_failure_aborts_login_and_pauses_safely() {
        let store = isolated_store("wal-fail");
        // 将 guard_state.json 路径占成目录，模拟持久化原子替换失败
        std::fs::create_dir(store.guard_state_path()).unwrap();

        let login_calls = Arc::new(AtomicU32::new(0));
        let login_calls_ref = login_calls.clone();
        let http = FakeHttp(Box::new(move |url| {
            if url.contains("robots.txt") {
                Ok(HttpResponse {
                    status: 302,
                    headers: vec![("Location".into(), "https://login.csust.edu.cn/drcom".into())],
                    body: vec![],
                })
            } else if url.contains("/drcom/chkstatus") {
                ok_json(r#"dr1001({"result":0,"v4ip":"10.10.20.30"});"#)
            } else if url.contains("msftconnecttest") {
                Ok(HttpResponse {
                    status: 302,
                    headers: vec![(
                        "Location".into(),
                        "https://login.csust.edu.cn/?wlanuserip=10.10.20.30&wlanacip=10.0.0.1&wlanacname=AC01&wlanusermac=aabbccddeeff".into(),
                    )],
                    body: vec![],
                })
            } else if url.contains("/loadConfig") {
                ok_json(
                    r#"dr1001({"result":1,"data":{"en_md5":0,"password_cut":"0","enable_r3":0}})"#,
                )
            } else if url.contains("/eportal/portal/login") {
                login_calls_ref.fetch_add(1, Ordering::SeqCst);
                ok_json(r#"dr1003({"result":"1"})"#)
            } else {
                Err(TransportError::Connect("unexpected".into()))
            }
        }));

        let wifi = FakeWifi {
            state: Arc::new(Mutex::new(WifiState::Ready)),
            connect_calls: Arc::new(AtomicU32::new(0)),
            disconnect_calls: Arc::new(AtomicU32::new(0)),
        };
        let mut engine = MonitorEngine::with_components(
            store.clone(),
            Box::new(wifi),
            RecoveryPolicy::new(
                &crate::policy::PersistedGuardState::default(),
                Instant::now(),
            ),
            Box::new(|| None),
        );
        engine.test_http = Some(Box::new(http));

        engine.tick(Instant::now());
        assert_eq!(
            login_calls.load(Ordering::SeqCst),
            0,
            "写前持久化失败后绝不得发出登录请求"
        );
        assert!(engine.policy.is_paused());
        assert!(engine.policy.has_safety_pause());

        let _ = std::fs::remove_dir_all(store.root());
    }

    #[test]
    fn post_submit_persist_failure_keeps_blocking_and_retains_pending_on_disk() {
        let store = isolated_store("post-fail");
        let guard_path = store.guard_state_path();
        let login_calls = Arc::new(AtomicU32::new(0));
        let login_calls_ref = login_calls.clone();

        let http = FakeHttp(Box::new(move |url| {
            if url.contains("robots.txt") {
                Ok(HttpResponse {
                    status: 302,
                    headers: vec![("Location".into(), "https://login.csust.edu.cn/drcom".into())],
                    body: vec![],
                })
            } else if url.contains("/drcom/chkstatus") {
                ok_json(r#"dr1001({"result":0,"v4ip":"10.10.20.30"});"#)
            } else if url.contains("msftconnecttest") {
                Ok(HttpResponse {
                    status: 302,
                    headers: vec![(
                        "Location".into(),
                        "https://login.csust.edu.cn/?wlanuserip=10.10.20.30&wlanacip=10.0.0.1&wlanacname=AC01&wlanusermac=aabbccddeeff".into(),
                    )],
                    body: vec![],
                })
            } else if url.contains("/loadConfig") {
                ok_json(
                    r#"dr1001({"result":1,"data":{"en_md5":0,"password_cut":"0","enable_r3":0}})"#,
                )
            } else if url.contains("/eportal/portal/login") {
                login_calls_ref.fetch_add(1, Ordering::SeqCst);
                // 发包前写盘已成功（此时 guard_state.json 已有 submission_pending=true），
                // 现在模拟发包返回时磁盘故障导致后续写盘失败：
                let saved = std::fs::read_to_string(&guard_path).unwrap();
                assert!(saved.contains("\"submission_pending\": true"));
                std::fs::remove_file(&guard_path).unwrap();
                std::fs::create_dir(&guard_path).unwrap();
                ok_json(r#"dr1003({"result":"0","msg":"userid error2"})"#)
            } else {
                Err(TransportError::Connect("unexpected".into()))
            }
        }));

        let wifi = FakeWifi {
            state: Arc::new(Mutex::new(WifiState::Ready)),
            connect_calls: Arc::new(AtomicU32::new(0)),
            disconnect_calls: Arc::new(AtomicU32::new(0)),
        };
        let mut engine = MonitorEngine::with_components(
            store.clone(),
            Box::new(wifi),
            RecoveryPolicy::new(
                &crate::policy::PersistedGuardState::default(),
                Instant::now(),
            ),
            Box::new(|| None),
        );
        engine.test_http = Some(Box::new(http));

        let t0 = Instant::now();
        engine.tick(t0);
        assert_eq!(login_calls.load(Ordering::SeqCst), 1);
        assert!(engine.policy.is_paused());
        assert!(
            engine.policy.has_safety_pause(),
            "发包后落盘失败必须继续维持安全暂停"
        );

        // 后续任意 tick 都必须持续阻断，绝不再发送凭据
        engine.tick(t0 + Duration::from_secs(120));
        assert_eq!(login_calls.load(Ordering::SeqCst), 1);

        let _ = std::fs::remove_dir_all(store.root());
    }

    #[test]
    fn pre_action_legacy_conflict_aborts_wifi_mutation_immediately() {
        let store = isolated_store("pre-action-conflict");
        let connect_calls = Arc::new(AtomicU32::new(0));
        let conflict_flag = Arc::new(AtomicBool::new(false));
        let flag_ref = conflict_flag.clone();
        let wifi = FakeWifi {
            state: Arc::new(Mutex::new(WifiState::Disconnected)),
            connect_calls: connect_calls.clone(),
            disconnect_calls: Arc::new(AtomicU32::new(0)),
        };

        // 模拟：tick 开头检查时无冲突，紧接着旧服务启动 -> 操作前复核必须拦下 connect！
        let call_count = Arc::new(AtomicU32::new(0));
        let count_ref = call_count.clone();
        let mut engine = MonitorEngine::with_components(
            store.clone(),
            Box::new(wifi),
            RecoveryPolicy::new(
                &crate::policy::PersistedGuardState::default(),
                Instant::now(),
            ),
            Box::new(move || {
                let n = count_ref.fetch_add(1, Ordering::SeqCst);
                if n >= 1 || flag_ref.load(Ordering::SeqCst) {
                    Some("旧版服务 AutoNetGuard 正在运行".into())
                } else {
                    None
                }
            }),
        );

        engine.tick(Instant::now());
        assert_eq!(
            connect_calls.load(Ordering::SeqCst),
            0,
            "操作前复核检出旧服务冲突后绝不得执行 Wi-Fi 连接"
        );
        assert_eq!(engine.last_snapshot().unwrap().state, "旧服务冲突");

        let _ = std::fs::remove_dir_all(store.root());
    }

    #[test]
    fn reconnect_request_is_consumed_by_active_guardian() {
        let store = isolated_store("reconnect-req-svc");
        let connect_calls = Arc::new(AtomicU32::new(0));
        let wifi = FakeWifi {
            state: Arc::new(Mutex::new(WifiState::Disconnected)),
            connect_calls: connect_calls.clone(),
            disconnect_calls: Arc::new(AtomicU32::new(0)),
        };
        let mut engine = MonitorEngine::with_components(
            store.clone(),
            Box::new(wifi),
            RecoveryPolicy::new(
                &crate::policy::PersistedGuardState::default(),
                Instant::now(),
            ),
            Box::new(|| None),
        );

        let t0 = Instant::now();
        engine.tick(t0);
        assert_eq!(connect_calls.load(Ordering::SeqCst), 1);
        // 冷却期内普通 tick 不会重复连接
        engine.tick(t0 + Duration::from_millis(500));
        assert_eq!(connect_calls.load(Ordering::SeqCst), 1);

        // 管理员通过 reconnect.req 委托后，守护者在下一轮立即消费并执行重连
        store.write_reconnect_request().unwrap();
        engine.tick(t0 + Duration::from_millis(800));
        assert_eq!(connect_calls.load(Ordering::SeqCst), 2);
        assert!(!store.reconnect_request_path().exists());

        let _ = std::fs::remove_dir_all(store.root());
    }
}
