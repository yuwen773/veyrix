//! Local acceptance helper for the plugin platform.
//!
//! This example is a test utility, not a shipped surface. It drives the same
//! `PluginManager` the desktop uses so Phase 4/5 acceptance can install signed
//! packages and toggle lifecycle state without a WebView.
//!
//! Environment:
//! - `VEYRIX_PLUGIN_USER_ROOT` (debug builds) selects an isolated plugin root.
//! - `VEYRIX_PLUGIN_TRUST_KEY_ID` / `VEYRIX_PLUGIN_TRUST_KEY_COORDINATES` trust a
//!   temporary test key.

use semver::Version;
use serde_json::json;
use std::{env, fs, path::PathBuf, process::ExitCode};
use veyrix_plugin_installer::{HostContext, InstalledPlugin, PluginManager};
use veyrix_plugin_package::{Architecture, Permission, TrustKey, decode_hex};

// The desktop binary has no library target, so the acceptance helper compiles
// the exact same lifecycle module the desktop uses.
#[allow(dead_code)]
#[path = "../src/plugin_lifecycle.rs"]
mod plugin_lifecycle;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let args = env::args().skip(1).collect::<Vec<_>>();
    let root = plugin_root()?;
    let manager = PluginManager::new(root, host_context())
        .map_err(|error| format!("plugin manager unavailable: {error}"))?;
    match args.as_slice() {
        [command, path, enable] if command == "install" => {
            let enable = parse_bool(enable)?;
            let id = env::var("VEYRIX_PLUGIN_TRUST_KEY_ID").map_err(|_| "trust key id missing")?;
            let coordinates = env::var("VEYRIX_PLUGIN_TRUST_KEY_COORDINATES")
                .map_err(|_| "trust key coordinates missing")?;
            let coordinates = decode_hex::<64>(&coordinates)
                .ok_or_else(|| "trust key coordinates are invalid".to_owned())?;
            let key = TrustKey {
                id: &id,
                coordinates,
            };
            let preflight = manager
                .preflight_package(std::path::Path::new(path), std::slice::from_ref(&key))
                .map_err(|error| format!("preflight failed: {error}"))?;
            let previous = manager.get(&preflight.id).ok();
            // Mirror the desktop: stamp the transaction before the install so a
            // crash mid-update is recoverable and the Worker is retired.
            if let Some(previous) = previous.as_ref().filter(|plugin| participates(plugin)) {
                plugin_lifecycle::begin_update(
                    &paths(previous),
                    &previous.id,
                    &format!("acceptance-{}", std::process::id()),
                )
                .map_err(|error| format!("update stamp failed: {error}"))?;
            }
            let outcome = manager
                .install_package(
                    std::path::Path::new(path),
                    std::slice::from_ref(&key),
                    enable,
                )
                .map_err(|error| format!("install failed: {error}"))?;
            let installed = manager
                .get(&outcome.plugin.id)
                .map_err(|error| format!("install verification failed: {error}"))?;
            if participates(&installed) {
                let expansion = previous.as_ref().is_some_and(|previous| {
                    installed
                        .manifest
                        .permissions
                        .contains(&Permission::BackgroundRun)
                        && !previous
                            .manifest
                            .permissions
                            .contains(&Permission::BackgroundRun)
                });
                if expansion {
                    // The installer already cleared the enable flag; project it
                    // and drop the update transaction.
                    plugin_lifecycle::sync_with_install(
                        &paths(&installed),
                        &installed.id,
                        plugin_lifecycle::state_from_install(
                            installed.enabled,
                            installed.paused_at_unix_ms,
                        ),
                    )
                    .map_err(|error| format!("lifecycle projection failed: {error}"))?;
                } else {
                    plugin_lifecycle::finish_update(
                        &paths(&installed),
                        &installed.id,
                        plugin_lifecycle::state_from_install(
                            installed.enabled,
                            installed.paused_at_unix_ms,
                        ),
                    )
                    .map_err(|error| format!("update commit failed: {error}"))?;
                }
            }
            println!(
                "{}",
                json!({"installed": outcome.plugin.id, "version": outcome.plugin.version.to_string(), "enabled": outcome.plugin.enabled})
            );
        }
        [command] if command == "list" => {
            let listing = manager
                .list_with_errors()
                .map_err(|error| format!("list failed: {error}"))?;
            let plugins = listing
                .plugins
                .iter()
                .map(|plugin| {
                    json!({
                        "id": plugin.id,
                        "name": plugin.name,
                        "version": plugin.version.to_string(),
                        "enabled": plugin.enabled,
                        "pausedAtUnixMs": plugin.paused_at_unix_ms,
                        "permissions": plugin.manifest.permissions,
                        "knownApps": plugin.manifest.known_apps,
                        "contributions": plugin.manifest.contributes.iter().map(|c| json!({"id": c.id, "page": c.page})).collect::<Vec<_>>(),
                        "data": plugin.data_directory,
                        "worker": plugin.worker,
                    })
                })
                .collect::<Vec<_>>();
            let errors = listing
                .errors
                .iter()
                .map(|error| format!("{:?}: {}", error.plugin_id, error.error))
                .collect::<Vec<_>>();
            println!("{}", json!({"plugins": plugins, "errors": errors}));
        }
        [command, id, value] if command == "set-enabled" => {
            let plugin = manager
                .set_enabled(id, parse_bool(value)?)
                .map_err(|error| format!("set-enabled failed: {error}"))?;
            println!(
                "{}",
                json!({"id": plugin.id, "enabled": plugin.enabled, "pausedAtUnixMs": plugin.paused_at_unix_ms})
            );
        }
        [command, id] if command == "sync" => {
            let plugin = load(&manager, id)?;
            project(&plugin)?;
            println!("{}", lifecycle_snapshot(&plugin)?);
        }
        [command, id] if command == "recover" => {
            // Exactly what the desktop does at startup: heal a transaction the
            // previous host left behind, then project the installed state.
            let plugin = load(&manager, id)?;
            plugin_lifecycle::recover_interrupted(
                &paths(&plugin),
                &plugin.id,
                plugin_lifecycle::state_from_install(plugin.enabled, plugin.paused_at_unix_ms),
            )
            .map_err(|error| format!("recovery failed: {error}"))?;
            project(&plugin)?;
            println!("{}", lifecycle_snapshot(&plugin)?);
        }
        [command, id] if command == "lifecycle" => {
            let plugin = load(&manager, id)?;
            println!("{}", lifecycle_snapshot(&plugin)?);
        }
        [command, id, state] if command == "force" => {
            let plugin = load(&manager, id)?;
            let state = parse_state(state)?;
            plugin_lifecycle::sync_with_install(&paths(&plugin), &plugin.id, state)
                .map_err(|error| format!("force failed: {error}"))?;
            println!("{}", lifecycle_snapshot(&plugin)?);
        }
        [command, id, value] if command == "uninstall" => {
            let plugin = load(&manager, id)?;
            // Match the desktop: stamp the removal before the runtime is
            // stopped so a crash cannot look like a valid enabled install.
            if participates(&plugin) {
                plugin_lifecycle::sync_with_install(
                    &paths(&plugin),
                    &plugin.id,
                    plugin_lifecycle::LifecycleState::Uninstalling,
                )
                .map_err(|error| format!("uninstall stamp failed: {error}"))?;
            }
            manager
                .uninstall(id, parse_bool(value)?)
                .map_err(|error| format!("uninstall failed: {error}"))?;
            println!("{}", json!({"uninstalled": id}));
        }
        [command, id] if command == "rollback" => {
            let current = load(&manager, id)?;
            if participates(&current) {
                plugin_lifecycle::begin_update(
                    &paths(&current),
                    &current.id,
                    &format!("acceptance-rollback-{}", std::process::id()),
                )
                .map_err(|error| format!("rollback stamp failed: {error}"))?;
            }
            let plugin = manager
                .rollback(id)
                .map_err(|error| format!("rollback failed: {error}"))?;
            if participates(&plugin) {
                let projected =
                    plugin_lifecycle::state_from_install(plugin.enabled, plugin.paused_at_unix_ms);
                let expansion = plugin
                    .manifest
                    .permissions
                    .contains(&Permission::BackgroundRun)
                    && !current
                        .manifest
                        .permissions
                        .contains(&Permission::BackgroundRun);
                if expansion {
                    plugin_lifecycle::sync_with_install(&paths(&plugin), &plugin.id, projected)
                        .map_err(|error| format!("rollback projection failed: {error}"))?;
                } else {
                    plugin_lifecycle::finish_update(&paths(&plugin), &plugin.id, projected)
                        .map_err(|error| format!("rollback commit failed: {error}"))?;
                }
            }
            println!(
                "{}",
                json!({"id": plugin.id, "version": plugin.version.to_string(), "enabled": plugin.enabled})
            );
        }
        _ => {
            return Err(
                "usage: plugin_admin <install <vxp> <enable>|list|set-enabled <id> <bool>|uninstall <id> <delete-data>|rollback <id>|sync <id>|recover <id>|lifecycle <id>|force <id> <state>>"
                    .into(),
            );
        }
    }
    Ok(())
}

