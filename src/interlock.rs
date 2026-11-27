//! 守护进程互斥：同一台机器同一时间只允许一个 Veyrix 守护者
//! （Windows 服务、前台 `run` 或无服务时的短生命周期 `reconnect`），
//! 并且禁止与任何旧版服务（`AutoNet`、`AutoNetGuard`）并发运行。
//!
//! 采用两道独立防线：
//! 1. **机器级 Windows 命名互斥量**（`Global\Veyrix.Guardian.Mutex`）：
//!    - 跨 Session 0（服务）与用户会话生效，且**独立于数据目录**（即使不同 debug `VEYRIX_DATA_DIR` 也无法并发）；
//!    - 显式设置受保护 SDDL ACL（仅 `SYSTEM` 与 `Administrators` 完全控制），限制已创建对象的访问；
//!    - 进程退出（含崩溃）时内核自动释放句柄，不会留下“假死锁”。
//! 2. **数据目录内独占锁文件**（`guardian.lock`，`share_mode(0)`）：作为第二层防线。

use std::fs::{File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::ptr;

use anyhow::{Context, Result, bail};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, GetLastError,
    HANDLE,
};
use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows_sys::Win32::System::Threading::{CreateMutexW, OpenMutexW};

use crate::scm;
use crate::store::{Store, verify_regular_object};

/// 机器级守护者命名互斥量（跨 Session 0 与用户会话，独立于数据目录）。
pub const GLOBAL_GUARDIAN_MUTEX: &str = r"Global\Veyrix.Guardian.Mutex";
/// 机器级安装/升级互斥量，防止多个 `veyrix install` 并发修改 SCM 与二进制。
pub const GLOBAL_INSTALL_MUTEX: &str = r"Global\Veyrix.Install.Mutex";
/// 仅允许 SYSTEM 与 Administrators 访问全局互斥量，拒绝普通用户访问已创建的对象。
pub const PRIVILEGED_MUTEX_SDDL: &str = "D:P(A;;GA;;;SY)(A;;GA;;;BA)";
const SYNCHRONIZE: u32 = 0x0010_0000;

#[derive(Debug)]
pub struct NamedMutexGuard {
    handle: HANDLE,
}

// Windows 内核互斥量句柄仅在持有它的进程退出或显式 Drop 时关闭，不跨线程共享内部状态。
unsafe impl Send for NamedMutexGuard {}

impl Drop for NamedMutexGuard {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                CloseHandle(self.handle);
            }
            self.handle = ptr::null_mut();
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MutexAcquireError {
    AlreadyHeld,
    AccessDenied(u32),
    Other(String),
}

impl std::fmt::Display for MutexAcquireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AlreadyHeld => write!(f, "互斥量已被其他进程持有"),
            Self::AccessDenied(code) => {
                write!(
                    f,
                    "无权创建或访问全局互斥量（Win32 错误码 {code}，需要管理员权限）"
                )
            }
            Self::Other(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for MutexAcquireError {}

impl NamedMutexGuard {
    fn open(name: &str) -> Result<Self> {
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let handle = unsafe { OpenMutexW(SYNCHRONIZE, 0, wide.as_ptr()) };
        if handle.is_null() {
            return Err(std::io::Error::last_os_error()).context("无法打开已有的命名租约");
        }
        Ok(Self { handle })
    }

    pub fn acquire(
        name: &str,
        privileged_acl: bool,
    ) -> std::result::Result<Self, MutexAcquireError> {
        let wide_name: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
        let mut sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: ptr::null_mut(),
            bInheritHandle: 0,
        };
        let sa_ptr = if privileged_acl {
            let sddl_w: Vec<u16> = PRIVILEGED_MUTEX_SDDL
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let ok = unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    sddl_w.as_ptr(),
                    1, // SDDL_REVISION_1
                    &mut sd,
                    ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(MutexAcquireError::Other(format!(
                    "解析互斥量 SDDL 失败：{}",
                    std::io::Error::last_os_error()
                )));
            }
            sa.lpSecurityDescriptor = sd;
            &sa as *const SECURITY_ATTRIBUTES
        } else {
            ptr::null()
        };

        let handle = unsafe { CreateMutexW(sa_ptr, 0, wide_name.as_ptr()) };
        let last_err = unsafe { GetLastError() };
        if !sd.is_null() {
            unsafe {
                windows_sys::Win32::Foundation::LocalFree(sd);
            }
        }

        if handle.is_null() {
            return if last_err == ERROR_ACCESS_DENIED {
                Err(MutexAcquireError::AccessDenied(last_err))
            } else {
                Err(MutexAcquireError::Other(format!(
                    "CreateMutexW({name}) 失败（Win32 错误码 {last_err}）"
                )))
            };
        }

        if last_err == ERROR_ALREADY_EXISTS {
            unsafe {
                CloseHandle(handle);
            }
            return Err(MutexAcquireError::AlreadyHeld);
        }

        Ok(Self { handle })
    }
}

