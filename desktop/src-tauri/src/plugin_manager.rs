use crate::plugin_issue;
use crate::plugin_lifecycle::PluginLifecycle;
use crate::plugin_policy::{PluginPolicy, RuntimePolicy, local_plugin_root, policy_restriction};
use crate::{
    plugin_bridge::PluginBridgeState,
    plugin_host::{WorkerDefinition, WorkerLimits, WorkerSupervisor},
    plugin_webview::{
        PluginViewBounds, PluginWebAssets, PluginWebviewDefinition, PluginWebviewError,
    },
};
use semver::Version;
use serde::Serialize;
use std::{
    ffi::OsStr,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tauri::{State, Webview};
use veyrix_plugin_catalog_store::PolicySnapshot;
use veyrix_plugin_installer::{HostContext, InstalledPlugin, InstallerError, PluginManager};
use veyrix_plugin_package::{
    Architecture, MAX_ARCHIVE_BYTES, Manifest, Permission, TrustKey, VerifiedPackage,
};
use veyrix_proto::PluginIssue;
use windows_sys::Win32::{
    Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::{GetExitCodeProcess, WaitForSingleObject},
    UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW},
};

const PROTOCOL_VERSION: u16 = 1;
const COLLECTOR_TIMEOUT: Duration = Duration::from_secs(30);
#[derive(Clone)]
pub struct PluginRuntimeState {
    manager: Result<Arc<PluginManager>, String>,
    policy: PluginPolicy,
    startup_errors: Arc<Mutex<Vec<PluginIssue>>>,
    initialized: Arc<AtomicBool>,
    lifecycle: Arc<Mutex<()>>,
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
    errors: Vec<PluginIssue>,
    trust_configured: bool,
}

