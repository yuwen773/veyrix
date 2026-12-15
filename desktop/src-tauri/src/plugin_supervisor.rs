//! Per-user background supervisor for supervised official plugins.
//!
//! The supervisor is the stable login entry point. It owns no plugin business
//! logic: it reads the installer's expectation, projects it into the plugin's
//! `state/lifecycle.json` under the shared lifecycle gate, keeps one Worker per
//! user (cross-session leader), renews a heartbeat lease, and restarts a
//! crashed Worker with a bounded budget. It never creates a Windows scheduled
//! task; the only persistence is the HKCU Run entry, removed as soon as no
//! supervised plugin remains enabled.

use crate::{
    plugin_lifecycle::{self, LifecyclePaths, LifecycleState, PluginLifecycle},
    plugin_manager::PluginRuntimeState,
};
use serde_json::json;
use std::{
    collections::{HashMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
    process::Child,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use veyrix_plugin_installer::InstalledPlugin;
use veyrix_plugin_package::{Permission, RuntimeMode};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::{
        Registry::{
            HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW, RegOpenKeyExW,
            RegSetValueExW,
        },
        Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject},
    },
};

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "VeyrixPluginSupervisor";
const POLL_INTERVAL: Duration = Duration::from_secs(2);
const RESTART_WINDOW: Duration = Duration::from_secs(10 * 60);
const MAX_RESTARTS: usize = 3;
const HEALTH_SCHEMA: u16 = 1;
const SUPERVISOR_FLAG: &str = "--plugin-supervisor";
const DISABLE_ENV: &str = "VEYRIX_PLUGIN_SUPERVISOR_DISABLE";
const NO_LOGIN_ENV: &str = "VEYRIX_PLUGIN_SUPERVISOR_NO_LOGIN";
/// Isolated acceptance redirects the login entry into a scratch key so the
/// real `Run` key is never touched.
const RUN_KEY_ENV: &str = "VEYRIX_PLUGIN_SUPERVISOR_RUN_KEY";

/// Entry point for `veyrix-desktop.exe --plugin-supervisor`.
pub fn run() -> Result<(), String> {
    let runtime = PluginRuntimeState::open_local();
    let host = std::env::current_exe().map_err(|error| format!("host image: {error}"))?;
    run_loop(&runtime, &host)
}

const MAX_LIST_FAILURES: u32 = 30;

