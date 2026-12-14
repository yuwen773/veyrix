//! Transactional user-level installation for signed Veyrix `.vxp` packages.

#[cfg(test)]
mod tests;

use semver::Version;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use veyrix_plugin_package::{
    Architecture, MAX_ARCHIVE_BYTES, Manifest, OperatingSystem, PackageError, Permission, Platform,
    TrustKey, VerifiedPackage,
};

const STATE_SCHEMA: u16 = 1;
const TRANSACTION_SCHEMA: u16 = 1;
const MAX_STATE_BYTES: u64 = 2 * 1024 * 1024;
const STATE_FILE: &str = "state.json";
const LOCK_FILE: &str = ".plugin.lock";
const VERSIONS_DIRECTORY: &str = "versions";
const DATA_DIRECTORY: &str = "data";
const CONFIG_DIRECTORY: &str = "config";
const TRANSACTIONS_DIRECTORY: &str = ".transactions";
const STAGING_DIRECTORY: &str = ".staging";
static NONCE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
pub enum InstallerError {
    Io(io::Error),
    Json(serde_json::Error),
    Package(PackageError),
    InvalidRoot(&'static str),
    InvalidPluginId,
    InvalidState(&'static str),
    Incompatible(&'static str),
    VersionConflict,
    Conflict,
    NotFound,
    UnsafePath,
}

impl std::fmt::Display for InstallerError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "plugin installation I/O failed: {error}"),
            Self::Json(error) => write!(formatter, "plugin installation state is invalid: {error}"),
            Self::Package(error) => {
                write!(formatter, "plugin package verification failed: {error}")
            }
            Self::InvalidRoot(message) | Self::InvalidState(message) => {
                formatter.write_str(message)
            }
            Self::InvalidPluginId => formatter.write_str("plugin identifier is not path-safe"),
            Self::Incompatible(message) => formatter.write_str(message),
            Self::VersionConflict => {
                formatter.write_str("plugin version is already installed with different content")
            }
            Self::Conflict => formatter.write_str("plugin installation is busy or conflicted"),
            Self::NotFound => formatter.write_str("plugin is not installed"),
            Self::UnsafePath => formatter.write_str("plugin installation path is unsafe"),
        }
    }
}

