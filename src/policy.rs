use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::portal::{LoginOutcome, PortalState};
use crate::probe::ConnectivityKind;
use crate::wifi::WifiState;

pub const FAST_RETRY_WINDOW: Duration = Duration::from_secs(15);
pub const FAST_RETRY_DELAY: Duration = Duration::from_secs(2);
pub const BACKOFF_CEILING: Duration = Duration::from_secs(60);

pub const STALLED_OBSERVATION: Duration = Duration::from_secs(30);
pub const STALLED_ROUND_THRESHOLD: u32 = 3;
pub const DISCONNECT_ATTEMPT_CAP: u32 = 3;
pub const DISCONNECT_COOLDOWN: Duration = Duration::from_secs(120);
pub const ONLINE_RESET_DURATION: Duration = Duration::from_secs(60);

pub const SUBMISSION_MAX_PER_OUTAGE: u32 = 3;
pub const SUBMISSION_UNKNOWN_RETRY_COOLDOWN: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observation {
    pub wifi: WifiState,
    pub direct_online: bool,
    pub portal: PortalState,
    /// 外网探测的结构化分类（区分纯 DNS、连通性未知、混合异常、HTTP/TLS 异常与纯传输不可达）。
    pub connectivity: ConnectivityKind,
    /// 无域名公网 IP 存活探测结果；仅在全传输不可达且双 IP 均不可达时才具备黑洞佐证。
    pub ip_liveness_reachable: Option<bool>,
    /// 门户 `/drcom/chkstatus` 是否同样因传输层超时/连接失败而不可达。
    pub portal_transport_unreachable: bool,
}

