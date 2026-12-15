use crate::{
    plugin_bridge::PluginBridgeState,
    plugin_host::{WorkerDefinition, WorkerLimits, WorkerSupervisor},
    plugin_webview::{
        PluginViewBounds, PluginWebAssets, PluginWebviewDefinition, PluginWebviewError,
    },
};
use semver::Version;
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsStr,
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tauri::{State, Webview};
use veyrix_plugin_catalog::{CatalogChannel, CatalogCheckpoint, PluginEntry, VerifiedCatalog};
use veyrix_plugin_catalog_store::{
    CachedCatalog, PluginCatalogStore, PolicyPlugin, PolicyRelease, PolicySnapshot,
};
use veyrix_plugin_installer::{HostContext, InstalledPlugin, InstallerError, PluginManager};
use veyrix_plugin_package::{
    Architecture, MAX_ARCHIVE_BYTES, Manifest, Permission, TrustKey, VerifiedPackage, decode_hex,
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::{GetExitCodeProcess, WaitForSingleObject},
    UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW},
};

const PROTOCOL_VERSION: u16 = 1;
const COLLECTOR_TIMEOUT: Duration = Duration::from_secs(30);
const CATALOG_SECURITY_FLOOR_FILE: &str = "catalog-security-floor-stable.json";
const CATALOG_SECURITY_FLOOR_SCHEMA_VERSION: u16 = 2;
const MAX_CATALOG_SECURITY_FLOOR_BYTES: u64 = 256 * 1024;
const LEGACY_MARKER: &str = "catalog-initialized-stable";
const CATALOG_INITIALIZED_FILE: &str = if cfg!(feature = "plugin-catalog-v2") {
    "catalog-initialized-v2-stable"
} else {
    LEGACY_MARKER
};

#[derive(Clone)]
struct OwnedTrustKey {
    id: String,
    coordinates: [u8; 64],
}

#[derive(Clone)]
enum RuntimePolicy {
    None,
    Trusted(PolicySnapshot),
    Unavailable(String),
}

impl RuntimePolicy {
    fn policy(&self) -> Result<Option<PolicySnapshot>, String> {
        match self {
            Self::None => Ok(None),
            Self::Trusted(policy) => Ok(Some(policy.clone())),
            Self::Unavailable(error) => Err(policy_unavailable_error(error)),
        }
    }

    fn restriction(
        &self,
        plugin_id: &str,
        version: &Version,
    ) -> Result<Option<&'static str>, String> {
        match self {
            Self::None => Ok(None),
            Self::Trusted(policy) => Ok(policy_restriction(Some(policy), plugin_id, version)),
            Self::Unavailable(error) => Err(policy_unavailable_error(error)),
        }
    }

    fn snapshot_restriction(&self, plugin_id: &str, version: &Version) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Trusted(policy) => policy_restriction(Some(policy), plugin_id, version),
            Self::Unavailable(_) => Some("catalog_policy_unavailable"),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CatalogSecurityFloor {
    checkpoint: CatalogCheckpoint,
    plugins: Vec<PolicyPlugin>,
}

impl CatalogSecurityFloor {
    #[cfg(test)]
    pub(crate) fn new(checkpoint: CatalogCheckpoint, plugins: Vec<PolicyPlugin>) -> Self {
        Self {
            checkpoint,
            plugins,
        }
    }

    pub(crate) fn checkpoint(&self) -> &CatalogCheckpoint {
        &self.checkpoint
    }

    pub(crate) fn merge_policy(&self, policy: &mut PolicySnapshot) {
        let current_ids = policy
            .plugins
            .iter()
            .map(|plugin| plugin.id.clone())
            .collect::<std::collections::HashSet<String>>();
        policy.plugins.extend(
            self.plugins
                .iter()
                .filter(|plugin| !current_ids.contains(&plugin.id))
                .cloned(),
        );
    }
}

#[derive(Clone)]
pub struct PluginRuntimeState {
    manager: Result<Arc<PluginManager>, String>,
    trust_keys: Vec<OwnedTrustKey>,
    startup_errors: Arc<Mutex<Vec<String>>>,
    initialized: Arc<AtomicBool>,
    lifecycle: Arc<Mutex<()>>,
    policy: Arc<Mutex<RuntimePolicy>>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginContributionView {
    id: String,
    label: String,
    page: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledPluginView {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) version: String,
    pub(crate) enabled: bool,
    pub(crate) paused_at_unix_ms: Option<u64>,
    pub(crate) publisher: String,
    pub(crate) permissions: Vec<Permission>,
    known_apps: Vec<String>,
    pub(crate) contributions: Vec<PluginContributionView>,
    pub(crate) has_worker: bool,
    pub(crate) has_collector: bool,
    pub(crate) policy_restriction: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginSnapshot {
    pub(crate) plugins: Vec<InstalledPluginView>,
    errors: Vec<String>,
    trust_configured: bool,
}

impl PluginRuntimeState {
    pub fn open_local() -> Self {
        let trust_keys = load_trust_keys();
        let manager = local_plugin_root().and_then(|root| {
            PluginManager::new(root, host_context())
                .map(Arc::new)
                .map_err(|error| error.to_string())
        });
        let (policy, startup_error) =
            runtime_policy_from_cache_result(load_cached_policy(&trust_keys));
        let startup_errors = startup_error.into_iter().collect();
        Self {
            manager,
            trust_keys,
            startup_errors: Arc::new(Mutex::new(startup_errors)),
            initialized: Arc::new(AtomicBool::new(false)),
            lifecycle: Arc::new(Mutex::new(())),
            policy: Arc::new(Mutex::new(policy)),
        }
    }

    pub fn initialize(
        &self,
        bridge: &PluginBridgeState,
        assets: &PluginWebAssets,
    ) -> Result<(), String> {
        let _lifecycle = self.lock_lifecycle()?;
        if self.initialized.load(Ordering::SeqCst) {
            return Ok(());
        }
        let manager = self.manager()?;
        let listing = manager
            .list_with_errors()
            .map_err(|error| error.to_string())?;
        let mut errors = listing
            .errors
            .into_iter()
            .map(|entry| match entry.plugin_id {
                Some(plugin_id) => format!("{plugin_id}: {}", entry.error),
                None => entry.error.to_string(),
            })
            .collect::<Vec<_>>();
        let policy = self.policy_state()?;
        for plugin in listing.plugins {
            let restriction = match runtime_restriction(&policy, &plugin) {
                Ok(restriction) => restriction,
                Err(_) => Some("catalog_policy_unavailable"),
            };
            if let Some(code) = restriction {
                errors.extend(
                    enforce_runtime_restriction(manager, bridge, assets, &plugin)
                        .into_iter()
                        .map(|error| format!("{}: {code}; {error}", plugin.id)),
                );
                continue;
            }
            // A previous host may have died between stamping `updating` /
            // `uninstalling` and committing. The installed state is the
            // authority; heal before projecting.
            let lifecycle = if uses_lifecycle(&plugin) {
                let projected = projected_lifecycle(&plugin);
                crate::plugin_lifecycle::recover_interrupted(
                    &lifecycle_paths(&plugin),
                    &plugin.id,
                    projected,
                )
                .and_then(|_| {
                    crate::plugin_lifecycle::sync_with_install(
                        &lifecycle_paths(&plugin),
                        &plugin.id,
                        projected,
                    )
                })
                .map(|_| ())
                .or_else(|_| {
                    crate::plugin_lifecycle::reset(&lifecycle_paths(&plugin), &plugin.id, projected)
                        .map(|_| ())
                })
            } else {
                Ok(())
            };
            if let Err(error) = lifecycle {
                errors.push(format!(
                    "{}: lifecycle projection failed: {error}",
                    plugin.id
                ));
            }
            let definition = webview_definition(&plugin)?;
            if let Err(error) = assets.publish(&definition) {
                errors.push(format!("{}: {error}", plugin.id));
            }
            if plugin.enabled
                && let Err(error) = register_worker(bridge, &plugin)
            {
                errors.push(format!("{}: {error}", plugin.id));
            }
        }
        *self.lock_errors()? = errors;
        self.initialized.store(true, Ordering::SeqCst);
        Ok(())
    }

    pub(crate) fn manager(&self) -> Result<&PluginManager, String> {
        self.manager.as_deref().map_err(|error| error.clone())
    }

    pub(crate) fn trust_keys(&self) -> Vec<TrustKey<'_>> {
        self.trust_keys
            .iter()
            .map(|key| TrustKey {
                id: &key.id,
                coordinates: key.coordinates,
            })
            .collect()
    }

    pub(crate) fn snapshot(&self) -> Result<PluginSnapshot, String> {
        let manager = self.manager()?;
        let listing = manager
            .list_with_errors()
            .map_err(|error| error.to_string())?;
        let mut errors = self
            .startup_errors
            .lock()
            .map_err(|_| "plugin runtime error registry is unavailable")?
            .clone();
        let policy = match self.policy_state() {
            Ok(policy) => policy,
            Err(error) => {
                errors.push(error.clone());
                RuntimePolicy::Unavailable(error)
            }
        };
        let plugins = listing
            .plugins
            .into_iter()
            .map(|plugin| {
                let restriction = snapshot_restriction(&policy, &plugin).map(str::to_owned);
                installed_view(&plugin, restriction)
            })
            .collect();
        errors.extend(
            listing
                .errors
                .into_iter()
                .map(|entry| match entry.plugin_id {
                    Some(plugin_id) => format!("{plugin_id}: {}", entry.error),
                    None => entry.error.to_string(),
                }),
        );
        Ok(PluginSnapshot {
            plugins,
            errors,
            trust_configured: !self.trust_keys.is_empty(),
        })
    }

    fn lock_errors(&self) -> Result<std::sync::MutexGuard<'_, Vec<String>>, String> {
        self.startup_errors
            .lock()
            .map_err(|_| "plugin runtime error registry is unavailable".into())
    }

    pub(crate) fn lock_lifecycle(&self) -> Result<std::sync::MutexGuard<'_, ()>, String> {
        self.lifecycle
            .lock()
            .map_err(|_| "plugin lifecycle operations are unavailable".into())
    }

    pub(crate) fn policy(&self) -> Result<Option<PolicySnapshot>, String> {
        self.policy_state()?.policy()
    }

    fn policy_state(&self) -> Result<RuntimePolicy, String> {
        self.policy
            .lock()
            .map(|policy| policy.clone())
            .map_err(|_| "plugin catalog policy is unavailable".into())
    }

    pub(crate) fn publish_policy(&self, policy: PolicySnapshot) -> Result<(), String> {
        let mut current = self
            .policy
            .lock()
            .map_err(|_| "plugin catalog policy is unavailable".to_string())?;
        *current = RuntimePolicy::Trusted(policy);
        Ok(())
    }

    /// Reload the cached catalog policy. The background supervisor uses this so
    /// an offline delisting or minimum-version bump still blocks a Worker.
    pub(crate) fn refresh_policy_from_cache(&self) -> Result<(), String> {
        let (policy, error) =
            runtime_policy_from_cache_result(load_cached_policy(&self.trust_keys));
        if let Some(error) = error {
            return Err(error);
        }
        let mut current = self
            .policy
            .lock()
            .map_err(|_| "plugin catalog policy is unavailable".to_string())?;
        *current = policy;
        Ok(())
    }

    pub(crate) fn restriction_for(
        &self,
        plugin: &InstalledPlugin,
    ) -> Result<Option<&'static str>, String> {
        let policy = self.policy_state()?;
        runtime_restriction(&policy, plugin)
    }
}

#[tauri::command]
pub fn plugin_manager_list(
    webview: Webview,
    state: State<'_, PluginRuntimeState>,
) -> Result<PluginSnapshot, String> {
    require_main(&webview)?;
    state.snapshot()
}

