use std::ffi::c_void;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::Ipv4Addr;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::ptr;
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::{ERROR_SUCCESS, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, ConvertStringSidToSidW,
    GetNamedSecurityInfoW, SE_FILE_OBJECT, SetNamedSecurityInfoW,
};
use windows_sys::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_LOCAL_MACHINE, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData,
    CryptUnprotectData,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACL, ACL_SIZE_INFORMATION, AclSizeInformation, DACL_SECURITY_INFORMATION,
    EqualSid, GetAce, GetAclInformation, GetSecurityDescriptorControl, GetSecurityDescriptorDacl,
    GetSecurityDescriptorOwner, OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID, SE_DACL_PRESENT, SE_DACL_PROTECTED, SECURITY_ATTRIBUTES,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateDirectoryW, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileInformationByHandle,
};
use zeroize::Zeroize;

use crate::json_out::{CliError, ErrorCode};
use crate::net::is_usable_resolved_ipv4;
use crate::policy::{LegacyGuardState, LegacyHandoff, PersistedGuardState, PolicySettings};
use crate::portal::{Credentials, PORTAL_ORIGIN, is_supported_portal_origin};
use crate::wifi::parse_guid;

pub const DEFAULT_DATA_DIR: &str = r"C:\ProgramData\Veyrix";
/// 宿主插件平台在数据根目录下维护的子目录名；其中的文件由插件管理器管理，
/// 不属于守护数据文件，因此不参与单链接校验与 ACL 收紧。
pub const PLATFORM_DATA_DIR_NAME: &str = "Plugins";
/// 过渡版 AutoNetGuard 数据目录（用于安全状态保守迁移，绝不写入或删除旧目录）。
pub const LEGACY_AUTONETGUARD_DATA_DIR: &str = r"C:\ProgramData\AutoNetGuard";
pub const RECONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const PORTAL_ADDRESS_MAX_AGE: chrono::TimeDelta = chrono::TimeDelta::days(7);
const PORTAL_ADDRESS_REFRESH: chrono::TimeDelta = chrono::TimeDelta::minutes(15);
const MAX_PORTAL_ADDRESSES: usize = 3;
/// 本地状态类文件（配置/守卫/凭据/快照/重连）的统一读取上限。
const MAX_STATE_FILE_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PortalNetwork {
    interface_id: String,
    wifi_profile: String,
    dns_servers: Vec<Ipv4Addr>,
}

impl PortalNetwork {
    pub(crate) fn new(cfg: &Config, dns_servers: &[Ipv4Addr]) -> Self {
        let mut dns_servers = dns_servers.to_vec();
        dns_servers.sort_unstable();
        dns_servers.dedup();
        Self {
            interface_id: cfg.interface_id.to_ascii_lowercase(),
            wifi_profile: cfg.wifi_profile.clone(),
            dns_servers,
        }
    }

    pub(crate) fn matches(&self, current: &Self) -> bool {
        self.interface_id == current.interface_id
            && self.wifi_profile == current.wifi_profile
            && (current.dns_servers.is_empty() || self.dns_servers == current.dns_servers)
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct PortalAddressHistory {
    pub(crate) network: PortalNetwork,
    addresses: Vec<VerifiedPortalAddress>,
}

#[derive(Clone, Serialize, Deserialize)]
struct VerifiedPortalAddress {
    ip: Ipv4Addr,
    verified_at: DateTime<Utc>,
}

impl VerifiedPortalAddress {
    fn is_current(&self, now: DateTime<Utc>) -> bool {
        is_usable_resolved_ipv4(self.ip)
            && now >= self.verified_at
            && now - self.verified_at < PORTAL_ADDRESS_MAX_AGE
    }
}

impl PortalAddressHistory {
    pub(crate) fn empty(network: PortalNetwork) -> Self {
        Self {
            network,
            addresses: Vec::new(),
        }
    }

    pub(crate) fn candidates(&self, now: DateTime<Utc>) -> Vec<Ipv4Addr> {
        self.addresses
            .iter()
            .filter(|entry| entry.is_current(now))
            .take(MAX_PORTAL_ADDRESSES)
            .map(|entry| entry.ip)
            .collect()
    }

    pub(crate) fn remember(&mut self, ip: Ipv4Addr, now: DateTime<Utc>) -> bool {
        if !is_usable_resolved_ipv4(ip) {
            return false;
        }
        self.addresses.retain(|entry| entry.is_current(now));
        if self
            .addresses
            .first()
            .is_some_and(|entry| entry.ip == ip && now - entry.verified_at < PORTAL_ADDRESS_REFRESH)
        {
            return false;
        }
        self.addresses.retain(|entry| entry.ip != ip);
        self.addresses.insert(
            0,
            VerifiedPortalAddress {
                ip,
                verified_at: now,
            },
        );
        self.addresses.truncate(MAX_PORTAL_ADDRESSES);
        true
    }

    pub(crate) fn revalidate(&mut self, ip: Ipv4Addr, now: DateTime<Utc>) -> bool {
        self.addresses
            .iter()
            .any(|entry| entry.ip == ip && entry.is_current(now))
            && self.remember(ip, now)
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ReconnectRequest {
    pub id: String,
    pub session: String,
    pub expires_ms: i64,
}

pub const LOG_RETENTION_DAYS: i64 = 14;
/// 运行中定期清理过期日志的间隔（启动时也会清理一次）。
pub const LOG_PRUNE_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
/// `ACCESS_ALLOWED_ACE_TYPE` 在 windows-sys 中位于 Win32_System_SystemServices；
/// 值恒为 0，这里直接内联以少开一个 feature。
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
const FILE_ALL_ACCESS: u32 = 0x001F_01FF;
/// FILE_GENERIC_READ | FILE_GENERIC_EXECUTE
const USERS_READ_EXECUTE: u32 = 0x0012_00A9;
const PRIVATE_DIR_SDDL: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";
const PUBLIC_READ_DIR_SDDL: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FRFX;;;BU)";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub interface_id: String,
    pub wifi_profile: String,
    #[serde(default = "default_true")]
    pub reclaim_other_profiles: bool,
    #[serde(default)]
    pub ignore_profiles: Vec<String>,
    #[serde(default)]
    pub allow_active_disconnect: bool,
    #[serde(default = "default_true")]
    pub keep_awake_on_ac: bool,
    #[serde(default = "default_portal_origin")]
    pub portal_origin: String,
}

fn default_true() -> bool {
    true
}

fn default_portal_origin() -> String {
    PORTAL_ORIGIN.to_string()
}

impl Config {
    pub fn validate(&self) -> Result<()> {
        parse_guid(&self.interface_id).context("interface_id 不是有效 GUID")?;
        if self.wifi_profile.trim().is_empty() {
            bail!("wifi_profile 不能为空");
        }
        if !is_supported_portal_origin(&self.portal_origin) {
            bail!("portal_origin 仅支持 {PORTAL_ORIGIN}");
        }
        Ok(())
    }

    pub fn to_policy_settings(&self, has_credentials: bool) -> PolicySettings {
        PolicySettings {
            enabled: self.enabled,
            has_credentials,
            allow_active_disconnect: self.allow_active_disconnect,
            reclaim_other_profiles: self.reclaim_other_profiles,
            ignore_profiles: self.ignore_profiles.clone(),
        }
    }
}

pub use veyrix_proto::StatusSnapshot;
use veyrix_proto::{LogEntry, LogEventFields, LogEventKind};

/// 从过渡版 AutoNetGuard 保守迁移守卫安全状态的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardMigrationOutcome {
    /// 旧版安全状态文件不存在，无需迁移。
    NotNeeded,
    /// 目标安全状态已包含旧版全部约束，无需写入。
    AlreadyUpToDate,
    /// 已将旧版安全暂停/待决/尝试/断线额度保守合并写入目标目录。
    Migrated(PersistedGuardState),
    /// 旧版状态文件存在但损坏或不可读：已按失败关闭原则在目标目录落盘安全暂停。
    BlockedFromCorruptLegacy(String),
}

#[derive(Debug, Clone)]
pub struct Store {
    root: PathBuf,
}

impl Store {
    pub fn default_location() -> Self {
        // `VEYRIX_DATA_DIR` 仅供本地开发/测试使用：release 构建永远使用固定目录，
        // 避免生产环境的服务与 CLI 被环境变量重定向到非预期路径（尤其是 uninstall --purge）。
        #[cfg(debug_assertions)]
        if let Some(value) = std::env::var_os("VEYRIX_DATA_DIR") {
            let candidate = PathBuf::from(&value);
            if candidate.is_absolute() && candidate.parent().is_some() {
                eprintln!(
                    "[开发模式] 使用 VEYRIX_DATA_DIR={}（release 构建会忽略该变量）",
                    candidate.display()
                );
                return Self { root: candidate };
            }
            eprintln!(
                "[开发模式] 忽略非绝对路径的 VEYRIX_DATA_DIR={}",
                candidate.display()
            );
        }
        Self {
            root: PathBuf::from(DEFAULT_DATA_DIR),
        }
    }

    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 是否指向默认生产数据目录（`C:\ProgramData\Veyrix`）。
    /// 用于限制自动读取宿主机旧目录（`AutoNetGuard`），确保测试临时目录完全隔离。
    pub fn is_default_production_location(&self) -> bool {
        paths_equal_ignore_case(&self.root, Path::new(DEFAULT_DATA_DIR))
    }

    pub fn guardian_lock_path(&self) -> PathBuf {
        self.root.join("guardian.lock")
    }

    pub fn private_dir(&self) -> PathBuf {
        self.root.join("private")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }

    pub fn config_path(&self) -> PathBuf {
        self.private_dir().join("config.toml")
    }

    pub fn cred_path(&self) -> PathBuf {
        self.private_dir().join("credentials.dpapi")
    }

    pub fn guard_state_path(&self) -> PathBuf {
        self.private_dir().join("guard_state.json")
    }

    pub fn install_journal_path(&self) -> PathBuf {
        self.private_dir().join("install-journal.json")
    }