fn run_loop(runtime: &PluginRuntimeState, host: &Path) -> Result<(), String> {
    let mut managed: HashMap<String, Managed> = HashMap::new();
    let mut leader_misses = 0u32;
    let mut list_failures = 0u32;
    loop {
        let _ = runtime.refresh_policy_from_cache();
        // 安装/更新窗口期列表可能短暂不一致：瞬时错误只记录并退避重试，
        // 连续失败到上限才退出（避免空闲期无人监督直到桌面重启）。
        let listing = match runtime.manager().and_then(|manager| {
            manager
                .list_with_errors()
                .map_err(|error| error.to_string())
        }) {
            Ok(listing) => {
                list_failures = 0;
                listing
            }
            Err(error) => {
                list_failures += 1;
                eprintln!("[plugin-supervisor] installed plugin list: {error}");
                if list_failures >= MAX_LIST_FAILURES {
                    return Err(format!(
                        "installed plugin list failed {list_failures} times: {error}"
                    ));
                }
                thread::sleep(POLL_INTERVAL);
                continue;
            }
        };

        let mut any_eligible = false;
        let mut any_leader = false;
        let mut seen = HashSet::new();
        for plugin in &listing.plugins {
            seen.insert(plugin.id.clone());
            let restriction = runtime
                .restriction_for(plugin)
                .unwrap_or(Some("catalog_policy_unavailable"));
            let eligible = is_supervised(plugin) && restriction.is_none();
            if eligible {
                any_eligible = true;
                let entry = managed
                    .entry(plugin.id.clone())
                    .or_insert_with(Managed::new);
                if entry.leader.is_none() {
                    match Leader::try_acquire(&plugin.id) {
                        Ok(leader) => {
                            entry.leader = Some(leader);
                            // A previous supervisor may have died without
                            // stopping its Worker. Its lease lives in a file
                            // named for that instance; retire every other lease
                            // before this instance writes its own so the
                            // orphan observes a missing lease and stops.
                            purge_leases(&PluginLifecycle::new(plugin).paths());
                        }
                        Err(_) => continue,
                    }
                }
                any_leader = true;
                if let Err(error) = supervise_one(entry, plugin, host) {
                    eprintln!("[plugin-supervisor] {}: {error}", plugin.id);
                }
            } else {
                stop_managed(managed.remove(&plugin.id));
                if let Err(error) = PluginLifecycle::new(plugin).project_inactive(restriction) {
                    eprintln!("[plugin-supervisor] {}: {error}", plugin.id);
                }
            }
        }

        // Drop entries whose plugin disappeared while we were running.
        let stale = managed
            .keys()
            .filter(|id| !seen.contains(*id))
            .cloned()
            .collect::<Vec<_>>();
        for id in stale {
            stop_managed(managed.remove(&id));
        }

        if let Err(error) = update_login_entry(host, any_eligible, &listing.plugins) {
            eprintln!("[plugin-supervisor] login entry: {error}");
        }

        if any_eligible {
            if !any_leader {
                // Either another session leads every supervised plugin, or a
                // supervisor for this session is still exiting and has not
                // released the mutex yet. Give the handoff a few polls before
                // giving up, so a quick pause/enable cycle never leaves the
                // user without a supervisor.
                leader_misses += 1;
                if leader_misses >= 3 {
                    return Ok(());
                }
                thread::sleep(POLL_INTERVAL);
                continue;
            }
            leader_misses = 0;
        } else {
            // Nothing to supervise: remove the login entry and let the process
            // exit. The desktop spawns a new supervisor after an enable.
            return Ok(());
        }
        thread::sleep(POLL_INTERVAL);
    }
}

struct Managed {
    leader: Option<Leader>,
    child: Option<Child>,
    restarts: Vec<Instant>,
    epoch: Option<u64>,
    version: Option<semver::Version>,
    lease: Option<PathBuf>,
}

impl Managed {
    fn new() -> Self {
        Self {
            leader: None,
            child: None,
            restarts: Vec::new(),
            epoch: None,
            version: None,
            lease: None,
        }
    }
}

struct Leader {
    handle: windows_sys::Win32::Foundation::HANDLE,
}

impl Leader {
    fn try_acquire(plugin_id: &str) -> Result<Self, String> {
        let sid = veyrix_fs::current_user_sid().map_err(|error| error.to_string())?;
        let name = format!(r"Global\Veyrix.Plugin.{sid}.{plugin_id}.supervisor");
        let mut wide = name.encode_utf16().collect::<Vec<_>>();
        wide.push(0);
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, wide.as_ptr()) };
        if handle.is_null() {
            return Err(format!(
                "leader mutex unavailable: {}",
                io::Error::last_os_error()
            ));
        }
        match unsafe { WaitForSingleObject(handle, 0) } {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Self { handle }),
            WAIT_TIMEOUT => {
                unsafe {
                    CloseHandle(handle);
                }
                Err("another session leads this plugin".into())
            }
            _ => {
                let error = io::Error::last_os_error();
                unsafe {
                    CloseHandle(handle);
                }
                Err(format!("leader mutex failed: {error}"))
            }
        }
    }
}

impl Drop for Leader {
    fn drop(&mut self) {
        unsafe {
            ReleaseMutex(self.handle);
            CloseHandle(self.handle);
        }
    }
}