#[tauri::command(async)]
pub fn plugin_manager_pick_package(webview: Webview) -> Result<Option<String>, String> {
    require_main(&webview)?;
    let owner = webview
        .window()
        .hwnd()
        .ok()
        .map(|handle| handle.0 as isize)
        .unwrap_or(0);
    std::thread::spawn(move || pick_vxp_package_dialog(owner))
        .join()
        .map_err(|_| "打开文件选择器失败".to_owned())?
}

fn pick_vxp_package_dialog(owner_hwnd: isize) -> Result<Option<String>, String> {
    use windows::Win32::Foundation::{ERROR_CANCELLED, HWND};
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
        CoInitializeEx, CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{
        FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FOS_PATHMUSTEXIST, FileOpenDialog,
        IFileOpenDialog, SIGDN_FILESYSPATH,
    };
    use windows::core::{PCWSTR, w};

    struct ComGuard(bool);
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    let initialized =
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_ok() };
    let _com = ComGuard(initialized);

    let dialog: IFileOpenDialog = unsafe {
        CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)
            .map_err(|_| "无法初始化系统文件选择对话框".to_owned())?
    };

    unsafe {
        let mut options = dialog
            .GetOptions()
            .map_err(|_| "无法配置系统文件选择对话框".to_owned())?;
        options |= FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST | FOS_PATHMUSTEXIST | FOS_NOCHANGEDIR;
        dialog
            .SetOptions(options)
            .map_err(|_| "无法配置系统文件选择对话框".to_owned())?;
        let _ = dialog.SetTitle(w!("选择 Veyrix 插件包 (.vxp)"));
        let filters = [COMDLG_FILTERSPEC {
            pszName: w!("Veyrix 插件包 (*.vxp)"),
            pszSpec: w!("*.vxp"),
        }];
        let _ = dialog.SetFileTypes(&filters);
        let _ = dialog.SetFileTypeIndex(1);
        let _ = dialog.SetDefaultExtension(w!("vxp"));

        let owner = HWND(owner_hwnd as *mut core::ffi::c_void);
        match dialog.Show(Some(owner)) {
            Ok(()) => {}
            Err(error) if error.code() == ERROR_CANCELLED.to_hresult() => return Ok(None),
            Err(_) => return Err("无法打开文件选择对话框".to_owned()),
        }

        let item = dialog
            .GetResult()
            .map_err(|_| "无法读取所选插件包".to_owned())?;
        let raw_path = item
            .GetDisplayName(SIGDN_FILESYSPATH)
            .map_err(|_| "无法读取所选文件路径".to_owned())?;
        let path = PCWSTR::from_raw(raw_path.0)
            .to_string()
            .map_err(|_| "所选文件路径包含无效字符".to_owned());
        CoTaskMemFree(Some(raw_path.0.cast()));
        path.map(Some)
    }
}

#[tauri::command(async)]
pub fn plugin_manager_install_local(
    webview: Webview,
    state: State<'_, PluginRuntimeState>,
    bridge: State<'_, PluginBridgeState>,
    assets: State<'_, Arc<PluginWebAssets>>,
    package_path: String,
    enable: bool,
) -> Result<PluginSnapshot, String> {
    require_main(&webview)?;
    let package_path = PathBuf::from(package_path);
    let (bytes, package) = read_verified_package(&package_path, &state.trust_keys())?;
    let snapshot = install_verified_package(
        &webview,
        state.inner(),
        bridge.inner(),
        assets.inner().as_ref(),
        bytes,
        &package,
        enable,
    )?;
    Ok(snapshot)
}

// App launch requires separate consent after the verified scope is visible.
// The installer preserves existing enablement unless permissions expand.
fn enable_on_install(requested: bool, permissions: &[Permission]) -> bool {
    requested && !permissions.contains(&Permission::AppsLaunchKnown)
}

pub(crate) fn install_verified_package(
    webview: &Webview,
    state: &PluginRuntimeState,
    bridge: &PluginBridgeState,
    assets: &PluginWebAssets,
    bytes: Vec<u8>,
    package: &Manifest,
    enable: bool,
) -> Result<PluginSnapshot, String> {
    let _lifecycle = state.lock_lifecycle()?;
    if let Some(code) = policy_restriction(state.policy()?.as_ref(), &package.id, &package.version)
    {
        return Err(code.into());
    }
    let manager = state.manager()?;
    let policy = state.policy_state()?;
    manager
        .preflight_bytes(&bytes, &state.trust_keys())
        .map_err(|error| error.to_string())?;
    let plugin_id = package.id.clone();
    crate::plugin_webview::close(webview, &plugin_id).map_err(webview_error)?;
    let previous = match manager.get(&plugin_id) {
        Ok(plugin) => Some(plugin),
        Err(InstallerError::NotFound) => None,
        Err(error) => return Err(error.to_string()),
    };

    if let Some(previous) = &previous
        && let Err(error) = begin_update_transaction(previous)
    {
        return Err(format!("plugin lifecycle update could not begin: {error}"));
    }
    if let Some(previous) = &previous {
        stop_worker_runtime(bridge, previous)?;
    } else {
        bridge.unregister_router(&plugin_id)?;
    }
    if let Some(previous) = &previous
        && let Err(error) = run_collector(previous, "remove")
    {
        let _ = sync_lifecycle(previous);
        if previous.enabled && runtime_restriction(&policy, previous)?.is_none() {
            let _ = register_worker(bridge, previous);
        }
        return Err(error);
    }

    let outcome = manager
        .install_bytes(
            &bytes,
            &state.trust_keys(),
            enable_on_install(enable, &package.permissions),
        )
        .map_err(|error| error.to_string());
    let mut installed = match outcome {
        Ok(_) => manager.get(&plugin_id).map_err(|error| error.to_string())?,
        Err(error) => {
            restore_after_failed_update(
                manager,
                bridge,
                assets,
                &policy,
                previous.as_ref(),
                &error,
            )?;
            return Err(error);
        }
    };
    // A package that starts requesting background execution is a permission
    // expansion. Never carry the preview's enabled state into automatic
    // scheduling: the user must enable again, which stamps a fresh watermark.
    let permission_expansion = previous.as_ref().is_some_and(|previous| {
        package.permissions.contains(&Permission::BackgroundRun)
            && !previous
                .manifest
                .permissions
                .contains(&Permission::BackgroundRun)
    });
    if permission_expansion && installed.enabled {
        installed = manager
            .set_enabled(&plugin_id, false)
            .map_err(|error| error.to_string())?;
    }
    let lifecycle = if permission_expansion {
        sync_lifecycle(&installed)
    } else if previous.is_some() {
        finish_update_transaction(&installed)
    } else {
        sync_lifecycle(&installed)
    };
    if let Err(error) = lifecycle {
        rollback_failed_install(
            manager,
            bridge,
            assets,
            &policy,
            previous.as_ref(),
            &plugin_id,
            &error,
        )
        .map_err(|rollback_error| {
            format!("plugin lifecycle activation failed: {error}; rollback also failed: {rollback_error}")
        })?;
        return Err(format!(
            "plugin lifecycle activation failed and was rolled back: {error}"
        ));
    }
    if let Err(error) = assets.publish(&webview_definition(&installed)?) {
        let error = error.to_string();
        rollback_failed_install(
            manager,
            bridge,
            assets,
            &policy,
            previous.as_ref(),
            &plugin_id,
            &error,
        )
        .map_err(|rollback_error| {
            format!("plugin UI activation failed: {error}; rollback also failed: {rollback_error}")
        })?;
        return Err(format!(
            "plugin UI activation failed and was rolled back: {error}"
        ));
    }

    if installed.enabled
        && let Err(error) =
            run_collector(&installed, "install").and_then(|()| register_worker(bridge, &installed))
    {
        let _ = bridge.unregister_router(&plugin_id);
        let _ = run_collector(&installed, "remove");
        rollback_failed_install(
            manager,
            bridge,
            assets,
            &policy,
            previous.as_ref(),
            &plugin_id,
            &error,
        )
        .map_err(|rollback_error| {
            format!("plugin activation failed: {error}; rollback also failed: {rollback_error}")
        })?;
        return Err(format!(
            "plugin activation failed and was rolled back: {error}"
        ));
    }
    // Every install path, including the market download flow, must leave a
    // supervisor behind when the plugin asks for background execution.
    crate::plugin_supervisor::ensure_running();
    state.snapshot()
}

#[tauri::command(async)]
pub fn plugin_manager_set_enabled(
    webview: Webview,
    state: State<'_, PluginRuntimeState>,
    bridge: State<'_, PluginBridgeState>,
    assets: State<'_, Arc<PluginWebAssets>>,
    plugin_id: String,
    enabled: bool,
) -> Result<PluginSnapshot, String> {
    require_main(&webview)?;
    let _lifecycle = state.lock_lifecycle()?;
    let manager = state.manager()?;
    let plugin = manager.get(&plugin_id).map_err(|error| error.to_string())?;
    if enabled && let Some(code) = runtime_restriction(&state.policy_state()?, &plugin)? {
        return Err(code.into());
    }
    if plugin.enabled == enabled {
        return state.snapshot();
    }
    // Persist the admission decision before the runtime is torn down or built
    // up. Pausing advances the watermark so a schedule from the enabled period
    // cannot fire during the transition.
    let previous_lifecycle = projected_lifecycle(&plugin);
    force_lifecycle_recovering(
        &plugin,
        if enabled {
            crate::plugin_lifecycle::LifecycleState::Enabled
        } else {
            crate::plugin_lifecycle::LifecycleState::Paused
        },
    )?;
    crate::plugin_webview::close(&webview, &plugin_id).map_err(webview_error)?;
    stop_worker_runtime(bridge.inner(), &plugin)?;
    if enabled {
        if let Err(error) = run_collector(&plugin, "install") {
            let _ = force_lifecycle(&plugin, previous_lifecycle);
            return Err(error);
        }
        if let Err(error) = manager.set_enabled(&plugin_id, true) {
            let _ = run_collector(&plugin, "pause");
            let _ = force_lifecycle(&plugin, previous_lifecycle);
            return Err(error.to_string());
        }
        let enabled_plugin = manager.get(&plugin_id).map_err(|error| error.to_string())?;
        if let Err(error) = assets.publish(&webview_definition(&enabled_plugin)?) {
            let _ = force_lifecycle(&plugin, previous_lifecycle);
            return Err(error.to_string());
        }
        if let Err(error) = register_worker(bridge.inner(), &enabled_plugin) {
            let _ = bridge.unregister_router(&plugin_id);
            let _ = run_collector(&enabled_plugin, "pause");
            let _ = manager.set_enabled(&plugin_id, false);
            let _ = force_lifecycle(&plugin, previous_lifecycle);
            return Err(error);
        }
    } else {
        if let Err(error) = run_collector(&plugin, "pause") {
            if runtime_restriction(&state.policy_state()?, &plugin)?.is_none() {
                let _ = register_worker(bridge.inner(), &plugin);
            }
            let _ = force_lifecycle(&plugin, previous_lifecycle);
            return Err(error);
        }
        if let Err(error) = manager.set_enabled(&plugin_id, false) {
            if runtime_restriction(&state.policy_state()?, &plugin)?.is_none() {
                let collector_restore = run_collector(&plugin, "install");
                let worker_restore = register_worker(bridge.inner(), &plugin);
                let _ = force_lifecycle(&plugin, previous_lifecycle);
                if let Err(restore_error) = collector_restore.and(worker_restore) {
                    return Err(format!(
                        "plugin state update failed: {error}; runtime restore also failed: {restore_error}"
                    ));
                }
            } else {
                let _ = force_lifecycle(&plugin, previous_lifecycle);
            }
            return Err(error.to_string());
        }
    }
    let snapshot = state.snapshot()?;
    if enabled {
        crate::plugin_supervisor::ensure_running();
    }
    Ok(snapshot)
}