    pub fn has_install_journal(&self) -> Result<bool> {
        match fs::symlink_metadata(self.install_journal_path()) {
            Ok(_) => Ok(true),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err.into()),
        }
    }

    pub fn reconnect_request_path(&self) -> PathBuf {
        self.private_dir().join("reconnect.req")
    }

    pub fn status_path(&self) -> PathBuf {
        self.root.join("status.json")
    }

    /// 创建数据目录（不做权限收紧）。仅供已在安全目录内追加文件的路径使用。
    pub fn ensure_dirs(&self) -> Result<()> {
        self.assert_no_reparse_points()?;
        if cfg!(test) && !self.is_default_production_location() {
            fs::create_dir_all(&self.root)?;
            fs::create_dir_all(self.private_dir())?;
            fs::create_dir_all(self.logs_dir())?;
        } else {
            ensure_secure_directory(&self.root, true)?;
            let _root = pin_directory(&self.root)?;
            verify_directory_acl(&self.root, true)?;
            ensure_secure_directory(&self.private_dir(), false)?;
            verify_directory_acl(&self.private_dir(), false)?;
            ensure_secure_directory(&self.logs_dir(), true)?;
            verify_directory_acl(&self.logs_dir(), true)?;
        }
        Ok(())
    }

    pub fn prepare_private_storage(&self) -> Result<()> {
        self.ensure_dirs()?;
        let _pins = self.pin_storage()?;
        let mut existing_files = Vec::new();
        for (dir, public_read) in [
            (self.root.clone(), true),
            (self.logs_dir(), true),
            (self.private_dir(), false),
        ] {
            let allow_platform_dir = dir == self.root;
            for entry in fs::read_dir(dir)? {
                let entry = entry?;
                let path = entry.path();
                if path == self.private_dir() || path == self.logs_dir() {
                    continue;
                }
                if entry.file_type()?.is_dir() && allow_platform_dir {
                    if is_platform_data_dir(&path) {
                        verify_platform_data_dir(&path)?;
                        continue;
                    }
                    bail!("安全拒绝：数据目录下出现未授权的子目录 {}", path.display());
                }
                verify_regular_object(&path)?;
                if !cfg!(test) {
                    verify_object_acl(&path, public_read, false)?;
                }
                existing_files.push((path, public_read));
            }
        }
        for (path, public_read) in [
            (self.root.clone(), true),
            (self.logs_dir(), true),
            (self.private_dir(), false),
        ] {
            set_directory_acl(&path, public_read)?;
            verify_directory_acl(&path, public_read)?;
        }
        for (path, public_read) in existing_files {
            if path.file_name().is_some_and(|name| {
                matches!(
                    name.to_str(),
                    Some(
                        "guardian.lock"
                            | "guard_state.lock"
                            | "reconnect.lock"
                            | "reconnect.consumer"
                    )
                )
            }) {
                verify_object_acl(&path, public_read, false)?;
            } else {
                set_directory_acl(&path, public_read)?;
                verify_directory_acl(&path, public_read)?;
            }
        }
        Ok(())
    }

    fn assert_no_reparse_points(&self) -> Result<()> {
        for path in [
            self.root.clone(),
            self.private_dir(),
            self.logs_dir(),
            self.status_path(),
        ] {
            validate_path_components(&path)?;
        }
        Ok(())
    }

    pub fn pin_storage(&self) -> Result<Vec<File>> {
        let mut pins = Vec::new();
        if let Some(parent) = self.root.parent()
            && (self.is_default_production_location() || parent.is_dir())
        {
            pins.push(pin_directory(parent)?);
        }
        for path in [self.root.clone(), self.private_dir(), self.logs_dir()] {
            let pin = pin_directory(&path)?;
            if !(cfg!(test) && !self.is_default_production_location()) {
                require_privileged_owner(&path)?;
            }
            pins.push(pin);
        }
        Ok(pins)
    }

    pub fn verify_runtime_storage(&self) -> Result<()> {
        self.assert_no_reparse_points()?;
        if cfg!(test) && !self.is_default_production_location() {
            return Ok(());
        }
        for path in [self.root.clone(), self.private_dir(), self.logs_dir()] {
            require_privileged_owner(&path)?;
        }
        verify_directory_acl(&self.root, true)?;
        verify_directory_acl(&self.private_dir(), false)?;
        verify_directory_acl(&self.logs_dir(), true)
    }

    pub(crate) fn verify_file(&self, path: &Path, public_read: bool) -> Result<()> {
        require_regular_path(path)?;
        if path.try_exists()? && !(cfg!(test) && !self.is_default_production_location()) {
            verify_regular_object(path)?;
            verify_object_acl(path, public_read, false)?;
        }
        Ok(())
    }

    pub fn history_path(&self) -> PathBuf {
        self.private_dir().join("recovery.sqlite3")
    }

    pub fn verify_history_files(&self) -> Result<()> {
        self.verify_runtime_storage()?;
        for basename in [
            "recovery.sqlite3",
            "recovery.sqlite3.bak",
            "recovery.sqlite3.bak.tmp",
        ] {
            for suffix in ["", "-wal", "-shm", "-journal"] {
                self.verify_file(
                    &self.private_dir().join(format!("{basename}{suffix}")),
                    false,
                )?;
            }
        }
        Ok(())
    }

    pub fn load_config(&self) -> Result<Option<Config>> {
        let path = self.config_path();
        self.verify_file(&path, false)?;
        if !path.try_exists()? {
            return Ok(None);
        }
        let bytes = read_state_bounded(&path, MAX_STATE_FILE_BYTES)?
            .with_context(|| format!("读取配置失败：{}", path.display()))
            .unwrap_or_default();
        let text = String::from_utf8(bytes).unwrap_or_default();
        let invalid_config = || {
            CliError::new(
                ErrorCode::ConfigInvalid,
                "磁盘配置无效，请检查配置或重新运行 veyrix setup",
            )
        };
        let cfg: Config = toml::from_str(&text).with_context(invalid_config)?;
        cfg.validate().with_context(invalid_config)?;
        Ok(Some(cfg))
    }

    pub fn save_config(&self, cfg: &Config) -> Result<()> {
        cfg.validate()?;
        self.ensure_dirs()?;
        let text = toml::to_string_pretty(cfg)?;
        self.verify_file(&self.config_path(), false)?;
        atomic_write(&self.config_path(), text.as_bytes())
    }

    pub(crate) fn load_portal_addresses(&self, network: PortalNetwork) -> PortalAddressHistory {
        let path = self.private_dir().join("portal-addresses.json");
        let stored = (|| {
            self.verify_file(&path, false).ok()?;
            let bytes = veyrix_fs::read_regular_bounded(&path, 4096).ok()??;
            serde_json::from_slice::<PortalAddressHistory>(&bytes).ok()
        })();
        match stored {
            Some(history) if history.network.matches(&network) => history,
            _ => PortalAddressHistory::empty(network),
        }
    }

    pub(crate) fn save_portal_addresses(&self, history: &PortalAddressHistory) -> Result<()> {
        let path = self.private_dir().join("portal-addresses.json");
        self.verify_file(&path, false)?;
        atomic_write(&path, &serde_json::to_vec(history)?)
    }

    pub fn save_credentials(&self, creds: &Credentials) -> Result<()> {
        if creds.username.trim().is_empty() || creds.password.is_empty() {
            bail!("校园网账号和密码不能为空");
        }
        // 凭据落盘前的强制前置条件：目录已创建、路径非重解析点、ACL 已收紧并验证通过。
        self.prepare_private_storage()?;
        atomic_write(&self.cred_path(), &encrypt_credentials(creds)?)
    }

    /// 仅校验加密凭据文件是否存在且路径安全（绝不解密明文）。
    pub fn has_credentials(&self) -> Result<bool> {
        let path = self.cred_path();
        self.verify_file(&path, false)?;
        Ok(path.try_exists()?)
    }

    pub fn load_credentials(&self) -> Result<Option<Credentials>> {
        let path = self.cred_path();
        self.verify_file(&path, false)?;
        if !path.try_exists()? {
            return Ok(None);
        }
        let encrypted = read_state_bounded(&path, MAX_STATE_FILE_BYTES)?
            .with_context(|| format!("读取加密凭据失败：{}", path.display()))
            .unwrap_or_default();
        let mut plain = dpapi_unprotect_local_machine(&encrypted)?;
        let parsed =
            serde_json::from_slice::<Credentials>(&plain).context("解密后的凭据 JSON 解析失败");
        plain.zeroize();
        Ok(Some(parsed?))
    }

    /// The caller holds the guard-state lock.
    pub(crate) fn unblock_auth(&self) -> Result<bool> {
        let mut gs = self
            .load_guard_state()
            .context("请先核对并修复守卫状态文件")?;
        if gs.paused_reason.is_none() && !gs.submission_pending && gs.submission_attempts == 0 {
            return Ok(false);
        }
        gs.unblock_generation = gs
            .unblock_generation
            .checked_add(1)
            .context("解除代际溢出")?;
        gs.paused_reason = None;
        gs.submission_pending = false;
        gs.submission_in_flight = false;
        gs.submission_attempts = 0;
        gs.auth_not_before_ms = None;
        self.save_guard_state(&gs)?;
        Ok(true)
    }

    pub fn load_guard_state(&self) -> Result<PersistedGuardState> {
        self.read_guard_state()?.map_or_else(
            || {
                if self.guard_initialized_path().try_exists()? {
                    bail!("已初始化的守卫状态文件缺失，请恢复可信备份");
                }
                Ok(PersistedGuardState::default())
            },
            Ok,
        )
    }

    pub fn read_guard_state(&self) -> Result<Option<PersistedGuardState>> {
        let path = self.guard_state_path();
        self.verify_file(&path, false)?;
        let Some(bytes) = (match read_state_bounded(&path, MAX_STATE_FILE_BYTES) {
            Ok(bytes) => bytes,
            Err(err) => {
                return Err(err).context(format!("读取守卫状态失败：{}", path.display()));
            }
        }) else {
            return Ok(None);
        };
        serde_json::from_slice(&bytes)
            .with_context(|| format!("解析守卫状态失败：{}", path.display()))
            .map(Some)
    }