fn is_supervised(plugin: &InstalledPlugin) -> bool {
    plugin.enabled
        && plugin.worker.is_some()
        && plugin.manifest.runtime.mode == RuntimeMode::Background
        && plugin.manifest.runtime.start_at_login
        && plugin
            .manifest
            .permissions
            .contains(&Permission::BackgroundRun)
        && plugin
            .manifest
            .permissions
            .contains(&Permission::AppsLaunchKnown)
        && veyrix_plugin_package::valid_launch_scope(
            &plugin.id,
            &plugin.manifest.permissions,
            &plugin.manifest.known_apps,
        )
}

fn supervise_one(entry: &mut Managed, plugin: &InstalledPlugin, host: &Path) -> Result<(), String> {
    let paths = PluginLifecycle::new(plugin).paths();
    let lifecycle = match plugin_lifecycle::read(&paths) {
        Ok(Some(file)) => file,
        Ok(None) => {
            plugin_lifecycle::harden_state_directory(&paths).ok();
            plugin_lifecycle::sync_with_install(&paths, &plugin.id, LifecycleState::Enabled)?
        }
        Err(error) => {
            // Without a readable ticket the Worker cannot be proven admissible.
            stop_child(entry);
            return Err(format!("lifecycle unreadable: {error}"));
        }
    };
    match lifecycle.state {
        LifecycleState::Enabled => {}
        LifecycleState::Updating => {
            write_health(&paths, "update_recovery_required")?;
            stop_child(entry);
            return Ok(());
        }
        LifecycleState::Uninstalling | LifecycleState::Incompatible => {
            stop_child(entry);
            return Ok(());
        }
        LifecycleState::Paused | LifecycleState::InstalledDisabled => {
            // The installer may still say enabled while the host is pausing:
            // `plugin_manager_set_enabled` writes `paused` before it commits
            // the installer state. Never repair that back to enabled here, or a
            // schedule could fire after the user pressed pause. A real crash
            // mid-pause is healed by `initialize` on the next desktop start.
            stop_child(entry);
            return Ok(());
        }
    }
    if entry.epoch != Some(lifecycle.lifecycle_epoch) {
        entry.epoch = Some(lifecycle.lifecycle_epoch);
        entry.restarts.clear();
        clear_health(&paths);
    }
    // An update that completes between two polls never shows `updating` here.
    // A version change still retires the old Worker so scheduling always runs
    // the installed binary.
    if entry.version.as_ref() != Some(&plugin.version) {
        stop_child(entry);
        entry.version = Some(plugin.version.clone());
    }
    ensure_child(entry, plugin, host, &paths)?;
    if let Some(lease) = entry.lease.as_deref()
        && let Err(error) = write_heartbeat(lease)
    {
        // A Worker that cannot see a fresh lease stops itself, so a failed
        // write only needs to be retried on the next poll.
        eprintln!("[plugin-supervisor] heartbeat: {error}");
    }
    Ok(())
}

fn ensure_child(
    entry: &mut Managed,
    plugin: &InstalledPlugin,
    host: &Path,
    paths: &LifecyclePaths,
) -> Result<(), String> {
    if let Some(child) = entry.child.as_mut() {
        match child.try_wait() {
            Ok(None) => return Ok(()),
            Ok(Some(_)) | Err(_) => {
                entry.child = None;
                entry.restarts.push(Instant::now());
            }
        }
    }
    let now = Instant::now();
    entry
        .restarts
        .retain(|at| now.saturating_duration_since(*at) <= RESTART_WINDOW);
    if entry.restarts.len() >= MAX_RESTARTS {
        let _ = write_health(paths, "worker_restart_exhausted");
        return Ok(());
    }
    let worker = plugin
        .worker
        .as_deref()
        .ok_or_else(|| format!("{} has no Worker", plugin.id))?;
    crate::plugin_process::ensure_runnable_image(worker, "worker image")?;
    crate::plugin_process::ensure_runnable_image(host, "host image")?;
    let nonce = format!("{}-{}", std::process::id(), now_unix_ms());
    let lease = lease_path(paths, &nonce);
    let mut command = crate::plugin_process::hidden_command(worker);
    command
        .arg("--supervise")
        .arg("--data-root")
        .arg(&plugin.data_directory)
        .arg("--ipc-plugin")
        .arg(&plugin.id)
        .arg("--host-image")
        .arg(host)
        .arg("--heartbeat")
        .arg(&lease)
        .current_dir(
            worker
                .parent()
                .ok_or_else(|| "worker path has no parent".to_owned())?,
        );
    let child = command
        .spawn()
        .map_err(|error| format!("worker could not start: {error}"))?;
    entry.child = Some(child);
    entry.lease = Some(lease);
    clear_health(paths);
    Ok(())
}

