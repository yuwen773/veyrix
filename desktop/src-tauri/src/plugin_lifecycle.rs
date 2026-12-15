//! Host-owned runtime lifecycle for supervised plugins.
//!
//! The installed plugin state (enabled / paused / version) is the host's
//! expectation. This module projects that expectation into the plugin's own
//! `state/lifecycle.json`, which the Worker reads as its runtime admission
//! ticket. Both the desktop host and the background supervisor write through
//! the same per-user, per-plugin named mutex that the plugin's own scheduler
//! uses, so a lifecycle transition and a launch commit cannot interleave.

use chrono::{DateTime, FixedOffset, Local};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};
use veyrix_plugin_installer::InstalledPlugin;
use veyrix_plugin_package::Permission;
use windows_sys::Win32::{
    Foundation::{CloseHandle, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject},
};

pub const LIFECYCLE_SCHEMA_VERSION: u16 = 1;
const MAX_LIFECYCLE_BYTES: u64 = 64 * 1024;
const GATE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleState {
    InstalledDisabled,
    Enabled,
    Paused,
    Updating,
    Uninstalling,
    Incompatible,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LifecycleFile {
    pub schema_version: u16,
    pub state: LifecycleState,
    pub lifecycle_epoch: u64,
    #[serde(default)]
    pub suppress_before: Option<DateTime<FixedOffset>>,
    #[serde(default)]
    pub pre_update_state: Option<LifecycleState>,
    #[serde(default)]
    pub update_transaction_id: Option<String>,
}

impl Default for LifecycleFile {
    fn default() -> Self {
        Self {
            schema_version: LIFECYCLE_SCHEMA_VERSION,
            state: LifecycleState::InstalledDisabled,
            lifecycle_epoch: 0,
            suppress_before: None,
            pre_update_state: None,
            update_transaction_id: None,
        }
    }
}

impl LifecycleFile {
    fn validate(&self) -> Result<(), String> {
        if self.schema_version != LIFECYCLE_SCHEMA_VERSION {
            return Err("unsupported lifecycle schema".into());
        }
        if matches!(self.state, LifecycleState::Enabled | LifecycleState::Paused)
            && self.suppress_before.is_none()
        {
            return Err("enabled or paused lifecycle requires a suppression watermark".into());
        }
        if matches!(
            self.pre_update_state,
            Some(
                LifecycleState::Updating
                    | LifecycleState::Uninstalling
                    | LifecycleState::Incompatible
            )
        ) {
            return Err("pre-update state must be a settled lifecycle state".into());
        }
        Ok(())
    }
}

/// Paths for one installed plugin. `data_root` is the plugin's private data
/// directory, the same root the Worker receives via `--data-root`.
pub struct LifecyclePaths {
    data_root: PathBuf,
}

impl LifecyclePaths {
    pub fn new(data_root: impl Into<PathBuf>) -> Self {
        Self {
            data_root: data_root.into(),
        }
    }

    pub fn data_root(&self) -> &Path {
        &self.data_root
    }

    pub fn state_directory(&self) -> PathBuf {
        self.data_root.join("state")
    }

    pub fn file(&self) -> PathBuf {
        self.state_directory().join("lifecycle.json")
    }
}

/// Read the current lifecycle without creating or repairing anything.
pub fn read(paths: &LifecyclePaths) -> Result<Option<LifecycleFile>, String> {
    let path = paths.file();
    let bytes = match veyrix_fs::read_regular_bounded(&path, MAX_LIFECYCLE_BYTES) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Ok(None),
        Err(veyrix_fs::FsError::UnsafePath | veyrix_fs::FsError::TooLarge) => {
            return Err("lifecycle path is unsafe".into());
        }
        Err(veyrix_fs::FsError::Io(error)) => {
            return Err(format!("lifecycle read failed: {error}"));
        }
    };
    let file: LifecycleFile =
        serde_json::from_slice(&bytes).map_err(|_| "lifecycle state is corrupt".to_owned())?;
    file.validate()?;
    Ok(Some(file))
}