    fn guard_initialized_path(&self) -> PathBuf {
        self.private_dir().join("guard_state.initialized")
    }

    pub fn lock_guard_state(&self) -> Result<File> {
        self.verify_runtime_storage()?;
        let path = self.private_dir().join("guard_state.lock");
        self.verify_file(&path, false)?;
        OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .share_mode(0)
            .open(path)
            .context("守卫状态事务正在进行或无法取得文件锁，请稍后重试")
    }

    pub fn wait_for_guard_state_lock(&self) -> Result<File> {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            let result = self.lock_guard_state();
            if !matches!(&result, Err(err) if err.downcast_ref::<io::Error>()
                .is_some_and(|err| err.raw_os_error() == Some(32)))
                || std::time::Instant::now() >= deadline
            {
                return result;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    pub fn initialize_guard_state(&self) -> Result<PersistedGuardState> {
        let mut state = self.load_guard_state()?;
        if !self.guard_initialized_path().try_exists()? {
            // Previous versions persisted portal-supplied text in this field.
            if state.paused_reason.is_some() {
                state.paused_reason = Some("原有认证暂停，请人工核验后解除".into());
            }
            self.save_guard_state(&state)?;
        }
        Ok(state)
    }

    /// 读取守卫状态；文件存在但损坏时**失败关闭**（返回持久暂停），绝不静默回退到默认态。
    /// 默认态会丢失“已暂停/待决提交”标记，可能导致重复发送凭据。
    pub fn load_guard_state_or_block(&self) -> PersistedGuardState {
        match self.load_guard_state() {
            Ok(state) => state,
            Err(err) => {
                PersistedGuardState::blocked(format!("守卫状态文件损坏，已安全暂停：{err}"))
            }
        }
    }

    pub fn save_guard_state(&self, state: &PersistedGuardState) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(state)?;
        self.verify_file(&self.guard_initialized_path(), false)?;
        self.verify_file(&self.guard_state_path(), false)?;
        if !self.guard_initialized_path().try_exists()? {
            atomic_write(&self.guard_initialized_path(), b"1\n")?;
        }
        atomic_write(&self.guard_state_path(), &bytes)
    }

    /// 从旧版数据目录（如 `C:\ProgramData\AutoNetGuard`）保守迁移守卫安全状态：
    /// - 保留旧版 `paused_reason`、`submission_pending`、`submission_attempts` 与 `disconnect_attempts`；
    /// - 旧状态文件损坏或不可读时按失败关闭落盘安全暂停；
    /// - 绝不因更名或新建目录而重置任何安全状态。
    pub fn migrate_legacy_guard_state_from(
        &self,
        legacy_root: &Path,
    ) -> Result<GuardMigrationOutcome> {
        if paths_equal_ignore_case(&self.root, legacy_root) {
            return Ok(GuardMigrationOutcome::NotNeeded);
        }
        let legacy_private = legacy_root.join("private");
        let legacy_state_path = legacy_private.join("guard_state.json");
        for path in [
            legacy_root,
            legacy_private.as_path(),
            legacy_state_path.as_path(),
        ] {
            if path_is_reparse_point(path)? {
                bail!(
                    "安全拒绝：旧版安全状态迁移源路径是符号链接/重解析点：{}",
                    path.display()
                );
            }
        }
        let current = self.load_guard_state()?;
        if current.legacy_imported {
            return Ok(GuardMigrationOutcome::AlreadyUpToDate);
        }
        if !legacy_state_path.try_exists()? {
            return Ok(GuardMigrationOutcome::NotNeeded);
        }

        if !cfg!(test) {
            verify_regular_object(&legacy_state_path)?;
        }
        let source =
            read_state_bounded(&legacy_state_path, MAX_STATE_FILE_BYTES).and_then(|maybe| {
                let bytes = maybe.context("旧版守卫状态文件缺失")?;
                Ok(serde_json::from_slice::<PersistedGuardState>(&bytes)?)
            });
        match source {
            Ok(mut legacy) => {
                if legacy.paused_reason.is_some() {
                    legacy.paused_reason = Some("旧版守护记录了认证暂停，请人工核验".into());
                }
                let mut merged = current.merge_conservative(&legacy);
                if !self.guard_initialized_path().try_exists()? && current.paused_reason.is_some() {
                    merged.paused_reason = Some("原有认证暂停，请人工核验后解除".into());
                }
                merged.legacy_imported = true;
                merged.legacy_handoff = None;
                self.save_guard_state(&merged)?;
                if self.load_guard_state()? != merged {
                    bail!("迁移后守卫状态回读不一致");
                }
                Ok(GuardMigrationOutcome::Migrated(merged))
            }
            Err(err) => {
                let reason = format!(
                    "旧版 AutoNetGuard 守卫状态文件损坏或无法读取（{}），已保守继承安全暂停：{err}",
                    legacy_state_path.display()
                );
                let mut blocked = current.merge_conservative(&PersistedGuardState::blocked(
                    "旧版守卫状态损坏或不可读取，需人工核对",
                ));
                blocked.legacy_imported = true;
                blocked.legacy_handoff = None;
                self.save_guard_state(&blocked)?;
                Ok(GuardMigrationOutcome::BlockedFromCorruptLegacy(reason))
            }
        }
    }

    pub fn transfer_guard_state_to_legacy(&self, legacy_root: &Path) -> Result<()> {
        let legacy_path = legacy_root.join("private").join("guard_state.json");
        let _pins = pin_legacy_storage(legacy_root, &legacy_path)?;
        let mut current = self.read_guard_state()?.context("Veyrix 守卫状态不存在")?;
        if current
            .legacy_handoff
            .as_ref()
            .is_some_and(|handoff| handoff.completed)
        {
            return Ok(());
        }
        let read_legacy = || -> Result<LegacyGuardState> {
            let bytes = read_state_bounded(&legacy_path, MAX_STATE_FILE_BYTES)?
                .context("旧版守卫状态文件缺失")?;
            serde_json::from_slice(&bytes).context("旧版守卫状态不符合已知的四字段格式")
        };
        let previous = read_legacy()?;
        if current.legacy_handoff.is_none() {
            // Unknown lineage can contain independent actions on both sides.
            let after = LegacyGuardState {
                paused_reason: Some("从 Veyrix 回退，核验认证状态后再手动解除暂停".into()),
                disconnect_attempts: previous
                    .disconnect_attempts
                    .saturating_add(current.disconnect_attempts),
                submission_pending: previous.submission_pending
                    || current.submission_pending
                    || current.submission_in_flight,
                submission_attempts: previous
                    .submission_attempts
                    .saturating_add(current.submission_attempts),
            };
            current.legacy_imported = false;
            current.legacy_handoff = Some(LegacyHandoff {
                before: previous.clone(),
                after,
                completed: false,
            });
            self.save_guard_state(&current)?;
        }
        let handoff = current
            .legacy_handoff
            .as_mut()
            .context("缺少反向迁移记录")?;
        if previous != handoff.after {
            if previous != handoff.before {
                bail!("旧版状态自上次读取后已变化，保留迁移记录等待核验");
            }
            atomic_write(&legacy_path, &serde_json::to_vec_pretty(&handoff.after)?)?;
        }
        let _readback_pins = pin_legacy_storage(legacy_root, &legacy_path)?;
        if read_legacy()? != handoff.after {
            bail!("旧版状态回读与迁移快照不一致");
        }
        handoff.completed = true;
        self.save_guard_state(&current)?;
        Ok(())
    }

    pub fn register_reconnect_consumer(&self) -> Result<(String, File)> {
        let path = self.private_dir().join("reconnect.consumer");
        self.verify_file(&path, false)?;
        let session = format!(
            "{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        );
        atomic_write(&path, session.as_bytes())?;
        let lease = OpenOptions::new()
            .write(true)
            .share_mode(FILE_SHARE_READ)
            .open(&path)?;
        Ok((session, lease))
    }

    pub fn lock_reconnect_request(&self) -> Result<File> {
        let path = self.private_dir().join("reconnect.lock");
        self.verify_file(&path, false)?;
        OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .share_mode(0)
            .open(path)
            .context("已有重连命令正在等待回执")
    }

    pub fn write_reconnect_request(&self) -> Result<ReconnectRequest> {
        let consumer_path = self.private_dir().join("reconnect.consumer");
        self.verify_file(&consumer_path, false)?;
        match OpenOptions::new()
            .write(true)
            .share_mode(0)
            .open(&consumer_path)
        {
            Ok(_) => bail!("当前数据目录没有运行中的重连接收者"),
            Err(err) if err.raw_os_error() == Some(32) => {}
            Err(err) => return Err(err).context("无法确认当前数据目录有运行中的重连接收者"),
        }
        use std::io::Read;
        let mut session = String::new();
        OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&consumer_path)?
            .read_to_string(&mut session)?;
        let now = Utc::now();
        let req = ReconnectRequest {
            id: format!(
                "{}-{}",
                std::process::id(),
                now.timestamp_nanos_opt().unwrap_or_default()
            ),
            session,
            expires_ms: now.timestamp_millis() + RECONNECT_TIMEOUT.as_millis() as i64,
        };
        self.verify_file(&self.reconnect_request_path(), false)?;
        atomic_write(&self.reconnect_request_path(), &serde_json::to_vec(&req)?)?;
        Ok(req)
    }

    pub fn take_reconnect_request(&self, session: &str) -> Result<Option<ReconnectRequest>> {
        let req_path = self.reconnect_request_path();
        self.verify_file(&req_path, false)?;
        let Some(bytes) = read_state_bounded(&req_path, MAX_STATE_FILE_BYTES)? else {
            return Ok(None);
        };
        let parsed = serde_json::from_slice::<ReconnectRequest>(&bytes);
        // The pre-R0-D format cannot be attributed to any guardian session.
        fs::remove_file(&req_path)?;
        let req = parsed?;
        Ok(
            (req.session == session && Utc::now().timestamp_millis() < req.expires_ms)
                .then_some(req),
        )
    }

    pub fn reply_to_reconnect(
        &self,
        req: &ReconnectRequest,
        ok: bool,
        message: &str,
    ) -> Result<()> {
        let path = self.private_dir().join("reconnect.reply");
        self.verify_file(&path, false)?;
        atomic_write(&path, &serde_json::to_vec(&(&req.id, ok, message))?)
    }

    pub fn read_reconnect_reply(&self, req: &ReconnectRequest) -> Result<Option<(bool, String)>> {
        let path = self.private_dir().join("reconnect.reply");
        self.verify_file(&path, false)?;
        match read_state_bounded(&path, MAX_STATE_FILE_BYTES)? {
            Some(bytes) => {
                let (id, ok, message): (String, bool, String) = serde_json::from_slice(&bytes)?;
                Ok((req.id == id).then_some((ok, message)))
            }
            None => Ok(None),
        }
    }

    // 与公开快照的 updated_at 配对。CLI 仅在两份记录对齐时确认一致性。
    pub fn save_running_config(&self, updated_at: DateTime<Utc>, config: &Config) -> Result<()> {
        let path = self.private_dir().join("running-config.json");
        self.verify_file(&path, false)?;
        atomic_write(&path, &serde_json::to_vec(&(updated_at, config))?)
    }

    pub fn load_running_config(&self, updated_at: DateTime<Utc>) -> Result<Option<Config>> {
        let path = self.private_dir().join("running-config.json");
        self.verify_file(&path, false)?;
        let Some(bytes) = read_state_bounded(&path, MAX_STATE_FILE_BYTES)? else {
            return Ok(None);
        };
        let (recorded_at, config): (DateTime<Utc>, Config) = serde_json::from_slice(&bytes)?;
        Ok((recorded_at == updated_at).then_some(config))
    }

    pub fn save_status(&self, snapshot: &StatusSnapshot) -> Result<()> {
        self.ensure_dirs()?;
        let bytes = serde_json::to_vec_pretty(snapshot)?;
        self.verify_file(&self.status_path(), true)?;
        atomic_write(&self.status_path(), &bytes)
    }

    pub fn load_status(&self) -> Result<Option<StatusSnapshot>> {
        let path = self.status_path();
        self.verify_file(&path, true)?;
        let Some(bytes) = read_state_bounded(&path, MAX_STATE_FILE_BYTES)? else {
            return Ok(None);
        };
        Ok(Some(serde_json::from_slice(&bytes)?))
    }

    pub fn append_log(&self, level: &str, message: &str) {
        let fault = level != "INFO";
        self.append_structured_log(
            level,
            message,
            LogEventFields {
                fault,
                ..Default::default()
            },
        );
    }

    pub fn append_structured_log(&self, level: &str, message: &str, fields: LogEventFields) {
        if self.verify_runtime_storage().is_err() {
            return;
        }
        let now = Local::now();
        let date = now.format("%Y-%m-%d").to_string();
        let time = now.format("%H:%M:%S").to_string();
        let timestamp_ms = now.timestamp_millis();
        let log_path = self.logs_dir().join(format!("veyrix-{date}.log"));
        if self.verify_file(&log_path, true).is_ok()
            && let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&log_path)
        {
            let line = format!("[{date} {time}] [{level}] {message}\n");
            let _ = f.write_all(line.as_bytes());
        }
        let events_path = self.logs_dir().join(format!("veyrix-{date}.events.jsonl"));
        if self.verify_file(&events_path, true).is_ok()
            && let Ok(mut f) = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&events_path)
            && let Ok(mut line) = serde_json::to_string(&LogEntry {
                date,
                time,
                timestamp_ms,
                level: level.to_string(),
                message: message.to_string(),
                fields,
            })
        {
            line.push('\n');
            let _ = f.write_all(line.as_bytes());
        }
    }

    pub fn prune_old_logs(&self) {
        let Ok(entries) = fs::read_dir(self.logs_dir()) else {
            return;
        };
        let cutoff = Local::now().date_naive() - chrono::Duration::days(LOG_RETENTION_DAYS);
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            let date_part = name_str.strip_prefix("veyrix-").and_then(|s| {
                s.strip_suffix(".log")
                    .or_else(|| s.strip_suffix(".events.jsonl"))
            });
            if let Some(date_part) = date_part
                && let Ok(date) = NaiveDate::parse_from_str(date_part, "%Y-%m-%d")
                && date < cutoff
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    /// 按文件名倒序收集某后缀的日志文件（文本 `.log` 与结构化 `.events.jsonl` 共用）。
    fn recent_log_files(&self, suffix: &str) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = fs::read_dir(self.logs_dir())
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|s| s.starts_with("veyrix-") && s.ends_with(suffix))
            })
            .collect();
        files.sort();
        files.reverse();
        files
    }

    pub fn read_recent_logs(&self, max_lines: usize) -> Result<Vec<String>> {
        let mut collected = Vec::new();
        for path in self.recent_log_files(".log") {
            if collected.len() >= max_lines {
                break;
            }
            let remaining = max_lines - collected.len();
            for line in read_last_lines(&path, remaining).into_iter().rev() {
                collected.push(line);
            }
        }
        collected.reverse();
        Ok(collected)
    }

    pub fn read_recent_events(&self, max_lines: usize) -> Result<Vec<LogEntry>> {
        let files = self.recent_log_files(".events.jsonl");
        let mut collected = Vec::new();
        if !files.is_empty() {
            let earliest_date = files.last().and_then(|path| {
                path.file_name()
                    .and_then(|n| n.to_str())
                    .and_then(|s| s.strip_prefix("veyrix-"))
                    .and_then(|s| s.strip_suffix(".events.jsonl"))
                    .map(str::to_string)
            });
            for path in &files {
                if collected.len() >= max_lines {
                    break;
                }
                let remaining = max_lines - collected.len();
                for line in read_last_lines(path, remaining).iter().rev() {
                    if let Ok(entry) = serde_json::from_str::<LogEntry>(line) {
                        collected.push(entry);
                    }
                }
            }
            collected.reverse();
            if collected.len() < max_lines
                && let Some(earliest) = earliest_date.as_deref()
            {
                // events 只覆盖最近日期时，把更早日期的旧文本日志解析后拼在前面，
                // 避免升级结构化日志后历史记录在界面上整体消失。事件文件覆盖日期
                // 的文本行（结构化日志双写）按日期过滤掉，防止重复。
                let want = max_lines - collected.len();
                let mut legacy: Vec<LogEntry> = self
                    .read_recent_logs(max_lines + want)?
                    .iter()
                    .map(|line| parse_legacy_log_line(line))
                    .filter(|entry| !entry.date.is_empty() && entry.date.as_str() < earliest)
                    .collect();
                let skip = legacy.len().saturating_sub(want);
                legacy.drain(..skip);
                legacy.extend(collected);
                collected = legacy;
            }
            return Ok(collected);
        }
        let lines = self.read_recent_logs(max_lines)?;
        Ok(lines
            .iter()
            .map(|line| parse_legacy_log_line(line))
            .collect())
    }

    /// 删除整个数据目录（`uninstall --purge`）。必须先通过固定目标/所有权/重解析点校验。
    pub fn purge(&self) -> Result<()> {
        validate_purge_target(&self.root)?;
        let _pins = self.pin_storage()?;
        self.verify_history_files()?;
        for (dir, public_read) in [
            (self.root.clone(), true),
            (self.private_dir(), false),
            (self.logs_dir(), true),
        ] {
            for entry in fs::read_dir(&dir)? {
                let path = entry?.path();
                if path != self.private_dir() && path != self.logs_dir() {
                    self.verify_file(&path, public_read)?;
                }
            }
        }
        drop(_pins);
        fs::remove_dir_all(&self.root)
            .with_context(|| format!("清理数据目录失败：{}", self.root.display()))
    }
}