fn participates(plugin: &InstalledPlugin) -> bool {
    plugin
        .manifest
        .permissions
        .contains(&Permission::AppsLaunchKnown)
}

fn load(manager: &PluginManager, id: &str) -> Result<InstalledPlugin, String> {
    manager
        .get(id)
        .map_err(|error| format!("plugin lookup failed: {error}"))
}

fn paths(plugin: &InstalledPlugin) -> plugin_lifecycle::LifecyclePaths {
    plugin_lifecycle::LifecyclePaths::new(&plugin.data_directory)
}

/// Mimic the desktop host after an enable/pause: project the installer state.
fn project(plugin: &InstalledPlugin) -> Result<(), String> {
    let target = plugin_lifecycle::state_from_install(plugin.enabled, plugin.paused_at_unix_ms);
    plugin_lifecycle::sync_with_install(&paths(plugin), &plugin.id, target)
        .map(|_| ())
        .map_err(|error| format!("lifecycle projection failed: {error}"))
}

fn parse_state(value: &str) -> Result<plugin_lifecycle::LifecycleState, String> {
    match value {
        "installed_disabled" => Ok(plugin_lifecycle::LifecycleState::InstalledDisabled),
        "enabled" => Ok(plugin_lifecycle::LifecycleState::Enabled),
        "paused" => Ok(plugin_lifecycle::LifecycleState::Paused),
        "updating" => Ok(plugin_lifecycle::LifecycleState::Updating),
        "uninstalling" => Ok(plugin_lifecycle::LifecycleState::Uninstalling),
        "incompatible" => Ok(plugin_lifecycle::LifecycleState::Incompatible),
        _ => Err(format!("invalid lifecycle state: {value}")),
    }
}