/// Atomically replace the lifecycle file under the shared per-plugin gate.
pub fn write_locked(
    paths: &LifecyclePaths,
    plugin_id: &str,
    transform: impl FnOnce(LifecycleFile) -> LifecycleFile,
) -> Result<LifecycleFile, String> {
    let _guard = LifecycleGate::acquire(plugin_id)?;
    let current = match read(paths) {
        Ok(Some(value)) => value,
        Ok(None) => LifecycleFile::default(),
        Err(error) => return Err(error),
    };
    let next = transform(current);
    next.validate()?;
    write_atomic(paths, &next)?;
    Ok(next)
}

/// Project an installed plugin's enable/pause state. The suppression watermark
/// advances to `now` on every transition into enabled or paused so a schedule
/// saved before the transition cannot be replayed by a later supervisor.
pub fn sync_with_install(
    paths: &LifecyclePaths,
    plugin_id: &str,
    state: LifecycleState,
) -> Result<LifecycleFile, String> {
    let now = now_offset()?;
    write_locked(paths, plugin_id, |mut current| {
        if current.state == state {
            return current;
        }
        current.suppress_before = Some(match current.suppress_before {
            Some(existing) if existing > now => existing,
            _ => now,
        });
        current.state = state;
        // Transaction metadata is only meaningful while `updating`.
        current.pre_update_state = None;
        current.update_transaction_id = None;
        current.lifecycle_epoch = current.lifecycle_epoch.saturating_add(1);
        current
    })
}

/// Begin an update transaction: persist `updating`, remember the previous
/// state and stamp a transaction id before the Worker is stopped.
pub fn begin_update(
    paths: &LifecyclePaths,
    plugin_id: &str,
    transaction_id: &str,
) -> Result<LifecycleFile, String> {
    // 已有未完成事务时拒绝重复开始，避免静默覆盖事务号与 pre-update 状态。
    if let Ok(Some(current)) = read(paths)
        && current.state == LifecycleState::Updating
        && current.update_transaction_id.is_some()
    {
        return Err("plugin update already in progress".into());
    }
    let now = now_offset()?;
    write_locked(paths, plugin_id, |mut current| {
        let previous = match current.state {
            LifecycleState::Enabled | LifecycleState::Paused => current.state,
            LifecycleState::Updating | LifecycleState::Uninstalling => current
                .pre_update_state
                .unwrap_or(LifecycleState::InstalledDisabled),
            LifecycleState::InstalledDisabled | LifecycleState::Incompatible => {
                LifecycleState::InstalledDisabled
            }
        };
        current.suppress_before = Some(match current.suppress_before {
            Some(existing) if existing > now => existing,
            _ => now,
        });
        current.state = LifecycleState::Updating;
        current.pre_update_state = Some(previous);
        current.update_transaction_id = Some(transaction_id.to_owned());
        current.lifecycle_epoch = current.lifecycle_epoch.saturating_add(1);
        current
    })
}

/// Commit an update: restore the state saved by `begin_update` (or the supplied
/// fallback) and clear the transaction id.
pub fn finish_update(
    paths: &LifecyclePaths,
    plugin_id: &str,
    fallback: LifecycleState,
) -> Result<LifecycleFile, String> {
    let now = now_offset()?;
    write_locked(paths, plugin_id, |mut current| {
        // pre-update 状态若被损坏地写成 Updating/Uninstalling，回退到投影状态。
        let target = match current.pre_update_state.take() {
            Some(
                state @ (LifecycleState::Enabled
                | LifecycleState::Paused
                | LifecycleState::InstalledDisabled),
            ) => state,
            _ if matches!(
                fallback,
                LifecycleState::Updating | LifecycleState::Uninstalling
            ) =>
            {
                LifecycleState::InstalledDisabled
            }
            _ => fallback,
        };
        current.suppress_before = Some(match current.suppress_before {
            Some(existing) if existing > now => existing,
            _ => now,
        });
        current.state = target;
        current.update_transaction_id = None;
        current.lifecycle_epoch = current.lifecycle_epoch.saturating_add(1);
        current
    })
}

pub fn state_from_install(enabled: bool, paused_at_unix_ms: Option<u64>) -> LifecycleState {
    if enabled {
        LifecycleState::Enabled
    } else if paused_at_unix_ms.is_some() {
        LifecycleState::Paused
    } else {
        LifecycleState::InstalledDisabled
    }
}

