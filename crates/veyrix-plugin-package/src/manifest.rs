use crate::MANIFEST_DOMAIN;
use crate::error::PackageError;
use crate::path::{collision_key, validate_path};
use semver::Version;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use veyrix_plugin_signature::{TrustKey, decode_hex, verify_signed_document};

pub const MANIFEST_PATH: &str = "manifest.json";
pub const SIGNATURE_PATH: &str = "manifest.sig";
pub const MAX_MANIFEST_BYTES: u64 = 256 * 1024;
pub const MAX_FILES: usize = 4096;
pub const MAX_FILE_BYTES: u64 = 128 * 1024 * 1024;
pub const MAX_TOTAL_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Manifest {
    pub schema_version: u16,
    pub id: String,
    pub version: Version,
    pub publisher: Publisher,
    pub compatibility: Compatibility,
    pub entrypoints: Entrypoints,
    pub runtime: Runtime,
    pub permissions: Vec<Permission>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub known_apps: Vec<String>,
    pub contributes: Vec<Contribution>,
    pub files: Vec<FileRecord>,
    pub data: DataContract,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Publisher {
    pub id: String,
    pub name: String,
    pub key_id: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Compatibility {
    pub min_host: Version,
    pub max_host_exclusive: Version,
    pub min_protocol: u16,
    pub max_protocol: u16,
    pub platforms: Vec<Platform>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Platform {
    pub os: OperatingSystem,
    pub architecture: Architecture,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum OperatingSystem {
    Windows,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Architecture {
    X86_64,
    Aarch64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Entrypoints {
    pub ui: String,
    pub worker: Option<String>,
    pub collector: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Runtime {
    pub mode: RuntimeMode,
    pub start_at_login: bool,
    pub idle_timeout_seconds: Option<u32>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeMode {
    OnDemand,
    Background,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    StoragePrivate,
    Notifications,
    NetworkTrafficObserve,
    BackgroundRun,
    WindowsService,
    AppsLaunchKnown,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Contribution {
    pub kind: ContributionKind,
    pub id: String,
    pub label: String,
    pub page: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ContributionKind {
    Navigation,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FileRecord {
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DataContract {
    pub format: u16,
    pub migrations: Vec<DataMigration>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DataMigration {
    pub from: u16,
    pub to: u16,
}

/// The first launch profile grants exactly the reviewed adapters as a set.
/// Phase 3 granted the foreground pair; Phase 4 adds `background_run` for the
/// supervised scheduler. No other permission may be combined with the launcher
/// adapters, and the adapter list itself is frozen.
pub fn valid_launch_scope(id: &str, permissions: &[Permission], apps: &[String]) -> bool {
    if !permissions.contains(&Permission::AppsLaunchKnown) {
        return apps.is_empty() && id != "official.remote-dev-launcher";
    }
    let mut unique = permissions.to_vec();
    unique.sort_by_key(|permission| format!("{permission:?}"));
    unique.dedup();
    unique.len() == permissions.len()
        && permissions.contains(&Permission::StoragePrivate)
        && apps.len() == 2
        && apps.iter().map(String::as_str).collect::<Vec<_>>() == ["uu-remote", "t3-code"]
        && (permissions.len() == 2
            || (permissions.len() == 3 && permissions.contains(&Permission::BackgroundRun)))
        && id == "official.remote-dev-launcher"
}

/// Known-app plugins declare either the Phase 3 foreground profile or the
/// Phase 4 supervised background profile. `background_run` and login restore
/// must move together so a package cannot request background execution without
/// a login path, or vice versa.
fn valid_launch_runtime(runtime: &Runtime, permissions: &[Permission], known_apps: usize) -> bool {
    if known_apps == 0 {
        return true;
    }
    if permissions.contains(&Permission::BackgroundRun) {
        runtime.mode == RuntimeMode::Background && runtime.start_at_login
    } else {
        runtime.mode == RuntimeMode::OnDemand && !runtime.start_at_login
    }
}

impl Manifest {
    pub fn open(bytes: &[u8], keys: &[TrustKey<'_>]) -> Result<Self, PackageError> {
        let envelope = verify_signed_document(bytes, MANIFEST_DOMAIN, keys)
            .map_err(PackageError::ManifestSignature)?;
        let payload = envelope
            .payload_bytes()
            .map_err(PackageError::ManifestSignature)?;
        Self::open_payload(&payload, &envelope.key_id)
    }

    pub(crate) fn open_signed_payload(
        payload: &[u8],
        signature: &[u8],
        keys: &[TrustKey<'_>],
    ) -> Result<Self, PackageError> {
        let envelope = verify_signed_document(signature, MANIFEST_DOMAIN, keys)
            .map_err(PackageError::ManifestSignature)?;
        let signed = envelope
            .payload_bytes()
            .map_err(PackageError::ManifestSignature)?;
        if signed != payload {
            return Err(PackageError::ManifestSignature(
                crate::SignatureError::InvalidSignature,
            ));
        }
        Self::open_payload(payload, &envelope.key_id)
    }

    fn open_payload(payload: &[u8], key_id: &str) -> Result<Self, PackageError> {
        let manifest: Self =
            serde_json::from_slice(payload).map_err(|_| PackageError::ManifestEncoding)?;
        if manifest.publisher.key_id != key_id {
            return Err(PackageError::Schema);
        }
        manifest.validate()?;
        Ok(manifest)
    }

    pub(crate) fn validate(&self) -> Result<(), PackageError> {
        if !valid_launch_scope(&self.id, &self.permissions, &self.known_apps)
            || self.schema_version != if self.known_apps.is_empty() { 1 } else { 2 }
            || (!self.known_apps.is_empty()
                && (self.entrypoints.worker.is_none()
                    || self.entrypoints.collector.is_some()
                    || !valid_launch_runtime(
                        &self.runtime,
                        &self.permissions,
                        self.known_apps.len(),
                    )))
            || !valid_plugin_id(&self.id)
            || !valid_plugin_id(&self.publisher.id)
            || !valid_label(&self.publisher.name, 100)
            || !valid_token(&self.publisher.key_id, 100)
            || !self.version.build.is_empty()
            || self.files.is_empty()
            || self.files.len() > MAX_FILES
            || self.compatibility.platforms.is_empty()
            || self.compatibility.min_protocol == 0
            || self.compatibility.min_protocol > self.compatibility.max_protocol
            || !self.compatibility.min_host.build.is_empty()
            || !self.compatibility.max_host_exclusive.build.is_empty()
            || self.compatibility.min_host >= self.compatibility.max_host_exclusive
            || self.data.format == 0
            || self.contributes.len() > 32
        {
            return Err(PackageError::Schema);
        }

        let platforms = self.compatibility.platforms.iter().collect::<HashSet<_>>();
        if platforms.len() != self.compatibility.platforms.len() {
            return Err(PackageError::Schema);
        }
        let permissions = self.permissions.iter().copied().collect::<HashSet<_>>();
        if permissions.len() != self.permissions.len()
            || (self.runtime.mode == RuntimeMode::Background
                && !permissions.contains(&Permission::BackgroundRun))
            || (self.runtime.start_at_login && !permissions.contains(&Permission::BackgroundRun))
            || (self.entrypoints.collector.is_some()
                && !permissions.contains(&Permission::WindowsService))
        {
            return Err(PackageError::Schema);
        }

        let mut names = HashSet::new();
        let mut collisions = HashSet::new();
        let mut total = 0u64;
        for file in &self.files {
            let path = validate_path(&file.path)?;
            if path != file.path || !collisions.insert(collision_key(&path)) {
                return Err(PackageError::CaseCollision);
            }
            if path == MANIFEST_PATH
                || !names.insert(path.clone())
                || !(1..=MAX_FILE_BYTES).contains(&file.bytes)
                || decode_hex::<32>(&file.sha256).is_none()
                || (path.to_ascii_lowercase().ends_with(".exe") && !path.starts_with("bin/"))
            {
                return Err(PackageError::Schema);
            }
            total = total
                .checked_add(file.bytes)
                .ok_or(PackageError::SizeLimit)?;
            if total > MAX_TOTAL_BYTES {
                return Err(PackageError::SizeLimit);
            }
        }

        validate_ui_entry(&self.entrypoints.ui, &names)?;
        validate_optional_entry(self.entrypoints.worker.as_deref(), &names, "worker")?;
        validate_optional_entry(self.entrypoints.collector.as_deref(), &names, "collector")?;

        let mut migration_pairs = HashSet::new();
        for migration in &self.data.migrations {
            if migration.from == 0
                || migration.from >= migration.to
                || migration.to > self.data.format
                || !migration_pairs.insert((migration.from, migration.to))
            {
                return Err(PackageError::Schema);
            }
        }

        for contribution in &self.contributes {
            if !valid_token(&contribution.id, 64)
                || !valid_label(&contribution.label, 80)
                || !valid_page(&contribution.page)
            {
                return Err(PackageError::Schema);
            }
        }
        Ok(())
    }
}

fn validate_ui_entry(value: &str, files: &HashSet<String>) -> Result<(), PackageError> {
    let path = validate_path(value)?;
    if path != "ui/index.html" || !files.contains(&path) {
        return Err(PackageError::Schema);
    }
    Ok(())
}

fn validate_optional_entry(
    value: Option<&str>,
    files: &HashSet<String>,
    kind: &str,
) -> Result<(), PackageError> {
    let Some(value) = value else {
        return Ok(());
    };
    let path = validate_path(value)?;
    let prefix = format!("bin/{kind}");
    if !path.starts_with(&prefix) || !path.to_ascii_lowercase().ends_with(".exe") {
        return Err(PackageError::Schema);
    }
    if !files.contains(&path) {
        return Err(PackageError::FileSetMismatch);
    }
    Ok(())
}

fn valid_plugin_id(value: &str) -> bool {
    valid_token(value, 64)
        && value.contains('.')
        && value
            .split('.')
            .all(|segment| !segment.is_empty() && value.is_ascii())
}

fn valid_token(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_' | b'-')
        })
        && value
            .as_bytes()
            .last()
            .is_some_and(u8::is_ascii_alphanumeric)
}

fn valid_label(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.chars().count() <= max && !value.chars().any(char::is_control)
}

fn valid_page(value: &str) -> bool {
    valid_token(value, 64)
}

#[cfg(test)]
pub(crate) fn unsigned_manifest(bytes: &[u8]) -> Result<Manifest, PackageError> {
    let manifest: Manifest =
        serde_json::from_slice(bytes).map_err(|_| PackageError::ManifestEncoding)?;
    manifest.validate()?;
    Ok(manifest)
}