#[tauri::command(async)]
pub fn plugin_manager_rollback(
    webview: Webview,
    state: State<'_, PluginRuntimeState>,
    bridge: State<'_, PluginBridgeState>,
    assets: State<'_, Arc<PluginWebAssets>>,
    plugin_id: String,
) -> Result<PluginSnapshot, String> {
    require_main(&webview)?;
    let _lifecycle = state.lock_lifecycle()?;
    let manager = state.manager()?;
    let current = manager.get(&plugin_id).map_err(|error| error.to_string())?;
    let target = manager
        .rollback_preflight(&plugin_id)
        .map_err(|error| error.to_string())?;
    let policy = state.policy_state()?;
    if let Some(code) = policy_restriction(
        policy.policy()?.as_ref(),
        &target.id,
        &target.target_version,
    ) {
        return Err(code.into());
    }
    crate::plugin_webview::close(&webview, &plugin_id).map_err(webview_error)?;
    begin_update_transaction(&current)?;
    stop_worker_runtime(bridge.inner(), &current)?;
    if let Err(error) = run_collector(&current, "remove") {
        let _ = sync_lifecycle(&current);
        if current.enabled && runtime_restriction(&policy, &current)?.is_none() {
            let _ = register_worker(bridge.inner(), &current);
        }
        return Err(error);
    }
    let rolled_back = match manager.rollback(&plugin_id) {
        Ok(plugin) => plugin,
        Err(error) => {
            let _ = sync_lifecycle(&current);
            let restore = if current.enabled && runtime_restriction(&policy, &current)?.is_none() {
                run_collector(&current, "install")
                    .and_then(|()| register_worker(bridge.inner(), &current))
            } else {
                Ok(())
            };
            return match restore {
                Ok(()) => Err(error.to_string()),
                Err(restore_error) => Err(format!(
                    "plugin rollback failed: {error}; current runtime restore also failed: {restore_error}"
                )),
            };
        }
    };
    // Restoring a background manifest over a foreground one is a permission
    // expansion; project the installer's forced pause instead of restoring the
    // pre-rollback enabled state.
    let permission_expansion = rolled_back
        .manifest
        .permissions
        .contains(&Permission::BackgroundRun)
        && !current
            .manifest
            .permissions
            .contains(&Permission::BackgroundRun);
    if permission_expansion {
        sync_lifecycle(&rolled_back)?;
    } else {
        finish_update_transaction(&rolled_back)?;
    }
    assets
        .publish(&webview_definition(&rolled_back)?)
        .map_err(|error| error.to_string())?;
    if rolled_back.enabled {
        run_collector(&rolled_back, "install")?;
        register_worker(bridge.inner(), &rolled_back)?;
    }
    state.snapshot()
}

#[tauri::command(async)]
pub fn plugin_manager_uninstall(
    webview: Webview,
    state: State<'_, PluginRuntimeState>,
    bridge: State<'_, PluginBridgeState>,
    assets: State<'_, Arc<PluginWebAssets>>,
    plugin_id: String,
    delete_data: bool,
) -> Result<PluginSnapshot, String> {
    require_main(&webview)?;
    let _lifecycle = state.lock_lifecycle()?;
    let manager = state.manager()?;
    let policy = state.policy_state()?;
    let plugin = manager.get(&plugin_id).map_err(|error| error.to_string())?;
    // Mark the uninstall before stopping the runtime. If cleanup is interrupted,
    // the supervisor sees `uninstalling` and refuses to admit a Worker.
    force_lifecycle_recovering(
        &plugin,
        crate::plugin_lifecycle::LifecycleState::Uninstalling,
    )?;
    crate::plugin_webview::close(&webview, &plugin_id).map_err(webview_error)?;
    stop_worker_runtime(bridge.inner(), &plugin)?;
    if let Err(error) = run_collector(&plugin, "remove") {
        let _ = sync_lifecycle(&plugin);
        if plugin.enabled && runtime_restriction(&policy, &plugin)?.is_none() {
            let _ = register_worker(bridge.inner(), &plugin);
        }
        return Err(error);
    }
    if let Err(error) = manager.uninstall(&plugin_id, delete_data) {
        // A failed uninstall may already have removed the state file. Never
        // recreate a lifecycle ticket (or a data directory) for a plugin the
        // installer no longer knows.
        if manager.get(&plugin_id).is_ok() {
            let _ = sync_lifecycle(&plugin);
            if plugin.enabled && runtime_restriction(&policy, &plugin)?.is_none() {
                let _ = run_collector(&plugin, "install");
                let _ = register_worker(bridge.inner(), &plugin);
            }
        }
        return Err(error.to_string());
    }
    assets
        .remove(&plugin_id)
        .map_err(|error| error.to_string())?;
    state.snapshot()
}

pub(crate) fn disable_for_policy(
    webview: &Webview,
    state: &PluginRuntimeState,
    bridge: &PluginBridgeState,
    assets: &PluginWebAssets,
    plugin_id: &str,
) -> Result<(), String> {
    let _lifecycle = state.lock_lifecycle()?;
    let manager = state.manager()?;
    let plugin = manager.get(plugin_id).map_err(|error| error.to_string())?;
    let state_error = manager
        .set_enabled(plugin_id, false)
        .map_err(|error| error.to_string())
        .err();
    let lifecycle_error = force_lifecycle_recovering(
        &plugin,
        crate::plugin_lifecycle::LifecycleState::Incompatible,
    )
    .err();
    let webview_error = crate::plugin_webview::close(webview, plugin_id)
        .map_err(webview_error)
        .err();
    let router_error = bridge.unregister_router(plugin_id).err();
    let worker_error = shutdown_persisted_worker(&plugin).err();
    let collector_error = run_collector(&plugin, "pause").err();
    let asset_error = assets
        .remove(plugin_id)
        .map_err(|error| error.to_string())
        .err();
    match (
        state_error,
        lifecycle_error,
        webview_error,
        router_error,
        worker_error,
        collector_error,
        asset_error,
    ) {
        (None, None, None, None, None, None, None) => Ok(()),
        errors => Err(format!(
            "plugin was disabled by catalog policy with partial cleanup failures: {errors:?}"
        )),
    }
}

#[tauri::command(async)]
pub fn plugin_view_open(
    webview: Webview,
    state: State<'_, PluginRuntimeState>,
    bridge: State<'_, PluginBridgeState>,
    assets: State<'_, Arc<PluginWebAssets>>,
    plugin_id: String,
    bounds: PluginViewBounds,
) -> Result<(), String> {
    require_main(&webview)?;
    let _lifecycle = state.lock_lifecycle()?;
    let plugin = state
        .manager()?
        .get(&plugin_id)
        .map_err(|error| error.to_string())?;
    if let Some(code) = runtime_restriction(&state.policy_state()?, &plugin)? {
        return Err(code.into());
    }
    if !plugin.enabled {
        register_worker(bridge.inner(), &plugin)?;
    }
    let result = crate::plugin_webview::open(
        &webview,
        bridge.inner(),
        assets.inner().as_ref(),
        webview_definition(&plugin)?,
        bounds,
    );
    if result.is_err() && !plugin.enabled {
        let _ = bridge.unregister_router(&plugin_id);
    }
    result.map_err(webview_error)
}

#[tauri::command(async)]
pub fn plugin_view_bounds(
    webview: Webview,
    plugin_id: String,
    bounds: PluginViewBounds,
) -> Result<(), String> {
    require_main(&webview)?;
    crate::plugin_webview::set_bounds(&webview, &plugin_id, bounds).map_err(webview_error)
}

#[tauri::command(async)]
pub fn plugin_view_theme(webview: Webview, plugin_id: String, theme: String) -> Result<(), String> {
    require_main(&webview)?;
    crate::plugin_webview::set_theme(&webview, &plugin_id, &theme).map_err(webview_error)
}

#[tauri::command(async)]
pub fn plugin_view_close(
    webview: Webview,
    state: State<'_, PluginRuntimeState>,
    bridge: State<'_, PluginBridgeState>,
    plugin_id: String,
) -> Result<(), String> {
    require_main(&webview)?;
    crate::plugin_webview::close(&webview, &plugin_id).map_err(webview_error)?;
    let stop_on_demand_worker = match state.manager() {
        Ok(manager) => manager
            .get(&plugin_id)
            .map(|plugin| !plugin.enabled)
            .unwrap_or(true),
        Err(_) => true,
    };
    if stop_on_demand_worker {
        bridge.unregister_router(&plugin_id)?;
    }
    Ok(())
}

// Serialize foreground actions with shutdown. A router cloned just before
// revocation must never restart a worker after pause or uninstall.
struct ForegroundRouter {
    worker: Mutex<Option<WorkerSupervisor>>,
    apps: Vec<String>,
    state: &'static str,
}

impl crate::plugin_bridge::PluginRouter for ForegroundRouter {
    fn invoke(
        &self,
        id: &str,
        command: &str,
        args: serde_json::Value,
        deadline: std::time::Instant,
    ) -> Result<serde_json::Value, String> {
        let guard = self
            .worker
            .lock()
            .map_err(|_| "worker router unavailable")?;
        let worker = guard.as_ref().ok_or("worker router revoked")?;
        let allowed = match command {
            "remotedev.snapshot" => args == serde_json::json!({}),
            "remotedev.launch.now" | "remotedev.schedule.set" | "remotedev.schedule.clear" => {
                (self.state == "enabled"
                    || (self.state == "paused" && command != "remotedev.launch.now"))
                    && args
                        .get("appId")
                        .and_then(|v| v.as_str())
                        .is_some_and(|app| self.apps.iter().any(|a| a == app))
            }
            _ => false,
        };
        if !allowed {
            return Err("plugin command denied".into());
        }
        let payload = serde_json::json!({"state":self.state,"args":args});
        let result =
            crate::plugin_bridge::PluginRouter::invoke(worker, id, command, payload, deadline);
        if self.state != "enabled" {
            worker.shutdown().map_err(|e| e.to_string())?;
        }
        result
    }

    fn shutdown(&self) -> Result<(), String> {
        let mut guard = self
            .worker
            .lock()
            .map_err(|_| "worker router unavailable")?;
        if let Some(worker) = guard.as_ref() {
            worker.shutdown().map_err(|e| e.to_string())?;
        }
        *guard = None;
        Ok(())
    }
}

fn register_worker(bridge: &PluginBridgeState, plugin: &InstalledPlugin) -> Result<(), String> {
    let worker = plugin
        .worker
        .as_deref()
        .ok_or_else(|| format!("{} does not provide a Worker", plugin.id))?;
    let host = std::env::current_exe().map_err(|error| error.to_string())?;
    let definition = WorkerDefinition::new(&plugin.id, worker, host, &plugin.data_directory)
        .map_err(|error| error.to_string())?;
    let supervisor = WorkerSupervisor::new(definition, WorkerLimits::default());
    if !veyrix_plugin_package::valid_launch_scope(
        &plugin.id,
        &plugin.manifest.permissions,
        &plugin.manifest.known_apps,
    ) {
        return Err("invalid application launch scope".into());
    }
    if !plugin.manifest.known_apps.is_empty() {
        let state = if plugin.enabled {
            "enabled"
        } else if plugin.paused_at_unix_ms.is_some() {
            "paused"
        } else {
            "installed_disabled"
        };
        return bridge.register_router(
            &plugin.id,
            Arc::new(ForegroundRouter {
                worker: Mutex::new(Some(supervisor)),
                apps: plugin.manifest.known_apps.clone(),
                state,
            }),
        );
    }
    let supervisor = Arc::new(supervisor);
    if let Err(error) = supervisor.invoke(
        "worker.health",
        serde_json::json!({}),
        std::time::Instant::now() + std::time::Duration::from_secs(8),
    ) {
        let _ = supervisor.shutdown();
        return Err(error.to_string());
    }
    bridge.register_router(&plugin.id, supervisor)
}