/// 从文件尾部分块读取最近 `max_lines` 行（正序），避免整文件读入内存。
/// 切块边界按字节切分行文本无碍（UTF-8 续字节不含换行字节，逐行再解码）。
fn read_last_lines(path: &Path, max_lines: usize) -> Vec<String> {
    if max_lines == 0 {
        return Vec::new();
    }
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(_) => return Vec::new(),
    };
    let Ok(mut pos) = file.seek(SeekFrom::End(0)) else {
        return Vec::new();
    };
    let mut chunks: Vec<Vec<u8>> = Vec::new();
    let mut newlines = 0usize;
    while pos > 0 {
        let chunk_len = 8192u64.min(pos);
        pos -= chunk_len;
        if file.seek(SeekFrom::Start(pos)).is_err() {
            break;
        }
        let mut buf = vec![0u8; chunk_len as usize];
        if file.read_exact(&mut buf).is_err() {
            break;
        }
        newlines += buf.iter().filter(|byte| **byte == b'\n').count();
        chunks.push(buf);
        if newlines > max_lines {
            break;
        }
    }
    chunks.reverse();
    let bytes: Vec<u8> = chunks.concat();
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    if pos > 0 && !lines.is_empty() {
        // 停在文件中间：首行是被切断的残行，丢弃（后续行已足够）。
        lines.remove(0);
    }
    let skip = lines.len().saturating_sub(max_lines);
    lines.drain(..skip);
    lines
}