impl PluginRuntimeState {
    pub fn open_local() -> Self {
        let manager = local_plugin_root().and_then(|root| {
            PluginManager::new(root, host_context())
                .map(Arc::new)
                .map_err(|error| error.to_string())
        });
        let (policy, startup_error) = PluginPolicy::open_local();
        let startup_errors = startup_error
            .into_iter()
            .map(|error| plugin_issue::from_message(&error))
            .collect();
        Self {
            manager,
            policy,
            startup_errors: Arc::new(Mutex::new(startup_errors)),
            initialized: Arc::new(AtomicBool::new(false)),
            lifecycle: Arc::new(Mutex::new(())),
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
                Some(plugin_id) => plugin_issue::for_plugin(&plugin_id, &entry.error.to_string()),
                None => plugin_issue::from_message(&entry.error.to_string()),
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
                        .map(|error| PluginIssue::for_plugin(&plugin.id, code, Some(error))),
                );
                continue;
            }
            // A previous host may have died between stamping `updating` /
            // `uninstalling` and committing. The installed state is the
            // authority; heal before projecting.
            let lifecycle = PluginLifecycle::new(&plugin).heal_installed();
            if let Err(error) = lifecycle {
                errors.push(PluginIssue::for_plugin(
                    &plugin.id,
                    "plugin_lifecycle_projection_failed",
                    Some(error),
                ));
            }
            let definition = webview_definition(&plugin)?;
            if let Err(error) = assets.publish(&definition) {
                errors.push(PluginIssue::for_plugin(
                    &plugin.id,
                    "plugin_ui_activation_failed",
                    Some(error.to_string()),
                ));
            }
            if plugin.enabled
                && let Err(error) = register_worker(bridge, &plugin)
            {
                errors.push(PluginIssue::for_plugin(
                    &plugin.id,
                    "plugin_worker_start_failed",
                    Some(error),
                ));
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
        self.policy.trust_keys()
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
                errors.push(plugin_issue::from_message(&error));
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
                    Some(plugin_id) => {
                        plugin_issue::for_plugin(&plugin_id, &entry.error.to_string())
                    }
                    None => plugin_issue::from_message(&entry.error.to_string()),
                }),
        );
        Ok(PluginSnapshot {
            plugins,
            errors,
            trust_configured: self.policy.trust_configured(),
        })
    }

    fn lock_errors(&self) -> Result<std::sync::MutexGuard<'_, Vec<PluginIssue>>, String> {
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
        self.policy.policy()
    }

    fn policy_state(&self) -> Result<RuntimePolicy, String> {
        self.policy.state()
    }

    pub(crate) fn publish_policy(&self, policy: PolicySnapshot) -> Result<(), String> {
        self.policy.publish(policy)
    }

    /// Reload the cached catalog policy. The background supervisor uses this so
    /// an offline delisting or minimum-version bump still blocks a Worker.
    pub(crate) fn refresh_policy_from_cache(&self) -> Result<(), String> {
        self.policy.refresh_from_cache()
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
        && let Err(error) = PluginLifecycle::new(previous).begin_update()
    {
        return Err(format!("plugin lifecycle update could not begin: {error}"));
    }
    if let Some(previous) = &previous {
        if let Err(error) = stop_worker_runtime(bridge, previous) {
            // 已落盘 updating：恢复生命周期投影，避免本会话卡死在更新中。
            let _ = PluginLifecycle::new(previous).sync();
            return Err(error);
        }
    } else {
        bridge.unregister_router(&plugin_id)?;
    }
    if let Some(previous) = &previous
        && let Err(error) = run_collector(previous, "remove")
    {
        let _ = PluginLifecycle::new(previous).sync();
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
        PluginLifecycle::new(&installed).sync()
    } else if previous.is_some() {
        PluginLifecycle::new(&installed).finish_update()
    } else {
        PluginLifecycle::new(&installed).sync()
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
    let lifecycle = PluginLifecycle::new(&plugin);
    let previous_lifecycle = lifecycle.projected();
    lifecycle.force_recovering(if enabled {
        crate::plugin_lifecycle::LifecycleState::Enabled
    } else {
        crate::plugin_lifecycle::LifecycleState::Paused
    })?;
    crate::plugin_webview::close(&webview, &plugin_id).map_err(webview_error)?;
    stop_worker_runtime(bridge.inner(), &plugin)?;
    if enabled {
        if let Err(error) = run_collector(&plugin, "install") {
            let _ = PluginLifecycle::new(&plugin).force(previous_lifecycle);
            return Err(error);
        }
        if let Err(error) = manager.set_enabled(&plugin_id, true) {
            let _ = run_collector(&plugin, "pause");
            let _ = PluginLifecycle::new(&plugin).force(previous_lifecycle);
            return Err(error.to_string());
        }
        let enabled_plugin = manager.get(&plugin_id).map_err(|error| error.to_string())?;
        if let Err(error) = assets.publish(&webview_definition(&enabled_plugin)?) {
            let _ = PluginLifecycle::new(&plugin).force(previous_lifecycle);
            return Err(error.to_string());
        }
        if let Err(error) = register_worker(bridge.inner(), &enabled_plugin) {
            let _ = bridge.unregister_router(&plugin_id);
            let _ = run_collector(&enabled_plugin, "pause");
            let _ = manager.set_enabled(&plugin_id, false);
            let _ = PluginLifecycle::new(&plugin).force(previous_lifecycle);
            return Err(error);
        }
    } else {
        if let Err(error) = run_collector(&plugin, "pause") {
            if runtime_restriction(&state.policy_state()?, &plugin)?.is_none() {
                let _ = register_worker(bridge.inner(), &plugin);
            }
            let _ = PluginLifecycle::new(&plugin).force(previous_lifecycle);
            return Err(error);
        }
        if let Err(error) = manager.set_enabled(&plugin_id, false) {
            if runtime_restriction(&state.policy_state()?, &plugin)?.is_none() {
                let collector_restore = run_collector(&plugin, "install");
                let worker_restore = register_worker(bridge.inner(), &plugin);
                let _ = PluginLifecycle::new(&plugin).force(previous_lifecycle);
                if let Err(restore_error) = collector_restore.and(worker_restore) {
                    return Err(format!(
                        "plugin state update failed: {error}; runtime restore also failed: {restore_error}"
                    ));
                }
            } else {
                let _ = PluginLifecycle::new(&plugin).force(previous_lifecycle);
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
    PluginLifecycle::new(&current).begin_update()?;
    if let Err(error) = stop_worker_runtime(bridge.inner(), &current) {
        let _ = PluginLifecycle::new(&current).sync();
        return Err(error);
    }
    if let Err(error) = run_collector(&current, "remove") {
        let _ = PluginLifecycle::new(&current).sync();
        if current.enabled && runtime_restriction(&policy, &current)?.is_none() {
            let _ = register_worker(bridge.inner(), &current);
        }
        return Err(error);
    }
    let rolled_back = match manager.rollback(&plugin_id) {
        Ok(plugin) => plugin,
        Err(error) => {
            let _ = PluginLifecycle::new(&current).sync();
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
        PluginLifecycle::new(&rolled_back).sync()?;
    } else {
        PluginLifecycle::new(&rolled_back).finish_update()?;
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
    PluginLifecycle::new(&plugin)
        .force_recovering(crate::plugin_lifecycle::LifecycleState::Uninstalling)?;
    crate::plugin_webview::close(&webview, &plugin_id).map_err(webview_error)?;
    stop_worker_runtime(bridge.inner(), &plugin)?;
    if let Err(error) = run_collector(&plugin, "remove") {
        let _ = PluginLifecycle::new(&plugin).sync();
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
            let _ = PluginLifecycle::new(&plugin).sync();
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
    let lifecycle_error = PluginLifecycle::new(&plugin)
        .force_recovering(crate::plugin_lifecycle::LifecycleState::Incompatible)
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
    if let Err(error) =
        PluginLifecycle::new(plugin).force(crate::plugin_lifecycle::LifecycleState::Incompatible)
    {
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
    let _ = PluginLifecycle::new(&restored).sync();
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
            let _ = PluginLifecycle::new(&rolled_back).sync();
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
    use veyrix_plugin_package::decode_hex;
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
            policy: PluginPolicy::from_runtime_policy(RuntimePolicy::Unavailable(
                "test policy outage".into(),
            )),
            startup_errors: Arc::new(Mutex::new(Vec::new())),
            initialized: Arc::new(AtomicBool::new(false)),
            lifecycle: Arc::new(Mutex::new(())),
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
        PluginLifecycle::new(&plugin).sync().unwrap();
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
        PluginLifecycle::new(&plugin).sync().unwrap();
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
        PluginLifecycle::new(&plugin).sync().unwrap();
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
}