/// Report the effective lifecycle without changing it.
fn lifecycle_snapshot(plugin: &InstalledPlugin) -> Result<serde_json::Value, String> {
    let paths = paths(plugin);
    let state = plugin_lifecycle::read(&paths)?;
    let heartbeat = heartbeat_age(&paths);
    let snapshot = json!({
        "id": plugin.id,
        "installed": {
            "version": plugin.version.to_string(),
            "enabled": plugin.enabled,
            "pausedAtUnixMs": plugin.paused_at_unix_ms,
        },
        "lifecycle": state.as_ref().map(|file| json!({
            "state": lifecycle_name(file.state),
            "epoch": file.lifecycle_epoch,
            "suppressBefore": file.suppress_before.map(|value| value.to_rfc3339()),
            "preUpdateState": file.pre_update_state.map(lifecycle_name),
            "updateTransactionId": file.update_transaction_id,
        })),
        "heartbeatAgeMs": heartbeat,
    });
    Ok(snapshot)
}

fn heartbeat_age(paths: &plugin_lifecycle::LifecyclePaths) -> Option<u128> {
    let directory = paths.data_root().join("runtime");
    let mut youngest: Option<u128> = None;
    for entry in fs::read_dir(directory).ok()?.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.starts_with("supervisor-heartbeat") || !name.ends_with(".json") {
            continue;
        }
        let Ok(modified) = entry.metadata().and_then(|value| value.modified()) else {
            continue;
        };
        let Ok(age) = modified.elapsed() else {
            continue;
        };
        let age = age.as_millis();
        youngest = Some(youngest.map_or(age, |current| current.min(age)));
    }
    youngest
}

fn lifecycle_name(state: plugin_lifecycle::LifecycleState) -> &'static str {
    match state {
        plugin_lifecycle::LifecycleState::InstalledDisabled => "installed_disabled",
        plugin_lifecycle::LifecycleState::Enabled => "enabled",
        plugin_lifecycle::LifecycleState::Paused => "paused",
        plugin_lifecycle::LifecycleState::Updating => "updating",
        plugin_lifecycle::LifecycleState::Uninstalling => "uninstalling",
        plugin_lifecycle::LifecycleState::Incompatible => "incompatible",
    }
}

fn parse_bool(value: &str) -> Result<bool, String> {
    match value {
        "true" | "1" => Ok(true),
        "false" | "0" => Ok(false),
        _ => Err(format!("invalid boolean: {value}")),
    }
}

fn host_context() -> HostContext {
    HostContext {
        version: Version::parse(env!("CARGO_PKG_VERSION")).expect("package version is valid"),
        protocol: 1,
        architecture: Architecture::X86_64,
    }
}

fn plugin_root() -> Result<PathBuf, String> {
    if let Some(root) = env::var_os("VEYRIX_PLUGIN_USER_ROOT") {
        return Ok(PathBuf::from(root));
    }
    env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .map(|root| root.join("Veyrix").join("Plugins"))
        .ok_or_else(|| "LOCALAPPDATA is unavailable".to_owned())
}