fn parse_legacy_log_line(line: &str) -> LogEntry {
    let mut date = String::new();
    let mut time = String::new();
    let mut level = "INFO".to_string();
    let mut message = line.to_string();
    if let Some(rest) = line.strip_prefix('[')
        && let Some((stamp, rest)) = rest.split_once("] [")
        && let Some((level_part, message_part)) = rest.split_once("] ")
    {
        if let Some((date_part, time_part)) = stamp.split_once(' ') {
            date = date_part.to_string();
            time = time_part.to_string();
        }
        level = level_part.to_string();
        message = message_part.to_string();
    }
    let timestamp_ms =
        NaiveDateTime::parse_from_str(&format!("{date} {time}"), "%Y-%m-%d %H:%M:%S")
            .ok()
            .and_then(|naive| naive.and_local_timezone(Local).single())
            .map(|local| local.timestamp_millis())
            .unwrap_or(0);
    let mut fields = LogEventFields {
        fault: level != "INFO",
        ..Default::default()
    };
    if let Some(rest) = message.strip_prefix("状态=")
        && let Some((state, rest)) = rest.split_once(" | Wi-Fi=")
        && let Some((wifi, detail)) = rest.split_once(" | ")
    {
        fields.kind = LogEventKind::State;
        fields.state = Some(state.to_string());
        // 旧文本日志没有稳定码，只能在此一处按已知状态文案回填（新日志写码，不走这里）。
        fields.state_code = Some(
            match state {
                "校园网在线" => "online",
                "已暂停恢复" => "guard_disabled",
                "认证已暂停" => "paused",
                "提交结果待复检" => "submission_pending",
                "正在自愈" => "needs_login",
                _ => "other",
            }
            .to_string(),
        );
        fields.wifi = Some(wifi.to_string());
        if wifi == "已连接" {
            fields.wifi_code = Some("connected".to_string());
        }
        fields.detail = Some(detail.to_string());
        fields.fault = fields.state_code.as_deref() != Some("online");
    }
    LogEntry {
        date,
        time,
        timestamp_ms,
        level,
        message,
        fields,
    }
}

/// 有界读取状态文件：不存在返回 `None`，重解析点/超限按安全拒绝处理。
fn read_state_bounded(path: &Path, maximum: u64) -> Result<Option<Vec<u8>>> {
    match veyrix_fs::read_regular_bounded(path, maximum) {
        Ok(bytes) => Ok(bytes),
        Err(veyrix_fs::FsError::Io(error)) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(veyrix_fs::FsError::Io(error)) => {
            Err(error).with_context(|| format!("读取 {} 失败", path.display()))
        }
        Err(veyrix_fs::FsError::UnsafePath | veyrix_fs::FsError::TooLarge) => {
            Err(anyhow::Error::new(veyrix_fs::FsError::UnsafePath)
                .context(format!("安全拒绝：{} 不安全或过大", path.display())))
        }
    }
}

/// 原子写文件（带重试，容忍 Windows Defender / 索引器的短暂文件锁竞争）。
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    require_regular_path(path)?;
    let delays = [50u64, 100, 200];
    for attempt in 0..=delays.len() {
        match veyrix_fs::atomic_replace(path, bytes) {
            Ok(()) => return Ok(()),
            Err(error) => {
                if attempt < delays.len() {
                    thread::sleep(Duration::from_millis(delays[attempt]));
                } else {
                    return Err(match error {
                        veyrix_fs::FsError::Io(error) => anyhow::Error::from(error)
                            .context(format!("原子写入失败：{}", path.display())),
                        veyrix_fs::FsError::UnsafePath => {
                            // 保留类型供 json_out 分类为 STORAGE_SECURITY_ERROR，不回显路径。
                            anyhow::Error::new(veyrix_fs::FsError::UnsafePath)
                                .context("安全拒绝：不安全（重解析点）写入路径")
                        }
                        veyrix_fs::FsError::TooLarge => {
                            anyhow!("原子写入数据过大：{}", path.display())
                        }
                    });
                }
            }
        }
    }
    unreachable!()
}

pub(crate) fn encrypt_credentials(creds: &Credentials) -> Result<Vec<u8>> {
    if creds.username.trim().is_empty() || creds.password.is_empty() {
        bail!("校园网账号和密码不能为空");
    }
    let mut plain = serde_json::to_vec(creds)?;
    let result = dpapi_protect_local_machine(&plain);
    plain.zeroize();
    result
}

pub fn dpapi_protect_local_machine(plain: &[u8]) -> Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(plain.len()).context("明文过长")?,
        pbData: plain.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };
    let ok = unsafe {
        CryptProtectData(
            &input,
            ptr::null(),
            ptr::null(),
            ptr::null_mut(),
            ptr::null(),
            CRYPTPROTECT_LOCAL_MACHINE | CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error()).context("DPAPI 加密失败");
    }
    let result = if output.cbData == 0 || output.pbData.is_null() {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_vec()
    };
    unsafe {
        LocalFree(output.pbData.cast());
    }
    Ok(result)
}

pub fn dpapi_unprotect_local_machine(cipher: &[u8]) -> Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(cipher.len()).context("密文过长")?,
        pbData: cipher.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };
    let ok = unsafe {
        CryptUnprotectData(
            &input,
            ptr::null_mut(),
            ptr::null(),
            ptr::null_mut(),
            ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error()).context("DPAPI 解密失败");
    }
    let result = if output.cbData == 0 || output.pbData.is_null() {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_vec()
    };
    // 释放前先清零系统分配的明文缓冲区
    if !output.pbData.is_null() && output.cbData > 0 {
        unsafe {
            ptr::write_bytes(output.pbData, 0, output.cbData as usize);
        }
    }
    unsafe {
        LocalFree(output.pbData.cast());
    }
    Ok(result)
}

/// 为目录设置严格受保护 ACL：
/// - `public_read = false`：仅 SYSTEM 与 Administrators 完全控制（保护凭据/配置）
/// - `public_read = true`：SYSTEM/Admins 完全控制，普通 Users 只读与执行
pub fn set_directory_acl(path: &Path, public_read: bool) -> Result<()> {
    let sddl = if public_read {
        PUBLIC_READ_DIR_SDDL
    } else {
        PRIVATE_DIR_SDDL
    };
    apply_sddl(path, sddl)
}

fn apply_sddl(path: &Path, sddl: &str) -> Result<()> {
    let sddl_w: Vec<u16> = sddl.encode_utf16().chain(std::iter::once(0)).collect();
    let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl_w.as_ptr(),
            1, // SDDL_REVISION_1
            &mut sd,
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error()).context("解析 SDDL 安全描述符失败");
    }

    let mut dacl_present = 0i32;
    let mut dacl: *mut ACL = ptr::null_mut();
    let mut dacl_defaulted = 0i32;
    let dacl_ok =
        unsafe { GetSecurityDescriptorDacl(sd, &mut dacl_present, &mut dacl, &mut dacl_defaulted) };
    if dacl_ok == 0 || dacl_present == 0 {
        unsafe {
            LocalFree(sd);
        }
        bail!("无法从 SDDL 提取 DACL");
    }

    let mut path_w = to_wide_nul(path.as_os_str());
    let rc = unsafe {
        SetNamedSecurityInfoW(
            path_w.as_mut_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            dacl,
            ptr::null_mut(),
        )
    };
    unsafe {
        LocalFree(sd);
    }
    if rc != ERROR_SUCCESS {
        bail!(
            "SetNamedSecurityInfoW 设置 ACL 失败（{}），错误码 {rc}",
            path.display()
        );
    }
    Ok(())
}

/// 回读并验证目录 DACL：必须是受保护（不可继承）的 DACL，且只包含预期的受托人。
/// 这是 `prepare_private_storage` 的最后一道闸门，防止“以为设了 ACL 其实没生效”。
pub fn verify_directory_acl(path: &Path, public_read: bool) -> Result<()> {
    verify_object_acl(path, public_read, true)
}

pub fn verify_object_acl(path: &Path, public_read: bool, require_protected: bool) -> Result<()> {
    let mut path_w = to_wide_nul(path.as_os_str());
    let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
    let mut dacl: *mut ACL = ptr::null_mut();
    let rc = unsafe {
        GetNamedSecurityInfoW(
            path_w.as_mut_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut dacl,
            ptr::null_mut(),
            &mut sd,
        )
    };
    if rc != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(rc as i32))
            .with_context(|| format!("读取 ACL 失败（{}），错误码 {rc}", path.display()));
    }
    let result = (|| -> Result<()> {
        let mut control = 0u16;
        let mut revision = 0u32;
        if unsafe { GetSecurityDescriptorControl(sd, &mut control, &mut revision) } == 0 {
            bail!("读取安全描述符控制位失败（{}）", path.display());
        }
        if control & SE_DACL_PRESENT == 0 {
            bail!("安全拒绝：{} 没有 DACL", path.display());
        }
        if require_protected && control & SE_DACL_PROTECTED == 0 {
            bail!(
                "安全拒绝：{} 的 DACL 仍可继承，权限未被真正收紧",
                path.display()
            );
        }

        let mut present = 0i32;
        let mut dacl_ptr: *mut ACL = ptr::null_mut();
        let mut defaulted = 0i32;
        if unsafe { GetSecurityDescriptorDacl(sd, &mut present, &mut dacl_ptr, &mut defaulted) }
            == 0
            || present == 0
            || dacl_ptr.is_null()
        {
            bail!("安全拒绝：{} 没有可用的 DACL", path.display());
        }

        let mut size_info = ACL_SIZE_INFORMATION {
            AceCount: 0,
            AclBytesInUse: 0,
            AclBytesFree: 0,
        };
        if unsafe {
            GetAclInformation(
                dacl_ptr,
                (&mut size_info as *mut ACL_SIZE_INFORMATION).cast::<c_void>(),
                std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            )
        } == 0
        {
            bail!("读取 ACL 条目失败（{}）", path.display());
        }

        let system_sid = well_known_sid("S-1-5-18")?;
        let admins_sid = well_known_sid("S-1-5-32-544")?;
        let users_sid = well_known_sid("S-1-5-32-545")?;
        let mut has_system = false;
        let mut has_admins = false;

        for index in 0..size_info.AceCount {
            let mut ace_ptr: *mut c_void = ptr::null_mut();
            if unsafe { GetAce(dacl_ptr, index, &mut ace_ptr) } == 0 {
                bail!("读取 ACL 条目失败（{}，索引 {index}）", path.display());
            }
            let ace = unsafe { &*(ace_ptr.cast::<ACCESS_ALLOWED_ACE>()) };
            if ace.Header.AceType != ACCESS_ALLOWED_ACE_TYPE {
                bail!(
                    "安全拒绝：{} 含非允许类型的 ACE（类型 {}）",
                    path.display(),
                    ace.Header.AceType
                );
            }
            if ace.Header.AceFlags & 0x08 != 0 {
                bail!("安全拒绝：{} 的 ACL 含仅继承 ACE", path.display());
            }
            let sid: PSID = (&ace.SidStart as *const u32).cast_mut().cast();
            if unsafe { EqualSid(sid, system_sid.0) } != 0 {
                has_system = true;
                require_full_access(ace.Mask, path)?;
            } else if unsafe { EqualSid(sid, admins_sid.0) } != 0 {
                has_admins = true;
                require_full_access(ace.Mask, path)?;
            } else if public_read && unsafe { EqualSid(sid, users_sid.0) } != 0 {
                if ace.Mask & !USERS_READ_EXECUTE != 0 {
                    bail!(
                        "安全拒绝：{} 对 Users 授予了写/删除权限（mask=0x{:08X}）",
                        path.display(),
                        ace.Mask
                    );
                }
            } else {
                bail!(
                    "安全拒绝：{} 的 ACL 授权了非预期主体（未授权的 SID）",
                    path.display()
                );
            }
        }

        if !has_system || !has_admins {
            bail!(
                "安全拒绝：{} 的 ACL 缺少 SYSTEM 或 Administrators 的完全控制授权",
                path.display()
            );
        }
        Ok(())
    })();
    unsafe {
        LocalFree(sd);
    }
    result
}