impl std::error::Error for InstallerError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Json(error) => Some(error),
            Self::Package(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for InstallerError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for InstallerError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

impl From<PackageError> for InstallerError {
    fn from(error: PackageError) -> Self {
        Self::Package(error)
    }
}

#[derive(Clone, Debug)]
pub struct HostContext {
    pub version: Version,
    pub protocol: u16,
    pub architecture: Architecture,
}

#[derive(Clone, Debug)]
pub struct InstalledPlugin {
    pub id: String,
    pub name: String,
    pub version: Version,
    pub enabled: bool,
    pub paused_at_unix_ms: Option<u64>,
    pub manifest: Manifest,
    pub program_directory: PathBuf,
    pub ui_directory: PathBuf,
    pub ui_entry: PathBuf,
    pub worker: Option<PathBuf>,
    pub collector: Option<PathBuf>,
    pub data_directory: PathBuf,
    pub config_directory: PathBuf,
    pub compatibility_restriction: Option<&'static str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallOutcome {
    pub plugin: InstalledSurface,
    pub previous_version: Option<Version>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginPreflight {
    pub id: String,
    pub version: Version,
    pub active_version: Option<Version>,
    pub previous_version: Option<Version>,
    pub enabled: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RollbackPreflight {
    pub id: String,
    pub current_version: Version,
    pub target_version: Version,
    pub enabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledSurface {
    pub id: String,
    pub name: String,
    pub version: Version,
    pub enabled: bool,
}

#[derive(Debug)]
pub struct PluginListError {
    pub plugin_id: Option<String>,
    pub error: InstallerError,
}

#[derive(Debug)]
pub struct PluginList {
    pub plugins: Vec<InstalledPlugin>,
    pub errors: Vec<PluginListError>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PluginState {
    schema: u16,
    manifest: Manifest,
    active_version: Version,
    enabled: bool,
    paused_at_unix_ms: Option<u64>,
    installed_at_unix_ms: u64,
    updated_at_unix_ms: u64,
    previous_version: Option<Version>,
    previous_manifest: Option<Manifest>,
}

impl PluginState {
    fn validate_for(
        &self,
        plugin_id: &str,
        directory_version: Option<&Version>,
    ) -> Result<(), InstallerError> {
        if self.schema != STATE_SCHEMA
            || self.manifest.id != plugin_id
            || self.manifest.version != self.active_version
            || directory_version.is_some_and(|version| version != &self.active_version)
            || self.installed_at_unix_ms == 0
            || self.updated_at_unix_ms < self.installed_at_unix_ms
            || self.previous_version.is_some() != self.previous_manifest.is_some()
            || self
                .previous_version
                .as_ref()
                .is_some_and(|version| version == &self.active_version)
        {
            return Err(InstallerError::InvalidState(
                "plugin installation state is inconsistent",
            ));
        }
        if let Some(previous_manifest) = &self.previous_manifest {
            let previous_version =
                self.previous_version
                    .as_ref()
                    .ok_or(InstallerError::InvalidState(
                        "previous plugin state is incomplete",
                    ))?;
            if previous_manifest.id != self.manifest.id
                || previous_manifest.version != *previous_version
            {
                return Err(InstallerError::InvalidState(
                    "previous plugin installation state is inconsistent",
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TransactionJournal {
    schema: u16,
    transaction_id: String,
    action: TransactionAction,
    plugin_id: String,
    version: Option<Version>,
    destination_existed: bool,
    delete_data: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum TransactionAction {
    Install,
    Uninstall,
}

pub struct PluginManager {
    root: PathBuf,
    host: HostContext,
}

impl PluginManager {
    pub fn new(root: impl Into<PathBuf>, host: HostContext) -> Result<Self, InstallerError> {
        let root = std::path::absolute(root.into())?;
        ensure_private_directory(&root, "plugin data root")?;
        ensure_private_directory(&root.join(TRANSACTIONS_DIRECTORY), "transaction root")?;
        ensure_private_directory(&root.join(STAGING_DIRECTORY), "staging root")?;
        let manager = Self { root, host };
        manager.recover_pending_transactions()?;
        Ok(manager)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn list(&self) -> Result<Vec<InstalledPlugin>, InstallerError> {
        self.list_with_errors().map(|listing| listing.plugins)
    }

    pub fn list_with_errors(&self) -> Result<PluginList, InstallerError> {
        let mut installed = Vec::new();
        let mut errors = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    errors.push(PluginListError {
                        plugin_id: None,
                        error: error.into(),
                    });
                    continue;
                }
            };
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            let file_type = match entry.file_type() {
                Ok(file_type) => file_type,
                Err(error) => {
                    errors.push(PluginListError {
                        plugin_id: Some(name.to_owned()),
                        error: error.into(),
                    });
                    continue;
                }
            };
            if !file_type.is_dir() {
                continue;
            }
            let plugin_root = entry.path();
            if !plugin_root.join(STATE_FILE).is_file() {
                continue;
            }
            match self
                .read_plugin_state(name, &plugin_root)
                .and_then(|state| self.installed_from_state(name, state))
            {
                Ok(plugin) => installed.push(plugin),
                Err(error) => errors.push(PluginListError {
                    plugin_id: Some(name.to_owned()),
                    error,
                }),
            }
        }
        installed.sort_by(|left, right| left.id.cmp(&right.id));
        errors.sort_by(|left, right| left.plugin_id.cmp(&right.plugin_id));
        Ok(PluginList {
            plugins: installed,
            errors,
        })
    }

    pub fn get(&self, plugin_id: &str) -> Result<InstalledPlugin, InstallerError> {
        validate_path_component(plugin_id)?;
        let plugin_root = self.plugin_root(plugin_id);
        let state = match self.read_plugin_state(plugin_id, &plugin_root) {
            Ok(state) => state,
            Err(InstallerError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                return Err(InstallerError::NotFound);
            }
            Err(error) => return Err(error),
        };
        self.installed_from_state(plugin_id, state)
    }

    pub fn preflight_package(
        &self,
        package_path: &Path,
        trust_keys: &[TrustKey<'_>],
    ) -> Result<PluginPreflight, InstallerError> {
        let bytes = read_package_file(package_path)?;
        self.preflight_bytes(&bytes, trust_keys)
    }

    pub fn preflight_bytes(
        &self,
        bytes: &[u8],
        trust_keys: &[TrustKey<'_>],
    ) -> Result<PluginPreflight, InstallerError> {
        let package = VerifiedPackage::verify(bytes, trust_keys)?;
        self.preflight_verified(&package)
    }

    pub fn rollback_preflight(&self, plugin_id: &str) -> Result<RollbackPreflight, InstallerError> {
        validate_path_component(plugin_id)?;
        let plugin_root = self.plugin_root(plugin_id);
        let state = self.read_plugin_state(plugin_id, &plugin_root)?;
        self.rollback_preflight_from_state(plugin_id, &state)
    }

    pub fn install_package(
        &self,
        package_path: &Path,
        trust_keys: &[TrustKey<'_>],
        enable: bool,
    ) -> Result<InstallOutcome, InstallerError> {
        let bytes = read_package_file(package_path)?;
        self.install_bytes(&bytes, trust_keys, enable)
    }

    pub fn install_bytes(
        &self,
        bytes: &[u8],
        trust_keys: &[TrustKey<'_>],
        enable: bool,
    ) -> Result<InstallOutcome, InstallerError> {
        self.install_bytes_with_hook(bytes, trust_keys, enable, |_| Ok(()))
    }

    fn preflight_verified(
        &self,
        package: &VerifiedPackage,
    ) -> Result<PluginPreflight, InstallerError> {
        let manifest = package.manifest();
        validate_path_component(&manifest.id)?;
        self.validate_compatibility(manifest)?;

        let plugin_root = self.plugin_root(&manifest.id);
        let state_path = plugin_root.join(STATE_FILE);
        let current = match fs::symlink_metadata(&state_path) {
            Ok(_) => Some(self.read_plugin_state(&manifest.id, &plugin_root)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        if current
            .as_ref()
            .is_some_and(|state| state.active_version == manifest.version)
        {
            return Err(InstallerError::VersionConflict);
        }
        let destination = plugin_root
            .join(VERSIONS_DIRECTORY)
            .join(manifest.version.to_string());
        if path_exists(&destination)? {
            // A rollback can commit while its failed version directory is still
            // held open. That directory is neither active nor the rollback
            // target, so retry its removal here; a real duplicate still fails.
            let stale = current.as_ref().is_none_or(|state| {
                state.active_version != manifest.version
                    && state.previous_version.as_ref() != Some(&manifest.version)
            });
            if stale {
                remove_tree_retrying(&destination)?;
            }
            if path_exists(&destination)? {
                return Err(InstallerError::VersionConflict);
            }
        }
        Ok(PluginPreflight {
            id: manifest.id.clone(),
            version: manifest.version.clone(),
            active_version: current.as_ref().map(|state| state.active_version.clone()),
            previous_version: current
                .as_ref()
                .and_then(|state| state.previous_version.clone()),
            enabled: current.as_ref().map(|state| state.enabled),
        })
    }

    fn rollback_preflight_from_state(
        &self,
        plugin_id: &str,
        state: &PluginState,
    ) -> Result<RollbackPreflight, InstallerError> {
        let target_version = state
            .previous_version
            .clone()
            .ok_or(InstallerError::NotFound)?;
        let target_manifest = state
            .previous_manifest
            .as_ref()
            .ok_or(InstallerError::NotFound)?;
        self.validate_compatibility(target_manifest)?;
        let target_directory = self
            .plugin_root(plugin_id)
            .join(VERSIONS_DIRECTORY)
            .join(target_version.to_string());
        ensure_normal_directory(&target_directory, "installed plugin version")?;
        ensure_regular_file(
            &target_directory.join(&target_manifest.entrypoints.ui),
            "installed plugin UI entry",
        )?;
        if let Some(path) = &target_manifest.entrypoints.worker {
            ensure_regular_file(&target_directory.join(path), "installed plugin Worker")?;
        }
        if let Some(path) = &target_manifest.entrypoints.collector {
            ensure_regular_file(&target_directory.join(path), "installed plugin Collector")?;
        }
        Ok(RollbackPreflight {
            id: plugin_id.to_owned(),
            current_version: state.active_version.clone(),
            target_version,
            enabled: state.enabled,
        })
    }

    pub fn set_enabled(
        &self,
        plugin_id: &str,
        enabled: bool,
    ) -> Result<InstalledPlugin, InstallerError> {
        validate_path_component(plugin_id)?;
        let plugin_root = self.plugin_root(plugin_id);
        let _lock = self.acquire_lock(plugin_id)?;
        let mut state = self.read_plugin_state(plugin_id, &plugin_root)?;
        if enabled {
            self.validate_compatibility(&state.manifest)?;
        }
        if state.enabled != enabled {
            state.enabled = enabled;
            state.paused_at_unix_ms = (!enabled).then(unix_millis);
            state.updated_at_unix_ms = unix_millis();
            self.write_state(&plugin_root, &state)?;
        }
        self.installed_from_state(plugin_id, state)
    }

    pub fn rollback(&self, plugin_id: &str) -> Result<InstalledPlugin, InstallerError> {
        validate_path_component(plugin_id)?;
        let plugin_root = self.plugin_root(plugin_id);
        let _lock = self.acquire_lock(plugin_id)?;
        let mut state = self.read_plugin_state(plugin_id, &plugin_root)?;
        let preflight = self.rollback_preflight_from_state(plugin_id, &state)?;
        let previous_version = state
            .previous_version
            .take()
            .ok_or(InstallerError::NotFound)?;
        let previous_manifest = state
            .previous_manifest
            .take()
            .ok_or(InstallerError::NotFound)?;
        debug_assert_eq!(preflight.current_version, state.active_version);
        debug_assert_eq!(preflight.target_version, previous_version);
        let failed_version = state.active_version.clone();
        // Rolling back from the foreground profile to a background manifest is
        // a permission expansion in reverse: the restored package asks for
        // automatic scheduling, so it must not inherit the enabled flag.
        let permission_expansion = previous_manifest
            .permissions
            .contains(&Permission::BackgroundRun)
            && !state
                .manifest
                .permissions
                .contains(&Permission::BackgroundRun);
        state.manifest = previous_manifest;
        state.active_version = previous_version;
        state.previous_version = None;
        state.previous_manifest = None;
        state.updated_at_unix_ms = unix_millis();
        if permission_expansion {
            state.enabled = false;
            state.paused_at_unix_ms = Some(state.updated_at_unix_ms);
        }
        self.write_state(&plugin_root, &state)?;
        let failed_directory = plugin_root
            .join(VERSIONS_DIRECTORY)
            .join(failed_version.to_string());
        // The rollback is committed at this point. A directory that stays
        // locked (antivirus, a Worker in its last moment) is retried by the
        // next install of that version; reporting Err here would make callers
        // restart the runtime of a version that is no longer installed.
        let _ = remove_tree_retrying(&failed_directory);
        self.installed_from_state(plugin_id, state)
    }

    pub fn uninstall(&self, plugin_id: &str, delete_data: bool) -> Result<(), InstallerError> {
        self.uninstall_with_hook(plugin_id, delete_data, |_| Ok(()))
    }

    fn uninstall_with_hook(
        &self,
        plugin_id: &str,
        delete_data: bool,
        mut hook: impl FnMut(UninstallPhase) -> Result<(), InstallerError>,
    ) -> Result<(), InstallerError> {
        validate_path_component(plugin_id)?;
        let plugin_root = self.plugin_root(plugin_id);
        let _lock = self.acquire_lock(plugin_id)?;
        let state = self.read_plugin_state(plugin_id, &plugin_root)?;
        state.validate_for(plugin_id, None)?;
        let transaction_id = transaction_id();
        let journal = TransactionJournal {
            schema: TRANSACTION_SCHEMA,
            transaction_id: transaction_id.clone(),
            action: TransactionAction::Uninstall,
            plugin_id: plugin_id.to_owned(),
            version: None,
            destination_existed: true,
            delete_data,
        };
        self.write_journal(&journal)?;
        hook(UninstallPhase::StateBefore)?;

        let state_path = plugin_root.join(STATE_FILE);
        remove_file_checked(&state_path)?;
        hook(UninstallPhase::StateAfter)?;
        hook(UninstallPhase::VersionsBefore)?;
        remove_tree_retrying(&plugin_root.join(VERSIONS_DIRECTORY))?;
        hook(UninstallPhase::VersionsAfter)?;
        if delete_data {
            hook(UninstallPhase::DataBefore)?;
            remove_tree_retrying(&plugin_root.join(DATA_DIRECTORY))?;
            hook(UninstallPhase::DataAfter)?;
            hook(UninstallPhase::ConfigBefore)?;
            remove_tree_retrying(&plugin_root.join(CONFIG_DIRECTORY))?;
            hook(UninstallPhase::ConfigAfter)?;
        }
        hook(UninstallPhase::JournalBefore)?;
        self.remove_journal(&transaction_id)?;
        hook(UninstallPhase::JournalAfter)?;
        drop(_lock);
        Ok(())
    }

    fn install_bytes_with_hook(
        &self,
        bytes: &[u8],
        trust_keys: &[TrustKey<'_>],
        enable: bool,
        mut hook: impl FnMut(InstallPhase) -> Result<(), InstallerError>,
    ) -> Result<InstallOutcome, InstallerError> {
        let package = VerifiedPackage::verify(bytes, trust_keys)?;
        let manifest = package.manifest().clone();
        validate_path_component(&manifest.id)?;
        self.validate_compatibility(&manifest)?;

        let plugin_id = manifest.id.clone();
        let version = manifest.version.clone();
        let plugin_root = self.plugin_root(&plugin_id);
        let _lock = self.acquire_lock(&plugin_id)?;
        let previous_state = match fs::symlink_metadata(plugin_root.join(STATE_FILE)) {
            Ok(_) => Some(self.read_plugin_state(&plugin_id, &plugin_root)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        if previous_state
            .as_ref()
            .is_some_and(|state| state.active_version == version)
        {
            return Err(InstallerError::VersionConflict);
        }

        ensure_private_directory(&plugin_root, "plugin directory")?;
        let versions_root = plugin_root.join(VERSIONS_DIRECTORY);
        ensure_private_directory(&versions_root, "plugin versions directory")?;
        ensure_private_directory(&plugin_root.join(DATA_DIRECTORY), "plugin data directory")?;
        ensure_private_directory(
            &plugin_root.join(CONFIG_DIRECTORY),
            "plugin configuration directory",
        )?;

        let destination = versions_root.join(version.to_string());
        let mut destination_existed = path_exists(&destination)?;
        if destination_existed {
            // A previously committed rollback may have left the failed version
            // directory behind. It is neither active nor a rollback target, so
            // reclaim it before reporting a conflict.
            let stale = previous_state.as_ref().is_none_or(|state| {
                state.active_version != version && state.previous_version.as_ref() != Some(&version)
            });
            if stale {
                remove_tree_retrying(&destination)?;
                destination_existed = path_exists(&destination)?;
            }
        }
        if destination_existed {
            return Err(InstallerError::VersionConflict);
        }
        let transaction_id = transaction_id();
        let staging = self.root.join(STAGING_DIRECTORY).join(&transaction_id);
        ensure_private_directory(&staging, "plugin staging directory")?;
        let journal = TransactionJournal {
            schema: TRANSACTION_SCHEMA,
            transaction_id: transaction_id.clone(),
            action: TransactionAction::Install,
            plugin_id: plugin_id.clone(),
            version: Some(version.clone()),
            destination_existed,
            delete_data: false,
        };
        self.write_journal(&journal)?;

        let mut state_committed = false;
        let staged = (|| {
            write_package_files(&staging, &package)?;
            hook(InstallPhase::FilesStaged)?;
            fs::rename(&staging, &destination)?;
            sync_parent_directory(&versions_root)?;
            hook(InstallPhase::VersionRenamed)?;
            let now = unix_millis();
            // A package that starts requesting background execution is a
            // permission expansion. Never carry a foreground enabled state into
            // automatic scheduling; the user must enable again, which stamps a
            // fresh suppression watermark.
            let permission_expansion = previous_state.as_ref().is_some_and(|previous| {
                manifest.permissions.contains(&Permission::BackgroundRun)
                    && !previous
                        .manifest
                        .permissions
                        .contains(&Permission::BackgroundRun)
            });
            let state = PluginState {
                schema: STATE_SCHEMA,
                manifest: manifest.clone(),
                active_version: version.clone(),
                enabled: if permission_expansion {
                    false
                } else {
                    previous_state
                        .as_ref()
                        .map_or(enable, |previous| previous.enabled)
                },
                paused_at_unix_ms: if permission_expansion {
                    Some(now)
                } else {
                    previous_state
                        .as_ref()
                        .and_then(|previous| previous.paused_at_unix_ms)
                },
                installed_at_unix_ms: previous_state
                    .as_ref()
                    .map_or(now, |previous| previous.installed_at_unix_ms),
                updated_at_unix_ms: now,
                previous_version: previous_state
                    .as_ref()
                    .map(|previous| previous.active_version.clone()),
                previous_manifest: previous_state
                    .as_ref()
                    .map(|previous| previous.manifest.clone()),
            };
            self.write_state(&plugin_root, &state)?;
            state_committed = true;
            hook(InstallPhase::StateCommitted)?;
            Ok(state)
        })();

        let state = match staged {
            Ok(state) => state,
            Err(error) => {
                let _ = remove_tree_checked(&staging);
                if !state_committed && !destination_existed {
                    let _ = remove_tree_checked(&destination);
                }
                if !state_committed {
                    let _ = self.remove_journal(&transaction_id);
                }
                return Err(error);
            }
        };
        self.remove_journal(&transaction_id)?;
        Ok(InstallOutcome {
            plugin: InstalledSurface {
                id: state.manifest.id.clone(),
                name: state
                    .manifest
                    .contributes
                    .first()
                    .map(|item| item.label.clone())
                    .unwrap_or_else(|| plugin_id.to_owned()),
                version: state.active_version,
                enabled: state.enabled,
            },
            previous_version: previous_state.map(|previous| previous.active_version),
        })
    }

    fn validate_compatibility(&self, manifest: &Manifest) -> Result<(), InstallerError> {
        if let Some(restriction) = self.compatibility_restriction(manifest) {
            return Err(InstallerError::Incompatible(match restriction {
                "plugin_host_too_old" => "plugin requires a newer Veyrix host",
                "plugin_host_too_new" => "plugin does not support this Veyrix host version",
                "plugin_protocol_incompatible" => "plugin does not support this host protocol",
                "plugin_platform_incompatible" => {
                    "plugin does not support this Windows architecture"
                }
                _ => unreachable!("known compatibility restriction"),
            }));
        }
        Ok(())
    }

    fn compatibility_restriction(&self, manifest: &Manifest) -> Option<&'static str> {
        let compatibility = &manifest.compatibility;
        if self.host.version < compatibility.min_host {
            return Some("plugin_host_too_old");
        }
        if self.host.version >= compatibility.max_host_exclusive {
            return Some("plugin_host_too_new");
        }
        if !(compatibility.min_protocol..=compatibility.max_protocol).contains(&self.host.protocol)
        {
            return Some("plugin_protocol_incompatible");
        }
        let expected = Platform {
            os: OperatingSystem::Windows,
            architecture: self.host.architecture,
        };
        if !compatibility.platforms.contains(&expected) {
            return Some("plugin_platform_incompatible");
        }
        None
    }

    fn installed_from_state(
        &self,
        plugin_id: &str,
        state: PluginState,
    ) -> Result<InstalledPlugin, InstallerError> {
        state.validate_for(plugin_id, None)?;
        let plugin_root = self.plugin_root(plugin_id);
        let program_directory = plugin_root
            .join(VERSIONS_DIRECTORY)
            .join(state.active_version.to_string());
        ensure_normal_directory(&program_directory, "installed plugin version")?;
        let ui_directory = program_directory.join("ui");
        let ui_entry = program_directory.join(&state.manifest.entrypoints.ui);
        ensure_normal_directory(&ui_directory, "installed plugin UI")?;
        ensure_regular_file(&ui_entry, "installed plugin UI entry")?;
        let worker = state
            .manifest
            .entrypoints
            .worker
            .as_ref()
            .map(|path| program_directory.join(path));
        let collector = state
            .manifest
            .entrypoints
            .collector
            .as_ref()
            .map(|path| program_directory.join(path));
        if let Some(path) = &worker {
            ensure_regular_file(path, "installed plugin Worker")?;
        }
        if let Some(path) = &collector {
            ensure_regular_file(path, "installed plugin Collector")?;
        }
        let compatibility_restriction = self.compatibility_restriction(&state.manifest);
        Ok(InstalledPlugin {
            id: plugin_id.to_owned(),
            name: state
                .manifest
                .contributes
                .first()
                .map(|item| item.label.clone())
                .unwrap_or_else(|| plugin_id.to_owned()),
            version: state.active_version,
            enabled: state.enabled,
            paused_at_unix_ms: state.paused_at_unix_ms,
            manifest: state.manifest,
            program_directory,
            ui_directory,
            ui_entry,
            worker,
            collector,
            data_directory: plugin_root.join(DATA_DIRECTORY),
            config_directory: plugin_root.join(CONFIG_DIRECTORY),
            compatibility_restriction,
        })
    }

    fn read_plugin_state(
        &self,
        plugin_id: &str,
        plugin_root: &Path,
    ) -> Result<PluginState, InstallerError> {
        ensure_normal_directory(plugin_root, "plugin directory")?;
        let path = plugin_root.join(STATE_FILE);
        let metadata = fs::symlink_metadata(&path)?;
        if !metadata.is_file()
            || metadata.file_type().is_symlink()
            || is_reparse_point(&metadata)
            || metadata.len() > MAX_STATE_BYTES
        {
            return Err(InstallerError::InvalidState(
                "plugin installation state path is unsafe",
            ));
        }
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;

            options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        }
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        options
            .open(path)?
            .take(MAX_STATE_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_STATE_BYTES {
            return Err(InstallerError::InvalidState(
                "plugin installation state is too large",
            ));
        }
        let state: PluginState = serde_json::from_slice(&bytes)?;
        state.validate_for(plugin_id, None)?;
        Ok(state)
    }

    fn write_state(&self, plugin_root: &Path, state: &PluginState) -> Result<(), InstallerError> {
        state.validate_for(&state.manifest.id, None)?;
        ensure_private_directory(plugin_root, "plugin directory")?;
        write_atomic_json(&plugin_root.join(STATE_FILE), state)
    }

    fn plugin_root(&self, plugin_id: &str) -> PathBuf {
        self.root.join(plugin_id)
    }

    fn acquire_lock(&self, plugin_id: &str) -> Result<File, InstallerError> {
        ensure_private_directory(&self.plugin_root(plugin_id), "plugin directory")?;
        let path = self.plugin_root(plugin_id).join(LOCK_FILE);
        let mut options = OpenOptions::new();
        options.create(true).write(true).read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;

            options.share_mode(0);
        }
        let file = options.open(path).map_err(|error| {
            if matches!(error.raw_os_error(), Some(5 | 32 | 33)) {
                InstallerError::Conflict
            } else {
                InstallerError::Io(error)
            }
        })?;
        ensure_private_path(&self.plugin_root(plugin_id).join(LOCK_FILE))?;
        Ok(file)
    }

    fn write_journal(&self, journal: &TransactionJournal) -> Result<(), InstallerError> {
        validate_path_component(&journal.plugin_id)?;
        if journal.schema != TRANSACTION_SCHEMA
            || !valid_transaction_id(&journal.transaction_id)
            || journal.version.as_ref().is_some_and(|version| {
                !version
                    .pre
                    .as_str()
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
            })
        {
            return Err(InstallerError::InvalidState(
                "plugin transaction journal is invalid",
            ));
        }
        let root = self.root.join(TRANSACTIONS_DIRECTORY);
        ensure_private_directory(&root, "transaction root")?;
        write_atomic_json(
            &root.join(format!("{}.json", journal.transaction_id)),
            journal,
        )
    }

    fn remove_journal(&self, transaction_id: &str) -> Result<(), InstallerError> {
        if !valid_transaction_id(transaction_id) {
            return Err(InstallerError::InvalidState(
                "invalid transaction identifier",
            ));
        }
        remove_file_checked(
            &self
                .root
                .join(TRANSACTIONS_DIRECTORY)
                .join(format!("{transaction_id}.json")),
        )
    }

    fn recover_pending_transactions(&self) -> Result<(), InstallerError> {
        let root = self.root.join(TRANSACTIONS_DIRECTORY);
        let mut paths = fs::read_dir(&root)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<Vec<_>, _>>()?;
        paths.sort();
        for path in paths {
            if path.extension().and_then(|value| value.to_str()) != Some("json") {
                continue;
            }
            let metadata = fs::symlink_metadata(&path)?;
            if !metadata.is_file() || is_reparse_point(&metadata) {
                return Err(InstallerError::UnsafePath);
            }
            let bytes = fs::read(&path)?;
            let journal: TransactionJournal = serde_json::from_slice(&bytes)?;
            validate_path_component(&journal.plugin_id)?;
            if journal.schema != TRANSACTION_SCHEMA
                || !valid_transaction_id(&journal.transaction_id)
            {
                return Err(InstallerError::InvalidState(
                    "pending plugin transaction is invalid",
                ));
            }
            // A supervisor or a second desktop may construct a manager while
            // another process is mid-transaction for this plugin. Only recover
            // a journal whose per-plugin lock is free; otherwise leave it for
            // the owner or the next startup.
            let _lock = match self.acquire_lock(&journal.plugin_id) {
                Ok(lock) => lock,
                Err(InstallerError::Conflict) => continue,
                Err(error) => return Err(error),
            };
            self.recover_transaction(&journal)?;
        }
        Ok(())
    }

    fn recover_transaction(&self, journal: &TransactionJournal) -> Result<(), InstallerError> {
        let plugin_root = self.plugin_root(&journal.plugin_id);
        let staging = self
            .root
            .join(STAGING_DIRECTORY)
            .join(&journal.transaction_id);
        match journal.action {
            TransactionAction::Install => {
                let version = journal
                    .version
                    .as_ref()
                    .ok_or(InstallerError::InvalidState(
                        "install transaction has no version",
                    ))?;
                let destination = plugin_root
                    .join(VERSIONS_DIRECTORY)
                    .join(version.to_string());
                let committed = match self.read_plugin_state(&journal.plugin_id, &plugin_root) {
                    Ok(state) => state.active_version == *version,
                    Err(InstallerError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                        false
                    }
                    Err(error) => return Err(error),
                };
                if !committed && !journal.destination_existed {
                    remove_tree_checked(&destination)?;
                }
                remove_tree_checked(&staging)?;
            }
            TransactionAction::Uninstall => {
                remove_file_checked(&plugin_root.join(STATE_FILE))?;
                remove_tree_checked(&plugin_root.join(VERSIONS_DIRECTORY))?;
                if journal.delete_data {
                    remove_tree_checked(&plugin_root.join(DATA_DIRECTORY))?;
                    remove_tree_checked(&plugin_root.join(CONFIG_DIRECTORY))?;
                }
            }
        }
        self.remove_journal(&journal.transaction_id)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InstallPhase {
    FilesStaged,
    VersionRenamed,
    StateCommitted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UninstallPhase {
    StateBefore,
    StateAfter,
    VersionsBefore,
    VersionsAfter,
    DataBefore,
    DataAfter,
    ConfigBefore,
    ConfigAfter,
    JournalBefore,
    JournalAfter,
}

fn read_package_file(package_path: &Path) -> Result<Vec<u8>, InstallerError> {
    if package_path
        .extension()
        .and_then(|value| value.to_str())
        .is_none_or(|value| !value.eq_ignore_ascii_case("vxp"))
    {
        return Err(InstallerError::InvalidRoot(
            "plugin package must use the .vxp extension",
        ));
    }
    let metadata = fs::metadata(package_path)?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_ARCHIVE_BYTES as u64 {
        return Err(InstallerError::InvalidRoot(
            "plugin package file is invalid or too large",
        ));
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    File::open(package_path)?
        .take(MAX_ARCHIVE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_ARCHIVE_BYTES {
        return Err(InstallerError::InvalidRoot(
            "plugin package exceeds the archive limit",
        ));
    }
    Ok(bytes)
}

fn write_package_files(root: &Path, package: &VerifiedPackage) -> Result<(), InstallerError> {
    let mut directories = HashSet::new();
    for file in package.files() {
        validate_relative_path(&file.path)?;
        let mut destination = root.to_path_buf();
        let parts = file.path.split('/').collect::<Vec<_>>();
        for component in &parts[..parts.len() - 1] {
            destination.push(component);
            if directories.insert(destination.clone()) {
                ensure_private_directory(&destination, "plugin package directory")?;
            }
        }
        destination.push(parts[parts.len() - 1]);
        if path_exists(&destination)? {
            return Err(InstallerError::UnsafePath);
        }
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_WRITE_THROUGH,
            };

            options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_WRITE_THROUGH);
        }
        let mut output = options.open(&destination)?;
        if is_reparse_point(&output.metadata()?) {
            return Err(InstallerError::UnsafePath);
        }
        output.write_all(&file.bytes)?;
        output.sync_all()?;
    }
    Ok(())
}

fn validate_relative_path(path: &str) -> Result<(), InstallerError> {
    if path.is_empty()
        || path.contains('\\')
        || path.contains(':')
        || path.starts_with('/')
        || path.chars().any(char::is_control)
    {
        return Err(InstallerError::UnsafePath);
    }
    for component in path.split('/') {
        validate_path_component(component)?;
    }
    Ok(())
}

fn validate_path_component(value: &str) -> Result<(), InstallerError> {
    if value.is_empty()
        || value.len() > 100
        || value == "."
        || value == ".."
        || value.ends_with('.')
        || value.ends_with(' ')
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_' | b'+'))
        || windows_reserved_name(value)
    {
        return Err(InstallerError::InvalidPluginId);
    }
    Ok(())
}

fn windows_reserved_name(value: &str) -> bool {
    let stem = value
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(stem.as_str(), "con" | "prn" | "aux" | "nul" | "clock$")
        || stem
            .strip_prefix("com")
            .is_some_and(|suffix| (1..=9).contains(&suffix.parse::<u8>().unwrap_or(0)))
        || stem
            .strip_prefix("lpt")
            .is_some_and(|suffix| (1..=9).contains(&suffix.parse::<u8>().unwrap_or(0)))
}

fn ensure_normal_directory(path: &Path, label: &str) -> Result<(), InstallerError> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() || is_reparse_point(&metadata) {
        return Err(InstallerError::InvalidState(match label {
            "plugin directory" => "plugin directory is unsafe",
            "installed plugin version" => "installed plugin version path is unsafe",
            "installed plugin UI" => "installed plugin UI path is unsafe",
            _ => "plugin installation directory is unsafe",
        }));
    }
    Ok(())
}

fn ensure_regular_file(path: &Path, label: &str) -> Result<(), InstallerError> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() || is_reparse_point(&metadata) {
        return Err(InstallerError::InvalidState(match label {
            "installed plugin UI entry" => "installed plugin UI entry is unsafe",
            "installed plugin Worker" => "installed plugin Worker path is unsafe",
            "installed plugin Collector" => "installed plugin Collector path is unsafe",
            _ => "plugin installation file is unsafe",
        }));
    }
    Ok(())
}

fn ensure_private_directory(path: &Path, label: &str) -> Result<(), InstallerError> {
    fs::create_dir_all(path)?;
    ensure_normal_directory(path, label)?;
    ensure_private_path(path)
}

fn path_exists(path: &Path) -> Result<bool, InstallerError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn remove_file_checked(path: &Path) -> Result<(), InstallerError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if !metadata.is_file()
                || metadata.file_type().is_symlink()
                || is_reparse_point(&metadata)
            {
                return Err(InstallerError::UnsafePath);
            }
            match fs::remove_file(path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error.into()),
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// A Worker that is still exiting holds its image and log files open. Windows
/// reports `ERROR_ACCESS_DENIED` (5) or a sharing violation (32/33) until the
/// process is gone. The host flips the lifecycle before calling here, so give
/// the supervisor a bounded window to stop the Worker instead of failing the
/// whole rollback or uninstall transaction.
fn remove_tree_retrying(path: &Path) -> Result<(), InstallerError> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match remove_tree_checked(path) {
            Ok(()) => return Ok(()),
            Err(InstallerError::Io(error))
                if matches!(
                    error.raw_os_error(),
                    Some(5) | Some(32) | Some(33) | Some(145)
                ) && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(error) => return Err(error),
        }
    }
}

fn remove_tree_checked(path: &Path) -> Result<(), InstallerError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if !metadata.is_dir()
                || metadata.file_type().is_symlink()
                || is_reparse_point(&metadata)
            {
                return Err(InstallerError::UnsafePath);
            }
            ensure_tree_has_no_reparse_points(path)?;
            fs::remove_dir_all(path)?;
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn ensure_tree_has_no_reparse_points(path: &Path) -> Result<(), InstallerError> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let metadata = fs::symlink_metadata(entry.path())?;
        if metadata.file_type().is_symlink() || is_reparse_point(&metadata) {
            return Err(InstallerError::UnsafePath);
        }
        if metadata.is_dir() {
            ensure_tree_has_no_reparse_points(&entry.path())?;
        } else if !metadata.is_file() {
            return Err(InstallerError::UnsafePath);
        }
    }
    Ok(())
}

fn write_atomic_json(path: &Path, value: &impl Serialize) -> Result<(), InstallerError> {
    let bytes = serde_json::to_vec(value)?;
    if bytes.len() as u64 > MAX_STATE_BYTES {
        return Err(InstallerError::InvalidState(
            "plugin installation state is too large",
        ));
    }
    let parent = path.parent().ok_or(InstallerError::UnsafePath)?;
    ensure_private_directory(parent, "plugin state directory")?;
    if fs::symlink_metadata(path)
        .is_ok_and(|metadata| metadata.file_type().is_symlink() || is_reparse_point(&metadata))
    {
        return Err(InstallerError::UnsafePath);
    }
    let temporary = path.with_extension(format!("tmp-{}-{}", std::process::id(), unique_nonce()));
    let result = (|| {
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_WRITE_THROUGH,
            };

            options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_WRITE_THROUGH);
        }
        let mut file = options.open(&temporary)?;
        ensure_private_path(&temporary)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        replace_file(&temporary, path)?;
        sync_parent_directory(parent)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn unique_nonce() -> String {
    let now = unix_millis();
    let sequence = NONCE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("{now:016x}-{:016x}-{sequence:016x}", std::process::id())
}

fn transaction_id() -> String {
    format!("txn-{}", unique_nonce())
}

fn valid_transaction_id(value: &str) -> bool {
    value.strip_prefix("txn-").is_some_and(|suffix| {
        (1..=64).contains(&suffix.len())
            && suffix
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
    })
}

#[cfg(windows)]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;

    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

#[cfg(windows)]
fn replace_file(source: &Path, destination: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };

    let source = source
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let destination = destination
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let result = unsafe {
        MoveFileExW(
            source.as_ptr(),
            destination.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn replace_file(source: &Path, destination: &Path) -> io::Result<()> {
    fs::rename(source, destination)
}

#[cfg(windows)]
fn sync_parent_directory(_path: &Path) -> io::Result<()> {
    // MoveFileExW with MOVEFILE_WRITE_THROUGH flushes the rename.
    Ok(())
}

#[cfg(not(windows))]
fn sync_parent_directory(path: &Path) -> io::Result<()> {
    OpenOptions::new().read(true).open(path)?.sync_all()
}

#[cfg(windows)]
fn ensure_private_path(path: &Path) -> Result<(), InstallerError> {
    use std::{
        ffi::OsStr,
        os::windows::{
            ffi::OsStrExt,
            io::{AsRawHandle, FromRawHandle, OwnedHandle},
        },
        ptr::null_mut,
    };
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::{
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
                SDDL_REVISION_1,
            },
            DACL_SECURITY_INFORMATION, GetTokenInformation, PROTECTED_DACL_SECURITY_INFORMATION,
            SetFileSecurityW, TOKEN_QUERY, TOKEN_USER, TokenUser,
        },
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };

    let mut raw_token = null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    let token = unsafe { OwnedHandle::from_raw_handle(raw_token) };
    let mut length = 0;
    unsafe {
        GetTokenInformation(token.as_raw_handle(), TokenUser, null_mut(), 0, &mut length);
    }
    if !(size_of::<TOKEN_USER>() as u32..=64 * 1024).contains(&length) {
        return Err(InstallerError::InvalidState(
            "current user token is unavailable",
        ));
    }
    let mut storage = vec![0usize; (length as usize).div_ceil(size_of::<usize>())];
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            storage.as_mut_ptr().cast(),
            length,
            &mut length,
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    let sid = unsafe { (*storage.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    let mut sid_text = null_mut();
    if unsafe { ConvertSidToStringSidW(sid, &mut sid_text) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    let mut sid_length = 0;
    while unsafe { *sid_text.add(sid_length) } != 0 {
        sid_length += 1;
    }
    let sid = String::from_utf16(unsafe { std::slice::from_raw_parts(sid_text, sid_length) })
        .map_err(|_| InstallerError::InvalidState("current user SID is invalid"))?;
    unsafe {
        LocalFree(sid_text.cast());
    }

    let sddl = private_acl(&sid);
    let wide_sddl = OsStr::new(&sddl)
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let mut descriptor = null_mut();
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide_sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    let path = path
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let result = unsafe {
        SetFileSecurityW(
            path.as_ptr(),
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            descriptor,
        )
    };
    unsafe {
        LocalFree(descriptor);
    }
    if result == 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

#[cfg(windows)]
fn private_acl(sid: &str) -> String {
    format!("D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;SY)")
}

#[cfg(not(windows))]
fn ensure_private_path(_path: &Path) -> Result<(), InstallerError> {
    Ok(())
}