/// 非阻塞探测指定命名互斥量是否正被其他进程持有；遇到拒绝访问等无法确认情况按失败关闭返回 true。
pub fn is_named_mutex_held(name: &str) -> bool {
    let wide_name: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let handle = unsafe { OpenMutexW(SYNCHRONIZE, 0, wide_name.as_ptr()) };
    if !handle.is_null() {
        unsafe {
            CloseHandle(handle);
        }
        return true;
    }
    let err = unsafe { GetLastError() };
    err != ERROR_FILE_NOT_FOUND
}

/// 探测本机当前是否有 Veyrix 守护进程（Windows 服务或前台 `run`）正在持有全局互斥量。
pub fn is_guardian_active() -> bool {
    is_named_mutex_held(GLOBAL_GUARDIAN_MUTEX)
}

#[derive(Debug)]
pub struct InstallLease {
    _mutex: NamedMutexGuard,
}

impl InstallLease {
    pub fn admit_service(token: Option<&str>) -> Result<(Option<Self>, bool)> {
        if let Some(token) = token.filter(|token| {
            token.len() <= 64
                && (token.starts_with("0-") || token.starts_with("1-"))
                && token.bytes().all(|b| b.is_ascii_digit() || b == b'-')
        }) && NamedMutexGuard::open(GLOBAL_INSTALL_MUTEX).is_ok()
            && NamedMutexGuard::open(&service_ticket_name(token)).is_ok()
        {
            return Ok((None, token.starts_with("1-")));
        }
        Ok((Some(Self::acquire()?), false))
    }

    pub fn service_start_ticket(handoff: bool) -> Result<(String, NamedMutexGuard)> {
        let token = format!(
            "{}-{}-{}",
            u8::from(handoff),
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        );
        let marker = NamedMutexGuard::acquire(&service_ticket_name(&token), true)?;
        Ok((token, marker))
    }

    pub fn acquire() -> Result<Self> {
        Self::acquire_named(GLOBAL_INSTALL_MUTEX, true)
    }

    pub(crate) fn acquire_named(name: &str, privileged_acl: bool) -> Result<Self> {
        let mutex = NamedMutexGuard::acquire(name, privileged_acl).map_err(|err| match err {
            MutexAcquireError::AlreadyHeld => {
                anyhow::anyhow!("已有另一个 `veyrix install` 正在执行，拒绝并发安装/升级。")
            }
            other => anyhow::Error::new(other).context("获取安装互斥锁失败"),
        })?;
        Ok(Self { _mutex: mutex })
    }
}

fn service_ticket_name(token: &str) -> String {
    format!(r"Global\Veyrix.ServiceStart.{token}")
}

pub fn lock_idle_guardian() -> Result<NamedMutexGuard> {
    NamedMutexGuard::acquire(GLOBAL_GUARDIAN_MUTEX, true)
        .context("守护者尚未退出或无法确认排他操作权")
}

