use std::any::Any;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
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
    GuardMigrationOutcome, LEGACY_AUTONETGUARD_DATA_DIR, Store,
    path_is_reparse_point as store_path_is_reparse_point, set_directory_acl,
};

/// 全部需与 Veyrix 严格互斥的旧版服务名（原 C# `AutoNet` 与过渡版 Rust `AutoNetGuard`）。
pub const LEGACY_SERVICE_NAMES: [&str; 2] = ["AutoNet", "AutoNetGuard"];
pub const INSTALL_DIR: &str = r"C:\Program Files\Veyrix";
pub const EXE_NAME: &str = "veyrix.exe";
pub const DISPLAY_NAME: &str = "Veyrix 校园网自愈守护";
pub const SERVICE_DESCRIPTION: &str =
    "Veyrix — Quietly resilient. 自动重连主校园 Wi-Fi 并维持 CSUST Dr.COM 认证（不重置网卡）。";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScmState {
    NotInstalled,
    Running,
    Stopped,
    Other,
}

impl ScmState {
    pub fn label(self) -> &'static str {
        match self {
            Self::NotInstalled => "未安装",
            Self::Running => "运行中",
            Self::Stopped => "已停止",
            Self::Other => "过渡状态",
        }
    }
}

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

pub fn path_is_reparse_point(path: &Path) -> Result<bool> {
    store_path_is_reparse_point(path)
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

#[derive(Debug, Default, Clone, Copy)]
struct InstallProgress {
    copied_binary: bool,
    created_service: bool,
    modified_config: bool,
    modified_description: bool,
    modified_failure_actions: bool,
    attempted_start: bool,
}

#[derive(Debug, Clone)]
pub struct InstallOutcome {
    pub migrated_guard_state: GuardMigrationOutcome,
    pub started: bool,
    pub start_type: ServiceStartType,
}

/// SCM 安装/升级操作的内部抽象层：生产使用 `Win32ScmOps`，单测可注入各类故障验证回滚。
trait ScmOps {
    fn acquire_install_lock(&mut self) -> Result<Box<dyn Any>>;
    fn find_legacy_conflict(&self) -> Option<LegacyServiceStatus>;
    fn prepare_storage_and_acls(&mut self) -> Result<()>;
    fn migrate_legacy_guard_state(&mut self) -> Result<GuardMigrationOutcome>;
    fn snapshot_existing(&self) -> Result<ScmConfigSnapshot>;
    fn check_foreground_guardian_conflict(&self, service_was_running: bool) -> Result<()>;
    fn backup_binary(&mut self) -> Result<()>;
    fn stop_existing_service(&mut self) -> Result<()>;
    fn copy_new_binary(&mut self) -> Result<()>;
    fn apply_service_config(&mut self, existed: bool, start_type: ServiceStartType) -> Result<()>;
    fn apply_description(&mut self, description: &str) -> Result<()>;
    fn apply_failure_actions(&mut self, actions: ServiceFailureActions) -> Result<()>;
    fn start_and_wait_running(&mut self) -> Result<()>;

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

    let legacy = ops.find_legacy_conflict();
    if let Some(conflict) = legacy
        && !allow_coexist
    {
        bail!(
            "检测到{}。\n\
             两个自愈服务同时接管 Wi-Fi 会互相抢连，因此拒绝安装。\n\
             请任选其一：\n\
             1) 停用旧服务并取消开机自启：Stop-Service {}; Set-Service {} -StartupType Manual\n\
             2) 仅安装新版文件、设为手动启动且不启动：veyrix install --allow-coexist",
            conflict.summary(),
            conflict.name,
            conflict.name
        );
    }
    if allow_coexist && legacy.is_none() {
        bail!(
            "当前没有与旧版服务（AutoNet / AutoNetGuard）的启动冲突，\
             `--allow-coexist` 没有意义；请直接运行 `veyrix install`。"
        );
    }

    // 先完成目录、ACL 与快照采集等准备工作，再停止正在运行的服务，避免“停了服务却没装成”。
    ops.prepare_storage_and_acls()?;
    let snap = ops.snapshot_existing()?;
    ops.check_foreground_guardian_conflict(snap.was_running)?;

    // 在修改二进制/服务前保守迁移过渡版 AutoNetGuard 的安全状态（若旧服务已停，此即最终状态）。
    let migrated_guard_state = ops.migrate_legacy_guard_state()?;

    if snap.had_previous_binary {
        ops.backup_binary()?;
    }

    if snap.existed {
        ops.stop_existing_service()?;
    }

    let start_type = if allow_coexist {
        ServiceStartType::OnDemand
    } else {
        ServiceStartType::AutoStart
    };
    let mut progress = InstallProgress::default();

    let apply_result: Result<bool> = (|| {
        // 标记在复制开始前即置位，确保即使发生“部分复制失败”也能通过回滚清理/从备份还原。
        progress.copied_binary = true;
        ops.copy_new_binary()?;

        ops.apply_service_config(snap.existed, start_type)?;
        if snap.existed {
            progress.modified_config = true;
        } else {
            progress.created_service = true;
        }

        ops.apply_description(SERVICE_DESCRIPTION)?;
        progress.modified_description = true;

        ops.apply_failure_actions(default_failure_actions())?;
        progress.modified_failure_actions = true;

        let should_start = if allow_coexist {
            snap.was_running
        } else {
            true
        };
        if should_start {
            progress.attempted_start = true;
            ops.start_and_wait_running()?;
        }
        Ok(should_start)
    })();

    match apply_result {
        Ok(started) => Ok(InstallOutcome {
            migrated_guard_state,
            started,
            start_type,
        }),
        Err(err) => {
            let report = rollback_with_ops(ops, &snap, progress);
            let summary = report.format_summary();
            eprintln!("{summary}");
            Err(err.context(format!("安装/升级失败；{summary}")))
        }
    }
}

fn rollback_with_ops(
    ops: &mut dyn ScmOps,
    snap: &ScmConfigSnapshot,
    progress: InstallProgress,
) -> RollbackReport {
    let mut report = RollbackReport::default();

    if progress.attempted_start {
        match ops.stop_service_for_rollback() {
            Ok(()) => report.restored.push("已停止异常过渡态服务".into()),
            Err(err) => report.failed.push(format!("停止失败的新服务失败：{err:#}")),
        }
    }

    if !snap.existed {
        // 首次安装失败：清理本次新建的服务与复制出的二进制，不留下半残状态。
        if progress.created_service {
            match ops.delete_created_service() {
                Ok(()) => report
                    .restored
                    .push("已删除未完成创建的 Windows 服务".into()),
                Err(err) => report.failed.push(format!("删除新建服务失败：{err:#}")),
            }
        }
        if progress.copied_binary {
            if snap.had_previous_binary {
                match ops.restore_binary_from_backup() {
                    Ok(()) => report.restored.push("已从备份恢复原有可执行文件".into()),
                    Err(err) => report
                        .failed
                        .push(format!("恢复原有可执行文件失败：{err:#}")),
                }
            } else {
                match ops.remove_new_binary() {
                    Ok(()) => report
                        .restored
                        .push("已清理未完成复制的新可执行文件".into()),
                    Err(err) => report.failed.push(format!("清理新可执行文件失败：{err:#}")),
                }
            }
        }
        return report;
    }

    // 升级失败：按顺序完整还原二进制、SCM 配置（含启动类型/命令行/依赖）、描述、失败策略与原运行态。
    if progress.copied_binary && snap.had_previous_binary {
        match ops.restore_binary_from_backup() {
            Ok(()) => report.restored.push("已恢复旧版可执行文件".into()),
            Err(err) => report
                .failed
                .push(format!("恢复旧版可执行文件失败：{err:#}")),
        }
    }
    if progress.modified_config {
        match ops.restore_service_config(snap) {
            Ok(()) => report.restored.push(format!(
                "已还原服务完整配置（含启动类型 {:?}）",
                snap.start_type
            )),
            Err(err) => report.failed.push(format!("还原服务配置失败：{err:#}")),
        }
    }
    if progress.modified_description {
        match ops.restore_description(snap.description.as_ref()) {
            Ok(()) => report.restored.push("已还原服务描述".into()),
            Err(err) => report.failed.push(format!("还原服务描述失败：{err:#}")),
        }
    }
    if progress.modified_failure_actions
        && let Some(actions) = &snap.failure_actions
    {
        match ops.restore_failure_actions(actions) {
            Ok(()) => report.restored.push("已还原失败自动重启策略".into()),
            Err(err) => report.failed.push(format!("还原失败重启策略失败：{err:#}")),
        }
    }
    if snap.was_running {
        match ops.start_and_wait_running() {
            Ok(()) => report.restored.push("已恢复旧版服务运行状态".into()),
            Err(err) => report.failed.push(format!("重新启动旧版服务失败：{err:#}")),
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

    fn find_legacy_conflict(&self) -> Option<LegacyServiceStatus> {
        find_legacy_conflict()
    }

    fn prepare_storage_and_acls(&mut self) -> Result<()> {
        assert_not_reparse_point(&self.install_dir)?;
        assert_not_reparse_point(&self.target_exe)?;
        assert_not_reparse_point(&self.backup_exe)?;
        fs::create_dir_all(&self.install_dir)
            .with_context(|| format!("创建安装目录失败：{}", self.install_dir.display()))?;
        set_directory_acl(&self.install_dir, true)?;
        self.store.prepare_private_storage()?;
        Ok(())
    }

    fn migrate_legacy_guard_state(&mut self) -> Result<GuardMigrationOutcome> {
        self.store
            .migrate_legacy_guard_state_from(Path::new(LEGACY_AUTONETGUARD_DATA_DIR))
    }

    fn snapshot_existing(&self) -> Result<ScmConfigSnapshot> {
        let had_previous_binary = self.target_exe.exists();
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

        let was_running = svc
            .query_status()
            .context("查询已有服务运行状态失败")?
            .current_state
            == ServiceState::Running;
        let cfg = svc
            .query_config()
            .context("采集已有服务 SCM 配置快照失败")?;
        let failure_actions = svc.get_failure_actions().ok();
        let description = query_service_description_win32(SERVICE_NAME).ok().flatten();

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
        fs::copy(&self.target_exe, &self.backup_exe)
            .with_context(|| format!("备份旧二进制失败：{}", self.target_exe.display()))?;
        Ok(())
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
            fs::copy(&self.current_exe, &self.target_exe)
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

    fn start_and_wait_running(&mut self) -> Result<()> {
        let manager = self.open_manager(ServiceManagerAccess::CONNECT)?;
        let svc = manager
            .open_service(
                SERVICE_NAME,
                ServiceAccess::START | ServiceAccess::QUERY_STATUS,
            )
            .context("打开服务以启动失败")?;
        svc.start(&[] as &[&str]).context("启动服务失败")?;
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
        let svc = manager
            .open_service(
                SERVICE_NAME,
                ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE,
            )
            .context("打开待清理的新建服务失败")?;
        let _ = stop_service_and_wait(&svc, Duration::from_secs(10));
        svc.delete().context("删除未完成创建的服务失败")?;
        Ok(())
    }

    fn remove_new_binary(&mut self) -> Result<()> {
        if self.target_exe.exists() && !same_path(&self.current_exe, &self.target_exe) {
            fs::remove_file(&self.target_exe).with_context(|| {
                format!("删除新复制的二进制失败：{}", self.target_exe.display())
            })?;
        }
        Ok(())
    }

    fn restore_binary_from_backup(&mut self) -> Result<()> {
        fs::copy(&self.backup_exe, &self.target_exe).with_context(|| {
            format!(
                "从备份 {} 恢复 {} 失败",
                self.backup_exe.display(),
                self.target_exe.display()
            )
        })?;
        Ok(())
    }

    fn restore_service_config(&mut self, snap: &ScmConfigSnapshot) -> Result<()> {
        restore_service_config_win32(SERVICE_NAME, snap)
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
        svc.update_failure_actions(actions.clone())
            .context("还原服务失败重启策略失败")?;
        Ok(())
    }
}

pub fn install_service(store: &Store, allow_coexist: bool) -> Result<()> {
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
            "已安装服务 `{SERVICE_NAME}` 到 {}（存在旧版服务冲突，新服务设为手动启动且{}）。\n\
             请先停用旧服务，再重新运行 `veyrix install` 恢复开机自启。",
            target_exe.display(),
            if outcome.started {
                "已恢复原有运行态"
            } else {
                "本次未启动"
            }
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
    if store.load_config()?.is_none() {
        println!("  下一步：运行 `veyrix setup` 配置主校园 Wi-Fi 和账号密码。");
    }
    Ok(())
}

pub fn uninstall_service(store: &Store, purge_data: bool) -> Result<()> {
    let _install_lock = InstallLease::acquire()?;
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .context("打开 Windows 服务管理器失败（请使用管理员权限运行）")?;

    match manager.open_service(
        SERVICE_NAME,
        ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE,
    ) {
        Ok(svc) => {
            stop_service_and_wait(&svc, Duration::from_secs(20))?;
            svc.delete().context("删除服务失败")?;
            println!("已停止并卸载服务 `{SERVICE_NAME}`。");
        }
        Err(_) => {
            println!("服务 `{SERVICE_NAME}` 当前未安装。");
        }
    }

    if purge_data {
        if store.root().exists() {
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
    let status = service.query_status()?;
    if status.current_state == ServiceState::Stopped {
        return Ok(());
    }
    let _ = service.stop();
    wait_for_state(service, ServiceState::Stopped, timeout)
}

fn wait_for_state(
    service: &windows_service::service::Service,
    desired: ServiceState,
    timeout: Duration,
) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        if service.query_status()?.current_state == desired {
            return Ok(());
        }
        if Instant::now() >= deadline {
            bail!("等待服务进入 {:?} 状态超时", desired);
        }
        thread::sleep(Duration::from_millis(250));
    }
}

fn assert_not_reparse_point(path: &Path) -> Result<()> {
    if store_path_is_reparse_point(path)? {
        bail!("安全拒绝：目标路径是符号链接/重解析点：{}", path.display());
    }
    Ok(())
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

        fn find_legacy_conflict(&self) -> Option<LegacyServiceStatus> {
            self.legacy_conflict
        }

        fn prepare_storage_and_acls(&mut self) -> Result<()> {
            self.events.push("prepare_acl".into());
            Ok(())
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

        fn start_and_wait_running(&mut self) -> Result<()> {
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
        // 模拟原服务为 AutoStart + Running，本次以 allow_coexist (OnDemand) 升级但在启动阶段超时：
        // 必须停止过渡服务、还原旧二进制、把启动类型还原回 AutoStart、还原描述与重启策略并重启旧服务！
        let mut ops = FakeScmOps::existing_upgrade_scenario();
        ops.legacy_conflict = Some(legacy(
            "AutoNetGuard",
            ScmState::Running,
            Some(ServiceStartType::OnDemand),
        ));
        ops.fail_start_timeout = true;

        let err = install_with_ops(&mut ops, true).unwrap_err();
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
        assert!(msg.contains("恢复旧版可执行文件失败"));
        assert!(msg.contains("还原服务配置失败"));
        assert!(msg.contains("重新启动旧版服务失败"));
    }
}