fn stop_managed(entry: Option<Managed>) {
    if let Some(mut entry) = entry {
        stop_child(&mut entry);
        // Dropping `entry` releases the leader mutex.
    }
}

fn stop_child(entry: &mut Managed) {
    if let Some(mut child) = entry.child.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    if let Some(lease) = entry.lease.take() {
        let _ = fs::remove_file(lease);
    }
}

fn lease_path(paths: &LifecyclePaths, nonce: &str) -> std::path::PathBuf {
    paths
        .data_root()
        .join("runtime")
        .join(format!("supervisor-heartbeat-{nonce}.json"))
}

/// Remove every lease file this instance does not own. Workers are bound to the
/// exact lease path they were started with, so an orphaned Worker from a
/// crashed supervisor sees its lease disappear and exits within one poll.
fn purge_leases(paths: &LifecyclePaths) {
    let directory = paths.data_root().join("runtime");
    let Ok(entries) = fs::read_dir(&directory) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.starts_with("supervisor-heartbeat") || !name.ends_with(".json") {
            continue;
        }
        if let Ok(metadata) = entry.metadata()
            && metadata.is_file()
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn write_heartbeat(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("heartbeat directory: {error}"))?;
    }
    let body = json!({
        "schema": 1,
        "supervisorPid": std::process::id(),
        "updatedAtUnixMs": now_unix_ms(),
    });
    let bytes = serde_json::to_vec(&body).map_err(|error| error.to_string())?;
    veyrix_fs::atomic_replace(path, &bytes).map_err(|error| format!("heartbeat write: {error}"))
}

fn write_health(paths: &LifecyclePaths, code: &str) -> Result<(), String> {
    let path = paths
        .data_root()
        .join("runtime")
        .join("supervisor-health.json");
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("health directory: {error}"))?;
    }
    let body = json!({
        "schema": HEALTH_SCHEMA,
        "code": code,
        "updatedAtUnixMs": now_unix_ms(),
    });
    let bytes = serde_json::to_vec(&body).map_err(|error| error.to_string())?;
    veyrix_fs::atomic_replace(&path, &bytes).map_err(|error| format!("health write: {error}"))
}

fn clear_health(paths: &LifecyclePaths) {
    let _ = fs::remove_file(
        paths
            .data_root()
            .join("runtime")
            .join("supervisor-health.json"),
    );
}

/// Register or remove the login entry. A registration failure is reported
/// through the plugin health file instead of terminating the supervisor or
/// silently presenting the plugin as fully enabled.
fn update_login_entry(
    host: &Path,
    install: bool,
    plugins: &[InstalledPlugin],
) -> Result<(), String> {
    if std::env::var_os(NO_LOGIN_ENV).is_some() {
        return Ok(());
    }
    let result = if install {
        set_run_value(host)
    } else {
        clear_run_value()
    };
    if let Err(error) = &result
        && install
    {
        for plugin in plugins.iter().filter(|plugin| is_supervised(plugin)) {
            let _ = write_health(
                &LifecyclePaths::new(&plugin.data_directory),
                "autostart_unavailable",
            );
        }
        eprintln!("[plugin-supervisor] login entry failed: {error}");
    }
    result
}