fn well_known_sid(sddl: &str) -> Result<OwnedSid> {
    let wide: Vec<u16> = sddl.encode_utf16().chain(std::iter::once(0)).collect();
    let mut sid: PSID = ptr::null_mut();
    if unsafe { ConvertStringSidToSidW(wide.as_ptr(), &mut sid) } == 0 {
        bail!("解析内置 SID 失败：{sddl}");
    }
    Ok(OwnedSid(sid))
}

struct OwnedSid(PSID);

impl Drop for OwnedSid {
    fn drop(&mut self) {
        unsafe {
            LocalFree(self.0);
        }
    }
}

/// `uninstall --purge` 的安全闸门：固定目标、真实路径、非重解析点、目录所有者受信。
pub fn validate_purge_target(root: &Path) -> Result<()> {
    if !paths_equal_ignore_case(root, Path::new(DEFAULT_DATA_DIR)) {
        bail!(
            "安全拒绝：{0} 不是固定的数据目录 {DEFAULT_DATA_DIR}，不允许执行 --purge。",
            root.display()
        );
    }
    validate_path_components(root)?;
    if !root.try_exists()? {
        return Ok(());
    }
    assert_tree_without_reparse_points(root)?;
    if !directory_owner_is_privileged(root)? {
        bail!(
            "安全拒绝：{} 的所有者不是 SYSTEM 或 Administrators，拒绝递归删除。",
            root.display()
        );
    }
    Ok(())
}

fn directory_owner_is_privileged(path: &Path) -> Result<bool> {
    let mut path_w = to_wide_nul(path.as_os_str());
    let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
    let rc = unsafe {
        GetNamedSecurityInfoW(
            path_w.as_mut_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut sd,
        )
    };
    if rc != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(rc as i32))
            .with_context(|| format!("读取目录所有者失败（{}），错误码 {rc}", path.display()));
    }
    let result = (|| -> Result<bool> {
        let mut owner: PSID = ptr::null_mut();
        let mut defaulted = 0i32;
        if unsafe { GetSecurityDescriptorOwner(sd, &mut owner, &mut defaulted) } == 0
            || owner.is_null()
        {
            bail!("无法解析目录所有者（{}）", path.display());
        }
        let system_sid = well_known_sid("S-1-5-18")?;
        let admins_sid = well_known_sid("S-1-5-32-544")?;
        Ok(unsafe { EqualSid(owner, system_sid.0) != 0 || EqualSid(owner, admins_sid.0) != 0 })
    })();
    unsafe {
        LocalFree(sd);
    }
    result
}

/// 路径是否为重解析点；路径不存在返回 false，读取失败则报错（失败关闭）。
fn pin_legacy_storage(root: &Path, state: &Path) -> Result<Vec<File>> {
    let private = state.parent().context("旧版状态路径缺少父目录")?;
    let pins = vec![pin_directory(root)?, pin_directory(private)?];
    if !cfg!(test) {
        require_privileged_owner(root)?;
        require_privileged_owner(private)?;
        verify_directory_acl(private, false)?;
    }
    verify_regular_object(state)?;
    if !cfg!(test) {
        verify_object_acl(state, false, false)?;
    }
    Ok(pins)
}

pub fn require_privileged_owner(path: &Path) -> Result<()> {
    if !directory_owner_is_privileged(path)? {
        bail!(
            "安全拒绝：{} 的所有者须为 SYSTEM 或 Administrators",
            path.display()
        );
    }
    Ok(())
}

pub fn pin_directory(path: &Path) -> Result<File> {
    validate_path_components(path)?;
    let dir = OpenOptions::new()
        .access_mode(0)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = dir.metadata()?;
    if !meta.is_dir() || veyrix_fs::is_reparse_point(&meta) {
        bail!("安全拒绝：需要普通目录 {}", path.display());
    }
    Ok(dir)
}

pub fn verify_regular_object(path: &Path) -> Result<()> {
    require_regular_path(path)?;
    if !(cfg!(test)) {
        require_privileged_owner(path)?;
    }
    let file = OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error()).context("校验文件句柄失败");
    }
    if info.nNumberOfLinks != 1 || info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        bail!("安全拒绝：需要普通单链接文件 {}", path.display());
    }
    Ok(())
}

fn is_platform_data_dir(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case(PLATFORM_DATA_DIR_NAME))
}

/// 插件平台目录由宿主插件管理器创建和维护，只做最低限度校验：
/// 必须是普通目录（无重解析点），所有者必须可信；不在守护侧改写其 ACL。
fn verify_platform_data_dir(path: &Path) -> Result<()> {
    validate_path_components(path)?;
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || veyrix_fs::is_reparse_point(&meta) {
        bail!("安全拒绝：插件平台目录不是普通目录 {}", path.display());
    }
    if !cfg!(test) {
        require_privileged_owner(path)?;
    }
    Ok(())
}

pub fn ensure_secure_directory(path: &Path, public_read: bool) -> Result<()> {
    validate_path_components(path)?;
    if !path.try_exists()? {
        let sddl = if public_read {
            PUBLIC_READ_DIR_SDDL
        } else {
            PRIVATE_DIR_SDDL
        };
        let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
        let sddl = to_wide_nul(std::ffi::OsStr::new(sddl));
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                1,
                &mut sd,
                ptr::null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error()).context("构造目录安全描述符失败");
        }
        let attrs = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        };
        let wide = to_wide_nul(path.as_os_str());
        let result = unsafe { CreateDirectoryW(wide.as_ptr(), &attrs) };
        let error = io::Error::last_os_error();
        unsafe { LocalFree(sd) };
        if result == 0 && error.kind() != io::ErrorKind::AlreadyExists {
            return Err(error).with_context(|| format!("创建受保护目录失败：{}", path.display()));
        }
    }
    let _pin = pin_directory(path)?;
    require_privileged_owner(path)
}

pub fn validate_path_components(path: &Path) -> Result<()> {
    for component in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        if !component.as_os_str().is_empty() && path_is_reparse_point(component)? {
            bail!("安全拒绝：重解析路径 {}", component.display());
        }
    }
    Ok(())
}

fn require_regular_path(path: &Path) -> Result<()> {
    validate_path_components(path)?;
    match fs::symlink_metadata(path) {
        Ok(meta) if !meta.is_file() => {
            bail!("安全拒绝：需要普通单链接文件（硬链接/重解析点拒绝）");
        }
        Ok(_) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err.into()),
    }
}

pub fn path_is_reparse_point(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(veyrix_fs::is_reparse_point(&meta)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err).with_context(|| format!("无法读取路径属性：{}", path.display())),
    }
}

/// 检查整棵目录树，拒绝任何重解析点，避免删除/ACL 被重定向（委托 veyrix-fs 有界遍历）。
fn assert_tree_without_reparse_points(root: &Path) -> Result<()> {
    match veyrix_fs::ensure_tree_has_no_reparse_points_bounded(root, 10_000) {
        Ok(()) => Ok(()),
        Err(veyrix_fs::FsError::TooLarge) => bail!(
            "安全拒绝：数据目录条目过多（{}），请人工核查",
            root.display()
        ),
        Err(veyrix_fs::FsError::UnsafePath) => bail!(
            "安全拒绝：数据目录包含重解析点（{}），请人工核查后再删除。",
            root.display()
        ),
        Err(veyrix_fs::FsError::Io(error)) => {
            Err(error).with_context(|| format!("读取数据目录属性失败：{}", root.display()))
        }
    }
}

fn require_full_access(mask: u32, path: &Path) -> Result<()> {
    if mask & FILE_ALL_ACCESS != FILE_ALL_ACCESS {
        bail!(
            "安全拒绝：{} 的 SYSTEM/Administrators 授权不是完全控制（mask=0x{:08X}）",
            path.display(),
            mask
        );
    }
    Ok(())
}

fn paths_equal_ignore_case(a: &Path, b: &Path) -> bool {
    a.as_os_str()
        .to_string_lossy()
        .eq_ignore_ascii_case(&b.as_os_str().to_string_lossy())
}

#[cfg(test)]
fn grant_users_full_control_for_cleanup(path: &Path) -> Result<()> {
    apply_sddl(path, "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;BU)")
}