fn shutdown_persisted_worker(plugin: &InstalledPlugin) -> Result<(), String> {
    let host = std::env::current_exe().map_err(|error| error.to_string())?;
    shutdown_persisted_worker_at(
        &plugin.id,
        plugin.worker.as_deref(),
        &plugin.data_directory,
        &host,
    )
}

fn stop_worker_runtime(bridge: &PluginBridgeState, plugin: &InstalledPlugin) -> Result<(), String> {
    let memory = bridge.unregister_router(&plugin.id);
    let persisted = shutdown_persisted_worker(plugin);
    match (memory, persisted) {
        (Ok(_), Ok(())) => Ok(()),
        (Err(memory), Ok(())) => Err(format!("memory router shutdown failed: {memory}")),
        (Ok(_), Err(persisted)) => Err(format!("persisted Worker shutdown failed: {persisted}")),
        (Err(memory), Err(persisted)) => Err(format!(
            "memory router shutdown failed: {memory}; persisted Worker shutdown failed: {persisted}"
        )),
    }
}

fn shutdown_persisted_worker_at(
    plugin_id: &str,
    worker: Option<&Path>,
    data_directory: &Path,
    host: &Path,
) -> Result<(), String> {
    let Some(worker) = worker else {
        return Ok(());
    };
    let definition = WorkerDefinition::new(plugin_id, worker, host, data_directory)
        .map_err(|error| error.to_string())?;
    WorkerSupervisor::new(definition, WorkerLimits::default())
        .shutdown()
        .map_err(|error| error.to_string())
}

fn enforce_runtime_restriction(
    manager: &PluginManager,
    bridge: &PluginBridgeState,
    assets: &PluginWebAssets,
    plugin: &InstalledPlugin,
) -> Vec<String> {
    let mut errors = Vec::new();
    if let Err(error) = force_lifecycle(
        plugin,
        crate::plugin_lifecycle::LifecycleState::Incompatible,
    ) {
        errors.push(format!("lifecycle update failed: {error}"));
    }
    if plugin.enabled
        && let Err(error) = manager.set_enabled(&plugin.id, false)
    {
        errors.push(format!("state update failed: {error}"));
    }
    if let Err(error) = bridge.unregister_router(&plugin.id) {
        errors.push(format!("memory router shutdown failed: {error}"));
    }
    if let Err(error) = shutdown_persisted_worker(plugin) {
        errors.push(format!("persisted Worker shutdown failed: {error}"));
    }
    if let Err(error) = run_collector(plugin, "pause") {
        errors.push(format!("Collector stop failed: {error}"));
    }
    if let Err(error) = assets.remove(&plugin.id) {
        errors.push(format!("page removal failed: {error}"));
    }
    errors
}

fn runtime_restriction(
    policy: &RuntimePolicy,
    plugin: &InstalledPlugin,
) -> Result<Option<&'static str>, String> {
    runtime_restriction_from(
        policy,
        plugin.compatibility_restriction,
        &plugin.id,
        &plugin.version,
    )
}

fn runtime_restriction_from(
    policy: &RuntimePolicy,
    compatibility_restriction: Option<&'static str>,
    plugin_id: &str,
    version: &Version,
) -> Result<Option<&'static str>, String> {
    if let Some(restriction) = compatibility_restriction {
        return Ok(Some(restriction));
    }
    policy.restriction(plugin_id, version)
}

fn snapshot_restriction(policy: &RuntimePolicy, plugin: &InstalledPlugin) -> Option<&'static str> {
    snapshot_restriction_from(
        policy,
        plugin.compatibility_restriction,
        &plugin.id,
        &plugin.version,
    )
}

fn snapshot_restriction_from(
    policy: &RuntimePolicy,
    compatibility_restriction: Option<&'static str>,
    plugin_id: &str,
    version: &Version,
) -> Option<&'static str> {
    compatibility_restriction.or_else(|| policy.snapshot_restriction(plugin_id, version))
}

fn webview_definition(plugin: &InstalledPlugin) -> Result<PluginWebviewDefinition, String> {
    PluginWebviewDefinition::new(&plugin.id, &plugin.ui_directory, &plugin.data_directory)
        .map_err(webview_error)
}

fn lifecycle_paths(plugin: &InstalledPlugin) -> crate::plugin_lifecycle::LifecyclePaths {
    crate::plugin_lifecycle::LifecyclePaths::new(&plugin.data_directory)
}

/// Only launch-scope plugins participate in the host-owned lifecycle. Other
/// plugins keep their prior runtime contract and get no extra files.
fn uses_lifecycle(plugin: &InstalledPlugin) -> bool {
    plugin
        .manifest
        .permissions
        .contains(&Permission::AppsLaunchKnown)
}

fn projected_lifecycle(plugin: &InstalledPlugin) -> crate::plugin_lifecycle::LifecycleState {
    crate::plugin_lifecycle::state_from_install(plugin.enabled, plugin.paused_at_unix_ms)
}

/// Project the installer's expectation into the plugin's runtime lifecycle.
/// This is idempotent; repeating the same state does not bump the epoch.
fn sync_lifecycle(plugin: &InstalledPlugin) -> Result<(), String> {
    if !uses_lifecycle(plugin) {
        return Ok(());
    }
    crate::plugin_lifecycle::sync_with_install(
        &lifecycle_paths(plugin),
        &plugin.id,
        projected_lifecycle(plugin),
    )
    .map(|_| ())
}

fn force_lifecycle(
    plugin: &InstalledPlugin,
    state: crate::plugin_lifecycle::LifecycleState,
) -> Result<(), String> {
    if !uses_lifecycle(plugin) {
        return Ok(());
    }
    crate::plugin_lifecycle::sync_with_install(&lifecycle_paths(plugin), &plugin.id, state)
        .map(|_| ())
}

/// Pause and uninstall must not be blocked by a corrupt or newer-schema
/// lifecycle file. Fall back to a path-safe reset of the admission ticket.
fn force_lifecycle_recovering(
    plugin: &InstalledPlugin,
    state: crate::plugin_lifecycle::LifecycleState,
) -> Result<(), String> {
    if !uses_lifecycle(plugin) {
        return Ok(());
    }
    match force_lifecycle(plugin, state) {
        Ok(()) => Ok(()),
        Err(error) => crate::plugin_lifecycle::reset(&lifecycle_paths(plugin), &plugin.id, state)
            .map(|_| ())
            .map_err(|reset| format!("{error}; lifecycle reset failed: {reset}")),
    }
}

/// Stamp an update transaction before the Worker is stopped. A plugin that was
/// enabled or paused is restored to that state after the update commits.
fn begin_update_transaction(plugin: &InstalledPlugin) -> Result<(), String> {
    if !uses_lifecycle(plugin) {
        return Ok(());
    }
    let transaction = format!(
        "{}-{}-{}",
        plugin.id,
        plugin.version,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    );
    crate::plugin_lifecycle::begin_update(&lifecycle_paths(plugin), &plugin.id, &transaction)
        .map(|_| ())
}

fn finish_update_transaction(plugin: &InstalledPlugin) -> Result<(), String> {
    if !uses_lifecycle(plugin) {
        return Ok(());
    }
    crate::plugin_lifecycle::finish_update(
        &lifecycle_paths(plugin),
        &plugin.id,
        projected_lifecycle(plugin),
    )
    .map(|_| ())
}

fn installed_view(
    plugin: &InstalledPlugin,
    policy_restriction: Option<String>,
) -> InstalledPluginView {
    InstalledPluginView {
        id: plugin.id.clone(),
        name: plugin.name.clone(),
        version: plugin.version.to_string(),
        enabled: plugin.enabled,
        paused_at_unix_ms: plugin.paused_at_unix_ms,
        publisher: plugin.manifest.publisher.name.clone(),
        permissions: plugin.manifest.permissions.clone(),
        known_apps: plugin.manifest.known_apps.clone(),
        contributions: plugin
            .manifest
            .contributes
            .iter()
            .map(|contribution| PluginContributionView {
                id: contribution.id.clone(),
                label: contribution.label.clone(),
                page: contribution.page.clone(),
            })
            .collect(),
        has_worker: plugin.worker.is_some(),
        has_collector: plugin.collector.is_some(),
        policy_restriction,
    }
}

fn restore_after_failed_update(
    manager: &PluginManager,
    bridge: &PluginBridgeState,
    assets: &PluginWebAssets,
    policy: &RuntimePolicy,
    previous: Option<&InstalledPlugin>,
    original: &str,
) -> Result<(), String> {
    let Some(previous) = previous else {
        return Ok(());
    };
    let restored = manager
        .get(&previous.id)
        .map_err(|error| format!("{original}; old installation is unavailable: {error}"))?;
    let _ = sync_lifecycle(&restored);
    if let Some(code) = runtime_restriction(policy, &restored)? {
        let errors = enforce_runtime_restriction(manager, bridge, assets, &restored);
        return if errors.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "{original}; restricted old installation could not be stopped ({code}): {errors:?}"
            ))
        };
    }
    assets
        .publish(&webview_definition(&restored)?)
        .map_err(|error| format!("{original}; asset restore failed: {error}"))?;
    if restored.enabled {
        run_collector(&restored, "install")
            .and_then(|()| register_worker(bridge, &restored))
            .map_err(|error| format!("{original}; service restore failed: {error}"))?;
    }
    Ok(())
}

fn rollback_failed_install(
    manager: &PluginManager,
    bridge: &PluginBridgeState,
    assets: &PluginWebAssets,
    policy: &RuntimePolicy,
    previous: Option<&InstalledPlugin>,
    plugin_id: &str,
    original: &str,
) -> Result<(), String> {
    match previous {
        Some(previous) => {
            if let Some(code) = runtime_restriction(policy, previous)? {
                let errors = enforce_runtime_restriction(manager, bridge, assets, previous);
                return if !errors.is_empty() {
                    Err(format!(
                        "{original}; restricted previous installation could not be stopped ({code}): {errors:?}"
                    ))
                } else {
                    Err(format!(
                        "{original}; rollback target is restricted by {code}"
                    ))
                };
            }
            let rolled_back = manager
                .rollback(&previous.id)
                .map_err(|error| format!("{original}; rollback failed: {error}"))?;
            let _ = sync_lifecycle(&rolled_back);
            assets
                .publish(&webview_definition(&rolled_back)?)
                .map_err(|error| format!("{original}; asset restore failed: {error}"))?;
            if rolled_back.enabled {
                run_collector(&rolled_back, "install")
                    .and_then(|()| register_worker(bridge, &rolled_back))
                    .map_err(|error| format!("{original}; runtime restore failed: {error}"))?;
            }
        }
        None => manager
            .uninstall(plugin_id, false)
            .map_err(|error| format!("{original}; first-install cleanup failed: {error}"))?,
    }
    Ok(())
}