#[derive(Debug)]
pub struct GuardianLease {
    _file: File,
    _storage_pins: Vec<File>,
    _mutex: NamedMutexGuard,
    path: PathBuf,
}

#[derive(Debug)]
pub enum ReconnectLeaseOutcome {
    /// 当前无守护者运行，已安全取得独占租约，可直接执行一次 Wi-Fi 连接。
    Acquired(GuardianLease),
    /// 已有 Veyrix 守护者（服务或前台 `run`）在运行，调用方应通过委托请求文件协调执行。
    GuardianActive,
}

impl GuardianLease {
    /// 获取守护者独占租约（机器级命名互斥量 + 数据目录锁文件 + 双旧服务冲突检查）。
    /// 任一闸门未通过即拒绝启动，绝不带着潜在第二守护者操作 Wi-Fi。
    pub fn acquire(store: &Store, role: &str) -> Result<Self> {
        Self::acquire_inner(
            store,
            role,
            GLOBAL_GUARDIAN_MUTEX,
            true,
            legacy_service_conflict,
        )
    }

    pub fn accept_installer_handoff(store: &Store) -> Result<Self> {
        let mutex = NamedMutexGuard::open(GLOBAL_GUARDIAN_MUTEX)?;
        Self::finish_acquire(store, mutex, legacy_service_conflict)
    }

    /// 供 `veyrix reconnect` 协调网络操作执行权：
    /// - 存在旧服务冲突：直接返回 Err 拒绝操作；
    /// - 已有 Veyrix 守护者运行：返回 `GuardianActive`，由外层写委托请求交给守护者统一执行；
    /// - 无守护者运行：返回 `Acquired(lease)`，持租约安全执行一次连接。
    pub fn try_acquire_for_reconnect(store: &Store) -> Result<ReconnectLeaseOutcome> {
        Self::try_acquire_for_reconnect_inner(
            store,
            GLOBAL_GUARDIAN_MUTEX,
            true,
            legacy_service_conflict,
        )
    }

    fn try_acquire_for_reconnect_inner<F>(
        store: &Store,
        mutex_name: &str,
        privileged_acl: bool,
        legacy_check: F,
    ) -> Result<ReconnectLeaseOutcome>
    where
        F: Fn() -> Option<String>,
    {
        if let Some(reason) = legacy_check() {
            bail!("检测到旧版服务冲突，拒绝执行重连：{reason}");
        }
        let mutex = match NamedMutexGuard::acquire(mutex_name, privileged_acl) {
            Ok(m) => m,
            Err(MutexAcquireError::AlreadyHeld) => {
                return Ok(ReconnectLeaseOutcome::GuardianActive);
            }
            Err(err) => bail!("获取守护互斥锁失败：{err}"),
        };
        Ok(ReconnectLeaseOutcome::Acquired(Self::finish_acquire(
            store,
            mutex,
            legacy_check,
        )?))
    }

    fn acquire_inner<F>(
        store: &Store,
        role: &str,
        mutex_name: &str,
        privileged_acl: bool,
        legacy_check: F,
    ) -> Result<Self>
    where
        F: Fn() -> Option<String>,
    {
        if let Some(reason) = legacy_check() {
            bail!(
                "检测到旧版服务冲突（{reason}）；为避免两个守护进程争抢 Wi-Fi，{role}拒绝启动。\n\
                 请先停用并设为手动/禁用旧服务后再试。"
            );
        }

        let mutex =
            NamedMutexGuard::acquire(mutex_name, privileged_acl).map_err(|err| match err {
                MutexAcquireError::AlreadyHeld => anyhow::anyhow!(
                    "已有 Veyrix 守护进程在运行（Windows 服务或前台 run）；{role}拒绝启动。"
                ),
                other => anyhow::anyhow!("获取机器级守护互斥锁失败（{role}）：{other}"),
            })?;

        Self::finish_acquire(store, mutex, legacy_check)
    }

