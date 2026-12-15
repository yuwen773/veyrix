mod desktop;

use std::any::Any;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use windows_service::service::{
    ServiceAccess, ServiceAction, ServiceActionType, ServiceDependency, ServiceErrorControl,
    ServiceFailureActions, ServiceFailureResetPeriod, ServiceInfo, ServiceStartType, ServiceState,
    ServiceType,
};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
use windows_sys::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
use windows_sys::Win32::System::Services::{
    ChangeServiceConfigW, CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceConfig2W,
    SC_MANAGER_CONNECT, SERVICE_CHANGE_CONFIG, SERVICE_CONFIG_DESCRIPTION, SERVICE_DESCRIPTIONW,
    SERVICE_QUERY_CONFIG,
};

use crate::interlock::{self, InstallLease};
use crate::service::SERVICE_NAME;
use crate::store::{
    GuardMigrationOutcome, LEGACY_AUTONETGUARD_DATA_DIR, Store, atomic_write,
    ensure_secure_directory, pin_directory, set_directory_acl, verify_directory_acl,
    verify_object_acl, verify_regular_object,
};

/// 全部需与 Veyrix 严格互斥的旧版服务名（原 C# `AutoNet` 与过渡版 Rust `AutoNetGuard`）。
pub const LEGACY_SERVICE_NAMES: [&str; 2] = ["AutoNet", "AutoNetGuard"];
pub const INSTALL_DIR: &str = r"C:\Program Files\Veyrix";
pub const EXE_NAME: &str = "veyrix.exe";
pub const DISPLAY_NAME: &str = "Veyrix 校园网自愈守护";
pub const SERVICE_DESCRIPTION: &str =
    "Veyrix — Quietly resilient. 自动重连主校园 Wi-Fi 并维持 CSUST Dr.COM 认证（不重置网卡）。";

pub use veyrix_proto::ScmState;

fn is_service_missing(err: &windows_service::Error) -> bool {
    matches!(err, windows_service::Error::Winapi(io_err) if io_err.raw_os_error() == Some(1060))
}