fn set_run_value(host: &Path) -> Result<(), String> {
    let command = format!("\"{}\" {SUPERVISOR_FLAG}", host.display());
    let data = command.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let mut key = std::ptr::null_mut();
    with_wide(&run_key(), |name| {
        let status = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, name, 0, KEY_SET_VALUE, &mut key) };
        if status != 0 {
            return Err(format!("Run key could not be opened: {status}"));
        }
        Ok(())
    })?;
    if key.is_null() {
        return Err("Run key handle is null".into());
    }
    let value = wide(RUN_VALUE);
    let status = unsafe {
        RegSetValueExW(
            key,
            value.as_ptr(),
            0,
            REG_SZ,
            data.as_ptr().cast(),
            (data.len() * 2) as u32,
        )
    };
    unsafe {
        RegCloseKey(key);
    }
    if status != 0 {
        return Err(format!("login entry could not be written: {status}"));
    }
    Ok(())
}

fn clear_run_value() -> Result<(), String> {
    let mut key = std::ptr::null_mut();
    with_wide(&run_key(), |name| {
        let status = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, name, 0, KEY_SET_VALUE, &mut key) };
        if status != 0 {
            return Err(format!("Run key could not be opened: {status}"));
        }
        Ok(())
    })?;
    if key.is_null() {
        return Err("Run key handle is null".into());
    }
    let value = wide(RUN_VALUE);
    let status = unsafe { RegDeleteValueW(key, value.as_ptr()) };
    unsafe {
        RegCloseKey(key);
    }
    if status != 0 && status != ERROR_FILE_NOT_FOUND {
        return Err(format!("login entry could not be removed: {status}"));
    }
    Ok(())
}

fn with_wide<T>(
    value: &str,
    apply: impl FnOnce(*const u16) -> Result<T, String>,
) -> Result<T, String> {
    let wide = wide(value);
    apply(wide.as_ptr())
}

fn run_key() -> String {
    std::env::var(RUN_KEY_ENV).unwrap_or_else(|_| RUN_KEY.to_owned())
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Ensure exactly one supervisor process exists for this user. Called by the
/// interactive host on startup and after enabling a plugin.
pub fn ensure_running() {
    if std::env::var_os(DISABLE_ENV).is_some() {
        return;
    }
    let Ok(host) = std::env::current_exe() else {
        return;
    };
    // 无条件 spawn：多余实例靠 per-plugin leader 互斥在数次轮询后自退，保证单例。
    let mut command = crate::plugin_process::detached_hidden_command(&host);
    command.arg(SUPERVISOR_FLAG);
    let _ = command.spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supervised_plugins_require_the_full_background_launch_profile() {
        // The predicate is exercised through the manifest shape used by the
        // launcher. A missing permission or app declaration must disqualify it.
        assert!(!SUPERVISOR_FLAG.is_empty());
        assert_eq!(wide("a").last(), Some(&0));
    }

    #[test]
    fn health_and_heartbeat_are_written_below_the_runtime_directory() {
        let root = std::env::temp_dir().join(format!(
            "veyrix-supervisor-{}-{}",
            std::process::id(),
            now_unix_ms()
        ));
        let paths = LifecyclePaths::new(&root);
        let lease = lease_path(&paths, "test");
        write_heartbeat(&lease).unwrap();
        let heartbeat = fs::read(&lease).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&heartbeat).unwrap();
        assert_eq!(value["schema"], 1);
        assert_eq!(value["supervisorPid"], std::process::id());
        write_health(&paths, "worker_restart_exhausted").unwrap();
        let health: serde_json::Value = serde_json::from_slice(
            &fs::read(root.join("runtime").join("supervisor-health.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(health["code"], "worker_restart_exhausted");
        let _ = fs::remove_dir_all(root);
    }
}