fn read_verified_package(
    path: &Path,
    trust_keys: &[TrustKey<'_>],
) -> Result<(Vec<u8>, veyrix_plugin_package::Manifest), String> {
    if trust_keys.is_empty() {
        return Err("no trusted official plugin signing key is configured".into());
    }
    if path
        .extension()
        .and_then(OsStr::to_str)
        .is_none_or(|value| !value.eq_ignore_ascii_case("vxp"))
    {
        return Err("plugin package must use the .vxp extension".into());
    }
    let metadata = fs::metadata(path).map_err(|error| error.to_string())?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_ARCHIVE_BYTES as u64 {
        return Err("plugin package is invalid or too large".into());
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    fs::File::open(path)
        .map_err(|error| error.to_string())?
        .take(MAX_ARCHIVE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() > MAX_ARCHIVE_BYTES {
        return Err("plugin package exceeds the archive limit".into());
    }
    let verified =
        VerifiedPackage::verify(&bytes, trust_keys).map_err(|error| error.to_string())?;
    Ok((bytes, verified.manifest().clone()))
}

fn run_collector(plugin: &InstalledPlugin, action: &str) -> Result<(), String> {
    let Some(collector) = plugin.collector.as_deref() else {
        return Ok(());
    };
    if !matches!(action, "install" | "pause" | "resume" | "remove") {
        return Err("unknown Collector action".into());
    }
    run_elevated(collector, action)
}

fn run_elevated(executable: &Path, argument: &str) -> Result<(), String> {
    let executable = executable
        .to_str()
        .ok_or_else(|| "Collector path is not Unicode".to_string())?;
    let directory = Path::new(executable)
        .parent()
        .and_then(Path::to_str)
        .ok_or_else(|| "Collector directory is invalid".to_string())?;
    let exe = wide(executable);
    let verb = wide("runas");
    let parameters = wide(argument);
    let directory = wide(directory);
    // Every pointer stays valid until ShellExecuteExW has opened the process.
    unsafe {
        let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
        info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_NOCLOSEPROCESS;
        info.lpFile = exe.as_ptr();
        info.lpVerb = verb.as_ptr();
        info.lpParameters = parameters.as_ptr();
        info.lpDirectory = directory.as_ptr();
        if ShellExecuteExW(&mut info) == 0 {
            return Err(io::Error::last_os_error().to_string());
        }
        let wait = WaitForSingleObject(info.hProcess, COLLECTOR_TIMEOUT.as_millis() as u32);
        let mut code = 1;
        let read = wait == WAIT_OBJECT_0 && GetExitCodeProcess(info.hProcess, &mut code) != 0;
        CloseHandle(info.hProcess);
        if wait == WAIT_TIMEOUT {
            return Err("Collector operation timed out".into());
        }
        if !read || code != 0 {
            return Err(format!("Collector operation failed with exit code {code}"));
        }
    }
    Ok(())
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}

fn require_main(webview: &Webview) -> Result<(), String> {
    require_main_label(webview.label())
}

fn require_main_label(label: &str) -> Result<(), String> {
    (label == "main")
        .then_some(())
        .ok_or_else(|| "plugin administration is only available from the main window".into())
}

fn webview_error(error: PluginWebviewError) -> String {
    error.to_string()
}

pub(crate) fn host_context() -> HostContext {
    HostContext {
        version: Version::parse(env!("CARGO_PKG_VERSION")).expect("package version is valid"),
        protocol: PROTOCOL_VERSION,
        architecture: Architecture::X86_64,
    }
}

pub(crate) fn check_catalog_schema(catalog: &VerifiedCatalog) -> Result<(), String> {
    let expected = if cfg!(feature = "plugin-catalog-v2") {
        2
    } else {
        1
    };
    if catalog.schema_version() != expected {
        return Err("plugin_catalog_wrong_schema".into());
    }
    Ok(())
}

fn legacy_floor() -> Result<Option<CatalogSecurityFloor>, String> {
    if !cfg!(feature = "plugin-catalog-v2") {
        return Ok(None);
    }
    let floor =
        load_catalog_security_floor_at(&legacy_cache_root()?.join(CATALOG_SECURITY_FLOOR_FILE))?;
    if floor.is_none() && catalog_initialized_at(&local_plugin_root()?.join(LEGACY_MARKER))? {
        return Err("plugin_catalog_missing_legacy_floor".into());
    }
    Ok(floor)
}

pub(crate) fn require_legacy_restrictions(policy: &mut PolicySnapshot) -> Result<(), String> {
    if let Some(floor) = legacy_floor()? {
        inherit_restrictions(policy, &floor)?;
    }
    Ok(())
}

fn inherit_restrictions(
    policy: &mut PolicySnapshot,
    floor: &CatalogSecurityFloor,
) -> Result<(), String> {
    for old in &floor.plugins {
        if let Some(current) = policy.plugins.iter().find(|p| p.id == old.id)
            && (current
                .minimum_version
                .cmp_precedence(&old.minimum_version)
                .is_lt()
                || old.blocked_versions.iter().any(|v| {
                    !current.blocked_versions.contains(v)
                        && !v.cmp_precedence(&current.minimum_version).is_lt()
                }))
        {
            return Err("plugin_catalog_weaker_legacy_policy".into());
        }
    }
    floor.merge_policy(policy);
    Ok(())
}

fn load_cached_policy(trust_keys: &[OwnedTrustKey]) -> Result<Option<PolicySnapshot>, String> {
    let plugin_root = local_plugin_root()?;
    let cache_root = local_plugin_cache_root()?;
    let store = PluginCatalogStore::open(&cache_root)
        .map_err(|error| format!("plugin catalog cache is unavailable: {error}"))?;
    let Some(cached) = store
        .load(CatalogChannel::Stable)
        .map_err(|error| format!("plugin catalog cache is corrupt: {error}"))?
    else {
        require_first_run_without_cached_policy(
            &plugin_root.join(CATALOG_INITIALIZED_FILE),
            &cache_root.join(CATALOG_SECURITY_FLOOR_FILE),
        )?;
        if legacy_floor()?.is_some() {
            return Err("plugin_catalog_v2_refresh_required".into());
        }
        return Ok(None);
    };
    let keys = trust_keys
        .iter()
        .map(|key| TrustKey {
            id: &key.id,
            coordinates: key.coordinates,
        })
        .collect::<Vec<_>>();
    let (_verified, policy) = verify_cached_catalog(&cached, &keys)
        .map_err(|error| format!("plugin catalog cache failed verification: {error}"))?;
    Ok(Some(policy))
}

fn runtime_policy_from_cache_result(
    result: Result<Option<PolicySnapshot>, String>,
) -> (RuntimePolicy, Option<String>) {
    match result {
        Ok(Some(policy)) => (RuntimePolicy::Trusted(policy), None),
        Ok(None) => (RuntimePolicy::None, None),
        Err(error) => (RuntimePolicy::Unavailable(error.clone()), Some(error)),
    }
}

fn require_first_run_without_cached_policy(
    marker_path: &Path,
    floor_path: &Path,
) -> Result<(), String> {
    if load_catalog_security_floor_at(floor_path)?.is_some() || catalog_initialized_at(marker_path)?
    {
        return Err(
            "plugin_catalog_recovery_baseline_required: installed catalog cache is missing after prior initialization or a security floor exists"
                .into(),
        );
    }
    Ok(())
}

pub(crate) fn verify_cached_catalog(
    cached: &CachedCatalog,
    keys: &[TrustKey<'_>],
) -> Result<(VerifiedCatalog, PolicySnapshot), String> {
    let verified = VerifiedCatalog::open_detached(
        cached.catalog_json(),
        cached.catalog_signature(),
        keys,
        Some(cached.checkpoint()),
        CatalogChannel::Stable,
        unix_seconds(),
    )
    .map_err(|error| error.code().to_string())?;
    check_catalog_schema(&verified)?;
    validate_policy_snapshot(cached.policy(), verified.plugins())?;
    let floor = load_catalog_security_floor()?;
    if floor.is_none() && catalog_cache_was_initialized()? {
        return Err(
            "plugin_catalog_recovery_baseline_required: security floor is missing after prior catalog initialization"
                .into(),
        );
    }
    validate_catalog_sequence(
        cached.checkpoint(),
        floor.as_ref().map(|floor| &floor.checkpoint),
    )?;
    let mut effective_policy = cached.policy().clone();
    if let Some(floor) = &floor {
        let signed_ids = verified
            .plugins()
            .iter()
            .map(|plugin| plugin.id.clone())
            .collect::<std::collections::HashSet<_>>();
        merge_historical_policy(&mut effective_policy, &signed_ids, floor);
    }
    require_legacy_restrictions(&mut effective_policy)?;
    record_catalog_security_floor(cached.checkpoint(), &effective_policy.plugins)?;
    mark_catalog_initialized()?;
    Ok((verified, effective_policy))
}

fn merge_historical_policy(
    policy: &mut PolicySnapshot,
    signed_ids: &std::collections::HashSet<String>,
    floor: &CatalogSecurityFloor,
) {
    for floor_plugin in &floor.plugins {
        if signed_ids.contains(&floor_plugin.id) {
            continue;
        }
        match policy
            .plugins
            .iter_mut()
            .find(|plugin| plugin.id == floor_plugin.id)
        {
            Some(cached_plugin) => *cached_plugin = floor_plugin.clone(),
            None => policy.plugins.push(floor_plugin.clone()),
        }
    }
}

pub(crate) fn validate_policy_snapshot(
    policy: &PolicySnapshot,
    plugins: &[PluginEntry],
) -> Result<(), String> {
    let expected = plugins
        .iter()
        .map(|plugin| PolicyPlugin {
            id: plugin.id.clone(),
            minimum_version: plugin.minimum_version.clone(),
            blocked_versions: plugin.blocked_versions.clone(),
            releases: plugin
                .releases
                .iter()
                .map(|release| PolicyRelease {
                    version: release.version.clone(),
                    availability: release.availability,
                })
                .collect(),
        })
        .collect::<Vec<_>>();
    validate_policy_entries(policy, &expected)
}

fn validate_policy_entries(
    policy: &PolicySnapshot,
    expected: &[PolicyPlugin],
) -> Result<(), String> {
    for expected_plugin in expected {
        let Some(actual) = policy
            .plugins
            .iter()
            .find(|plugin| plugin.id == expected_plugin.id)
        else {
            return Err(format!(
                "catalog_policy_plugin_missing: {}",
                expected_plugin.id
            ));
        };
        if actual != expected_plugin {
            return Err(format!(
                "catalog_policy_snapshot_mismatch: {}",
                expected_plugin.id
            ));
        }
    }
    Ok(())
}

fn validate_catalog_sequence(
    checkpoint: &CatalogCheckpoint,
    floor: Option<&CatalogCheckpoint>,
) -> Result<(), String> {
    let Some(floor) = floor else {
        return Ok(());
    };
    if checkpoint.sequence < floor.sequence {
        return Err("plugin_catalog_replay".into());
    }
    if checkpoint.sequence == floor.sequence && checkpoint.payload_digest != floor.payload_digest {
        return Err("plugin_catalog_sequence_conflict".into());
    }
    Ok(())
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CatalogSecurityFloorDocument {
    schema_version: u16,
    channel: CatalogChannel,
    sequence: u64,
    payload_sha256: String,
    plugins: Vec<PolicyPlugin>,
}

pub(crate) fn load_catalog_security_floor() -> Result<Option<CatalogSecurityFloor>, String> {
    load_catalog_security_floor_at(&local_plugin_cache_root()?.join(CATALOG_SECURITY_FLOOR_FILE))
}

fn load_catalog_security_floor_at(path: &Path) -> Result<Option<CatalogSecurityFloor>, String> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(format!(
                "plugin_catalog_security_floor_unavailable: {error}"
            ));
        }
    };
    if !metadata.file_type().is_file() || metadata.len() > MAX_CATALOG_SECURITY_FLOOR_BYTES {
        return Err("plugin_catalog_security_floor_corrupt".into());
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    fs::File::open(path)
        .and_then(|file| {
            file.take(MAX_CATALOG_SECURITY_FLOOR_BYTES + 1)
                .read_to_end(&mut bytes)
        })
        .map_err(|error| format!("plugin_catalog_security_floor_unavailable: {error}"))?;
    if bytes.len() as u64 > MAX_CATALOG_SECURITY_FLOOR_BYTES {
        return Err("plugin_catalog_security_floor_corrupt".into());
    }
    let document: CatalogSecurityFloorDocument =
        serde_json::from_slice(&bytes).map_err(|_| "plugin_catalog_security_floor_corrupt")?;
    if document.schema_version != CATALOG_SECURITY_FLOOR_SCHEMA_VERSION
        || document.channel != CatalogChannel::Stable
        || document.sequence == 0
    {
        return Err("plugin_catalog_security_floor_corrupt".into());
    }
    validate_security_floor_plugins(&document.plugins)?;
    let payload_digest = decode_hex::<32>(&document.payload_sha256)
        .ok_or_else(|| "plugin_catalog_security_floor_corrupt".to_string())?;
    Ok(Some(CatalogSecurityFloor {
        checkpoint: CatalogCheckpoint {
            channel: document.channel,
            sequence: document.sequence,
            payload_digest,
        },
        plugins: document.plugins,
    }))
}

fn validate_security_floor_plugins(plugins: &[PolicyPlugin]) -> Result<(), String> {
    use std::collections::HashSet;

    if plugins.len() > veyrix_plugin_catalog::MAX_CATALOG_PLUGINS {
        return Err("plugin_catalog_security_floor_corrupt".into());
    }
    let mut plugin_ids = HashSet::new();
    for plugin in plugins {
        if plugin.id.is_empty()
            || plugin.id.len() > 128
            || !plugin_ids.insert(plugin.id.as_str())
            || !plugin.minimum_version.build.is_empty()
            || plugin.blocked_versions.len()
                > veyrix_plugin_catalog::MAX_BLOCKED_VERSIONS_PER_PLUGIN
            || plugin.releases.len() > veyrix_plugin_catalog::MAX_RELEASES_PER_PLUGIN
        {
            return Err("plugin_catalog_security_floor_corrupt".into());
        }
        let mut blocked = HashSet::new();
        if plugin
            .blocked_versions
            .iter()
            .any(|version| !version.build.is_empty() || !blocked.insert(version))
        {
            return Err("plugin_catalog_security_floor_corrupt".into());
        }
        let mut releases = HashSet::new();
        if plugin
            .releases
            .iter()
            .any(|release| !release.version.build.is_empty() || !releases.insert(&release.version))
        {
            return Err("plugin_catalog_security_floor_corrupt".into());
        }
    }
    Ok(())
}

pub(crate) fn record_catalog_security_floor(
    checkpoint: &CatalogCheckpoint,
    plugins: &[PolicyPlugin],
) -> Result<(), String> {
    let path = local_plugin_cache_root()?.join(CATALOG_SECURITY_FLOOR_FILE);
    record_catalog_security_floor_at(&path, checkpoint, plugins)
}

fn record_catalog_security_floor_at(
    path: &Path,
    checkpoint: &CatalogCheckpoint,
    plugins: &[PolicyPlugin],
) -> Result<(), String> {
    let existing = load_catalog_security_floor_at(path)?;
    validate_catalog_sequence(
        checkpoint,
        existing.as_ref().map(|existing| &existing.checkpoint),
    )?;
    let mut merged_plugins = plugins.to_vec();
    if let Some(existing) = &existing {
        let current_ids = merged_plugins
            .iter()
            .map(|plugin| plugin.id.clone())
            .collect::<std::collections::HashSet<String>>();
        merged_plugins.extend(
            existing
                .plugins
                .iter()
                .filter(|plugin| !current_ids.contains(&plugin.id))
                .cloned(),
        );
    }
    validate_security_floor_plugins(&merged_plugins)?;
    let unchanged = existing.as_ref().is_some_and(|existing| {
        existing.checkpoint == *checkpoint && existing.plugins == merged_plugins
    });
    if unchanged {
        return Ok(());
    }
    let document = CatalogSecurityFloorDocument {
        schema_version: CATALOG_SECURITY_FLOOR_SCHEMA_VERSION,
        channel: CatalogChannel::Stable,
        sequence: checkpoint.sequence,
        payload_sha256: encode_sha256(&checkpoint.payload_digest),
        plugins: merged_plugins,
    };
    let bytes = serde_json::to_vec(&document)
        .map_err(|error| format!("plugin_catalog_security_floor_write_failed: {error}"))?;
    if let Some(directory) = path.parent() {
        fs::create_dir_all(directory)
            .map_err(|error| format!("plugin_catalog_security_floor_write_failed: {error}"))?;
    }
    let mut file = fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(path)
        .map_err(|error| format!("plugin_catalog_security_floor_write_failed: {error}"))?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| format!("plugin_catalog_security_floor_write_failed: {error}"))
}

fn encode_sha256(digest: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(64);
    for byte in digest {
        encoded.push(HEX[(byte >> 4) as usize] as char);
        encoded.push(HEX[(byte & 0x0f) as usize] as char);
    }
    encoded
}

pub(crate) fn catalog_cache_was_initialized() -> Result<bool, String> {
    catalog_initialized_at(&local_plugin_root()?.join(CATALOG_INITIALIZED_FILE))
}

fn catalog_initialized_at(path: &Path) -> Result<bool, String> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(format!("plugin_catalog_marker_unavailable: {error}")),
    };
    if !metadata.file_type().is_file() || metadata.len() != 1 {
        return Err("plugin_catalog_marker_corrupt".into());
    }
    let mut bytes = [0u8; 2];
    let count = fs::File::open(path)
        .and_then(|mut file| file.read(&mut bytes))
        .map_err(|error| format!("plugin_catalog_marker_unavailable: {error}"))?;
    if count != 1 || bytes[0] != b'1' {
        return Err("plugin_catalog_marker_corrupt".into());
    }
    Ok(true)
}