pub fn query_service_state(name: &str) -> ScmState {
    let Ok(manager) = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
    else {
        return ScmState::NotInstalled;
    };
    let Ok(service) = manager.open_service(name, ServiceAccess::QUERY_STATUS) else {
        return ScmState::NotInstalled;
    };
    match service.query_status() {
        Ok(st) => match st.current_state {
            ServiceState::Running => ScmState::Running,
            ServiceState::Stopped => ScmState::Stopped,
            _ => ScmState::Other,
        },
        Err(_) => ScmState::Other,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LegacyServiceStatus {
    pub name: &'static str,
    pub installed: bool,
    pub state: ScmState,
    pub start_type: Option<ServiceStartType>,
}

impl LegacyServiceStatus {
    /// 旧服务是否会在开机时自动启动。
    pub fn auto_starts(&self) -> bool {
        matches!(
            self.start_type,
            Some(
                ServiceStartType::AutoStart
                    | ServiceStartType::BootStart
                    | ServiceStartType::SystemStart
            )
        )
    }

    /// 严格冲突判定（用于安装期、启动期与运行期复核）：
    /// - 正在运行（`Running`）或处于 SCM 过渡/暂停状态（`Other`）；
    /// - 已安装且启动类型无法确认（失败关闭）或设为开机自启（`AutoStart`/`BootStart`/`SystemStart`）。
    ///
    /// 仅当未安装，或明确为 `Stopped` 且 `OnDemand`/`Disabled` 时才视为无冲突。
    pub fn conflicts(&self) -> bool {
        matches!(self.state, ScmState::Running | ScmState::Other)
            || (self.installed && (self.start_type.is_none() || self.auto_starts()))
    }

    pub fn summary(&self) -> String {
        let start_type = self
            .start_type
            .map(|t| format!("{t:?}"))
            .unwrap_or_else(|| "未知".into());
        format!(
            "旧版服务 `{}`（状态：{}，启动类型：{start_type}）",
            self.name,
            self.state.label()
        )
    }
}

pub fn legacy_service_status_for(name: &'static str) -> LegacyServiceStatus {
    let not_installed = LegacyServiceStatus {
        name,
        installed: false,
        state: ScmState::NotInstalled,
        start_type: None,
    };
    // 无法确认时按“存在且状态未知”失败关闭，防止漏掉并发旧服务。
    let unknown = LegacyServiceStatus {
        name,
        installed: true,
        state: ScmState::Other,
        start_type: None,
    };
    let Ok(manager) = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
    else {
        return unknown;
    };
    let service = match manager.open_service(
        name,
        ServiceAccess::QUERY_STATUS | ServiceAccess::QUERY_CONFIG,
    ) {
        Ok(service) => service,
        Err(err) if is_service_missing(&err) => return not_installed,
        Err(_) => return unknown,
    };
    let state = service
        .query_status()
        .map(|st| match st.current_state {
            ServiceState::Running => ScmState::Running,
            ServiceState::Stopped => ScmState::Stopped,
            _ => ScmState::Other,
        })
        .unwrap_or(ScmState::Other);
    let start_type = service.query_config().ok().map(|cfg| cfg.start_type);
    LegacyServiceStatus {
        name,
        installed: true,
        state,
        start_type,
    }
}

/// 返回所有旧版服务的当前状态列表（用于 `status` 展示与安装检查）。
pub fn require_service_disabled(name: &str, allow_missing: bool) -> Result<()> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
    let service = match manager.open_service(
        name,
        ServiceAccess::QUERY_STATUS | ServiceAccess::QUERY_CONFIG,
    ) {
        Ok(service) => service,
        Err(err) if allow_missing && is_service_missing(&err) => return Ok(()),
        Err(err) => return Err(err).with_context(|| format!("无法确认 {name} 已停写")),
    };
    if service.query_status()?.current_state != ServiceState::Stopped
        || service.query_config()?.start_type != ServiceStartType::Disabled
    {
        bail!("迁移前须停止并禁用 {name}");
    }
    Ok(())
}

pub fn all_legacy_statuses() -> Vec<LegacyServiceStatus> {
    LEGACY_SERVICE_NAMES
        .iter()
        .map(|&name| legacy_service_status_for(name))
        .collect()
}

/// 返回首个存在冲突的旧版服务（任一旧服务运行、过渡态、开机自启或查询失败即返回 `Some`）。
pub fn find_legacy_conflict() -> Option<LegacyServiceStatus> {
    all_legacy_statuses().into_iter().find(|s| s.conflicts())
}

/// 升级/安装前采集的完整 SCM 与二进制快照，供失败时精确全量回滚。
#[derive(Debug, Clone)]
pub struct ScmConfigSnapshot {
    pub existed: bool,
    pub was_running: bool,
    pub had_previous_binary: bool,
    pub service_type: ServiceType,
    pub start_type: ServiceStartType,
    pub error_control: ServiceErrorControl,
    pub raw_binary_path: OsString,
    pub dependencies: Vec<ServiceDependency>,
    pub display_name: OsString,
    pub account_name: Option<OsString>,
    pub description: Option<OsString>,
    pub failure_actions: Option<ServiceFailureActions>,
}

impl ScmConfigSnapshot {
    pub fn fresh_install(had_previous_binary: bool) -> Self {
        Self {
            existed: false,
            was_running: false,
            had_previous_binary,
            service_type: ServiceType::OWN_PROCESS,
            start_type: ServiceStartType::AutoStart,
            error_control: ServiceErrorControl::Normal,
            raw_binary_path: OsString::new(),
            dependencies: Vec::new(),
            display_name: OsString::new(),
            account_name: None,
            description: None,
            failure_actions: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct InstallJournal {
    version: u32,
    original: ServiceRestorePoint,
    modifying: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ServiceRestorePoint {
    existed: bool,
    was_running: bool,
    had_previous_binary: bool,
    service_type: u32,
    start_type: u32,
    error_control: u32,
    raw_binary_path: OsString,
    dependencies: Vec<OsString>,
    display_name: OsString,
    account_name: Option<OsString>,
    description: Option<OsString>,
    failure_actions: Option<FailureActionsRestorePoint>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FailureActionsRestorePoint {
    reset_period: u32,
    reboot_msg: Option<OsString>,
    command: Option<OsString>,
    actions: Vec<(i32, u32)>,
}

impl From<&ScmConfigSnapshot> for ServiceRestorePoint {
    fn from(snap: &ScmConfigSnapshot) -> Self {
        Self {
            existed: snap.existed,
            was_running: snap.was_running,
            had_previous_binary: snap.had_previous_binary,
            service_type: snap.service_type.bits(),
            start_type: snap.start_type.to_raw(),
            error_control: snap.error_control.to_raw(),
            raw_binary_path: snap.raw_binary_path.clone(),
            dependencies: snap
                .dependencies
                .iter()
                .map(ServiceDependency::to_system_identifier)
                .collect(),
            display_name: snap.display_name.clone(),
            account_name: snap.account_name.clone(),
            description: snap.description.clone(),
            failure_actions: snap.failure_actions.as_ref().map(|actions| {
                FailureActionsRestorePoint {
                    reset_period: actions.reset_period.to_raw(),
                    reboot_msg: actions.reboot_msg.clone(),
                    command: actions.command.clone(),
                    actions: actions
                        .actions
                        .iter()
                        .flatten()
                        .map(|action| {
                            (action.action_type.to_raw(), action.delay.as_millis() as u32)
                        })
                        .collect(),
                }
            }),
        }
    }
}

impl ServiceRestorePoint {
    fn decode(&self) -> Result<ScmConfigSnapshot> {
        let failure_actions = self
            .failure_actions
            .as_ref()
            .map(|actions| -> Result<_> {
                Ok(ServiceFailureActions {
                    reset_period: ServiceFailureResetPeriod::from_raw(actions.reset_period),
                    reboot_msg: actions.reboot_msg.clone(),
                    command: actions.command.clone(),
                    actions: Some(
                        actions
                            .actions
                            .iter()
                            .map(|&(kind, delay)| {
                                Ok(ServiceAction {
                                    action_type: ServiceActionType::from_raw(kind)?,
                                    delay: Duration::from_millis(u64::from(delay)),
                                })
                            })
                            .collect::<Result<Vec<_>>>()?,
                    ),
                })
            })
            .transpose()?;
        if self.existed && failure_actions.is_none() {
            bail!("安装日志缺少失败动作快照");
        }
        Ok(ScmConfigSnapshot {
            existed: self.existed,
            was_running: self.was_running,
            had_previous_binary: self.had_previous_binary,
            service_type: ServiceType::from_bits(self.service_type).context("无效的服务类型")?,
            start_type: ServiceStartType::from_raw(self.start_type)?,
            error_control: ServiceErrorControl::from_raw(self.error_control)?,
            raw_binary_path: self.raw_binary_path.clone(),
            dependencies: self
                .dependencies
                .iter()
                .cloned()
                .map(ServiceDependency::from_system_identifier)
                .collect(),
            display_name: self.display_name.clone(),
            account_name: self.account_name.clone(),
            description: self.description.clone(),
            failure_actions,
        })
    }
}

#[derive(Debug, Default, Clone)]
pub struct RollbackReport {
    pub restored: Vec<String>,
    pub failed: Vec<String>,
}

impl RollbackReport {
    pub fn format_summary(&self) -> String {
        if self.failed.is_empty() {
            if self.restored.is_empty() {
                "无需回滚（尚未修改二进制或服务配置）".into()
            } else {
                format!("已完整回滚：{}", self.restored.join("；"))
            }
        } else {
            format!(
                "部分回滚失败！已恢复：[{}]；失败项：[{}]",
                self.restored.join("；"),
                self.failed.join("；")
            )
        }
    }
}

#[derive(Debug, Clone)]
pub struct InstallOutcome {
    pub migrated_guard_state: GuardMigrationOutcome,
    pub start_type: ServiceStartType,
    pub configured: bool,
}

/// SCM 安装/升级操作的内部抽象层：生产使用 `Win32ScmOps`，单测可注入各类故障验证回滚。
trait ScmOps {
    fn acquire_install_lock(&mut self) -> Result<Box<dyn Any>>;
    fn find_legacy_conflict(&self) -> Option<String>;
    fn prepare_storage_and_acls(&mut self) -> Result<()>;
    fn load_journal(&mut self) -> Result<Option<InstallJournal>>;
    fn save_journal(&mut self, journal: &InstallJournal) -> Result<()>;
    fn clear_journal(&mut self) -> Result<()>;
    fn lock_idle_guardian(&self) -> Result<Box<dyn Any>>;
    fn validate_config(&self) -> Result<bool>;
    fn migrate_legacy_guard_state(&mut self) -> Result<GuardMigrationOutcome>;
    fn snapshot_existing(&self) -> Result<ScmConfigSnapshot>;
    fn check_foreground_guardian_conflict(&self, service_was_running: bool) -> Result<()>;
    fn backup_binary(&mut self) -> Result<()>;
    fn stop_existing_service(&mut self) -> Result<()>;
    fn copy_new_binary(&mut self) -> Result<()>;
    fn apply_service_config(&mut self, existed: bool, start_type: ServiceStartType) -> Result<()>;
    fn apply_description(&mut self, description: &str) -> Result<()>;
    fn apply_failure_actions(&mut self, actions: ServiceFailureActions) -> Result<()>;
    fn start_and_wait_running(&mut self, handoff: bool) -> Result<()>;

    // 回滚动作
    fn stop_service_for_rollback(&mut self) -> Result<()>;
    fn delete_created_service(&mut self) -> Result<()>;
    fn remove_new_binary(&mut self) -> Result<()>;
    fn restore_binary_from_backup(&mut self) -> Result<()>;
    fn restore_service_config(&mut self, snap: &ScmConfigSnapshot) -> Result<()>;
    fn restore_description(&mut self, desc: Option<&OsString>) -> Result<()>;
    fn restore_failure_actions(&mut self, actions: &ServiceFailureActions) -> Result<()>;
}

fn default_failure_actions() -> ServiceFailureActions {
    ServiceFailureActions {
        reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(86_400)),
        reboot_msg: None,
        command: None,
        actions: Some(vec![
            ServiceAction {
                action_type: ServiceActionType::Restart,
                delay: Duration::from_secs(5),
            },
            ServiceAction {
                action_type: ServiceActionType::Restart,
                delay: Duration::from_secs(15),
            },
            ServiceAction {
                action_type: ServiceActionType::Restart,
                delay: Duration::from_secs(60),
            },
        ]),
    }
}

fn install_with_ops(ops: &mut dyn ScmOps, allow_coexist: bool) -> Result<InstallOutcome> {
    let _install_lock = ops.acquire_install_lock()?;

    if let Some(journal) = ops.load_journal()? {
        ops.prepare_storage_and_acls()?;
        if journal.version != 1 {
            bail!("无法识别安装事务日志版本 {}", journal.version);
        }
        let report = rollback_with_ops(ops, &journal);
        if !report.failed.is_empty() {
            bail!(
                "恢复中断的安装失败，已保留备份和事务日志。{}",
                report.format_summary()
            );
        }
        ops.clear_journal()?;
        eprintln!("已恢复上一次未完成的安装。{}", report.format_summary());
    }
    let legacy = ops.find_legacy_conflict();
    if let Some(conflict) = &legacy
        && !allow_coexist
    {
        bail!(
            "检测到旧版守护冲突：{conflict}。请先完成停写，或使用 install --allow-coexist 仅安装。"
        );
    }
    if allow_coexist && legacy.is_none() {
        bail!(
            "当前没有与旧版服务（AutoNet / AutoNetGuard）的启动冲突，\
             `--allow-coexist` 没有意义；请直接运行 `veyrix install`。"
        );
    }

    ops.prepare_storage_and_acls()?;
    let configured = ops.validate_config()?;
    let snap = ops.snapshot_existing()?;
    ops.check_foreground_guardian_conflict(snap.was_running)?;
    if snap.had_previous_binary {
        ops.backup_binary()?;
    }

    let mut journal = InstallJournal {
        version: 1,
        original: (&snap).into(),
        modifying: false,
    };
    ops.save_journal(&journal)?;
    let start_type = if allow_coexist {
        ServiceStartType::OnDemand
    } else {
        ServiceStartType::AutoStart
    };
    let apply_result = (|| -> Result<GuardMigrationOutcome> {
        if snap.existed {
            ops.stop_existing_service()?;
        }
        let guardian = ops.lock_idle_guardian()?;
        let migrated = if allow_coexist {
            GuardMigrationOutcome::NotNeeded
        } else {
            ops.migrate_legacy_guard_state()?
        };
        journal.modifying = true;
        ops.save_journal(&journal)?;
        ops.copy_new_binary()?;
        ops.apply_service_config(snap.existed, start_type)?;
        ops.apply_description(SERVICE_DESCRIPTION)?;
        ops.apply_failure_actions(default_failure_actions())?;
        if !allow_coexist {
            ops.start_and_wait_running(true)?;
        }
        drop(guardian);
        ops.clear_journal()?;
        Ok(migrated)
    })();

    match apply_result {
        Ok(migrated_guard_state) => Ok(InstallOutcome {
            migrated_guard_state,
            start_type,
            configured,
        }),
        Err(err) => {
            let report = rollback_with_ops(ops, &journal);
            let summary = report.format_summary();
            if report.failed.is_empty() {
                ops.clear_journal().with_context(|| {
                    format!("已恢复安装状态但无法清理事务日志。{summary}。原始错误：{err:#}")
                })?;
            }
            Err(err.context(format!("安装/升级失败。{summary}")))
        }
    }
}

fn rollback_with_ops(ops: &mut dyn ScmOps, journal: &InstallJournal) -> RollbackReport {
    let mut report = RollbackReport::default();
    let mut record = |label: &str, result: Result<()>| match result {
        Ok(()) => report.restored.push(label.into()),
        Err(err) => report.failed.push(format!("{label}：{err:#}")),
    };

    let snap = match journal.original.decode() {
        Ok(snap) => snap,
        Err(err) => {
            record("解码安装事务快照失败", Err(err));
            return report;
        }
    };
    if snap.existed || journal.modifying {
        let stopped = ops.stop_service_for_rollback();
        let can_restore = stopped.is_ok();
        record("确认服务已停止", stopped);
        if !can_restore {
            return report;
        }
    }
    let guardian = match ops.lock_idle_guardian() {
        Ok(guardian) => guardian,
        Err(err) => {
            record("取得回滚排他操作权失败", Err(err));
            return report;
        }
    };

    if journal.modifying {
        if !snap.existed {
            record("删除本次安装的服务", ops.delete_created_service());
        }
        if snap.had_previous_binary {
            record("从备份恢复二进制", ops.restore_binary_from_backup());
        } else {
            record("清理本次安装的二进制", ops.remove_new_binary());
        }
        if snap.existed {
            record("还原服务配置", ops.restore_service_config(&snap));
            record(
                "还原服务描述",
                ops.restore_description(snap.description.as_ref()),
            );
            if let Some(actions) = &snap.failure_actions {
                record("还原失败重启策略", ops.restore_failure_actions(actions));
            }
        }
    }

    drop(guardian);
    if snap.was_running && report.failed.is_empty() {
        match ops.start_and_wait_running(false) {
            Ok(()) => report.restored.push("恢复旧版服务运行状态".into()),
            Err(err) => report.failed.push(format!("恢复旧版服务运行状态：{err:#}")),
        }
    }
    report
}

struct Win32ScmOps<'a> {
    store: &'a Store,
    install_dir: PathBuf,
    target_exe: PathBuf,
    backup_exe: PathBuf,
    current_exe: PathBuf,
    install_pins: Vec<fs::File>,
}

impl<'a> Win32ScmOps<'a> {
    fn open_manager(&self, access: ServiceManagerAccess) -> Result<ServiceManager> {
        ServiceManager::local_computer(None::<&str>, access)
            .context("打开 Windows 服务管理器失败（请使用管理员权限运行）")
    }
}

impl ScmOps for Win32ScmOps<'_> {
    fn acquire_install_lock(&mut self) -> Result<Box<dyn Any>> {
        Ok(Box::new(InstallLease::acquire()?))
    }

    fn find_legacy_conflict(&self) -> Option<String> {
        interlock::legacy_service_conflict()
    }

    fn prepare_storage_and_acls(&mut self) -> Result<()> {
        let parent = self.install_dir.parent().context("安装目录缺少父路径")?;
        self.install_pins.push(pin_directory(parent)?);
        ensure_secure_directory(&self.install_dir, true)?;
        self.install_pins.push(pin_directory(&self.install_dir)?);
        verify_directory_acl(&self.install_dir, true)?;
        for path in [&self.target_exe, &self.backup_exe] {
            if path.try_exists()? {
                verify_regular_object(path)?;
                verify_object_acl(path, true, false)?;
                set_directory_acl(path, true)?;
                verify_directory_acl(path, true)?;
            }
        }
        self.store.prepare_private_storage()?;
        self.install_pins.extend(self.store.pin_storage()?);
        Ok(())
    }

    fn load_journal(&mut self) -> Result<Option<InstallJournal>> {
        let path = self.store.install_journal_path();
        if !self.store.has_install_journal()? {
            return Ok(None);
        }
        let _pins = self.store.pin_storage()?;
        self.store.verify_runtime_storage()?;
        verify_regular_object(&path)?;
        let bytes = veyrix_fs::read_regular_bounded(&path, 1024 * 1024)
            .map_err(|error| anyhow::Error::new(error).context("读取安装日志失败"))?
            .context("安装日志文件缺失")?;
        Ok(Some(serde_json::from_slice(&bytes)?))
    }

    fn save_journal(&mut self, journal: &InstallJournal) -> Result<()> {
        atomic_write(
            &self.store.install_journal_path(),
            &serde_json::to_vec(journal)?,
        )
    }

    fn clear_journal(&mut self) -> Result<()> {
        remove_file_if_present(&self.store.install_journal_path())
    }

    fn lock_idle_guardian(&self) -> Result<Box<dyn Any>> {
        Ok(Box::new(interlock::lock_idle_guardian()?))
    }

    fn validate_config(&self) -> Result<bool> {
        let configured = self.store.load_config()?.is_some();
        self.store.load_credentials()?;
        self.store.load_guard_state()?;
        Ok(configured)
    }

    fn migrate_legacy_guard_state(&mut self) -> Result<GuardMigrationOutcome> {
        if let Some(conflict) = interlock::legacy_service_conflict() {
            bail!("迁移时旧版仍未停写：{conflict}");
        }
        let _state = self.store.lock_guard_state()?;
        let legacy = Store::at(LEGACY_AUTONETGUARD_DATA_DIR);
        if !self.store.load_guard_state()?.legacy_imported
            && legacy.guard_state_path().try_exists()?
        {
            require_service_disabled("AutoNetGuard", true)?;
        }
        self.store.migrate_legacy_guard_state_from(legacy.root())
    }

    fn snapshot_existing(&self) -> Result<ScmConfigSnapshot> {
        let had_previous_binary = self.target_exe.try_exists()?;
        let manager = self.open_manager(ServiceManagerAccess::CONNECT)?;
        let svc = match manager.open_service(
            SERVICE_NAME,
            ServiceAccess::QUERY_STATUS | ServiceAccess::QUERY_CONFIG,
        ) {
            Ok(s) => s,
            Err(err) if is_service_missing(&err) => {
                return Ok(ScmConfigSnapshot::fresh_install(had_previous_binary));
            }
            Err(err) => {
                return Err(err).context(format!("查询已有服务 `{SERVICE_NAME}` 配置失败"));
            }
        };

        let state = svc
            .query_status()
            .context("查询已有服务运行状态失败")?
            .current_state;
        if !matches!(state, ServiceState::Running | ServiceState::Stopped) {
            bail!("现有服务处于过渡状态，请在状态稳定后再安装");
        }
        let was_running = state == ServiceState::Running;
        let cfg = svc
            .query_config()
            .context("采集已有服务 SCM 配置快照失败")?;
        if cfg.service_type != ServiceType::OWN_PROCESS
            || cfg
                .account_name
                .as_ref()
                .is_some_and(|name| !name.eq_ignore_ascii_case("LocalSystem"))
        {
            bail!("仅支持升级以 LocalSystem 运行的独立 Veyrix 服务");
        }
        if was_running && cfg.start_type == ServiceStartType::Disabled {
            bail!("当前服务正在运行但启动类型为禁用，无法保证恢复原运行态");
        }
        let failure_actions = Some(
            svc.get_failure_actions()
                .context("读取已有服务失败动作失败")?,
        );
        let description = query_service_description_win32(SERVICE_NAME)?;

        Ok(ScmConfigSnapshot {
            existed: true,
            was_running,
            had_previous_binary,
            service_type: cfg.service_type,
            start_type: cfg.start_type,
            error_control: cfg.error_control,
            raw_binary_path: cfg.executable_path.into_os_string(),
            dependencies: cfg.dependencies,
            display_name: cfg.display_name,
            account_name: cfg.account_name,
            description,
            failure_actions,
        })
    }

    fn check_foreground_guardian_conflict(&self, service_was_running: bool) -> Result<()> {
        // 如果 Windows 服务本身不在运行，但全局守护互斥量被占用，说明存在前台 `veyrix run` 进程。
        if !service_was_running && interlock::is_guardian_active() {
            bail!(
                "检测到前台 `veyrix run` 守护进程正在运行；请先停止前台进程后再执行 `veyrix install`。"
            );
        }
        Ok(())
    }

    fn backup_binary(&mut self) -> Result<()> {
        copy_binary_atomically(&self.target_exe, &self.backup_exe).context("备份旧二进制失败")
    }

    fn stop_existing_service(&mut self) -> Result<()> {
        let manager = self.open_manager(ServiceManagerAccess::CONNECT)?;
        let svc = manager
            .open_service(
                SERVICE_NAME,
                ServiceAccess::QUERY_STATUS | ServiceAccess::STOP,
            )
            .context("打开已有服务以停止失败")?;
        stop_service_and_wait(&svc, Duration::from_secs(20))
    }

    fn copy_new_binary(&mut self) -> Result<()> {
        if !same_path(&self.current_exe, &self.target_exe) {
            copy_binary_atomically(&self.current_exe, &self.target_exe)
                .with_context(|| format!("复制可执行文件到 {} 失败", self.target_exe.display()))?;
        }
        Ok(())
    }

    fn apply_service_config(&mut self, existed: bool, start_type: ServiceStartType) -> Result<()> {
        let manager = self
            .open_manager(ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE)?;
        let info = ServiceInfo {
            name: OsString::from(SERVICE_NAME),
            display_name: OsString::from(DISPLAY_NAME),
            service_type: ServiceType::OWN_PROCESS,
            start_type,
            error_control: ServiceErrorControl::Normal,
            executable_path: self.target_exe.clone(),
            launch_arguments: vec![OsString::from("service")],
            dependencies: vec![
                ServiceDependency::Service(OsString::from("WlanSvc")),
                ServiceDependency::Service(OsString::from("Tcpip")),
            ],
            account_name: None, // LocalSystem
            account_password: None,
        };
        if existed {
            let svc = manager
                .open_service(SERVICE_NAME, ServiceAccess::CHANGE_CONFIG)
                .context("打开服务以更新配置失败")?;
            svc.change_config(&info).context("更新服务配置失败")?;
        } else {
            manager
                .create_service(
                    &info,
                    ServiceAccess::QUERY_STATUS
                        | ServiceAccess::START
                        | ServiceAccess::STOP
                        | ServiceAccess::CHANGE_CONFIG,
                )
                .context("创建 Windows 服务失败")?;
        }
        Ok(())
    }

    fn apply_description(&mut self, description: &str) -> Result<()> {
        let manager = self.open_manager(ServiceManagerAccess::CONNECT)?;
        let svc = manager
            .open_service(SERVICE_NAME, ServiceAccess::CHANGE_CONFIG)
            .context("打开服务以设置描述失败")?;
        svc.set_description(description)
            .context("设置服务描述失败")?;
        Ok(())
    }

    fn apply_failure_actions(&mut self, actions: ServiceFailureActions) -> Result<()> {
        let manager = self.open_manager(ServiceManagerAccess::CONNECT)?;
        let svc = manager
            .open_service(
                SERVICE_NAME,
                ServiceAccess::CHANGE_CONFIG | ServiceAccess::START,
            )
            .context("打开服务以配置失败重启策略失败")?;
        svc.update_failure_actions(actions)
            .context("配置服务异常重启策略失败")?;
        Ok(())
    }

    fn start_and_wait_running(&mut self, handoff: bool) -> Result<()> {
        let manager = self.open_manager(ServiceManagerAccess::CONNECT)?;
        let svc = manager
            .open_service(
                SERVICE_NAME,
                ServiceAccess::START | ServiceAccess::QUERY_STATUS,
            )
            .context("打开服务以启动失败")?;
        if let Some(conflict) = interlock::legacy_service_conflict() {
            bail!("旧版守护存在冲突，服务启动被阻止：{conflict}");
        }
        if svc.query_status()?.current_state == ServiceState::Running {
            bail!("服务已在安装启动授权之外启动");
        }
        let (token, _ticket) = InstallLease::service_start_ticket(handoff)?;
        svc.start(&[token]).context("启动服务失败")?;
        wait_for_state(&svc, ServiceState::Running, Duration::from_secs(20))
    }

    fn stop_service_for_rollback(&mut self) -> Result<()> {
        let manager = self.open_manager(ServiceManagerAccess::CONNECT)?;
        match manager.open_service(
            SERVICE_NAME,
            ServiceAccess::QUERY_STATUS | ServiceAccess::STOP,
        ) {
            Ok(svc) => stop_service_and_wait(&svc, Duration::from_secs(15)),
            Err(err) if is_service_missing(&err) => Ok(()),
            Err(err) => Err(err.into()),
        }
    }

    fn delete_created_service(&mut self) -> Result<()> {
        let manager = self.open_manager(ServiceManagerAccess::CONNECT)?;
        let svc = match manager.open_service(
            SERVICE_NAME,
            ServiceAccess::DELETE | ServiceAccess::QUERY_STATUS,
        ) {
            Ok(svc) => svc,
            Err(err) if is_service_missing(&err) => return Ok(()),
            Err(err) => return Err(err).context("打开待清理的新建服务失败"),
        };
        if svc.query_status()?.current_state != ServiceState::Stopped {
            bail!("待清理的新建服务尚未停止");
        }
        svc.delete().context("删除未完成创建的服务失败")?;
        Ok(())
    }

    fn remove_new_binary(&mut self) -> Result<()> {
        if same_path(&self.current_exe, &self.target_exe) && self.target_exe.try_exists()? {
            bail!("请从安装目录外运行安装器以恢复事务");
        }
        remove_file_if_present(&self.target_exe).context("删除本次安装的二进制失败")
    }

    fn restore_binary_from_backup(&mut self) -> Result<()> {
        verify_regular_object(&self.backup_exe)?;
        verify_directory_acl(&self.backup_exe, true)?;
        copy_binary_atomically(&self.backup_exe, &self.target_exe)
            .context("从受保护的备份原子恢复二进制失败")
    }

    fn restore_service_config(&mut self, snap: &ScmConfigSnapshot) -> Result<()> {
        restore_service_config_win32(SERVICE_NAME, snap)?;
        let manager = self.open_manager(ServiceManagerAccess::CONNECT)?;
        let config = manager
            .open_service(SERVICE_NAME, ServiceAccess::QUERY_CONFIG)?
            .query_config()?;
        if config.service_type != snap.service_type
            || config.start_type != snap.start_type
            || config.error_control != snap.error_control
            || config.executable_path.as_os_str() != snap.raw_binary_path
            || config.display_name != snap.display_name
            || config.dependencies != snap.dependencies
            || config.account_name != snap.account_name
        {
            bail!("还原后的 SCM 配置与快照不一致");
        }
        Ok(())
    }

    fn restore_description(&mut self, desc: Option<&OsString>) -> Result<()> {
        let manager = self.open_manager(ServiceManagerAccess::CONNECT)?;
        let svc = manager
            .open_service(SERVICE_NAME, ServiceAccess::CHANGE_CONFIG)
            .context("打开服务以还原描述失败")?;
        let text = desc
            .map(OsString::as_os_str)
            .unwrap_or_else(|| OsStr::new(""));
        svc.set_description(text).context("还原服务描述失败")?;
        if query_service_description_win32(SERVICE_NAME)?
            .as_deref()
            .unwrap_or_default()
            != text
        {
            bail!("还原后的服务描述与快照不一致");
        }
        Ok(())
    }

    fn restore_failure_actions(&mut self, actions: &ServiceFailureActions) -> Result<()> {
        let manager = self.open_manager(ServiceManagerAccess::CONNECT)?;
        let svc = manager
            .open_service(
                SERVICE_NAME,
                ServiceAccess::CHANGE_CONFIG | ServiceAccess::START,
            )
            .context("打开服务以还原失败重启策略失败")?;
        let mut restored = actions.clone();
        let clear_actions = restored.actions.as_ref().is_none_or(Vec::is_empty);
        restored.reboot_msg = Some(restored.reboot_msg.unwrap_or_default());
        restored.command = Some(restored.command.unwrap_or_default());
        restored.actions = Some(restored.actions.unwrap_or_default());
        svc.update_failure_actions(restored)
            .context("还原服务失败重启策略失败")?;
        let manager = self.open_manager(ServiceManagerAccess::CONNECT)?;
        let readback = manager
            .open_service(SERVICE_NAME, ServiceAccess::QUERY_CONFIG)?
            .get_failure_actions()?;
        let text_matches = |a: &Option<OsString>, b: &Option<OsString>| {
            a.as_deref().unwrap_or_default() == b.as_deref().unwrap_or_default()
        };
        let action_key = |a: &ServiceFailureActions| {
            a.actions
                .iter()
                .flatten()
                .map(|action| (action.action_type.to_raw(), action.delay))
                .collect::<Vec<_>>()
        };
        if (!clear_actions && readback.reset_period.to_raw() != actions.reset_period.to_raw())
            || !text_matches(&readback.command, &actions.command)
            || !text_matches(&readback.reboot_msg, &actions.reboot_msg)
            || action_key(&readback) != action_key(actions)
        {
            bail!("失败动作回读与快照不一致");
        }
        Ok(())
    }
}

pub(crate) use desktop::{enable_guard, resolve_target, verify_current_install};

pub fn install_service(store: &Store, allow_coexist: bool) -> Result<()> {
    if !store.is_default_production_location() {
        bail!("安装服务须使用固定 Veyrix 数据目录");
    }
    let install_dir = PathBuf::from(INSTALL_DIR);
    let target_exe = install_dir.join(EXE_NAME);
    let backup_exe = install_dir.join(format!("{EXE_NAME}.bak"));
    let current_exe = std::env::current_exe().context("无法获取当前可执行文件路径")?;

    let mut ops = Win32ScmOps {
        store,
        install_dir,
        target_exe: target_exe.clone(),
        backup_exe,
        current_exe,
        install_pins: Vec::new(),
    };

    let outcome = install_with_ops(&mut ops, allow_coexist)?;

    match &outcome.migrated_guard_state {
        GuardMigrationOutcome::Migrated(state) => {
            println!(
                "已从 AutoNetGuard 保守迁移安全状态（暂停={}，待决={}，提交次数={}，断线次数={}）。",
                state.paused_reason.is_some(),
                state.submission_pending,
                state.submission_attempts,
                state.disconnect_attempts
            );
        }
        GuardMigrationOutcome::BlockedFromCorruptLegacy(reason) => {
            eprintln!("警告：{reason}");
        }
        GuardMigrationOutcome::NotNeeded | GuardMigrationOutcome::AlreadyUpToDate => {}
    }

    if allow_coexist {
        println!(
            "已安装服务 `{SERVICE_NAME}` 到 {}，设为手动启动。停用旧版后可运行 `veyrix install` 启用开机自启。",
            target_exe.display()
        );
        return Ok(());
    }

    println!("安装成功！");
    println!(
        "  服务名称：{SERVICE_NAME}（运行中，启动类型：{:?}）",
        outcome.start_type
    );
    println!("  程序路径：{}", target_exe.display());
    println!("  数据目录：{}", store.root().display());
    if !outcome.configured {
        println!("  下一步：运行 `veyrix setup` 配置主校园 Wi-Fi 和账号密码。");
    }
    Ok(())
}

pub fn uninstall_service(store: &Store, purge_data: bool) -> Result<()> {
    if !store.is_default_production_location() {
        bail!("卸载服务须使用固定 Veyrix 数据目录");
    }
    let _install_lock = InstallLease::acquire()?;
    if store.has_install_journal()? {
        bail!("存在未完成的安装事务，请先执行 install 恢复");
    }
    if purge_data {
        crate::store::validate_purge_target(store.root())?;
    }
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .context("打开 Windows 服务管理器失败（请使用管理员权限运行）")?;

    let service = confirmed_uninstall_target(manager.open_service(
        SERVICE_NAME,
        ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE,
    ))?;
    if let Some(svc) = &service {
        stop_service_and_wait(svc, Duration::from_secs(20))?;
    }
    let _guardian = interlock::lock_idle_guardian()?;
    if let Some(svc) = service {
        if svc.query_status()?.current_state != ServiceState::Stopped {
            bail!("服务尚未停止，卸载已中止");
        }
        svc.delete().context("删除服务失败")?;
        println!("已停止并卸载服务 `{SERVICE_NAME}`。");
    } else {
        println!("服务 `{SERVICE_NAME}` 当前未安装。");
    }

    if purge_data {
        if store.root().try_exists()? {
            store.purge()?;
            println!("已清除数据目录：{}", store.root().display());
        }
    } else {
        println!(
            "已保留配置与日志目录：{}（如需清除请加 `--purge`）。",
            store.root().display()
        );
    }
    Ok(())
}

fn confirmed_uninstall_target<T>(opened: windows_service::Result<T>) -> Result<Option<T>> {
    match opened {
        Ok(service) => Ok(Some(service)),
        Err(err) if is_service_missing(&err) => Ok(None),
        Err(err) => Err(err).context("无法确认服务状态，卸载已中止"),
    }
}

/// 通过 Win32 `QueryServiceConfig2W` 读取服务原描述，供升级失败时无损还原。
fn query_service_description_win32(service_name: &str) -> Result<Option<OsString>> {
    let scm = unsafe { OpenSCManagerW(ptr::null(), ptr::null(), SC_MANAGER_CONNECT) };
    if scm.is_null() {
        return Err(std::io::Error::last_os_error()).context("OpenSCManagerW 失败");
    }
    let name_w = to_wide_nul(OsStr::new(service_name));
    let svc = unsafe { OpenServiceW(scm, name_w.as_ptr(), SERVICE_QUERY_CONFIG) };
    if svc.is_null() {
        let err = std::io::Error::last_os_error();
        unsafe { CloseServiceHandle(scm) };
        return Err(err).context("OpenServiceW(QUERY_CONFIG) 失败");
    }

    let result = (|| -> Result<Option<OsString>> {
        let mut needed = 0u32;
        let ok = unsafe {
            QueryServiceConfig2W(
                svc,
                SERVICE_CONFIG_DESCRIPTION,
                ptr::null_mut(),
                0,
                &mut needed,
            )
        };
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) || needed == 0 {
                return Ok(None);
            }
        }
        let mut buf = vec![0u8; needed as usize];
        let ok2 = unsafe {
            QueryServiceConfig2W(
                svc,
                SERVICE_CONFIG_DESCRIPTION,
                buf.as_mut_ptr(),
                needed,
                &mut needed,
            )
        };
        if ok2 == 0 {
            return Err(std::io::Error::last_os_error()).context("QueryServiceConfig2W 失败");
        }
        let desc = unsafe { &*(buf.as_ptr().cast::<SERVICE_DESCRIPTIONW>()) };
        if desc.lpDescription.is_null() {
            return Ok(None);
        }
        let mut len = 0usize;
        unsafe {
            while *desc.lpDescription.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(desc.lpDescription, len);
            Ok(Some(OsString::from_wide(slice)))
        }
    })();

    unsafe {
        CloseServiceHandle(svc);
        CloseServiceHandle(scm);
    }
    result
}

/// 通过 Win32 `ChangeServiceConfigW` 原样还原 `raw_binary_path`、启动类型、依赖与显示名，
/// 避免二次拼接引号导致原命令行参数损坏。
fn restore_service_config_win32(service_name: &str, snap: &ScmConfigSnapshot) -> Result<()> {
    let scm = unsafe { OpenSCManagerW(ptr::null(), ptr::null(), SC_MANAGER_CONNECT) };
    if scm.is_null() {
        return Err(std::io::Error::last_os_error()).context("OpenSCManagerW 失败");
    }
    let name_w = to_wide_nul(OsStr::new(service_name));
    let svc = unsafe { OpenServiceW(scm, name_w.as_ptr(), SERVICE_CHANGE_CONFIG) };
    if svc.is_null() {
        let err = std::io::Error::last_os_error();
        unsafe { CloseServiceHandle(scm) };
        return Err(err).context("OpenServiceW(CHANGE_CONFIG) 失败");
    }

    let binary_w = to_wide_nul(&snap.raw_binary_path);
    let display_w = to_wide_nul(&snap.display_name);
    let account_w = snap.account_name.as_deref().map(to_wide_nul);
    let deps_w = encode_dependencies_multi_sz(&snap.dependencies);

    let ok = unsafe {
        ChangeServiceConfigW(
            svc,
            snap.service_type.bits(),
            snap.start_type.to_raw(),
            snap.error_control.to_raw(),
            binary_w.as_ptr(),
            ptr::null(),
            ptr::null_mut(),
            deps_w.as_ptr(),
            account_w.as_ref().map_or(ptr::null(), |v| v.as_ptr()),
            ptr::null(),
            display_w.as_ptr(),
        )
    };
    let err = std::io::Error::last_os_error();
    unsafe {
        CloseServiceHandle(svc);
        CloseServiceHandle(scm);
    }
    if ok == 0 {
        return Err(err).context("ChangeServiceConfigW 还原服务配置失败");
    }
    Ok(())
}

fn encode_dependencies_multi_sz(deps: &[ServiceDependency]) -> Vec<u16> {
    let mut out = Vec::new();
    for dep in deps {
        let raw = dep.to_system_identifier();
        out.extend(raw.encode_wide());
        out.push(0);
    }
    if out.is_empty() {
        out.push(0);
    }
    out.push(0);
    out
}

fn to_wide_nul(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

fn stop_service_and_wait(
    service: &windows_service::service::Service,
    timeout: Duration,
) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        let status = service.query_status()?;
        match status.current_state {
            ServiceState::Stopped => return Ok(()),
            ServiceState::Running | ServiceState::Paused => {
                service.stop().context("SCM 未接受停服请求")?;
                return wait_for_state(
                    service,
                    ServiceState::Stopped,
                    deadline.saturating_duration_since(Instant::now()),
                );
            }
            _ => {}
        }
        if Instant::now() >= deadline {
            bail!("等待服务离开过渡状态超时：{:?}", status.current_state);
        }
        thread::sleep(Duration::from_millis(250));
    }
}