/// Heal a transaction interrupted by a host crash. Only `updating` and
/// `uninstalling` are recovered, and the installed state wins over the saved
/// `preUpdateState`: a crash after an update committed must not restore the
/// old enable flag (a permission expansion deliberately clears it).
pub fn recover_interrupted(
    paths: &LifecyclePaths,
    plugin_id: &str,
    projected: LifecycleState,
) -> Result<LifecycleFile, String> {
    if matches!(
        projected,
        LifecycleState::Updating | LifecycleState::Uninstalling
    ) {
        return Err("recovery target must be a settled lifecycle state".into());
    }
    let now = now_offset()?;
    write_locked(paths, plugin_id, |mut current| {
        if !matches!(
            current.state,
            LifecycleState::Updating | LifecycleState::Uninstalling
        ) {
            return current;
        }
        current.suppress_before = Some(match current.suppress_before {
            Some(existing) if existing > now => existing,
            _ => now,
        });
        current.state = projected;
        current.pre_update_state = None;
        current.update_transaction_id = None;
        current.lifecycle_epoch = current.lifecycle_epoch.saturating_add(1);
        current
    })
}

/// Replace an unusable lifecycle file with a settled state. Pause, uninstall
/// and policy shutdown must stay possible when the file is corrupt or was
/// written by a newer host; path safety (regular file, no reparse point) is
/// still enforced by the atomic writer.
pub fn reset(
    paths: &LifecyclePaths,
    plugin_id: &str,
    state: LifecycleState,
) -> Result<LifecycleFile, String> {
    let now = now_offset()?;
    // The gate is best effort here. If another local user squats the global
    // mutex name, a launch commit is impossible too (the plugin's gate fails),
    // so an atomic replace cannot race a launch. Pause, uninstall and policy
    // shutdown must still work in that degraded state.
    let _guard = LifecycleGate::acquire(plugin_id).ok();
    let epoch = match read(paths) {
        Ok(Some(file)) => file.lifecycle_epoch.saturating_add(1),
        // 文件损坏/新版 schema 时尽量从原始 JSON 抢救 epoch，避免回退到 1 破坏单调性。
        _ => salvage_epoch(paths)
            .map(|value| value.saturating_add(1))
            .unwrap_or(1),
    };
    let next = LifecycleFile {
        schema_version: LIFECYCLE_SCHEMA_VERSION,
        state,
        lifecycle_epoch: epoch,
        suppress_before: Some(now),
        pre_update_state: None,
        update_transaction_id: None,
    };
    next.validate()?;
    write_atomic(paths, &next)?;
    Ok(next)
}

/// Best-effort epoch recovery from a corrupt/newer lifecycle file.
fn salvage_epoch(paths: &LifecyclePaths) -> Option<u64> {
    let bytes = veyrix_fs::read_regular_bounded(&paths.file(), MAX_LIFECYCLE_BYTES)
        .ok()
        .flatten()?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    value.get("lifecycleEpoch")?.as_u64()
}

fn write_atomic(paths: &LifecyclePaths, value: &LifecycleFile) -> Result<(), String> {
    let directory = paths.state_directory();
    fs::create_dir_all(&directory).map_err(|error| format!("lifecycle directory: {error}"))?;
    ensure_dir_not_reparse(&directory)?;
    let destination = paths.file();
    if let Ok(metadata) = fs::symlink_metadata(&destination)
        && veyrix_fs::is_unsafe_link(&metadata)
    {
        return Err("lifecycle path is a reparse point".into());
    }
    let bytes =
        serde_json::to_vec_pretty(value).map_err(|error| format!("lifecycle encoding: {error}"))?;
    if bytes.len() as u64 > MAX_LIFECYCLE_BYTES {
        return Err("lifecycle state is too large".into());
    }
    veyrix_fs::atomic_replace(&destination, &bytes)
        .map_err(|error| format!("lifecycle write failed: {error}"))
}

fn now_offset() -> Result<DateTime<FixedOffset>, String> {
    let now = Local::now().fixed_offset();
    if now.offset().local_minus_utc().abs() > 24 * 3600 {
        return Err("local time offset is invalid".into());
    }
    Ok(now)
}

fn ensure_dir_not_reparse(path: &Path) -> Result<(), String> {
    let metadata = fs::symlink_metadata(path).map_err(|error| format!("lifecycle dir: {error}"))?;
    if veyrix_fs::ensure_normal_directory(&metadata).is_err() {
        return Err("lifecycle directory is unsafe".into());
    }
    Ok(())
}