pub(crate) fn mark_catalog_initialized() -> Result<(), String> {
    let path = local_plugin_root()?.join(CATALOG_INITIALIZED_FILE);
    if let Some(directory) = path.parent() {
        fs::create_dir_all(directory)
            .map_err(|error| format!("plugin_catalog_marker_write_failed: {error}"))?;
    }
    let mut file = fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(path)
        .map_err(|error| format!("plugin_catalog_marker_write_failed: {error}"))?;
    file.write_all(b"1")
        .and_then(|()| file.sync_all())
        .map_err(|error| format!("plugin_catalog_marker_write_failed: {error}"))
}

fn policy_unavailable_error(error: &str) -> String {
    format!("catalog_policy_unavailable: {error}")
}

pub(crate) fn policy_restriction(
    policy: Option<&PolicySnapshot>,
    plugin_id: &str,
    version: &Version,
) -> Option<&'static str> {
    let plugin = policy?
        .plugins
        .iter()
        .find(|plugin| plugin.id == plugin_id)?;
    if plugin.blocked_versions.contains(version) {
        return Some("plugin_version_blocked");
    }
    if version.cmp_precedence(&plugin.minimum_version).is_lt() {
        return Some("plugin_version_below_minimum");
    }
    None
}

pub(crate) fn unix_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

fn local_plugin_root() -> Result<PathBuf, String> {
    #[cfg(debug_assertions)]
    if let Some(root) = std::env::var_os("VEYRIX_PLUGIN_USER_ROOT") {
        return Ok(PathBuf::from(root));
    }
    let root = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .ok_or_else(|| "LOCALAPPDATA is unavailable".to_string())?
        .join("Veyrix")
        .join("Plugins");
    Ok(root)
}

pub(crate) fn local_plugin_cache_root() -> Result<PathBuf, String> {
    let root = legacy_cache_root()?;
    Ok(if cfg!(feature = "plugin-catalog-v2") {
        root.join("v2")
    } else {
        root
    })
}

fn legacy_cache_root() -> Result<PathBuf, String> {
    #[cfg(debug_assertions)]
    if let Some(root) = std::env::var_os("VEYRIX_PLUGIN_CACHE_ROOT") {
        return Ok(PathBuf::from(root));
    }
    let root = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .ok_or_else(|| "LOCALAPPDATA is unavailable".to_string())?
        .join("Veyrix")
        .join("Cache")
        .join("Plugins");
    Ok(root)
}

fn load_trust_keys() -> Vec<OwnedTrustKey> {
    let Some((id, coordinates)) = configured_trust_key() else {
        return Vec::new();
    };
    let Some(coordinates) = decode_hex::<64>(&coordinates) else {
        eprintln!("Veyrix plugin trust key coordinates are invalid");
        return Vec::new();
    };
    vec![OwnedTrustKey { id, coordinates }]
}

const OFFICIAL_TRUST_KEY_ID: &str = "official-v1";
const OFFICIAL_TRUST_KEY_COORDINATES: &str = "82c7e14122022def35b0fde2a13e90e9f9c5a66fc266ef539c506250da8429b1260ea8599e7c99450b7ecfa7adbf1d694843022ac0ce0f229ec3300df6a2d1f9";