fn wait_for_state(
    service: &windows_service::service::Service,
    desired: ServiceState,
    timeout: Duration,
) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        let status = service.query_status()?;
        if status.current_state == desired {
            return Ok(());
        }
        if desired == ServiceState::Running && status.current_state == ServiceState::Stopped {
            bail!("服务在初始化完成前退出：{:?}", status.exit_code);
        }
        if Instant::now() >= deadline {
            bail!("等待服务进入 {:?} 状态超时", desired);
        }
        thread::sleep(Duration::from_millis(250));
    }
}

fn remove_file_if_present(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err.into()),
    }
}

fn copy_binary_atomically(source: &Path, target: &Path) -> Result<()> {
    // 先比长度+内容哈希，相等直接跳过写入，避免把整个 exe 读两份进内存做比较。
    fn file_sha256(path: &Path) -> Result<Option<(u64, [u8; 32])>> {
        use sha2::{Digest, Sha256};
        use std::io::Read;
        let mut file = match veyrix_fs::open_regular(path) {
            Ok(file) => file,
            Err(veyrix_fs::FsError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(None);
            }
            Err(error) => return Err(error.into()),
        };
        let mut hasher = Sha256::new();
        let mut length = 0u64;
        let mut buffer = [0u8; 64 * 1024];
        loop {
            let read = file.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            length += read as u64;
            hasher.update(&buffer[..read]);
        }
        Ok(Some((length, hasher.finalize().into())))
    }

    if file_sha256(source)? == file_sha256(target)? && fs::metadata(target).is_ok() {
        // 内容一致：跳过重写（下方仍会复检目标与 ACL）。
    } else {
        let bytes = fs::read(source)?;
        atomic_write(target, &bytes)?;
    }
    verify_regular_object(target)?;
    set_directory_acl(target, true)?;
    verify_directory_acl(target, true)
}