    fn finish_acquire<F>(store: &Store, mutex: NamedMutexGuard, legacy_check: F) -> Result<Self>
    where
        F: Fn() -> Option<String>,
    {
        store
            .ensure_dirs()
            .context("创建数据目录失败（前台运行请使用管理员终端）")?;
        let storage_pins = store.pin_storage()?;
        store.verify_runtime_storage()?;
        let path = store.guardian_lock_path();
        if path.try_exists()? {
            verify_regular_object(&path)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .share_mode(0)
            .open(&path)
            .with_context(|| format!("无法独占守护锁 {}", path.display()))?;

        // 拿到全局互斥量与文件锁后再复核一次旧服务，覆盖“检查后旧服务刚好启动”的竞态。
        if let Some(reason) = legacy_check() {
            bail!("取得守护锁后检测到旧版冲突：{reason}");
        }

        Ok(Self {
            _mutex: mutex,
            _file: file,
            _storage_pins: storage_pins,
            path,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// 检查所有旧版服务（`AutoNet`、`AutoNetGuard`）是否存在运行、过渡态、开机自启或查询失败冲突。
/// 失败关闭：无法确认状态时返回 `Some(...)`，阻止一切网络变更。
pub fn legacy_service_conflict() -> Option<String> {
    scm::find_legacy_conflict()
        .map(|c| c.summary())
        .or_else(|| match legacy_process_running() {
            Ok(Some(name)) => Some(format!("旧版进程 {name} 仍在运行")),
            Ok(None) => None,
            Err(err) => Some(format!("无法确认旧版进程状态：{err}")),
        })
}

fn legacy_process_running() -> Result<Option<String>> {
    use windows_sys::Win32::Foundation::{ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    let handle = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if handle == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error()).context("枚举旧版进程失败");
    }
    let _snapshot = NamedMutexGuard { handle };
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    let mut found = unsafe { Process32FirstW(handle, &mut entry) };
    while found != 0 {
        let end = entry
            .szExeFile
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(entry.szExeFile.len());
        let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
        if [
            "AutoNet.exe",
            "AutoNetGuard.exe",
            "autonet-guard.exe",
            "auto-net-guard.exe",
            "AutoNet.Service.exe",
            "AutoNet.Tray.exe",
            "AutoNet.Tray.Avalonia.exe",
        ]
        .iter()
        .any(|candidate| name.eq_ignore_ascii_case(candidate))
        {
            return Ok(Some(name));
        }
        found = unsafe { Process32NextW(handle, &mut entry) };
    }
    if unsafe { GetLastError() } != ERROR_NO_MORE_FILES {
        return Err(std::io::Error::last_os_error()).context("读取进程列表失败");
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_stamp() -> u128 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    }

    fn isolated_store(tag: &str) -> Store {
        let dir = std::env::temp_dir().join(format!("veyrix-interlock-{tag}-{}", unique_stamp()));
        let store = Store::at(&dir);
        store.ensure_dirs().unwrap();
        store
    }

    #[test]
    fn privileged_mutex_sddl_parses_valid_security_descriptor() {
        let sddl_w: Vec<u16> = PRIVILEGED_MUTEX_SDDL
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl_w.as_ptr(),
                1,
                &mut sd,
                ptr::null_mut(),
            )
        };
        assert_ne!(ok, 0, "全局互斥量 SDDL 解析失败");
        unsafe {
            windows_sys::Win32::Foundation::LocalFree(sd);
        }
    }

    #[test]
    fn second_guardian_in_different_data_dir_is_rejected_by_machine_mutex() {
        let store_a = isolated_store("dir-a");
        let store_b = isolated_store("dir-b");
        let mutex_name = format!(r"Local\Veyrix.Test.CrossDir.{}", unique_stamp());

        let lease =
            GuardianLease::acquire_inner(&store_a, "守护者A", &mutex_name, false, || None).unwrap();
        assert!(lease.path().exists());
        assert!(is_named_mutex_held(&mutex_name));

        // 即使指向完全不同的数据目录，同一台机器上的第二个守护者也必须被机器级互斥量拦下。
        let err = GuardianLease::acquire_inner(&store_b, "守护者B", &mutex_name, false, || None)
            .unwrap_err();
        assert!(
            err.to_string().contains("已在运行") || err.to_string().contains("拒绝启动"),
            "unexpected error: {err}"
        );

        drop(lease);
        assert!(!is_named_mutex_held(&mutex_name));
        let _ = std::fs::remove_dir_all(store_a.root());
        let _ = std::fs::remove_dir_all(store_b.root());
    }

    #[test]
    fn lock_is_released_when_lease_drops() {
        let store = isolated_store("drop");
        let mutex_name = format!(r"Local\Veyrix.Test.Drop.{}", unique_stamp());
        {
            let _lease =
                GuardianLease::acquire_inner(&store, "测试守护者", &mutex_name, false, || {
                    None
                })
                .unwrap();
        }
        let _again =
            GuardianLease::acquire_inner(&store, "测试守护者", &mutex_name, false, || None)
                .unwrap();
        drop(_again);
        let _ = std::fs::remove_dir_all(store.root());
    }

    #[test]
    fn legacy_conflict_blocks_guardian_and_reconnect_acquisition() {
        let store = isolated_store("legacy-block");
        let mutex_name = format!(r"Local\Veyrix.Test.Legacy.{}", unique_stamp());
        let err =
            GuardianLease::acquire_inner(&store, "测试守护者", &mutex_name, false, || {
                Some("旧版服务 AutoNetGuard 处于过渡状态".into())
            })
            .unwrap_err();
        assert!(err.to_string().contains("旧版服务冲突"));

        let err2 =
            GuardianLease::try_acquire_for_reconnect_inner(&store, &mutex_name, false, || {
                Some("旧版服务 AutoNet 设为 AutoStart".into())
            })
            .unwrap_err();
        assert!(err2.to_string().contains("旧版服务冲突"));

        let _ = std::fs::remove_dir_all(store.root());
    }

    #[test]
    fn reconnect_detects_active_guardian_and_delegates_instead_of_racing() {
        let store = isolated_store("reconnect-coord");
        let mutex_name = format!(r"Local\Veyrix.Test.Reconnect.{}", unique_stamp());

        let lease =
            GuardianLease::acquire_inner(&store, "后台服务", &mutex_name, false, || None).unwrap();
        let outcome =
            GuardianLease::try_acquire_for_reconnect_inner(&store, &mutex_name, false, || None)
                .unwrap();
        assert!(matches!(outcome, ReconnectLeaseOutcome::GuardianActive));

        drop(lease);
        let outcome2 =
            GuardianLease::try_acquire_for_reconnect_inner(&store, &mutex_name, false, || None)
                .unwrap();
        assert!(matches!(outcome2, ReconnectLeaseOutcome::Acquired(_)));

        let _ = std::fs::remove_dir_all(store.root());
    }

    #[test]
    fn installer_guardian_handle_survives_transfer_without_admission_gap() {
        let name = format!(r"Local\VeyrixTestHandoff-{}", unique_stamp());
        let installer = NamedMutexGuard::acquire(&name, false).unwrap();
        let service = NamedMutexGuard::open(&name).unwrap();
        drop(installer);
        assert!(matches!(
            NamedMutexGuard::acquire(&name, false),
            Err(MutexAcquireError::AlreadyHeld)
        ));
        drop(service);
        assert!(NamedMutexGuard::acquire(&name, false).is_ok());
    }

    #[test]
    fn concurrent_install_lease_is_rejected() {
        let mutex_name = format!(r"Local\Veyrix.Test.Install.{}", unique_stamp());
        let first = InstallLease::acquire_named(&mutex_name, false).unwrap();
        let err = InstallLease::acquire_named(&mutex_name, false).unwrap_err();
        assert!(err.to_string().contains("并发安装"));
        drop(first);
        let _second = InstallLease::acquire_named(&mutex_name, false).unwrap();
    }
}