fn to_wide_nul(s: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.encode_wide().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn portal_addresses_are_bounded_fresh_and_scoped_to_the_campus_network() {
        let root = isolated_dir("portal-addresses");
        let store = Store::at(&root);
        store.ensure_dirs().unwrap();
        let network = || PortalNetwork {
            interface_id: "test-interface".into(),
            wifi_profile: "csust-bg".into(),
            dns_servers: vec![Ipv4Addr::new(10, 255, 255, 25)],
        };
        let now = Utc::now();
        let mut history = store.load_portal_addresses(network());
        let ips = [10, 11, 12, 13].map(|index| Ipv4Addr::new(192, 168, 7, index));
        for ip in ips {
            assert!(history.remember(ip, now));
        }
        assert!(!history.remember(ips[3], now));
        assert!(!history.remember(Ipv4Addr::new(198, 18, 0, 1), now));
        store.save_portal_addresses(&history).unwrap();

        let restored = Store::at(&root).load_portal_addresses(network());
        assert_eq!(restored.candidates(now), vec![ips[3], ips[2], ips[1]]);
        assert!(restored.candidates(now + PORTAL_ADDRESS_MAX_AGE).is_empty());
        let without_dns = PortalNetwork {
            dns_servers: vec![],
            ..network()
        };
        assert_eq!(
            store.load_portal_addresses(without_dns).candidates(now),
            vec![ips[3], ips[2], ips[1]]
        );
        let different_dns = PortalNetwork {
            dns_servers: vec![Ipv4Addr::new(10, 255, 255, 32)],
            ..network()
        };
        assert!(
            store
                .load_portal_addresses(different_dns)
                .candidates(now)
                .is_empty()
        );
        assert!(
            restored
                .candidates(now - chrono::TimeDelta::seconds(1))
                .is_empty()
        );
        let other_network = PortalNetwork {
            wifi_profile: "other-campus".into(),
            ..network()
        };
        assert!(
            store
                .load_portal_addresses(other_network)
                .candidates(now)
                .is_empty()
        );
        fs::write(
            store.private_dir().join("portal-addresses.json"),
            b"truncated",
        )
        .unwrap();
        assert!(
            store
                .load_portal_addresses(network())
                .candidates(now)
                .is_empty()
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn historical_portal_revalidation_renews_only_a_current_known_address() {
        let network = PortalNetwork {
            interface_id: "test-interface".into(),
            wifi_profile: "csust-bg".into(),
            dns_servers: vec![Ipv4Addr::new(10, 255, 255, 25)],
        };
        let mut history = PortalAddressHistory::empty(network);
        let previous = Ipv4Addr::new(192, 168, 7, 221);
        let unknown = Ipv4Addr::new(192, 168, 7, 222);
        let learned_at = Utc::now();
        let checked_at = learned_at + chrono::TimeDelta::days(6);
        assert!(history.remember(previous, learned_at));
        assert!(!history.revalidate(unknown, checked_at));
        assert!(history.revalidate(previous, checked_at));
        assert_eq!(
            history.candidates(learned_at + PORTAL_ADDRESS_MAX_AGE),
            vec![previous]
        );
        assert!(!history.revalidate(previous, checked_at + PORTAL_ADDRESS_MAX_AGE));
        assert!(
            history
                .candidates(checked_at + PORTAL_ADDRESS_MAX_AGE)
                .is_empty()
        );
    }
    use veyrix_proto::DesktopStatus;

    fn isolated_dir(tag: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("veyrix-test-{tag}-{stamp}"))
    }

    #[test]
    fn structured_log_events_round_trip_and_keep_text_lines() {
        let root = isolated_dir("structured-logs");
        let store = Store::at(&root);
        store.ensure_dirs().unwrap();
        store.append_structured_log(
            "WARN",
            "DNS 解析故障",
            LogEventFields {
                kind: LogEventKind::Diagnostic,
                topics: vec![veyrix_proto::LogTopic::Dns],
                fault: true,
                ..Default::default()
            },
        );
        let events = store.read_recent_events(10).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].level, "WARN");
        assert_eq!(events[0].fields.kind, LogEventKind::Diagnostic);
        assert_eq!(events[0].fields.topics, vec![veyrix_proto::LogTopic::Dns]);
        assert!(events[0].fields.fault);
        let lines = store.read_recent_logs(10).unwrap();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("DNS 解析故障"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn read_last_lines_returns_the_tail_across_chunks() {
        let root = isolated_dir("tail-lines");
        fs::create_dir_all(&root).unwrap();
        let path = root.join("big.log");
        let mut content = String::new();
        for index in 0..2000 {
            content.push_str(&format!("line-{index}\n"));
        }
        content.push_str("final-line-without-newline");
        fs::write(&path, content).unwrap();
        assert_eq!(
            read_last_lines(&path, 3),
            ["line-1998", "line-1999", "final-line-without-newline"]
        );
        assert_eq!(read_last_lines(&path, 0), Vec::<String>::new());
        assert!(read_last_lines(&root.join("missing.log"), 5).is_empty());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn read_recent_events_merges_older_legacy_text_logs() {
        let root = isolated_dir("structured-logs-legacy-merge");
        let store = Store::at(&root);
        store.ensure_dirs().unwrap();
        // 升级前的旧文本日志（更早日期）。
        fs::write(
            store.logs_dir().join("veyrix-2026-01-01.log"),
            "[2026-01-01 08:00:00] [INFO] 状态=校园网在线 | Wi-Fi=已连接 | 外网在线\n",
        )
        .unwrap();
        // 升级后的结构化日志（今天，双写文本+events，不应与自己重复）。
        store.append_structured_log(
            "INFO",
            "新的结构化状态",
            LogEventFields {
                kind: LogEventKind::State,
                state_code: Some("online".to_string()),
                ..Default::default()
            },
        );
        let events = store.read_recent_events(10).unwrap();
        assert_eq!(events.len(), 2, "旧文本行应拼在结构化行之前且不重复双写行");
        assert_eq!(events[0].date, "2026-01-01");
        assert_eq!(events[0].fields.state_code.as_deref(), Some("online"));
        assert_eq!(events[0].fields.wifi_code.as_deref(), Some("connected"));
        assert!(!events[0].fields.fault);
        assert_eq!(events[1].message, "新的结构化状态");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn tray_reads_v02_status_snapshot() {
        let snapshot = br#"{
            "updated_at": "2026-12-07T09:00:00Z",
            "state": "Online",
            "detail": "",
            "enabled": true,
            "wifi_profile": "Campus Wi-Fi",
            "wifi_state": "Ready",
            "direct_online": true,
            "dns_failure": false,
            "connectivity": "Online",
            "portal_state": "LoggedIn",
            "paused_reason": null,
            "submission_pending": false,
            "total_attempts": 0,
            "disconnect_attempts": 0,
            "last_recovery_seconds": null,
            "last_recovery_at": null,
            "schema_version": "0.2-experimental"
        }"#;
        let tray: DesktopStatus = serde_json::from_slice(snapshot).unwrap();
        assert!(tray.enabled);
        assert!(tray.direct_online);
        assert!(tray.paused_reason.is_none());
    }

    #[test]
    fn tray_reads_current_status_snapshot() {
        let snapshot = StatusSnapshot {
            updated_at: Utc::now(),
            state: "Paused".into(),
            detail: String::new(),
            enabled: true,
            wifi_profile: "Campus Wi-Fi".into(),
            wifi_state: "Ready".into(),
            direct_online: false,
            dns_failure: false,
            connectivity: None,
            portal_state: "Unknown".into(),
            paused_reason: Some("Authentication paused".into()),
            paused_code: None,
            submission_pending: true,
            total_attempts: 1,
            disconnect_attempts: 0,
            last_recovery_seconds: None,
            last_recovery_at: None,
            schema_version: Some(crate::json_out::EXPERIMENTAL_SCHEMA_VERSION.into()),
            effective_config: None,
        };
        let bytes = serde_json::to_vec_pretty(&snapshot).unwrap();
        let tray: DesktopStatus = serde_json::from_slice(&bytes).unwrap();
        assert!(tray.enabled);
        assert!(!tray.direct_online);
        assert_eq!(tray.paused_reason, snapshot.paused_reason);
    }

    #[test]
    fn config_and_dpapi_roundtrip_in_isolated_dir() {
        let dir = isolated_dir("roundtrip");
        let store = Store::at(&dir);
        store.ensure_dirs().unwrap();

        let cfg = Config {
            enabled: true,
            interface_id: "12345678-9abc-def0-1234-56789abcdef0".into(),
            wifi_profile: "CSUST-WiFi".into(),
            reclaim_other_profiles: true,
            ignore_profiles: vec!["MyPhone".into()],
            allow_active_disconnect: true,
            keep_awake_on_ac: true,
            portal_origin: PORTAL_ORIGIN.into(),
        };
        store.save_config(&cfg).unwrap();
        let loaded_cfg = store.load_config().unwrap().unwrap();
        assert_eq!(loaded_cfg.wifi_profile, "CSUST-WiFi");
        assert!(loaded_cfg.reclaim_other_profiles);

        // DPAPI 往返（不经过 ACL 收紧，确保测试可在非管理员会话下运行）
        let creds = Credentials {
            username: "20230001".into(),
            password: "s3cr3t-password!".into(),
        };
        let mut plain = serde_json::to_vec(&creds).unwrap();
        let encrypted = dpapi_protect_local_machine(&plain).unwrap();
        plain.zeroize();
        assert!(!encrypted.windows(16).any(|w| w == b"s3cr3t-password!"));

        let mut decrypted = dpapi_unprotect_local_machine(&encrypted).unwrap();
        let parsed: Credentials = serde_json::from_slice(&decrypted).unwrap();
        decrypted.zeroize();
        assert_eq!(parsed.username, "20230001");
        assert_eq!(parsed.password, "s3cr3t-password!");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sddl_strings_parse_valid_dacl() {
        for sddl in [PUBLIC_READ_DIR_SDDL, PRIVATE_DIR_SDDL] {
            let sddl_w: Vec<u16> = sddl.encode_utf16().chain(std::iter::once(0)).collect();
            let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
            let ok = unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    sddl_w.as_ptr(),
                    1,
                    &mut sd,
                    ptr::null_mut(),
                )
            };
            assert_ne!(
                ok,
                0,
                "SDDL 解析失败：{sddl} ({})",
                std::io::Error::last_os_error()
            );
            let mut present = 0i32;
            let mut dacl: *mut ACL = ptr::null_mut();
            let mut defaulted = 0i32;
            let dacl_ok =
                unsafe { GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted) };
            unsafe { LocalFree(sd) };
            assert_ne!(dacl_ok, 0);
            assert_ne!(present, 0);
        }
    }

    #[test]
    fn prepare_private_storage_locks_down_and_verifies_acl() {
        let dir = isolated_dir("acl");
        let store = Store::at(&dir);

        // 新建目录继承父目录 ACL：验证必须拒绝。
        store.ensure_dirs().unwrap();
        assert!(
            verify_directory_acl(&store.private_dir(), false).is_err(),
            "未收紧的目录不应通过 private ACL 验证"
        );

        store.prepare_private_storage().unwrap();
        verify_directory_acl(&store.private_dir(), false).unwrap();
        verify_directory_acl(store.root(), true).unwrap();
        verify_directory_acl(&store.logs_dir(), true).unwrap();

        // 恢复访问权限以便清理（非管理员会话下，收紧后的目录无法自行删除）。
        let _ = grant_users_full_control_for_cleanup(&store.private_dir());
        let _ = grant_users_full_control_for_cleanup(&store.logs_dir());
        let _ = grant_users_full_control_for_cleanup(store.root());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn prepare_private_storage_accepts_plugin_platform_directory() {
        let dir = isolated_dir("platform-dir");
        let store = Store::at(&dir);
        store.ensure_dirs().unwrap();
        fs::create_dir_all(dir.join(PLATFORM_DATA_DIR_NAME).join("official.demo")).unwrap();

        store.prepare_private_storage().unwrap();

        let _ = grant_users_full_control_for_cleanup(&store.private_dir());
        let _ = grant_users_full_control_for_cleanup(&store.logs_dir());
        let _ = grant_users_full_control_for_cleanup(store.root());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn prepare_private_storage_rejects_unknown_subdirectory() {
        let dir = isolated_dir("unknown-dir");
        let store = Store::at(&dir);
        store.ensure_dirs().unwrap();
        fs::create_dir_all(dir.join("rogue")).unwrap();

        let err = store.prepare_private_storage().unwrap_err();
        assert!(err.to_string().contains("未授权的子目录"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_guard_state_fails_closed() {
        let dir = isolated_dir("corrupt");
        let store = Store::at(&dir);
        store.ensure_dirs().unwrap();
        fs::write(store.guard_state_path(), b"{ not valid json").unwrap();

        let state = store.load_guard_state_or_block();
        assert!(state.paused_reason.is_some());
        assert!(state.paused_reason.unwrap().contains("损坏"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn purge_guard_rejects_non_fixed_target() {
        let dir = isolated_dir("purge");
        let store = Store::at(&dir);
        store.ensure_dirs().unwrap();
        let err = validate_purge_target(store.root()).unwrap_err();
        assert!(err.to_string().contains("固定的数据目录"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fixed_data_dir_comparison_is_case_insensitive() {
        assert!(paths_equal_ignore_case(
            Path::new(r"c:\programdata\veyrix"),
            Path::new(DEFAULT_DATA_DIR)
        ));
        assert!(!paths_equal_ignore_case(
            Path::new(r"C:\ProgramData\Veyrix2"),
            Path::new(DEFAULT_DATA_DIR)
        ));
    }

    #[test]
    fn legacy_guard_state_migration_preserves_pause_pending_and_budgets() {
        let legacy_dir = isolated_dir("legacy-src");
        let target_dir = isolated_dir("veyrix-dst");
        let legacy = Store::at(&legacy_dir);
        let target = Store::at(&target_dir);
        legacy.ensure_dirs().unwrap();
        target.ensure_dirs().unwrap();

        let legacy_state = PersistedGuardState {
            paused_reason: Some("凭据被拒绝：密码错误".into()),
            disconnect_attempts: 2,
            submission_pending: true,
            submission_attempts: 2,
            ..PersistedGuardState::default()
        };
        legacy.save_guard_state(&legacy_state).unwrap();

        let out = target.migrate_legacy_guard_state_from(&legacy_dir).unwrap();
        let imported = PersistedGuardState {
            legacy_imported: true,
            paused_reason: Some("旧版守护记录了认证暂停，请人工核验".into()),
            ..legacy_state
        };
        assert_eq!(out, GuardMigrationOutcome::Migrated(imported.clone()));
        assert_eq!(target.load_guard_state().unwrap(), imported);

        let cleared = PersistedGuardState {
            legacy_imported: true,
            unblock_generation: 1,
            ..PersistedGuardState::default()
        };
        target.save_guard_state(&cleared).unwrap();
        let second = target.migrate_legacy_guard_state_from(&legacy_dir).unwrap();
        assert_eq!(second, GuardMigrationOutcome::AlreadyUpToDate);
        assert_eq!(target.load_guard_state().unwrap(), cleared);

        let _ = fs::remove_dir_all(&legacy_dir);
        let _ = fs::remove_dir_all(&target_dir);
    }

    #[test]
    fn corrupt_legacy_guard_state_migrates_as_fail_closed_block() {
        let legacy_dir = isolated_dir("legacy-corrupt");
        let target_dir = isolated_dir("veyrix-dst-corrupt");
        let legacy = Store::at(&legacy_dir);
        let target = Store::at(&target_dir);
        legacy.ensure_dirs().unwrap();
        target.ensure_dirs().unwrap();
        fs::write(legacy.guard_state_path(), b"{ invalid json").unwrap();

        let out = target.migrate_legacy_guard_state_from(&legacy_dir).unwrap();
        assert!(matches!(
            out,
            GuardMigrationOutcome::BlockedFromCorruptLegacy(_)
        ));
        let loaded = target.load_guard_state().unwrap();
        assert!(loaded.paused_reason.is_some());
        assert!(loaded.paused_reason.unwrap().contains("损坏"));

        let _ = fs::remove_dir_all(&legacy_dir);
        let _ = fs::remove_dir_all(&target_dir);
    }

    #[test]
    fn reverse_state_handoff_reads_back_and_retry_preserves_same_budget() {
        let source = Store::at(isolated_dir("handoff-current"));
        let legacy = Store::at(isolated_dir("handoff-legacy"));
        source.ensure_dirs().unwrap();
        legacy.ensure_dirs().unwrap();
        source
            .save_guard_state(&PersistedGuardState {
                legacy_imported: true,
                submission_pending: true,
                submission_attempts: 2,
                disconnect_attempts: 1,
                ..PersistedGuardState::default()
            })
            .unwrap();
        let original = LegacyGuardState {
            paused_reason: None,
            disconnect_attempts: 1,
            submission_pending: false,
            submission_attempts: 1,
        };
        atomic_write(
            &legacy.guard_state_path(),
            &serde_json::to_vec(&original).unwrap(),
        )
        .unwrap();
        source
            .transfer_guard_state_to_legacy(legacy.root())
            .unwrap();
        let result: LegacyGuardState =
            serde_json::from_slice(&fs::read(legacy.guard_state_path()).unwrap()).unwrap();
        assert_eq!(result.submission_attempts, 3);
        assert_eq!(result.disconnect_attempts, 2);
        assert!(result.submission_pending && result.paused_reason.is_some());
        let mut interrupted = source.load_guard_state().unwrap();
        interrupted.legacy_handoff.as_mut().unwrap().completed = false;
        source.save_guard_state(&interrupted).unwrap();
        source
            .transfer_guard_state_to_legacy(legacy.root())
            .unwrap();
        let persisted = source.load_guard_state().unwrap();
        assert_eq!(persisted.legacy_handoff.unwrap().before, original);
        assert!(matches!(
            source
                .migrate_legacy_guard_state_from(legacy.root())
                .unwrap(),
            GuardMigrationOutcome::Migrated(_)
        ));
        assert!(source.load_guard_state().unwrap().legacy_handoff.is_none());
        let _ = fs::remove_dir_all(source.root());
        let _ = fs::remove_dir_all(legacy.root());
    }

    #[test]
    fn state_lock_excludes_admin_and_initialized_state_cannot_disappear_silently() {
        let store = Store::at(isolated_dir("guard-lock"));
        store.ensure_dirs().unwrap();
        let held = store.lock_guard_state().unwrap();
        store.initialize_guard_state().unwrap();
        assert!(store.lock_guard_state().is_err());
        drop(held);
        let _held = store.lock_guard_state().unwrap();
        fs::remove_file(store.guard_state_path()).unwrap();
        assert!(store.load_guard_state().is_err());
        drop(_held);
        let _ = fs::remove_dir_all(store.root());
    }

    #[test]
    fn reconnect_session_and_expiration_prevent_stale_action() {
        let store = Store::at(isolated_dir("reconnect-stale"));
        store.ensure_dirs().unwrap();
        let (old_session, old_consumer) = store.register_reconnect_consumer().unwrap();
        store.write_reconnect_request().unwrap();
        drop(old_consumer);
        assert!(store.write_reconnect_request().is_err());
        let (session, consumer) = store.register_reconnect_consumer().unwrap();
        assert_ne!(old_session, session);
        assert!(store.take_reconnect_request(&session).unwrap().is_none());
        let mut expired = store.write_reconnect_request().unwrap();
        expired.expires_ms = Utc::now().timestamp_millis() - 1;
        atomic_write(
            &store.reconnect_request_path(),
            &serde_json::to_vec(&expired).unwrap(),
        )
        .unwrap();
        assert!(store.take_reconnect_request(&session).unwrap().is_none());
        assert!(!store.reconnect_request_path().exists());
        drop(consumer);
        let _ = fs::remove_dir_all(store.root());
    }

    #[test]
    fn reconnect_request_roundtrip_consumes_once() {
        let dir = isolated_dir("reconnect-req");
        let store = Store::at(&dir);
        store.ensure_dirs().unwrap();
        assert!(store.write_reconnect_request().is_err());
        let (session, consumer) = store.register_reconnect_consumer().unwrap();
        assert!(store.take_reconnect_request(&session).unwrap().is_none());
        let req = store.write_reconnect_request().unwrap();
        let claimed = store.take_reconnect_request(&session).unwrap().unwrap();
        assert_eq!(req.id, claimed.id);
        assert!(store.take_reconnect_request(&session).unwrap().is_none());
        store.reply_to_reconnect(&claimed, true, "issued").unwrap();
        assert_eq!(
            store.read_reconnect_reply(&req).unwrap(),
            Some((true, "issued".into()))
        );
        drop(consumer);
        let _ = fs::remove_dir_all(&dir);
    }
}