fn same_path(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => a == b,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn legacy(
        name: &'static str,
        state: ScmState,
        start_type: Option<ServiceStartType>,
    ) -> LegacyServiceStatus {
        LegacyServiceStatus {
            name,
            installed: state != ScmState::NotInstalled,
            state,
            start_type,
        }
    }

    #[test]
    fn install_conflict_covers_running_transitional_autostart_and_unknown_legacy() {
        assert!(
            legacy(
                "AutoNet",
                ScmState::Running,
                Some(ServiceStartType::OnDemand)
            )
            .conflicts()
        );
        assert!(
            legacy(
                "AutoNetGuard",
                ScmState::Other,
                Some(ServiceStartType::OnDemand)
            )
            .conflicts(),
            "SCM 过渡状态必须判定为冲突"
        );
        assert!(
            legacy(
                "AutoNetGuard",
                ScmState::Stopped,
                Some(ServiceStartType::AutoStart)
            )
            .conflicts()
        );
        assert!(legacy("AutoNet", ScmState::Stopped, None).conflicts());
        assert!(
            !legacy(
                "AutoNetGuard",
                ScmState::Stopped,
                Some(ServiceStartType::OnDemand)
            )
            .conflicts()
        );
        assert!(
            !legacy(
                "AutoNet",
                ScmState::Stopped,
                Some(ServiceStartType::Disabled)
            )
            .conflicts()
        );
        assert!(!legacy("AutoNet", ScmState::NotInstalled, None).conflicts());
    }

    #[derive(Default)]
    struct FakeScmOps {
        // 初始状态与故障注入开关
        lock_busy: bool,
        foreground_running: bool,
        legacy_conflict: Option<LegacyServiceStatus>,
        snapshot: Option<ScmConfigSnapshot>,
        fail_copy_partial: bool,
        fail_config: bool,
        fail_description: bool,
        fail_failure_actions: bool,
        fail_start_timeout: bool,
        fail_stop_after_accepted: bool,
        fail_rollback_restore_binary: bool,
        fail_rollback_restore_config: bool,
        fail_rollback_restart: bool,

        // 模拟持久状态
        binary_content: Option<String>,
        backup_content: Option<String>,
        service_exists: bool,
        service_running: bool,
        current_start_type: Option<ServiceStartType>,
        current_description: Option<OsString>,
        current_failure_actions_restored: bool,
        start_calls: u32,
        events: Vec<String>,
        journal: Option<InstallJournal>,
    }

    impl FakeScmOps {
        fn existing_upgrade_scenario() -> Self {
            let snap = ScmConfigSnapshot {
                existed: true,
                was_running: true,
                had_previous_binary: true,
                service_type: ServiceType::OWN_PROCESS,
                start_type: ServiceStartType::AutoStart,
                error_control: ServiceErrorControl::Normal,
                raw_binary_path: OsString::from(r#""C:\Program Files\Veyrix\veyrix.exe" service"#),
                dependencies: vec![
                    ServiceDependency::Service(OsString::from("WlanSvc")),
                    ServiceDependency::Service(OsString::from("Tcpip")),
                ],
                display_name: OsString::from(DISPLAY_NAME),
                account_name: None,
                description: Some(OsString::from("old-desc")),
                failure_actions: Some(default_failure_actions()),
            };
            Self {
                snapshot: Some(snap),
                binary_content: Some("old-binary-v0".into()),
                service_exists: true,
                service_running: true,
                current_start_type: Some(ServiceStartType::AutoStart),
                current_description: Some(OsString::from("old-desc")),
                ..Self::default()
            }
        }
    }

    impl ScmOps for FakeScmOps {
        fn acquire_install_lock(&mut self) -> Result<Box<dyn Any>> {
            if self.lock_busy {
                bail!("已有另一个 `veyrix install` 正在执行，拒绝并发安装/升级。");
            }
            self.events.push("lock".into());
            Ok(Box::new(()))
        }

        fn find_legacy_conflict(&self) -> Option<String> {
            self.legacy_conflict.map(|conflict| conflict.summary())
        }

        fn prepare_storage_and_acls(&mut self) -> Result<()> {
            self.events.push("prepare_acl".into());
            Ok(())
        }

        fn load_journal(&mut self) -> Result<Option<InstallJournal>> {
            Ok(self.journal.clone())
        }

        fn save_journal(&mut self, journal: &InstallJournal) -> Result<()> {
            self.journal = Some(journal.clone());
            Ok(())
        }

        fn clear_journal(&mut self) -> Result<()> {
            self.journal = None;
            Ok(())
        }

        fn lock_idle_guardian(&self) -> Result<Box<dyn Any>> {
            if self.foreground_running {
                bail!("前台守护仍在运行");
            }
            Ok(Box::new(()))
        }

        fn validate_config(&self) -> Result<bool> {
            Ok(true)
        }

        fn migrate_legacy_guard_state(&mut self) -> Result<GuardMigrationOutcome> {
            self.events.push("migrate_guard".into());
            Ok(GuardMigrationOutcome::NotNeeded)
        }

        fn snapshot_existing(&self) -> Result<ScmConfigSnapshot> {
            Ok(self
                .snapshot
                .clone()
                .unwrap_or_else(|| ScmConfigSnapshot::fresh_install(self.binary_content.is_some())))
        }

        fn check_foreground_guardian_conflict(&self, service_was_running: bool) -> Result<()> {
            if !service_was_running && self.foreground_running {
                bail!("检测到前台 `veyrix run` 守护进程正在运行；拒绝安装。");
            }
            Ok(())
        }

        fn backup_binary(&mut self) -> Result<()> {
            self.backup_content = self.binary_content.clone();
            self.events.push("backup".into());
            Ok(())
        }

        fn stop_existing_service(&mut self) -> Result<()> {
            self.service_running = false;
            self.events.push("stop_existing".into());
            if self.fail_stop_after_accepted {
                bail!("SCM stopped the service, but the status query failed");
            }
            Ok(())
        }

        fn copy_new_binary(&mut self) -> Result<()> {
            if self.fail_copy_partial {
                // 模拟只写了一半就磁盘满/IO 错误
                self.binary_content = Some("PARTIAL-CORRUPT".into());
                bail!("磁盘空间不足：部分复制失败");
            }
            self.binary_content = Some("new-binary-v1".into());
            self.events.push("copy_new".into());
            Ok(())
        }

        fn apply_service_config(
            &mut self,
            existed: bool,
            start_type: ServiceStartType,
        ) -> Result<()> {
            if self.fail_config {
                bail!("ChangeServiceConfigW 失败");
            }
            if !existed {
                self.service_exists = true;
            }
            self.current_start_type = Some(start_type);
            self.events.push(format!("apply_config:{start_type:?}"));
            Ok(())
        }

        fn apply_description(&mut self, description: &str) -> Result<()> {
            if self.fail_description {
                bail!("设置服务描述失败");
            }
            self.current_description = Some(OsString::from(description));
            Ok(())
        }

        fn apply_failure_actions(&mut self, _actions: ServiceFailureActions) -> Result<()> {
            if self.fail_failure_actions {
                bail!("配置服务异常重启策略失败");
            }
            Ok(())
        }

        fn start_and_wait_running(&mut self, _handoff: bool) -> Result<()> {
            self.start_calls += 1;
            if self.fail_start_timeout && self.start_calls == 1 {
                bail!("等待服务进入 Running 状态超时");
            }
            if self.fail_rollback_restart && self.start_calls > 1 {
                bail!("回滚重启旧服务超时");
            }
            self.service_running = true;
            self.events.push("started".into());
            Ok(())
        }

        fn stop_service_for_rollback(&mut self) -> Result<()> {
            self.service_running = false;
            self.events.push("rollback_stop".into());
            Ok(())
        }

        fn delete_created_service(&mut self) -> Result<()> {
            self.service_exists = false;
            self.events.push("rollback_delete_service".into());
            Ok(())
        }

        fn remove_new_binary(&mut self) -> Result<()> {
            self.binary_content = None;
            self.events.push("rollback_remove_binary".into());
            Ok(())
        }

        fn restore_binary_from_backup(&mut self) -> Result<()> {
            if self.fail_rollback_restore_binary {
                bail!("目标文件被占用，无法回滚二进制");
            }
            self.binary_content = self.backup_content.clone();
            self.events.push("rollback_restore_binary".into());
            Ok(())
        }

        fn restore_service_config(&mut self, snap: &ScmConfigSnapshot) -> Result<()> {
            if self.fail_rollback_restore_config {
                bail!("SCM 拒绝还原配置");
            }
            self.current_start_type = Some(snap.start_type);
            self.events
                .push(format!("rollback_restore_config:{:?}", snap.start_type));
            Ok(())
        }

        fn restore_description(&mut self, desc: Option<&OsString>) -> Result<()> {
            self.current_description = desc.cloned();
            self.events.push("rollback_restore_desc".into());
            Ok(())
        }

        fn restore_failure_actions(&mut self, _actions: &ServiceFailureActions) -> Result<()> {
            self.current_failure_actions_restored = true;
            self.events.push("rollback_restore_actions".into());
            Ok(())
        }
    }

    #[test]
    fn scm_partial_copy_failure_restores_backup_on_upgrade_and_cleans_on_fresh_install() {
        // 1) 升级时部分复制失败：必须用 .bak 还原旧二进制并恢复服务运行态
        let mut upgrade = FakeScmOps::existing_upgrade_scenario();
        upgrade.fail_copy_partial = true;
        let err = install_with_ops(&mut upgrade, false).unwrap_err();
        assert!(err.to_string().contains("已完整回滚"));
        assert_eq!(upgrade.binary_content.as_deref(), Some("old-binary-v0"));
        assert!(upgrade.service_running);

        // 2) 首次安装时部分复制失败：必须清理半截二进制，不残留服务
        let mut fresh = FakeScmOps {
            fail_copy_partial: true,
            ..FakeScmOps::default()
        };
        let err2 = install_with_ops(&mut fresh, false).unwrap_err();
        assert!(err2.to_string().contains("已完整回滚"));
        assert_eq!(fresh.binary_content, None);
        assert!(!fresh.service_exists);
    }

    #[test]
    fn scm_start_timeout_rolls_back_full_config_start_type_binary_and_running_state() {
        let mut ops = FakeScmOps::existing_upgrade_scenario();
        ops.fail_start_timeout = true;

        let err = install_with_ops(&mut ops, false).unwrap_err();
        assert!(err.to_string().contains("已完整回滚"));
        assert_eq!(ops.binary_content.as_deref(), Some("old-binary-v0"));
        assert_eq!(ops.current_start_type, Some(ServiceStartType::AutoStart));
        assert_eq!(ops.current_description, Some(OsString::from("old-desc")));
        assert!(ops.current_failure_actions_restored);
        assert!(ops.service_running);
    }

    #[test]
    fn scm_concurrent_install_and_foreground_guardian_are_rejected_without_mutation() {
        let mut concurrent = FakeScmOps::existing_upgrade_scenario();
        concurrent.lock_busy = true;
        let err = install_with_ops(&mut concurrent, false).unwrap_err();
        assert!(err.to_string().contains("并发安装"));
        assert!(concurrent.service_running, "并发安装被拒时不得停止现有服务");
        assert!(concurrent.events.is_empty());

        let mut fg = FakeScmOps {
            foreground_running: true,
            ..FakeScmOps::default()
        };
        let err2 = install_with_ops(&mut fg, false).unwrap_err();
        assert!(err2.to_string().contains("前台 `veyrix run`"));
        assert!(!fg.service_exists);
    }

    #[test]
    fn uninstall_aborts_on_unknown_scm_state() {
        let winerr = |code| windows_service::Error::Winapi(std::io::Error::from_raw_os_error(code));
        assert_eq!(confirmed_uninstall_target(Ok(())).unwrap(), Some(()));
        assert_eq!(
            confirmed_uninstall_target::<()>(Err(winerr(1060))).unwrap(),
            None
        );
        assert!(confirmed_uninstall_target::<()>(Err(winerr(5))).is_err());
        assert!(confirmed_uninstall_target::<()>(Err(winerr(1072))).is_err());
    }

    #[test]
    fn stop_accepted_followed_by_query_failure_restores_running_state() {
        let mut ops = FakeScmOps::existing_upgrade_scenario();
        ops.fail_stop_after_accepted = true;
        assert!(install_with_ops(&mut ops, false).is_err());
        assert!(ops.service_running);
        assert_eq!(ops.binary_content.as_deref(), Some("old-binary-v0"));
        assert!(!ops.events.iter().any(|event| event == "copy_new"));
        assert!(ops.journal.is_none());
    }

    #[test]
    fn coexist_leaves_originally_running_service_stopped_and_skips_migration() {
        let mut ops = FakeScmOps::existing_upgrade_scenario();
        ops.legacy_conflict = Some(legacy(
            "AutoNetGuard",
            ScmState::Running,
            Some(ServiceStartType::OnDemand),
        ));
        install_with_ops(&mut ops, true).unwrap();
        assert_eq!(ops.current_start_type, Some(ServiceStartType::OnDemand));
        assert_eq!(ops.start_calls, 0);
        assert!(!ops.service_running);
        assert!(!ops.events.iter().any(|event| event == "migrate_guard"));
        assert!(ops.journal.is_none());
    }

    #[test]
    fn persisted_install_is_restored_before_retry_writes_new_backup() {
        let mut ops = FakeScmOps::existing_upgrade_scenario();
        let original = ops.snapshot.clone().unwrap();
        let journal = InstallJournal {
            version: 1,
            original: (&original).into(),
            modifying: true,
        };
        let bytes = serde_json::to_vec(&journal).unwrap();
        ops.journal = Some(serde_json::from_slice(&bytes).unwrap());
        ops.backup_content = ops.binary_content.take();
        ops.binary_content = Some("previous-interrupted-build".into());
        ops.service_running = false;
        install_with_ops(&mut ops, false).unwrap();
        let index = |event| ops.events.iter().position(|value| value == event).unwrap();
        assert!(index("rollback_restore_binary") < index("backup"));
        assert_eq!(ops.backup_content.as_deref(), Some("old-binary-v0"));
        assert_eq!(ops.binary_content.as_deref(), Some("new-binary-v1"));
        assert!(ops.journal.is_none());
    }

    #[test]
    fn scm_fresh_install_mid_abort_cleans_created_service_and_binary() {
        let mut fresh = FakeScmOps {
            fail_failure_actions: true,
            ..FakeScmOps::default()
        };
        let err = install_with_ops(&mut fresh, false).unwrap_err();
        assert!(err.to_string().contains("已完整回滚"));
        assert!(!fresh.service_exists, "首次安装中途失败不得遗留半残服务");
        assert_eq!(fresh.binary_content, None);
    }

    #[test]
    fn scm_rollback_failure_explicitly_reports_partial_rollback_failure() {
        let mut ops = FakeScmOps::existing_upgrade_scenario();
        ops.fail_start_timeout = true;
        ops.fail_rollback_restore_binary = true;
        ops.fail_rollback_restore_config = true;
        ops.fail_rollback_restart = true;

        let err = install_with_ops(&mut ops, false).unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("部分回滚失败"),
            "回滚失败必须明确声明部分回滚失败，实际：{msg}"
        );
        assert!(msg.contains("从备份恢复二进制"));
        assert!(msg.contains("还原服务配置"));
        assert_eq!(ops.start_calls, 1);
        assert!(ops.journal.is_some());
    }
}