/// Named mutex matching the plugin's `lifecycle` gate exactly:
/// `Global\Veyrix.Plugin.<SID>.<plugin-id>.lifecycle`.
struct LifecycleGate {
    handle: windows_sys::Win32::Foundation::HANDLE,
}

impl LifecycleGate {
    fn acquire(plugin_id: &str) -> Result<Self, String> {
        let sid = veyrix_fs::current_user_sid()
            .map_err(|error| format!("current user token unavailable: {error}"))?;
        let name = format!(r"Global\Veyrix.Plugin.{sid}.{plugin_id}.lifecycle");
        let mut wide = name.encode_utf16().collect::<Vec<_>>();
        wide.push(0);
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, wide.as_ptr()) };
        if handle.is_null() {
            return Err(format!(
                "lifecycle gate unavailable: {}",
                io::Error::last_os_error()
            ));
        }
        let timeout = u32::try_from(GATE_TIMEOUT.as_millis()).unwrap_or(u32::MAX);
        match unsafe { WaitForSingleObject(handle, timeout) } {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Self { handle }),
            WAIT_TIMEOUT => {
                unsafe {
                    CloseHandle(handle);
                }
                Err("lifecycle gate timed out".into())
            }
            _ => {
                let error = io::Error::last_os_error();
                unsafe {
                    CloseHandle(handle);
                }
                Err(format!("lifecycle gate failed: {error}"))
            }
        }
    }
}

impl Drop for LifecycleGate {
    fn drop(&mut self) {
        unsafe {
            ReleaseMutex(self.handle);
            CloseHandle(self.handle);
        }
    }
}

/// Restrict a newly created state directory to the current user and SYSTEM.
/// Best effort: the installer already created the data root privately.
pub fn harden_state_directory(paths: &LifecyclePaths) -> Result<(), String> {
    let directory = paths.state_directory();
    veyrix_fs::ensure_private_dir(&directory).map_err(|error| match error {
        veyrix_fs::FsError::Io(error) => format!("lifecycle ACL could not be applied: {error}"),
        veyrix_fs::FsError::UnsafePath | veyrix_fs::FsError::TooLarge => {
            "lifecycle directory is unsafe".into()
        }
    })
}

/// Projection and admission facade for one installed plugin.
pub struct PluginLifecycle<'a> {
    plugin: &'a InstalledPlugin,
}

impl<'a> PluginLifecycle<'a> {
    pub fn new(plugin: &'a InstalledPlugin) -> Self {
        Self { plugin }
    }

    /// Only launch-scope plugins participate in the host-owned lifecycle.
    pub fn uses(&self) -> bool {
        self.plugin
            .manifest
            .permissions
            .contains(&Permission::AppsLaunchKnown)
    }

    pub fn paths(&self) -> LifecyclePaths {
        LifecyclePaths::new(&self.plugin.data_directory)
    }

    pub fn projected(&self) -> LifecycleState {
        state_from_install(self.plugin.enabled, self.plugin.paused_at_unix_ms)
    }

    pub fn sync(&self) -> Result<(), String> {
        if !self.uses() {
            return Ok(());
        }
        sync_with_install(&self.paths(), &self.plugin.id, self.projected()).map(|_| ())
    }

    pub fn force(&self, state: LifecycleState) -> Result<(), String> {
        if !self.uses() {
            return Ok(());
        }
        sync_with_install(&self.paths(), &self.plugin.id, state).map(|_| ())
    }

    /// Pause and uninstall must not be blocked by a corrupt or newer-schema
    /// lifecycle file. Fall back to a path-safe reset of the admission ticket.
    pub fn force_recovering(&self, state: LifecycleState) -> Result<(), String> {
        if !self.uses() {
            return Ok(());
        }
        match self.force(state) {
            Ok(()) => Ok(()),
            Err(error) => reset(&self.paths(), &self.plugin.id, state)
                .map(|_| ())
                .map_err(|reset| format!("{error}; lifecycle reset failed: {reset}")),
        }
    }

    /// Heal a transaction interrupted by a host crash and project the
    /// installer's expectation into the lifecycle ticket.
    pub fn heal_installed(&self) -> Result<(), String> {
        if !self.uses() {
            return Ok(());
        }
        let projected = self.projected();
        recover_interrupted(&self.paths(), &self.plugin.id, projected)
            .and_then(|_| sync_with_install(&self.paths(), &self.plugin.id, projected))
            .map(|_| ())
            .or_else(|_| reset(&self.paths(), &self.plugin.id, projected).map(|_| ()))
    }