#[allow(clippy::option_zip_none)]
fn configured_trust_key() -> Option<(String, String)> {
    #[cfg(debug_assertions)]
    {
        if let (Ok(id), Ok(coordinates)) = (
            std::env::var("VEYRIX_PLUGIN_TRUST_KEY_ID"),
            std::env::var("VEYRIX_PLUGIN_TRUST_KEY_COORDINATES"),
        ) {
            return Some((id, coordinates));
        }
    }
    if let Some((id, coordinates)) = option_env!("VEYRIX_PLUGIN_TRUST_KEY_ID")
        .zip(option_env!("VEYRIX_PLUGIN_TRUST_KEY_COORDINATES"))
    {
        return Some((id.to_owned(), coordinates.to_owned()));
    }
    Some((
        OFFICIAL_TRUST_KEY_ID.to_owned(),
        OFFICIAL_TRUST_KEY_COORDINATES.to_owned(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin_host::{RuntimeState, StateStore, observed_process_for_test};
    use std::{
        os::windows::process::CommandExt,
        process::{Child, Command, Stdio},
        sync::atomic::{AtomicU64, Ordering},
    };
    use veyrix_plugin_ipc::PluginPipeName;
    use veyrix_plugin_package::{
        Compatibility, DataContract, Entrypoints, OperatingSystem, Platform, Publisher, Runtime,
        RuntimeMode,
    };
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    struct TestDirectory {
        path: PathBuf,
    }

    impl TestDirectory {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "veyrix-plugin-manager-{}-{}",
                std::process::id(),
                TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    struct TestChild(Option<Child>);

    impl Drop for TestChild {
        fn drop(&mut self) {
            if let Some(child) = &mut self.0 {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    fn expected_policy_plugin() -> PolicyPlugin {
        PolicyPlugin {
            id: "official.traffic-monitor".into(),
            minimum_version: Version::parse("1.1.0").unwrap(),
            blocked_versions: vec![Version::parse("1.2.0").unwrap()],
            releases: vec![
                PolicyRelease {
                    version: Version::parse("1.1.0").unwrap(),
                    availability: veyrix_plugin_catalog::Availability::Available,
                },
                PolicyRelease {
                    version: Version::parse("1.2.0").unwrap(),
                    availability: veyrix_plugin_catalog::Availability::Delisted,
                },
            ],
        }
    }

    fn policy_with(plugins: Vec<PolicyPlugin>) -> PolicySnapshot {
        PolicySnapshot {
            schema_version: 1,
            channel: CatalogChannel::Stable,
            sequence: 7,
            catalog_payload_digest: [3; 32],
            plugins,
        }
    }

    fn install_fixture(root: &Path, worker_image: &Path) -> Manifest {
        let plugin_root = root.join("official.traffic-monitor");
        let program = plugin_root.join("versions").join("1.0.0");
        let ui = program.join("ui");
        let bin = program.join("bin");
        fs::create_dir_all(&ui).unwrap();
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(plugin_root.join("data")).unwrap();
        fs::create_dir_all(plugin_root.join("config")).unwrap();
        fs::write(
            ui.join("index.html"),
            b"<!doctype html><title>fixture</title>",
        )
        .unwrap();
        fs::copy(worker_image, bin.join("worker.exe")).unwrap();
        let manifest = Manifest {
            schema_version: 1,
            id: "official.traffic-monitor".into(),
            version: Version::parse("1.0.0").unwrap(),
            publisher: Publisher {
                id: "official.veyrix".into(),
                name: "Veyrix".into(),
                key_id: "test-key".into(),
            },
            compatibility: Compatibility {
                min_host: Version::parse("0.1.0").unwrap(),
                max_host_exclusive: Version::parse("1.0.0").unwrap(),
                min_protocol: 1,
                max_protocol: 1,
                platforms: vec![Platform {
                    os: OperatingSystem::Windows,
                    architecture: Architecture::X86_64,
                }],
            },
            entrypoints: Entrypoints {
                ui: "ui/index.html".into(),
                worker: Some("bin/worker.exe".into()),
                collector: None,
            },
            runtime: Runtime {
                mode: RuntimeMode::Background,
                start_at_login: true,
                idle_timeout_seconds: None,
            },
            known_apps: vec![],
            permissions: vec![],
            contributes: vec![],
            files: vec![],
            data: DataContract {
                format: 1,
                migrations: vec![],
            },
        };
        let state = serde_json::json!({
            "schema": 1,
            "manifest": manifest.clone(),
            "activeVersion": "1.0.0",
            "enabled": true,
            "pausedAtUnixMs": null,
            "installedAtUnixMs": 1,
            "updatedAtUnixMs": 1,
            "previousVersion": null,
            "previousManifest": null,
        });
        fs::write(
            plugin_root.join("state.json"),
            serde_json::to_vec_pretty(&state).unwrap(),
        )
        .unwrap();
        manifest
    }

    #[test]
    fn local_root_matches_the_plugin_platform_contract() {
        let previous = std::env::var_os("LOCALAPPDATA");
        unsafe {
            std::env::set_var("LOCALAPPDATA", r"C:\Users\test\AppData\Local");
        }
        assert_eq!(
            local_plugin_root().unwrap(),
            PathBuf::from(r"C:\Users\test\AppData\Local\Veyrix\Plugins")
        );
        unsafe {
            match previous {
                Some(value) => std::env::set_var("LOCALAPPDATA", value),
                None => std::env::remove_var("LOCALAPPDATA"),
            }
        }
    }

    #[test]
    fn launch_permission_requires_explicit_enable_after_install() {
        let launch = Permission::AppsLaunchKnown;
        assert!(!enable_on_install(true, &[launch]));
        assert!(!enable_on_install(
            true,
            &[launch, Permission::BackgroundRun]
        ));
        assert!(enable_on_install(true, &[Permission::BackgroundRun]));
        assert!(!enable_on_install(false, &[Permission::BackgroundRun]));
    }

    #[test]
    fn package_path_requires_vxp_before_any_io() {
        assert!(read_verified_package(Path::new("plugin.zip"), &[]).is_err());
    }

    #[test]
    fn only_the_main_window_can_administer_plugins() {
        assert!(require_main_label("main").is_ok());
        assert!(require_main_label("plugin-official-traffic-monitor").is_err());
    }

    #[test]
    fn v2_migration_cannot_drop_legacy_blocks_or_lower_minimum() {
        let old = expected_policy_plugin();
        let floor = CatalogSecurityFloor::new(
            CatalogCheckpoint {
                channel: CatalogChannel::Stable,
                sequence: 99,
                payload_digest: [1; 32],
            },
            vec![old.clone()],
        );
        let mut policy = policy_with(vec![]);
        inherit_restrictions(&mut policy, &floor).unwrap();
        assert_eq!(policy.plugins.as_slice(), std::slice::from_ref(&old));
        assert_eq!(policy.sequence, 7);
        policy.plugins[0].blocked_versions.clear();
        assert!(inherit_restrictions(&mut policy, &floor).is_err());
        policy.plugins[0] = old;
        policy.plugins[0].minimum_version = Version::parse("1.0.0").unwrap();
        assert!(inherit_restrictions(&mut policy, &floor).is_err());
    }

    #[test]
    fn cached_policy_must_match_signed_minimum_blocked_and_availability() {
        let expected = vec![expected_policy_plugin()];
        let policy = policy_with(expected.clone());
        assert!(validate_policy_entries(&policy, &expected).is_ok());

        let mut blocked_changed = policy.clone();
        blocked_changed.plugins[0].blocked_versions.clear();
        assert!(
            validate_policy_entries(&blocked_changed, &expected)
                .unwrap_err()
                .contains("catalog_policy_snapshot_mismatch")
        );

        let mut minimum_changed = policy.clone();
        minimum_changed.plugins[0].minimum_version = Version::parse("1.0.0").unwrap();
        assert!(
            validate_policy_entries(&minimum_changed, &expected)
                .unwrap_err()
                .contains("catalog_policy_snapshot_mismatch")
        );

        let mut availability_changed = policy;
        availability_changed.plugins[0].releases[1].availability =
            veyrix_plugin_catalog::Availability::Available;
        assert!(
            validate_policy_entries(&availability_changed, &expected)
                .unwrap_err()
                .contains("catalog_policy_snapshot_mismatch")
        );
    }

    #[test]
    fn cached_policy_may_retain_history_but_cannot_omit_a_signed_plugin() {
        let expected = vec![expected_policy_plugin()];
        let mut historical = expected_policy_plugin();
        historical.id = "removed.plugin".into();
        let policy = policy_with(vec![expected[0].clone(), historical.clone()]);
        assert!(validate_policy_entries(&policy, &expected).is_ok());

        let missing = policy_with(vec![historical]);
        assert!(
            validate_policy_entries(&missing, &expected)
                .unwrap_err()
                .contains("catalog_policy_plugin_missing")
        );
    }

    #[test]
    fn unavailable_runtime_policy_fails_closed_but_remains_visible() {
        let policy = RuntimePolicy::Unavailable("snapshot mismatch".into());
        let version = Version::parse("1.0.0").unwrap();
        assert_eq!(
            policy.restriction("demo.plugin", &version).unwrap_err(),
            "catalog_policy_unavailable: snapshot mismatch"
        );
        assert_eq!(
            policy.snapshot_restriction("demo.plugin", &version),
            Some("catalog_policy_unavailable")
        );
    }

    #[test]
    fn persistent_catalog_security_floor_rejects_replay_and_conflicts() {
        let directory = TestDirectory::new();
        let path = directory.path.join(CATALOG_SECURITY_FLOOR_FILE);
        let current = CatalogCheckpoint {
            channel: CatalogChannel::Stable,
            sequence: 7,
            payload_digest: [7; 32],
        };
        let plugins = vec![expected_policy_plugin()];
        record_catalog_security_floor_at(&path, &current, &plugins).unwrap();
        let stored = load_catalog_security_floor_at(&path).unwrap().unwrap();
        assert_eq!(stored.checkpoint(), &current);
        assert_eq!(stored.plugins, plugins);
        record_catalog_security_floor_at(&path, &current, &[]).unwrap();
        assert_eq!(
            load_catalog_security_floor_at(&path)
                .unwrap()
                .unwrap()
                .plugins,
            plugins
        );

        let replay = CatalogCheckpoint {
            channel: CatalogChannel::Stable,
            sequence: 6,
            payload_digest: [6; 32],
        };
        assert_eq!(
            record_catalog_security_floor_at(&path, &replay, &[]).unwrap_err(),
            "plugin_catalog_replay"
        );

        let conflict = CatalogCheckpoint {
            channel: CatalogChannel::Stable,
            sequence: 7,
            payload_digest: [8; 32],
        };
        assert_eq!(
            record_catalog_security_floor_at(&path, &conflict, &[]).unwrap_err(),
            "plugin_catalog_sequence_conflict"
        );
    }

    #[test]
    fn catalog_initialization_marker_distinguishes_first_run_from_lost_cache() {
        let directory = TestDirectory::new();
        let path = directory.path.join(CATALOG_INITIALIZED_FILE);
        assert!(!catalog_initialized_at(&path).unwrap());
        fs::write(&path, b"1").unwrap();
        assert!(catalog_initialized_at(&path).unwrap());
        fs::write(&path, b"0").unwrap();
        assert_eq!(
            catalog_initialized_at(&path).unwrap_err(),
            "plugin_catalog_marker_corrupt"
        );
    }

    #[test]
    fn initialized_catalog_without_cache_fails_closed_on_startup() {
        let directory = TestDirectory::new();
        let marker = directory.path.join(CATALOG_INITIALIZED_FILE);
        let floor = directory.path.join(CATALOG_SECURITY_FLOOR_FILE);
        assert!(require_first_run_without_cached_policy(&marker, &floor).is_ok());
        assert!(matches!(
            runtime_policy_from_cache_result(Ok(None)).0,
            RuntimePolicy::None
        ));

        fs::write(&marker, b"1").unwrap();
        let missing_cache = require_first_run_without_cached_policy(&marker, &floor)
            .map(|()| None::<PolicySnapshot>);
        assert!(
            missing_cache
                .as_ref()
                .unwrap_err()
                .contains("recovery_baseline_required")
        );
        let (policy, startup_error) = runtime_policy_from_cache_result(missing_cache);
        assert!(matches!(policy, RuntimePolicy::Unavailable(_)));
        assert!(startup_error.is_some_and(|error| error.contains("cache is missing")));

        fs::remove_file(&marker).unwrap();
        record_catalog_security_floor_at(
            &floor,
            &CatalogCheckpoint {
                channel: CatalogChannel::Stable,
                sequence: 7,
                payload_digest: [7; 32],
            },
            &[],
        )
        .unwrap();
        assert!(
            require_first_run_without_cached_policy(&marker, &floor)
                .unwrap_err()
                .contains("security floor exists")
        );
        fs::write(&floor, b"{").unwrap();
        assert!(
            require_first_run_without_cached_policy(&marker, &floor)
                .unwrap_err()
                .contains("security_floor_corrupt")
        );
    }

    #[test]
    fn compatibility_restriction_blocks_runtime_before_catalog_policy_lookup() {
        let version = Version::parse("1.0.0").unwrap();
        assert_eq!(
            runtime_restriction_from(
                &RuntimePolicy::Unavailable("policy failed".into()),
                Some("plugin_host_too_new"),
                "official.traffic-monitor",
                &version,
            )
            .unwrap(),
            Some("plugin_host_too_new")
        );
        assert_eq!(
            snapshot_restriction_from(
                &RuntimePolicy::Unavailable("policy failed".into()),
                Some("plugin_protocol_incompatible"),
                "official.traffic-monitor",
                &version,
            ),
            Some("plugin_protocol_incompatible")
        );
        assert_eq!(
            runtime_restriction_from(
                &RuntimePolicy::Unavailable("policy failed".into()),
                None,
                "official.traffic-monitor",
                &version,
            )
            .unwrap_err(),
            "catalog_policy_unavailable: policy failed"
        );
    }

    #[test]
    fn startup_shutdowns_a_persisted_worker_without_a_memory_router() {
        let directory = TestDirectory::new();
        let system_root = std::env::var_os("SystemRoot").expect("Windows system root");
        let ping = PathBuf::from(system_root).join("System32").join("PING.EXE");
        let child = Command::new(&ping)
            .args(["-n", "60", "127.0.0.1"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .expect("start test worker process");
        let process_id = child.id();
        let mut child = TestChild(Some(child));
        let (alive, image, start_time_100ns) =
            observed_process_for_test(process_id).expect("observe test worker");
        assert!(alive);

        let plugin_id = "official.traffic-monitor";
        let host = std::env::current_exe().unwrap();
        let definition =
            WorkerDefinition::new(plugin_id, image, host.clone(), directory.path.clone()).unwrap();
        let store = StateStore::new(definition.clone());
        let pipe = PluginPipeName::new(plugin_id, [9; 16]).unwrap();
        let wrong_identity = RuntimeState::new(
            &definition,
            [9; 16],
            &pipe,
            process_id,
            start_time_100ns + 1,
        )
        .unwrap();
        store.save(&wrong_identity).unwrap();

        let bridge = PluginBridgeState::default();
        assert!(!bridge.unregister_router(plugin_id).unwrap());
        let identity_error = shutdown_persisted_worker_at(
            plugin_id,
            Some(definition.worker_image()),
            directory.path.as_path(),
            &host,
        )
        .unwrap_err();
        assert!(identity_error.contains("identity changed"));
        assert!(child.0.as_mut().unwrap().try_wait().unwrap().is_none());

        let pipe = PluginPipeName::new(plugin_id, [10; 16]).unwrap();
        let verified =
            RuntimeState::new(&definition, [10; 16], &pipe, process_id, start_time_100ns).unwrap();
        store.save(&verified).unwrap();
        shutdown_persisted_worker_at(
            plugin_id,
            Some(definition.worker_image()),
            directory.path.as_path(),
            &host,
        )
        .unwrap();

        assert!(!child.0.as_mut().unwrap().wait().unwrap().success());
        assert!(!definition.state_path().exists());
    }

    #[test]
    fn restricted_initialize_stops_a_persisted_worker_without_a_memory_router() {
        let directory = TestDirectory::new();
        let system_root = std::env::var_os("SystemRoot").expect("Windows system root");
        let ping = PathBuf::from(system_root).join("System32").join("PING.EXE");
        install_fixture(&directory.path, &ping);

        let plugin_root = directory.path.join("official.traffic-monitor");
        let worker_image = plugin_root
            .join("versions")
            .join("1.0.0")
            .join("bin")
            .join("worker.exe");
        let child = Command::new(&worker_image)
            .args(["-n", "60", "127.0.0.1"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .expect("start persisted test worker");
        let mut child = TestChild(Some(child));
        let process_id = child.0.as_ref().unwrap().id();
        let (alive, image, start_time_100ns) =
            observed_process_for_test(process_id).expect("observe persisted test worker");
        assert!(alive);

        let data_directory = plugin_root.join("data");
        let host = std::env::current_exe().unwrap();
        let definition = WorkerDefinition::new(
            "official.traffic-monitor",
            image,
            host,
            data_directory.clone(),
        )
        .unwrap();
        let pipe = PluginPipeName::new("official.traffic-monitor", [11; 16]).unwrap();
        let runtime =
            RuntimeState::new(&definition, [11; 16], &pipe, process_id, start_time_100ns).unwrap();
        StateStore::new(definition.clone()).save(&runtime).unwrap();

        let bridge = PluginBridgeState::default();
        assert!(
            !bridge
                .unregister_router("official.traffic-monitor")
                .unwrap()
        );
        let assets = PluginWebAssets::default();
        let runtime_state = PluginRuntimeState {
            manager: Ok(Arc::new(
                PluginManager::new(&directory.path, host_context()).unwrap(),
            )),
            trust_keys: Vec::new(),
            startup_errors: Arc::new(Mutex::new(Vec::new())),
            initialized: Arc::new(AtomicBool::new(false)),
            lifecycle: Arc::new(Mutex::new(())),
            policy: Arc::new(Mutex::new(RuntimePolicy::Unavailable(
                "test policy outage".into(),
            ))),
        };

        runtime_state.initialize(&bridge, &assets).unwrap();
        let snapshot = runtime_state.snapshot().unwrap();
        assert_eq!(snapshot.plugins.len(), 1);
        assert!(!snapshot.plugins[0].enabled);
        assert_eq!(
            snapshot.plugins[0].policy_restriction.as_deref(),
            Some("catalog_policy_unavailable")
        );
        assert!(!child.0.as_mut().unwrap().wait().unwrap().success());
        assert!(!definition.state_path().exists());
    }

    #[test]
    fn historical_policy_cannot_be_loosened_by_a_tampered_cache_entry() {
        let restricted = expected_policy_plugin();
        let floor = CatalogSecurityFloor::new(
            CatalogCheckpoint {
                channel: CatalogChannel::Stable,
                sequence: 7,
                payload_digest: [7; 32],
            },
            vec![restricted.clone()],
        );
        let mut loosened = restricted.clone();
        loosened.minimum_version = Version::parse("0.1.0").unwrap();
        loosened.blocked_versions.clear();
        let mut cached_policy = policy_with(vec![loosened]);
        let signed_ids = std::collections::HashSet::new();
        merge_historical_policy(&mut cached_policy, &signed_ids, &floor);
        assert_eq!(cached_policy.plugins, vec![restricted.clone()]);

        let signed_ids = std::collections::HashSet::from([restricted.id.clone()]);
        let mut signed_policy = policy_with(vec![restricted.clone()]);
        merge_historical_policy(&mut signed_policy, &signed_ids, &floor);
        assert_eq!(signed_policy.plugins, vec![restricted]);
    }

    #[test]
    fn catalog_policy_blocks_versions_below_minimum_and_ignores_delisting_at_runtime() {
        let policy = PolicySnapshot {
            schema_version: 1,
            channel: CatalogChannel::Stable,
            sequence: 7,
            catalog_payload_digest: [0; 32],
            plugins: vec![veyrix_plugin_catalog_store::PolicyPlugin {
                id: "official.traffic-monitor".into(),
                minimum_version: Version::parse("1.0.1").unwrap(),
                blocked_versions: vec![Version::parse("1.2.0").unwrap()],
                releases: vec![
                    veyrix_plugin_catalog_store::PolicyRelease {
                        version: Version::parse("1.0.0").unwrap(),
                        availability: veyrix_plugin_catalog::Availability::Available,
                    },
                    veyrix_plugin_catalog_store::PolicyRelease {
                        version: Version::parse("1.1.0").unwrap(),
                        availability: veyrix_plugin_catalog::Availability::Delisted,
                    },
                    veyrix_plugin_catalog_store::PolicyRelease {
                        version: Version::parse("1.2.0").unwrap(),
                        availability: veyrix_plugin_catalog::Availability::Available,
                    },
                ],
            }],
        };

        assert_eq!(
            policy_restriction(
                Some(&policy),
                "official.traffic-monitor",
                &Version::parse("1.0.0").unwrap()
            ),
            Some("plugin_version_below_minimum")
        );
        assert_eq!(
            policy_restriction(
                Some(&policy),
                "official.traffic-monitor",
                &Version::parse("1.1.0").unwrap()
            ),
            None
        );
        assert_eq!(
            policy_restriction(
                Some(&policy),
                "official.traffic-monitor",
                &Version::parse("1.2.0").unwrap()
            ),
            Some("plugin_version_blocked")
        );
        assert_eq!(
            policy_restriction(
                Some(&policy),
                "official.other-plugin",
                &Version::parse("1.0.0").unwrap()
            ),
            None
        );
    }

    #[test]
    #[ignore = "requires a locally signed preview package and a running verified T3 Code"]
    fn foreground_package_round_trip() {
        use crate::plugin_bridge::BridgeRequest;
        use serde_json::json;
        let root = TestDirectory::new();
        let manager = PluginManager::new(&root.path, host_context()).unwrap();
        let key = TrustKey {
            id: "local-test",
            coordinates: decode_hex(&std::env::var("VEYRIX_TEST_PUBLIC").unwrap()).unwrap(),
        };
        let bytes = fs::read(std::env::var_os("VEYRIX_TEST_VXP").unwrap()).unwrap();
        manager.install_bytes(&bytes, &[key], false).unwrap();
        let id = "official.remote-dev-launcher";
        let plugin = manager.get(id).unwrap();
        sync_lifecycle(&plugin).unwrap();
        assert_eq!(
            installed_view(&plugin, None).contributions[0].id,
            "remote-dev"
        );
        let assets = PluginWebAssets::default();
        assets
            .publish(&webview_definition(&plugin).unwrap())
            .unwrap();
        for asset in [
            "index.html",
            "app.js",
            "style.css",
            "icons/t3-code.svg",
            "icons/uu-remote.svg",
        ] {
            let uri = format!("http://veyrix-plugin.localhost/plugin/{id}/{asset}")
                .parse()
                .unwrap();
            assert_eq!(
                crate::plugin_webview::protocol_response(&assets, &uri).status(),
                200
            );
        }
        let bridge = PluginBridgeState::default();
        let lease = bridge.issue_lease(id).unwrap();
        let call = |cmd: &str, payload| {
            bridge.dispatch_for_test(
                lease.webview_label().as_str(),
                &BridgeRequest {
                    lease_token: lease.token().to_string(),
                    claimed_plugin_id: id.into(),
                    command: cmd.into(),
                    payload,
                },
            )
        };
        let app = json!({"appId":"t3-code"});
        let schedule = json!({"appId":"t3-code","enabled":true,"timeLocal":"23:05"});
        register_worker(&bridge, &plugin).unwrap();
        assert!(call("remotedev.launch.now", app.clone()).is_err());
        assert!(call("remotedev.schedule.set", schedule.clone()).is_err());
        assert_eq!(
            call("remotedev.snapshot", json!({})).unwrap()["state"],
            "installed_disabled"
        );
        bridge.unregister_router(id).unwrap();
        let plugin = manager.set_enabled(id, true).unwrap();
        sync_lifecycle(&plugin).unwrap();
        register_worker(&bridge, &plugin).unwrap();
        let snapshot = call("remotedev.snapshot", json!({})).unwrap();
        assert!(
            snapshot["apps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["appId"] == "t3-code"
                    && v["running"] == true
                    && v["identity"] == "verified")
        );
        assert!(call("remotedev.launch.now", json!({"appId":"other"})).is_err());
        assert!(
            call(
                "remotedev.launch.now",
                json!({"appId":"t3-code","path":"other"})
            )
            .is_err()
        );
        call("remotedev.schedule.set", schedule).unwrap();
        let saved = call("remotedev.snapshot", json!({})).unwrap();
        assert!(
            saved["apps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["appId"] == "t3-code" && v["timeLocal"] == "23:05")
        );
        let outcome = call("remotedev.launch.now", app.clone()).unwrap();
        assert_eq!(outcome["result"], "already_running", "{outcome}");
        bridge.unregister_router(id).unwrap();
        let plugin = manager.set_enabled(id, false).unwrap();
        sync_lifecycle(&plugin).unwrap();
        register_worker(&bridge, &plugin).unwrap();
        assert!(call("remotedev.launch.now", app.clone()).is_err());
        call("remotedev.schedule.clear", app).unwrap();
        assert_eq!(
            call("remotedev.snapshot", json!({})).unwrap()["state"],
            "paused"
        );
        bridge.unregister_router(id).unwrap();
        assert!(call("remotedev.snapshot", json!({})).is_err());
        manager.uninstall(id, true).unwrap();
        assert!(manager.list().unwrap().is_empty());
    }

    #[test]
    fn builtin_official_trust_key_decodes_valid_p256_coordinates() {
        let keys = load_trust_keys();
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].id, OFFICIAL_TRUST_KEY_ID);
        assert_eq!(keys[0].coordinates.len(), 64);
    }
}