/// 主动断线兜底的独立准入条件：
/// 严禁仅凭纯 DNS 故障（公网 IP 仍可达）、DNS 成功后的 TLS/HTTP 失败、无门户佐证的异常或单点 IP 不可达就断开 Wi-Fi。
/// 必须同时满足：
/// 1) Wi-Fi 已就绪且外网不在线；
/// 2) 外网探测未出现 DNS 成功后的 HTTP/TLS 响应（允许 `TransportUnreachable`，以及黑洞期间外网 DNS 缓存过期后退化出的 `MixedFailure` / `ConnectivityUnknown`）；
/// 3) 全部无域名公网 IP 存活探针均确认 TCP 不可达（排除纯 DNS / WFP 53 拦截与局部路由故障）；
/// 4) 具备门户侧独立佐证：门户已登录（数据面黑洞）或门户自身同样传输不可达。
pub fn is_active_disconnect_admitted(obs: &Observation) -> bool {
    obs.wifi == WifiState::Ready
        && !obs.direct_online
        && matches!(
            obs.connectivity,
            ConnectivityKind::TransportUnreachable
                | ConnectivityKind::ConnectivityUnknown
                | ConnectivityKind::MixedFailure
        )
        && obs.ip_liveness_reachable == Some(false)
        && (obs.portal == PortalState::LoggedIn || obs.portal_transport_unreachable)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryAction {
    None,
    ConnectPrimaryWifi,
    ReclaimPrimaryWifi { from_profile: String },
    Authenticate,
    RecheckPortal,
    DisconnectWifi,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicySettings {
    pub enabled: bool,
    pub has_credentials: bool,
    pub allow_active_disconnect: bool,
    pub reclaim_other_profiles: bool,
    pub ignore_profiles: Vec<String>,
}

impl PolicySettings {
    pub fn should_reclaim(&self, current_profile: &str) -> bool {
        self.reclaim_other_profiles
            && !self
                .ignore_profiles
                .iter()
                .any(|p| p.eq_ignore_ascii_case(current_profile))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LegacyGuardState {
    pub paused_reason: Option<String>,
    pub disconnect_attempts: u32,
    pub submission_pending: bool,
    pub submission_attempts: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyHandoff {
    pub before: LegacyGuardState,
    pub after: LegacyGuardState,
    pub completed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedGuardState {
    #[serde(default)]
    pub unblock_generation: u64,
    #[serde(default)]
    pub legacy_imported: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_handoff: Option<LegacyHandoff>,
    #[serde(default)]
    pub submission_in_flight: bool,
    #[serde(default)]
    pub auth_not_before_ms: Option<i64>,
    #[serde(default)]
    pub disconnect_not_before_ms: Option<i64>,
    pub paused_reason: Option<String>,
    pub disconnect_attempts: u32,
    pub submission_pending: bool,
    pub submission_attempts: u32,
}

impl PersistedGuardState {
    /// 失败关闭：无法确认历史状态时，按“已暂停认证”处理，绝不回退到可自动发包的默认态。
    pub fn blocked(reason: impl Into<String>) -> Self {
        Self {
            paused_reason: Some(reason.into()),
            ..Self::default()
        }
    }

    /// 保守合并（用于 `AutoNetGuard` → `Veyrix` 迁移或回退校验）：
    /// 保留任一方的安全暂停原因与待决标记，不同来源的提交/断线计数保守累加，绝不因新建目录而清零安全态。
    pub fn merge_conservative(&self, legacy: &Self) -> Self {
        Self {
            paused_reason: self
                .paused_reason
                .clone()
                .or_else(|| legacy.paused_reason.clone()),
            disconnect_attempts: self
                .disconnect_attempts
                .saturating_add(legacy.disconnect_attempts),
            submission_pending: self.submission_pending || legacy.submission_pending,
            submission_attempts: self
                .submission_attempts
                .saturating_add(legacy.submission_attempts),
            submission_in_flight: self.submission_in_flight || legacy.submission_in_flight,
            auth_not_before_ms: self.auth_not_before_ms.max(legacy.auth_not_before_ms),
            disconnect_not_before_ms: self
                .disconnect_not_before_ms
                .max(legacy.disconnect_not_before_ms),
            ..self.clone()
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct PendingSubmission {
    retry_at: Instant,
    next_recheck_at: Instant,
    recheck_count: u32,
    attempts: u32,
    /// 标记本次提交是否已通过写前持久化提前递增过 attempts，避免记录结果时重复计数。
    pre_committed: bool,
}

#[derive(Debug, Clone)]
pub struct Decision {
    pub action: RecoveryAction,
    pub reason: String,
    pub recovered_after_secs: Option<f64>,
    pub persisted_changed: bool,
}

pub struct RecoveryPolicy {
    pub paused_reason: Option<String>,
    pub disconnect_attempts: u32,
    pub next_disconnect_at: Option<Instant>,
    pub outage_since: Option<Instant>,
    pub total_attempts: u32,

    online_since: Option<Instant>,
    stalled_since: Option<Instant>,
    stalled_rounds: u32,

    wifi_attempts: u32,
    next_wifi_at: Option<Instant>,

    auth_attempts: u32,
    auth_failures_before_submit: u32,
    unblock_generation: u64,
    legacy_imported: bool,
    auth_not_before_ms: Option<i64>,
    disconnect_not_before_ms: Option<i64>,
    next_auth_at: Option<Instant>,

    pending: Option<PendingSubmission>,
    /// 本地安全暂停（持久化失败/状态不可信）。不能被磁盘上的旧状态“顺手”解除。
    safety_pause: bool,
}

impl RecoveryPolicy {
    pub fn new(persisted: &PersistedGuardState, now: Instant) -> Self {
        let next_disconnect_at = if persisted.disconnect_attempts > 0 {
            Some(restore_deadline(
                now,
                persisted.disconnect_not_before_ms,
                DISCONNECT_COOLDOWN,
            ))
        } else {
            None
        };
        let pending = if persisted.submission_pending {
            Some(PendingSubmission {
                retry_at: restore_deadline(
                    now,
                    persisted.auth_not_before_ms,
                    SUBMISSION_UNKNOWN_RETRY_COOLDOWN,
                ),
                next_recheck_at: now + Duration::from_secs(2),
                recheck_count: 0,
                attempts: persisted.submission_attempts.max(1),
                pre_committed: false,
            })
        } else {
            None
        };
        Self {
            paused_reason: persisted.paused_reason.clone().or_else(|| {
                persisted
                    .submission_in_flight
                    .then(|| "上次认证在结果持久化前中止，核验后执行 veyrix unblock".into())
            }),
            unblock_generation: persisted.unblock_generation,
            legacy_imported: persisted.legacy_imported,
            auth_not_before_ms: persisted.auth_not_before_ms,
            disconnect_not_before_ms: persisted.disconnect_not_before_ms,
            disconnect_attempts: persisted.disconnect_attempts,
            next_disconnect_at,
            outage_since: None,
            total_attempts: 0,
            online_since: None,
            stalled_since: None,
            stalled_rounds: 0,
            wifi_attempts: 0,
            next_wifi_at: None,
            auth_attempts: persisted.submission_attempts,
            auth_failures_before_submit: 0,
            next_auth_at: persisted
                .auth_not_before_ms
                .map(|at| restore_deadline(now, Some(at), BACKOFF_CEILING)),
            pending,
            safety_pause: false,
        }
    }

    pub fn snapshot_persisted(&self) -> PersistedGuardState {
        PersistedGuardState {
            unblock_generation: self.unblock_generation,
            legacy_imported: self.legacy_imported,
            legacy_handoff: None,
            submission_in_flight: self.pending.is_some_and(|p| p.pre_committed),
            auth_not_before_ms: self.auth_not_before_ms,
            disconnect_not_before_ms: self.disconnect_not_before_ms,
            paused_reason: self.paused_reason.clone(),
            disconnect_attempts: self.disconnect_attempts,
            submission_pending: self.pending.is_some(),
            submission_attempts: self
                .pending
                .as_ref()
                .map(|p| p.attempts)
                .unwrap_or(self.auth_attempts),
        }
    }

    /// 同步外部管理命令（如 `veyrix unblock`）对暂停状态的解除。
    pub fn sync_external_unblock(&mut self, external: &PersistedGuardState) {
        if external.unblock_generation > self.unblock_generation && external.paused_reason.is_none()
        {
            self.unblock_generation = external.unblock_generation;
            self.safety_pause = false;
            self.paused_reason = None;
            self.pending = None;
            self.auth_attempts = 0;
            self.auth_failures_before_submit = 0;
            self.auth_not_before_ms = None;
            self.next_auth_at = None;
        }
    }

    /// 构造凭据发送前的写前持久化快照：提前置 `submission_pending = true` 并递增尝试次数。
    /// 若写入磁盘失败，调用方必须中止发包并调用 `pause_with_reason`。
    pub fn prepare_pending_submission(&self) -> PersistedGuardState {
        let next_attempts = self
            .pending
            .as_ref()
            .map(|p| p.attempts)
            .unwrap_or(self.auth_attempts)
            .saturating_add(1);
        PersistedGuardState {
            submission_pending: true,
            submission_in_flight: true,
            submission_attempts: next_attempts,
            auth_not_before_ms: Some(wall_deadline(SUBMISSION_UNKNOWN_RETRY_COOLDOWN)),
            ..self.snapshot_persisted()
        }
    }

    /// 写前持久化成功后提交内存待决态；随后才允许向门户发送 `:802/login`。
    pub fn commit_pending_submission(&mut self, now: Instant) {
        let next_attempts = self
            .pending
            .as_ref()
            .map(|p| p.attempts)
            .unwrap_or(self.auth_attempts)
            .saturating_add(1);
        self.pending = Some(PendingSubmission {
            retry_at: now + SUBMISSION_UNKNOWN_RETRY_COOLDOWN,
            next_recheck_at: now + Duration::from_secs(2),
            recheck_count: 0,
            attempts: next_attempts,
            pre_committed: true,
        });
        self.auth_attempts = next_attempts;
        self.auth_not_before_ms = Some(wall_deadline(SUBMISSION_UNKNOWN_RETRY_COOLDOWN));
    }

    pub fn is_paused(&self) -> bool {
        self.paused_reason.is_some()
    }

    pub fn is_submission_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// 是否存在“因持久化失败而本地暂停”的标记（磁盘上可能尚未记录）。
    pub fn has_safety_pause(&self) -> bool {
        self.safety_pause
    }

    /// 安全暂停已成功落盘后调用：后续可由显式 `veyrix unblock` 正常解除。
    pub fn mark_safety_pause_persisted(&mut self) {
        self.safety_pause = false;
    }

    /// 持久化失败或状态不可信时的强制安全暂停：保持待决/尝试证据不丢，立即停止一切认证动作。
    pub fn pause_with_reason(&mut self, reason: impl Into<String>) {
        self.safety_pause = true;
        self.paused_reason = Some(reason.into());
        self.next_auth_at = None;
        self.clear_stalled();
    }

    /// 把自由文本暂停原因归类为稳定码，供快照/前端按码映射文案（关键词只在此一处）。
    pub fn paused_code_for(reason: Option<&str>) -> Option<&'static str> {
        let value = reason?;
        let code = if value.contains("写入") || value.contains("持久化") {
            "storage_write"
        } else if value.contains("缺失")
            || value.contains("损坏")
            || value.contains("不可读")
            || value.contains("无法验证")
        {
            "state_unreadable"
        } else if value.contains("未确认") || value.contains("结果未知") {
            "login_unknown"
        } else if value.contains("凭据") || value.contains("密码") || value.contains("账号") {
            "credentials_rejected"
        } else if value.contains("VLAN") || value.contains("MAC") || value.contains("绑定") {
            "binding_rejected"
        } else if value.contains("人工验证") || value.contains("验证码") {
            "manual_verification"
        } else if value.contains("协议") || value.contains("TLS") {
            "protocol_changed"
        } else if value.contains("旧版冲突") {
            "legacy_conflict"
        } else if value.contains("旧版") || value.contains("回退") {
            "legacy_record"
        } else if value.contains("暂时异常") {
            "portal_temporary"
        } else {
            "unknown"
        };
        Some(code)
    }

    pub fn decide(&mut self, obs: &Observation, cfg: &PolicySettings, now: Instant) -> Decision {
        let mut persisted_changed = false;

        // 1. 外网直连正常：清零故障态与待决提交；持续在线 60s 后重置断线额度。
        if obs.direct_online {
            let recovered_after_secs = self.outage_since.map(|s| {
                ((now.saturating_duration_since(s)).as_secs_f64() * 100.0).round() / 100.0
            });
            let since = self.online_since.unwrap_or(now);
            if self.pending.is_some() && !self.is_paused() {
                self.pending = None;
                self.auth_not_before_ms = None;
                persisted_changed = true;
            }
            self.reset_transient();
            self.online_since = Some(since);
            if self.disconnect_attempts > 0
                && now.saturating_duration_since(since) >= ONLINE_RESET_DURATION
            {
                self.disconnect_attempts = 0;
                self.next_disconnect_at = None;
                self.disconnect_not_before_ms = None;
                persisted_changed = true;
            }
            if self.auth_attempts > 0
                && !self.is_paused()
                && now.saturating_duration_since(since) >= ONLINE_RESET_DURATION
            {
                self.auth_attempts = 0;
                self.auth_not_before_ms = None;
                persisted_changed = true;
            }
            return Decision {
                action: RecoveryAction::None,
                reason: "外网在线".into(),
                recovered_after_secs,
                persisted_changed,
            };
        }

        self.online_since = None;

        if !cfg.enabled {
            self.reset_transient();
            return Decision {
                action: RecoveryAction::None,
                reason: "自动恢复已暂停".into(),
                recovered_after_secs: None,
                persisted_changed: false,
            };
        }

        // 2. 处理其他 Wi-Fi：在忽略名单外且开启自动拉回时，主动拉回主校园 SSID。
        if let WifiState::OtherProfile(current) = &obs.wifi {
            if !cfg.should_reclaim(current) {
                self.reset_transient();
                return Decision {
                    action: RecoveryAction::None,
                    reason: format!("保留当前网络（{current}）"),
                    recovered_after_secs: None,
                    persisted_changed: false,
                };
            }
            self.outage_since.get_or_insert(now);
            self.clear_stalled();
            if let Some(next) = self.next_wifi_at
                && now < next
            {
                return Decision {
                    action: RecoveryAction::None,
                    reason: format!("等待拉回主 SSID 冷却（当前 {current}）"),
                    recovered_after_secs: None,
                    persisted_changed: false,
                };
            }
            return Decision {
                action: RecoveryAction::ReclaimPrimaryWifi {
                    from_profile: current.clone(),
                },
                reason: format!("检测到切至 {current}，拉回主校园 Wi-Fi"),
                recovered_after_secs: None,
                persisted_changed: false,
            };
        }

        self.outage_since.get_or_insert(now);

        // 3. Wi-Fi 链路本身未就绪：优先处理连接或等待，不提交凭据。
        match &obs.wifi {
            WifiState::Disconnected => {
                self.clear_stalled();
                if let Some(next) = self.next_wifi_at
                    && now < next
                {
                    return Decision {
                        action: RecoveryAction::None,
                        reason: "等待 Wi-Fi 重连冷却".into(),
                        recovered_after_secs: None,
                        persisted_changed: false,
                    };
                }
                return Decision {
                    action: RecoveryAction::ConnectPrimaryWifi,
                    reason: "校园 Wi-Fi 未连接，请求重连".into(),
                    recovered_after_secs: None,
                    persisted_changed: false,
                };
            }
            WifiState::Associating => {
                self.clear_stalled();
                return Decision {
                    action: RecoveryAction::None,
                    reason: "Wi-Fi 正在关联/认证，等待完成".into(),
                    recovered_after_secs: None,
                    persisted_changed: false,
                };
            }
            WifiState::WaitingForAddress => {
                self.clear_stalled();
                return Decision {
                    action: RecoveryAction::None,
                    reason: "Wi-Fi 已关联，等待 DHCP 分配 IPv4".into(),
                    recovered_after_secs: None,
                    persisted_changed: false,
                };
            }
            WifiState::Unavailable => {
                self.clear_stalled();
                return Decision {
                    action: RecoveryAction::None,
                    reason: "目标无线网卡暂不可用".into(),
                    recovered_after_secs: None,
                    persisted_changed: false,
                };
            }
            WifiState::OtherProfile(_) => unreachable!(),
            WifiState::Ready => {}
        }

        // 4. 若认证已安全暂停，优先级高于待决复检：绝不发起认证或重试，也不主动断线。
        if let Some(reason) = self.paused_reason.clone() {
            self.clear_stalled();
            return Decision {
                action: RecoveryAction::None,
                reason: format!("认证已安全暂停：{reason}"),
                recovered_after_secs: None,
                persisted_changed: false,
            };
        }

        // 5. Wi-Fi 已就绪，检查是否处于“提交结果未知”待决态。
        if let Some(pending) = self.pending {
            self.clear_stalled();
            if obs.portal == PortalState::LoggedIn {
                self.pending = None;
                return Decision {
                    action: RecoveryAction::None,
                    reason: "只读复检确认门户已登录，解除待决状态".into(),
                    recovered_after_secs: None,
                    persisted_changed: true,
                };
            }
            if now >= pending.next_recheck_at && pending.recheck_count < 2 {
                return Decision {
                    action: RecoveryAction::RecheckPortal,
                    reason: format!(
                        "提交结果未知，执行第 {} 次只读复检",
                        pending.recheck_count + 1
                    ),
                    recovered_after_secs: None,
                    persisted_changed: false,
                };
            }
            if pending.attempts >= SUBMISSION_MAX_PER_OUTAGE {
                let reason =
                    "连续凭据提交结果均未确认且达到上限，已暂停认证，请排查后执行 veyrix unblock"
                        .to_string();
                self.paused_reason = Some(reason.clone());
                self.pending = None;
                return Decision {
                    action: RecoveryAction::None,
                    reason,
                    recovered_after_secs: None,
                    persisted_changed: true,
                };
            }
            if now >= pending.retry_at
                && obs.portal == PortalState::NeedsLogin
                && pending.recheck_count >= 2
                && cfg.has_credentials
                && !self.is_paused()
            {
                return Decision {
                    action: RecoveryAction::Authenticate,
                    reason: "待决复检仍未登录且冷却已满，执行受控重试".into(),
                    recovered_after_secs: None,
                    persisted_changed: false,
                };
            }
            if now >= pending.next_recheck_at {
                return Decision {
                    action: RecoveryAction::RecheckPortal,
                    reason: "待决等待期间继续低频只读复检".into(),
                    recovered_after_secs: None,
                    persisted_changed: false,
                };
            }
            return Decision {
                action: RecoveryAction::None,
                reason: "上次凭据提交结果未确认，等待复检/冷却".into(),
                recovered_after_secs: None,
                persisted_changed: false,
            };
        }

        if !cfg.has_credentials {
            self.clear_stalled();
            return Decision {
                action: RecoveryAction::None,
                reason: "尚未配置校园网凭据，请运行 veyrix setup".into(),
                recovered_after_secs: None,
                persisted_changed: false,
            };
        }

        // 6. 明确需要登录：执行 Dr.COM 认证。
        // 门户走校园本地 DNS；外网 DNS 在未认证状态下本就可能被网关拦截，不能据此阻止登录。
        if obs.portal == PortalState::NeedsLogin {
            self.clear_stalled();
            if self.auth_attempts >= SUBMISSION_MAX_PER_OUTAGE {
                let reason =
                    "本次断网的认证提交次数已达上限，请核验后执行 veyrix unblock".to_string();
                self.paused_reason = Some(reason.clone());
                return Decision {
                    action: RecoveryAction::None,
                    reason,
                    recovered_after_secs: None,
                    persisted_changed: true,
                };
            }
            if let Some(next) = self.next_auth_at
                && now < next
            {
                return Decision {
                    action: RecoveryAction::None,
                    reason: "等待认证退避冷却".into(),
                    recovered_after_secs: None,
                    persisted_changed: false,
                };
            }
            return Decision {
                action: RecoveryAction::Authenticate,
                reason: "门户显示未登录，提交认证".into(),
                recovered_after_secs: None,
                persisted_changed: false,
            };
        }

        // 7. 若未满足双 IP + 门户独立黑洞准入条件，则按细分类保留额度、绝不累计卡死窗口。
        if !is_active_disconnect_admitted(obs) {
            self.clear_stalled();
            if obs.connectivity.is_dns_unresolved() {
                let reason = match obs.connectivity {
                    ConnectivityKind::DnsFailure => {
                        "DNS 解析故障（IP 链路可达）：不计入断网判定，保留主动断线额度"
                    }
                    ConnectivityKind::ConnectivityUnknown => {
                        "DNS 全部失败且连通性未知：无独立链路假死证据，保留主动断线额度"
                    }
                    ConnectivityKind::MixedFailure => {
                        "DNS 与传输混合异常：结论不充分，保留主动断线额度"
                    }
                    _ => unreachable!(),
                };
                return Decision {
                    action: RecoveryAction::None,
                    reason: reason.into(),
                    recovered_after_secs: None,
                    persisted_changed: false,
                };
            }

            if obs.connectivity == ConnectivityKind::HttpOrTlsFailure {
                return Decision {
                    action: RecoveryAction::None,
                    reason: "DNS 已解析但 HTTP/TLS 响应异常：不视为物理链路假死，保留主动断线额度"
                        .into(),
                    recovered_after_secs: None,
                    persisted_changed: false,
                };
            }

            return Decision {
                action: RecoveryAction::None,
                reason: "外网异常但未满足主动断线独立准入条件（IP 存活仍可达或缺少门户黑洞佐证），继续观察"
                    .into(),
                recovered_after_secs: None,
                persisted_changed: false,
            };
        }

        if !cfg.allow_active_disconnect {
            self.clear_stalled();
            return Decision {
                action: RecoveryAction::None,
                reason: "外网不可达但已关闭主动断线兜底".into(),
                recovered_after_secs: None,
                persisted_changed: false,
            };
        }

        let stalled_since = *self.stalled_since.get_or_insert(now);
        self.stalled_rounds += 1;

        if self.disconnect_attempts >= DISCONNECT_ATTEMPT_CAP {
            return Decision {
                action: RecoveryAction::None,
                reason: format!(
                    "主动断线额度已用尽（{}/{DISCONNECT_ATTEMPT_CAP}），继续观察外网",
                    self.disconnect_attempts
                ),
                recovered_after_secs: None,
                persisted_changed: false,
            };
        }

        if self.stalled_rounds < STALLED_ROUND_THRESHOLD
            || now.saturating_duration_since(stalled_since) < STALLED_OBSERVATION
        {
            return Decision {
                action: RecoveryAction::None,
                reason: format!(
                    "外网异常观察中（第 {} 轮，已持续 {}s / {}s）",
                    self.stalled_rounds,
                    now.saturating_duration_since(stalled_since).as_secs(),
                    STALLED_OBSERVATION.as_secs()
                ),
                recovered_after_secs: None,
                persisted_changed: false,
            };
        }

        if let Some(next) = self.next_disconnect_at
            && now < next
        {
            return Decision {
                action: RecoveryAction::None,
                reason: format!(
                    "等待主动断线冷却（剩余 {}s）",
                    next.saturating_duration_since(now).as_secs()
                ),
                recovered_after_secs: None,
                persisted_changed: false,
            };
        }

        Decision {
            action: RecoveryAction::DisconnectWifi,
            reason: "连续外网异常达到阈值，主动断开重连校园 Wi-Fi".into(),
            recovered_after_secs: None,
            persisted_changed: false,
        }
    }

    pub fn record_wifi_attempt(&mut self, now: Instant) {
        self.total_attempts += 1;
        self.wifi_attempts += 1;
        let delay = self.retry_delay(self.wifi_attempts, now);
        self.next_wifi_at = Some(now + delay);
    }

    pub fn record_disconnect_attempt(&mut self, now: Instant) -> bool {
        self.total_attempts += 1;
        self.disconnect_attempts += 1;
        self.next_disconnect_at = Some(now + DISCONNECT_COOLDOWN);
        self.disconnect_not_before_ms = Some(wall_deadline(DISCONNECT_COOLDOWN));
        self.clear_stalled();
        true
    }

    pub fn record_recheck_result(&mut self, state: PortalState, now: Instant) -> bool {
        let Some(pending) = &mut self.pending else {
            return false;
        };
        if state == PortalState::LoggedIn {
            self.pending = None;
            return true;
        }
        pending.recheck_count += 1;
        pending.next_recheck_at = match pending.recheck_count {
            1 => now + Duration::from_secs(4), // 发送后 +2s 第一次，再 +4s（约 +6s）第二次
            _ => now + Duration::from_secs(30),
        };
        false
    }

    /// 记录认证结果，返回是否需要落盘更新持久化守卫状态。
    pub fn record_login_outcome(&mut self, outcome: &LoginOutcome, now: Instant) -> bool {
        if matches!(outcome, LoginOutcome::PreSubmitAborted(_)) {
            // 写前闸门中止：凭据未发出，不增加总发包尝试，也不覆盖已置位的安全暂停。
            return false;
        }
        self.total_attempts += 1;
        match outcome {
            LoginOutcome::Accepted => {
                let changed = self.pending.is_some();
                self.pending = None;
                self.auth_not_before_ms = None;
                self.next_auth_at = None;
                changed
            }
            LoginOutcome::RejectedCredentials(_)
            | LoginOutcome::RejectedBinding(_)
            | LoginOutcome::NeedsInteraction(_)
            | LoginOutcome::UnsupportedProtocol(_) => {
                self.paused_reason = Some(outcome.summary());
                self.pending = None;
                self.auth_not_before_ms = None;
                true
            }
            LoginOutcome::SubmissionUnknown(_) => {
                let attempts = match self.pending {
                    Some(p) if p.pre_committed => p.attempts,
                    Some(p) => p.attempts.saturating_add(1),
                    None => self.auth_attempts.saturating_add(1),
                };
                self.pending = Some(PendingSubmission {
                    retry_at: now + SUBMISSION_UNKNOWN_RETRY_COOLDOWN,
                    next_recheck_at: now + Duration::from_secs(2),
                    recheck_count: 0,
                    attempts,
                    pre_committed: false,
                });
                self.auth_attempts = attempts;
                self.auth_not_before_ms = Some(wall_deadline(SUBMISSION_UNKNOWN_RETRY_COOLDOWN));
                true
            }
            LoginOutcome::PreconditionNotMet(_) | LoginOutcome::TransientError(_) => {
                let submitted = self.pending.is_some_and(|p| p.pre_committed);
                if submitted {
                    self.pending = None;
                    let delay = self.retry_delay(self.auth_attempts, now);
                    self.next_auth_at = Some(now + delay);
                    self.auth_not_before_ms = Some(wall_deadline(delay));
                } else {
                    self.auth_failures_before_submit =
                        self.auth_failures_before_submit.saturating_add(1);
                    let delay = self.retry_delay(self.auth_failures_before_submit, now);
                    self.next_auth_at = Some(now + delay);
                }
                submitted
            }
            LoginOutcome::PreSubmitAborted(_) => unreachable!(),
        }
    }

    fn retry_delay(&self, attempts: u32, now: Instant) -> Duration {
        let in_fast_window = self
            .outage_since
            .is_some_and(|s| now.saturating_duration_since(s) < FAST_RETRY_WINDOW);
        if in_fast_window {
            return FAST_RETRY_DELAY;
        }
        let shift = attempts.saturating_sub(3).min(3);
        let secs = (10u64 << shift).min(BACKOFF_CEILING.as_secs());
        Duration::from_secs(secs)
    }

    fn clear_stalled(&mut self) {
        self.stalled_since = None;
        self.stalled_rounds = 0;
    }

    fn reset_transient(&mut self) {
        self.outage_since = None;
        self.total_attempts = 0;
        self.wifi_attempts = 0;
        self.next_wifi_at = None;
        self.auth_failures_before_submit = 0;
        self.clear_stalled();
    }
}

fn wall_deadline(delay: Duration) -> i64 {
    chrono::Utc::now().timestamp_millis() + delay.as_millis() as i64
}

fn restore_deadline(now: Instant, wall_ms: Option<i64>, limit: Duration) -> Instant {
    let remaining = wall_ms.map_or(limit, |at| {
        let ms = at
            .saturating_sub(chrono::Utc::now().timestamp_millis())
            .max(0);
        Duration::from_millis(ms as u64).min(limit)
    });
    now + remaining
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_cfg() -> PolicySettings {
        PolicySettings {
            enabled: true,
            has_credentials: true,
            allow_active_disconnect: true,
            reclaim_other_profiles: true,
            ignore_profiles: vec!["MyPhone".into()],
        }
    }

    fn obs(
        wifi: WifiState,
        direct_online: bool,
        portal: PortalState,
        connectivity: ConnectivityKind,
        ip_liveness_reachable: Option<bool>,
        portal_transport_unreachable: bool,
    ) -> Observation {
        Observation {
            wifi,
            direct_online,
            portal,
            connectivity,
            ip_liveness_reachable,
            portal_transport_unreachable,
        }
    }

    #[test]
    fn reclaims_other_campus_ssid_but_respects_ignore_list() {
        let t0 = Instant::now();
        let mut p = RecoveryPolicy::new(&PersistedGuardState::default(), t0);
        let cfg = default_cfg();

        // 同校其他配置 -> 立即拉回主 SSID
        let other = obs(
            WifiState::OtherProfile("CSUST-5G".into()),
            false,
            PortalState::Unknown,
            ConnectivityKind::TransportUnreachable,
            None,
            false,
        );
        let d = p.decide(&other, &cfg, t0);
        assert_eq!(
            d.action,
            RecoveryAction::ReclaimPrimaryWifi {
                from_profile: "CSUST-5G".into()
            }
        );

        // 忽略名单中的手机热点 -> 礼让不拉回
        let phone = obs(
            WifiState::OtherProfile("myphone".into()),
            false,
            PortalState::Unknown,
            ConnectivityKind::TransportUnreachable,
            None,
            false,
        );
        let d2 = p.decide(&phone, &cfg, t0 + Duration::from_secs(2));
        assert_eq!(d2.action, RecoveryAction::None);
    }

    #[test]
    fn terminal_rejection_pauses_auth_but_still_reconnects_wifi() {
        let t0 = Instant::now();
        let mut p = RecoveryPolicy::new(&PersistedGuardState::default(), t0);
        let cfg = default_cfg();

        let changed = p.record_login_outcome(
            &LoginOutcome::RejectedBinding("只能绑定指定的VLAN设备".into()),
            t0,
        );
        assert!(changed);
        assert!(p.is_paused());

        // 已连 Wi-Fi 但未登录 -> 不发密码
        let d = p.decide(
            &obs(
                WifiState::Ready,
                false,
                PortalState::NeedsLogin,
                ConnectivityKind::HttpOrTlsFailure,
                None,
                false,
            ),
            &cfg,
            t0 + Duration::from_secs(2),
        );
        assert_eq!(d.action, RecoveryAction::None);

        // Wi-Fi 断开 -> 仍允许重连 Wi-Fi
        let d2 = p.decide(
            &obs(
                WifiState::Disconnected,
                false,
                PortalState::Unknown,
                ConnectivityKind::TransportUnreachable,
                None,
                false,
            ),
            &cfg,
            t0 + Duration::from_secs(4),
        );
        assert_eq!(d2.action, RecoveryAction::ConnectPrimaryWifi);
    }

    #[test]
    fn submission_unknown_rechecks_readonly_before_controlled_retry() {
        let t0 = Instant::now();
        let mut p = RecoveryPolicy::new(&PersistedGuardState::default(), t0);
        let cfg = default_cfg();
        let needs_login = obs(
            WifiState::Ready,
            false,
            PortalState::NeedsLogin,
            ConnectivityKind::HttpOrTlsFailure,
            None,
            false,
        );

        assert!(p.record_login_outcome(&LoginOutcome::SubmissionUnknown("timeout".into()), t0));
        // 1s 时等待
        assert_eq!(
            p.decide(&needs_login, &cfg, t0 + Duration::from_secs(1))
                .action,
            RecoveryAction::None
        );
        // 2s 时只读复检
        assert_eq!(
            p.decide(&needs_login, &cfg, t0 + Duration::from_secs(2))
                .action,
            RecoveryAction::RecheckPortal
        );
        p.record_recheck_result(PortalState::NeedsLogin, t0 + Duration::from_secs(2));
        // 6s 时第二次只读复检
        assert_eq!(
            p.decide(&needs_login, &cfg, t0 + Duration::from_secs(6))
                .action,
            RecoveryAction::RecheckPortal
        );
        p.record_recheck_result(PortalState::NeedsLogin, t0 + Duration::from_secs(6));
        // 60s 冷却满后才允许第二次受控提交
        assert_eq!(
            p.decide(&needs_login, &cfg, t0 + Duration::from_secs(61))
                .action,
            RecoveryAction::Authenticate
        );
    }

    #[test]
    fn dns_failure_unknown_mixed_and_http_tls_never_disconnect_or_consume_budget() {
        let t0 = Instant::now();
        let mut p = RecoveryPolicy::new(&PersistedGuardState::default(), t0);
        let cfg = default_cfg();

        let cases = [
            obs(
                WifiState::Ready,
                false,
                PortalState::Unknown,
                ConnectivityKind::DnsFailure,
                Some(true),
                false,
            ),
            // OPEN-001：三级 DNS 全失败且缺少门户黑洞佐证 -> 连通性未知，绝不主动断线
            obs(
                WifiState::Ready,
                false,
                PortalState::Unknown,
                ConnectivityKind::ConnectivityUnknown,
                Some(false),
                false,
            ),
            // 混合失败：部分 DNS、部分传输/TLS（或无域名 IP 仍可达） -> 绝不主动断线
            obs(
                WifiState::Ready,
                false,
                PortalState::Unknown,
                ConnectivityKind::MixedFailure,
                None,
                false,
            ),
            obs(
                WifiState::Ready,
                false,
                PortalState::LoggedIn,
                ConnectivityKind::MixedFailure,
                Some(true),
                false,
            ),
            // DNS 已解析但 HTTP/TLS 失败 -> 不视为物理链路假死，绝不主动断线
            obs(
                WifiState::Ready,
                false,
                PortalState::LoggedIn,
                ConnectivityKind::HttpOrTlsFailure,
                None,
                false,
            ),
            // 外网域名超时但无域名公网 IP 仍可达 -> 未满足独立准入，绝不主动断线
            obs(
                WifiState::Ready,
                false,
                PortalState::LoggedIn,
                ConnectivityKind::TransportUnreachable,
                Some(true),
                false,
            ),
        ];

        for (case_idx, sample) in cases.iter().enumerate() {
            let base = t0 + Duration::from_secs(case_idx as u64 * 200);
            for step in 0..5 {
                let d = p.decide(sample, &cfg, base + Duration::from_secs(step * 15));
                assert_eq!(d.action, RecoveryAction::None);
                assert_eq!(p.disconnect_attempts, 0);
            }
        }

        // 只有在满足独立准入条件（全传输不可达 + 双 IP 不可达 + 门户已登录或门户传输不可达）后，
        // 才从 0 开始累计 30s + 3 轮窗口并触发主动断线。
        let blackhole = obs(
            WifiState::Ready,
            false,
            PortalState::LoggedIn,
            ConnectivityKind::TransportUnreachable,
            Some(false),
            false,
        );
        let resumed = t0 + Duration::from_secs(1200);
        assert_eq!(
            p.decide(&blackhole, &cfg, resumed).action,
            RecoveryAction::None
        );
        assert_eq!(
            p.decide(&blackhole, &cfg, resumed + Duration::from_secs(15))
                .action,
            RecoveryAction::None
        );
        assert_eq!(
            p.decide(&blackhole, &cfg, resumed + Duration::from_secs(30))
                .action,
            RecoveryAction::DisconnectWifi
        );
    }

    #[test]
    fn portal_transport_unreachable_with_ip_blackhole_admits_active_disconnect() {
        let t0 = Instant::now();
        let mut p = RecoveryPolicy::new(&PersistedGuardState::default(), t0);
        let cfg = default_cfg();
        let blackhole = obs(
            WifiState::Ready,
            false,
            PortalState::Unknown,
            ConnectivityKind::TransportUnreachable,
            Some(false),
            true,
        );
        assert!(is_active_disconnect_admitted(&blackhole));
        assert_eq!(p.decide(&blackhole, &cfg, t0).action, RecoveryAction::None);
        assert_eq!(
            p.decide(&blackhole, &cfg, t0 + Duration::from_secs(15))
                .action,
            RecoveryAction::None
        );
        assert_eq!(
            p.decide(&blackhole, &cfg, t0 + Duration::from_secs(30))
                .action,
            RecoveryAction::DisconnectWifi
        );
    }

    #[test]
    fn restart_with_pending_submission_rechecks_before_resend() {
        let t0 = Instant::now();
        let persisted = PersistedGuardState {
            submission_pending: true,
            submission_attempts: 1,
            ..PersistedGuardState::default()
        };
        let mut p = RecoveryPolicy::new(&persisted, t0);
        let cfg = default_cfg();
        let needs_login = obs(
            WifiState::Ready,
            false,
            PortalState::NeedsLogin,
            ConnectivityKind::HttpOrTlsFailure,
            None,
            false,
        );

        // 重启后 2s 内不得立刻重发，只能等待/只读复检。
        assert_eq!(
            p.decide(&needs_login, &cfg, t0 + Duration::from_secs(1))
                .action,
            RecoveryAction::None
        );
        assert_eq!(
            p.decide(&needs_login, &cfg, t0 + Duration::from_secs(2))
                .action,
            RecoveryAction::RecheckPortal
        );
        p.record_recheck_result(PortalState::NeedsLogin, t0 + Duration::from_secs(2));
        assert_eq!(
            p.decide(&needs_login, &cfg, t0 + Duration::from_secs(6))
                .action,
            RecoveryAction::RecheckPortal
        );
        p.record_recheck_result(PortalState::NeedsLogin, t0 + Duration::from_secs(6));
        assert_eq!(
            p.decide(&needs_login, &cfg, t0 + Duration::from_secs(60))
                .action,
            RecoveryAction::Authenticate
        );
    }

    #[test]
    fn pre_commit_does_not_double_count_submission_unknown() {
        let t0 = Instant::now();
        let mut p = RecoveryPolicy::new(&PersistedGuardState::default(), t0);
        let pre = p.prepare_pending_submission();
        assert!(pre.submission_pending);
        assert_eq!(pre.submission_attempts, 1);

        p.commit_pending_submission(t0);
        assert!(p.is_submission_pending());
        assert_eq!(p.snapshot_persisted().submission_attempts, 1);

        p.record_login_outcome(&LoginOutcome::SubmissionUnknown("lost".into()), t0);
        assert_eq!(p.snapshot_persisted().submission_attempts, 1);
    }

    #[test]
    fn rejected_credentials_pause_once_without_retry() {
        let t0 = Instant::now();
        let mut p = RecoveryPolicy::new(&PersistedGuardState::default(), t0);
        let cfg = default_cfg();
        let needs_login = obs(
            WifiState::Ready,
            false,
            PortalState::NeedsLogin,
            ConnectivityKind::HttpOrTlsFailure,
            None,
            false,
        );

        let changed = p.record_login_outcome(
            &LoginOutcome::RejectedCredentials("请核对校园网账号或密码".into()),
            t0,
        );
        assert!(changed);
        assert!(p.is_paused());

        // 之后无论过多久都不得再次提交（必须人工 unblock）。
        for secs in [1u64, 60, 600, 86_400] {
            let d = p.decide(&needs_login, &cfg, t0 + Duration::from_secs(secs));
            assert_eq!(d.action, RecoveryAction::None);
            assert!(d.reason.contains("安全暂停"));
        }
    }

    #[test]
    fn external_unblock_keeps_disconnect_budget() {
        let t0 = Instant::now();
        let mut p = RecoveryPolicy::new(&PersistedGuardState::default(), t0);
        p.record_login_outcome(&LoginOutcome::RejectedBinding("vlan".into()), t0);
        p.disconnect_attempts = 2;
        assert!(p.is_paused());

        p.sync_external_unblock(&PersistedGuardState {
            unblock_generation: 1,
            ..PersistedGuardState::default()
        });
        assert!(!p.is_paused());
        assert_eq!(p.disconnect_attempts, 2, "解除认证暂停不应重置断线额度");
    }

    #[test]
    fn persist_failure_forces_safe_pause_and_keeps_pending_evidence() {
        let t0 = Instant::now();
        let mut p = RecoveryPolicy::new(&PersistedGuardState::default(), t0);
        p.commit_pending_submission(t0);
        p.record_login_outcome(&LoginOutcome::SubmissionUnknown("timeout".into()), t0);
        assert!(p.is_submission_pending());

        // 发送后落盘失败：强制阻断，同时保留 pending 与 submission_attempts 证据不丢。
        p.pause_with_reason("无法写入守卫状态文件");
        assert!(p.is_paused());
        assert!(p.is_submission_pending());
        assert_eq!(p.snapshot_persisted().submission_attempts, 1);

        // 磁盘上的旧状态没有暂停标记，也不能解除本地安全暂停。
        p.sync_external_unblock(&PersistedGuardState::default());
        assert!(p.is_paused(), "持久化失败的安全暂停不能被旧状态解除");

        let needs_login = obs(
            WifiState::Ready,
            false,
            PortalState::NeedsLogin,
            ConnectivityKind::HttpOrTlsFailure,
            None,
            false,
        );
        // 安全暂停优先级高于待决复检，绝不发起任何认证或重试动作。
        assert_eq!(
            p.decide(&needs_login, &default_cfg(), t0 + Duration::from_secs(60))
                .action,
            RecoveryAction::None
        );
    }

    #[test]
    fn conservative_merge_preserves_all_safety_budgets_and_pauses() {
        let current = PersistedGuardState {
            paused_reason: None,
            disconnect_attempts: 1,
            submission_pending: false,
            submission_attempts: 1,
            ..PersistedGuardState::default()
        };
        let legacy = PersistedGuardState {
            paused_reason: Some("凭据被拒绝".into()),
            disconnect_attempts: 2,
            submission_pending: true,
            submission_attempts: 3,
            ..PersistedGuardState::default()
        };
        let merged = current.merge_conservative(&legacy);
        assert_eq!(merged.paused_reason.as_deref(), Some("凭据被拒绝"));
        assert_eq!(merged.disconnect_attempts, 3);
        assert!(merged.submission_pending);
        assert_eq!(merged.submission_attempts, 4);
    }

    #[test]
    fn transient_responses_use_one_submission_each_and_stop_at_cap_after_restart() {
        let start = Instant::now();
        let mut policy = RecoveryPolicy::new(&PersistedGuardState::default(), start);
        let needs_login = obs(
            WifiState::Ready,
            false,
            PortalState::NeedsLogin,
            ConnectivityKind::HttpOrTlsFailure,
            None,
            false,
        );
        let transient = LoginOutcome::TransientError("temporary backend failure".into());
        for attempt in 1..=SUBMISSION_MAX_PER_OUTAGE {
            let now = start + Duration::from_secs(u64::from(attempt) * 120);
            assert_eq!(
                policy.decide(&needs_login, &default_cfg(), now).action,
                RecoveryAction::Authenticate
            );
            policy.commit_pending_submission(now);
            assert!(policy.record_login_outcome(&transient, now));
            let mut saved = policy.snapshot_persisted();
            assert_eq!(saved.submission_attempts, attempt);
            assert!(!saved.submission_pending);
            // Backoff persisted by the previous process has already elapsed.
            saved.auth_not_before_ms = Some(chrono::Utc::now().timestamp_millis() - 1);
            policy = RecoveryPolicy::new(&saved, now);
        }
        let now = start + Duration::from_secs(480);
        assert_eq!(
            policy.decide(&needs_login, &default_cfg(), now).action,
            RecoveryAction::None
        );
        assert!(policy.is_paused());
    }

    #[test]
    fn explicit_generation_clears_pending_only_and_preserves_disconnect_cooldown() {
        let now = Instant::now();
        let saved = PersistedGuardState {
            submission_pending: true,
            submission_attempts: 1,
            disconnect_attempts: 2,
            disconnect_not_before_ms: Some(wall_deadline(Duration::from_secs(30))),
            ..PersistedGuardState::default()
        };
        let mut policy = RecoveryPolicy::new(&saved, now);
        let deadline = policy.next_disconnect_at.unwrap();
        assert!(deadline > now && deadline < now + Duration::from_secs(31));
        policy.sync_external_unblock(&PersistedGuardState::default());
        assert!(policy.is_submission_pending());
        policy.sync_external_unblock(&PersistedGuardState {
            unblock_generation: 1,
            ..saved
        });
        assert!(!policy.is_submission_pending());
        assert_eq!(policy.disconnect_attempts, 2);
        assert_eq!(policy.next_disconnect_at, Some(deadline));
    }

    #[test]
    fn stalled_wifi_triggers_disconnect_after_30s_and_3_rounds_then_resets_after_60s_online() {
        let t0 = Instant::now();
        let mut p = RecoveryPolicy::new(&PersistedGuardState::default(), t0);
        let cfg = default_cfg();
        let stalled = obs(
            WifiState::Ready,
            false,
            PortalState::LoggedIn,
            ConnectivityKind::TransportUnreachable,
            Some(false),
            false,
        );

        assert_eq!(p.decide(&stalled, &cfg, t0).action, RecoveryAction::None);
        assert_eq!(
            p.decide(&stalled, &cfg, t0 + Duration::from_secs(15))
                .action,
            RecoveryAction::None
        );
        assert_eq!(
            p.decide(&stalled, &cfg, t0 + Duration::from_secs(30))
                .action,
            RecoveryAction::DisconnectWifi
        );
        p.record_disconnect_attempt(t0 + Duration::from_secs(30));
        assert_eq!(p.disconnect_attempts, 1);

        let online = obs(
            WifiState::Ready,
            true,
            PortalState::LoggedIn,
            ConnectivityKind::Online,
            None,
            false,
        );
        let d_rec = p.decide(&online, &cfg, t0 + Duration::from_secs(40));
        assert_eq!(d_rec.recovered_after_secs, Some(40.0));
        assert_eq!(p.disconnect_attempts, 1);
        let d_reset = p.decide(&online, &cfg, t0 + Duration::from_secs(100));
        assert!(d_reset.persisted_changed);
        assert_eq!(p.disconnect_attempts, 0);
    }

    #[test]
    fn portal_needs_login_authenticates_even_when_public_dns_fails() {
        let t0 = Instant::now();
        let mut p = RecoveryPolicy::new(&PersistedGuardState::default(), t0);
        let cfg = default_cfg();

        for connectivity in [
            ConnectivityKind::ConnectivityUnknown,
            ConnectivityKind::MixedFailure,
            ConnectivityKind::DnsFailure,
        ] {
            let sample = obs(
                WifiState::Ready,
                false,
                PortalState::NeedsLogin,
                connectivity,
                Some(false),
                false,
            );
            let d = p.decide(&sample, &cfg, t0 + Duration::from_secs(2));
            assert_eq!(
                d.action,
                RecoveryAction::Authenticate,
                "门户明确返回 NeedsLogin 时，外网 {connectivity:?} 不应阻止认证提交"
            );
        }
    }

    #[test]
    fn blackhole_survives_dns_cache_expiration_across_stalled_window() {
        let t0 = Instant::now();
        let mut p = RecoveryPolicy::new(&PersistedGuardState::default(), t0);
        let cfg = default_cfg();

        // 复现真实断网过程：首轮双外网命中缓存为 TransportUnreachable，随后缓存逐个过期退化为
        // MixedFailure -> ConnectivityUnknown，但双公网 IP 均确认不可达且门户佐证黑洞。
        let round1 = obs(
            WifiState::Ready,
            false,
            PortalState::LoggedIn,
            ConnectivityKind::TransportUnreachable,
            Some(false),
            false,
        );
        let round2 = obs(
            WifiState::Ready,
            false,
            PortalState::LoggedIn,
            ConnectivityKind::MixedFailure,
            Some(false),
            false,
        );
        let round3 = obs(
            WifiState::Ready,
            false,
            PortalState::Unknown,
            ConnectivityKind::ConnectivityUnknown,
            Some(false),
            true,
        );

        assert_eq!(p.decide(&round1, &cfg, t0).action, RecoveryAction::None);
        assert_eq!(
            p.decide(&round2, &cfg, t0 + Duration::from_secs(15)).action,
            RecoveryAction::None
        );
        assert_eq!(
            p.decide(&round3, &cfg, t0 + Duration::from_secs(30)).action,
            RecoveryAction::DisconnectWifi
        );
    }
}