    /// Stamp an update transaction before the Worker is stopped.
    pub fn begin_update(&self) -> Result<(), String> {
        if !self.uses() {
            return Ok(());
        }
        let transaction = format!(
            "{}-{}-{}",
            self.plugin.id,
            self.plugin.version,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );
        begin_update(&self.paths(), &self.plugin.id, &transaction).map(|_| ())
    }

    pub fn finish_update(&self) -> Result<(), String> {
        if !self.uses() {
            return Ok(());
        }
        finish_update(&self.paths(), &self.plugin.id, self.projected()).map(|_| ())
    }

    /// Project a non-supervised plugin into a safe lifecycle. Updating and
    /// Uninstalling are preserved so an interrupted transaction stays blocked.
    pub fn project_inactive(&self, restriction: Option<&'static str>) -> Result<(), String> {
        if !self.uses() {
            return Ok(());
        }
        let paths = self.paths();
        let current = match read(&paths) {
            Ok(value) => value,
            Err(_) => return Ok(()),
        };
        if current.as_ref().is_some_and(|file| {
            matches!(
                file.state,
                LifecycleState::Updating | LifecycleState::Uninstalling
            )
        }) {
            return Ok(());
        }
        let target = if restriction.is_some() {
            LifecycleState::Incompatible
        } else {
            self.projected()
        };
        sync_with_install(&paths, &self.plugin.id, target).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn root(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "veyrix-lifecycle-{name}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn transitions_increment_epoch_and_require_a_watermark() {
        let data = root("transition");
        let paths = LifecyclePaths::new(&data);
        let id = "official.test-transition";

        let enabled = sync_with_install(&paths, id, LifecycleState::Enabled).unwrap();
        assert_eq!(enabled.state, LifecycleState::Enabled);
        assert_eq!(enabled.lifecycle_epoch, 1);
        assert!(enabled.suppress_before.is_some());

        let paused = sync_with_install(&paths, id, LifecycleState::Paused).unwrap();
        assert_eq!(paused.state, LifecycleState::Paused);
        assert_eq!(paused.lifecycle_epoch, 2);
        assert!(paused.suppress_before >= enabled.suppress_before);

        // Repeating the same state is a no-op and must not bump the epoch.
        let repeat = sync_with_install(&paths, id, LifecycleState::Paused).unwrap();
        assert_eq!(repeat.lifecycle_epoch, 2);

        let _ = fs::remove_dir_all(data);
    }

    #[test]
    fn update_transaction_round_trips_the_previous_state() {
        let data = root("update");
        let paths = LifecyclePaths::new(&data);
        let id = "official.test-update";

        sync_with_install(&paths, id, LifecycleState::Enabled).unwrap();
        let updating = begin_update(&paths, id, "tx-1").unwrap();
        assert_eq!(updating.state, LifecycleState::Updating);
        assert_eq!(updating.pre_update_state, Some(LifecycleState::Enabled));
        assert_eq!(updating.update_transaction_id.as_deref(), Some("tx-1"));

        let finished = finish_update(&paths, id, LifecycleState::InstalledDisabled).unwrap();
        assert_eq!(finished.state, LifecycleState::Enabled);
        assert!(finished.update_transaction_id.is_none());
        assert_eq!(finished.pre_update_state, None);

        let _ = fs::remove_dir_all(data);
    }

    #[test]
    fn duplicate_begin_update_is_rejected_and_finish_never_lands_on_updating() {
        let data = root("dup-update");
        let paths = LifecyclePaths::new(&data);
        let id = "official.test-dup-update";

        sync_with_install(&paths, id, LifecycleState::Paused).unwrap();
        begin_update(&paths, id, "tx-a").unwrap();
        assert_eq!(
            begin_update(&paths, id, "tx-b").unwrap_err(),
            "plugin update already in progress"
        );
        let current = read(&paths).unwrap().unwrap();
        assert_eq!(current.update_transaction_id.as_deref(), Some("tx-a"));

        // finish with a bogus Updating fallback still settles on pre-update state.
        let finished = finish_update(&paths, id, LifecycleState::Updating).unwrap();
        assert_eq!(finished.state, LifecycleState::Paused);
        let _ = fs::remove_dir_all(data);
    }

    #[test]
    fn a_missing_watermark_is_rejected_when_loading() {
        let data = root("nowatermark");
        let paths = LifecyclePaths::new(&data);
        fs::create_dir_all(paths.state_directory()).unwrap();
        let body = serde_json::json!({
            "schemaVersion": 1,
            "state": "enabled",
            "lifecycleEpoch": 3
        });
        fs::write(paths.file(), serde_json::to_vec(&body).unwrap()).unwrap();
        assert_eq!(
            read(&paths).unwrap_err(),
            "enabled or paused lifecycle requires a suppression watermark"
        );
        let _ = fs::remove_dir_all(data);
    }

    #[test]
    fn interrupted_transactions_recover_from_the_installed_state() {
        let data = root("recover");
        let paths = LifecyclePaths::new(&data);
        let id = "official.test-recover";

        sync_with_install(&paths, id, LifecycleState::Enabled).unwrap();
        begin_update(&paths, id, "tx-2").unwrap();
        // The update committed with a permission expansion, so the installed
        // state is paused even though `preUpdateState` says enabled.
        let recovered = recover_interrupted(&paths, id, LifecycleState::Paused).unwrap();
        assert_eq!(recovered.state, LifecycleState::Paused);
        assert!(recovered.update_transaction_id.is_none());
        assert_eq!(recovered.pre_update_state, None);
        assert_eq!(recovered.lifecycle_epoch, 3);

        // Uninstalling is healed the same way when the plugin is still present.
        let uninstalled = write_locked(&paths, id, |mut current| {
            current.state = LifecycleState::Uninstalling;
            current
        })
        .unwrap();
        assert_eq!(uninstalled.state, LifecycleState::Uninstalling);
        let healed = recover_interrupted(&paths, id, LifecycleState::Enabled).unwrap();
        assert_eq!(healed.state, LifecycleState::Enabled);
        assert_eq!(healed.lifecycle_epoch, 4);

        // A settled state is never rewritten by recovery.
        let unchanged = recover_interrupted(&paths, id, LifecycleState::Paused).unwrap();
        assert_eq!(unchanged.state, LifecycleState::Enabled);
        assert_eq!(unchanged.lifecycle_epoch, 4);

        assert!(recover_interrupted(&paths, id, LifecycleState::Updating).is_err());
        let _ = fs::remove_dir_all(data);
    }

    #[test]
    fn a_corrupt_lifecycle_can_be_reset_for_pause_or_uninstall() {
        let data = root("reset");
        let paths = LifecyclePaths::new(&data);
        let id = "official.test-reset";
        fs::create_dir_all(paths.state_directory()).unwrap();
        fs::write(paths.file(), b"{not json").unwrap();
        assert!(read(&paths).is_err());

        let paused = reset(&paths, id, LifecycleState::Paused).unwrap();
        assert_eq!(paused.state, LifecycleState::Paused);
        assert_eq!(paused.lifecycle_epoch, 1);
        assert!(paused.suppress_before.is_some());
        assert_eq!(read(&paths).unwrap().unwrap().state, LifecycleState::Paused);

        // A schema from a newer host is replaced the same way.
        fs::write(
            paths.file(),
            br#"{"schemaVersion":99,"state":"enabled","lifecycleEpoch":7}"#,
        )
        .unwrap();
        let reset = reset(&paths, id, LifecycleState::Uninstalling).unwrap();
        assert_eq!(reset.state, LifecycleState::Uninstalling);
        // Epoch is salvaged from the newer host's file instead of regressing to 1.
        assert_eq!(reset.lifecycle_epoch, 8);
        assert!(
            read(&paths)
                .unwrap()
                .unwrap()
                .update_transaction_id
                .is_none()
        );
        let _ = fs::remove_dir_all(data);
    }

    #[test]
    fn install_state_maps_to_the_runtime_lifecycle() {
        assert_eq!(state_from_install(true, None), LifecycleState::Enabled);
        assert_eq!(state_from_install(false, Some(1)), LifecycleState::Paused);
        assert_eq!(
            state_from_install(false, None),
            LifecycleState::InstalledDisabled
        );
    }
}
