//! Catalog trust keys, cached policy verification, and fail-closed runtime
//! restrictions. Every catalog decision that can block a plugin lives here.

use semver::Version;
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use veyrix_plugin_catalog::{CatalogChannel, CatalogCheckpoint, PluginEntry, VerifiedCatalog};
use veyrix_plugin_catalog_store::{
    CachedCatalog, PluginCatalogStore, PolicyPlugin, PolicyRelease, PolicySnapshot,
};
use veyrix_plugin_package::{TrustKey, decode_hex};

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
pub(crate) enum RuntimePolicy {
    None,
    Trusted(PolicySnapshot),
    Unavailable(String),
}

impl RuntimePolicy {
    pub(crate) fn policy(&self) -> Result<Option<PolicySnapshot>, String> {
        match self {
            Self::None => Ok(None),
            Self::Trusted(policy) => Ok(Some(policy.clone())),
            Self::Unavailable(error) => Err(policy_unavailable_error(error)),
        }
    }

    pub(crate) fn restriction(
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

    pub(crate) fn snapshot_restriction(
        &self,
        plugin_id: &str,
        version: &Version,
    ) -> Option<&'static str> {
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
    let bytes = match veyrix_fs::read_regular_bounded(path, MAX_CATALOG_SECURITY_FLOOR_BYTES) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Ok(None),
        Err(veyrix_fs::FsError::UnsafePath | veyrix_fs::FsError::TooLarge) => {
            return Err("plugin_catalog_security_floor_corrupt".into());
        }
        Err(veyrix_fs::FsError::Io(error)) => {
            return Err(format!(
                "plugin_catalog_security_floor_unavailable: {error}"
            ));
        }
    };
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
    veyrix_fs::atomic_replace_private(path, &bytes)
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
    let bytes = match veyrix_fs::read_regular_bounded(path, 1) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Ok(false),
        Err(veyrix_fs::FsError::UnsafePath | veyrix_fs::FsError::TooLarge) => {
            return Err("plugin_catalog_marker_corrupt".into());
        }
        Err(veyrix_fs::FsError::Io(error)) => {
            return Err(format!("plugin_catalog_marker_unavailable: {error}"));
        }
    };
    if bytes != b"1" {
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
    veyrix_fs::atomic_replace_private(&path, b"1")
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

pub(crate) fn local_plugin_root() -> Result<PathBuf, String> {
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

/// Cohesive facade for catalog trust keys and the fail-closed runtime policy.
#[derive(Clone)]
pub(crate) struct PluginPolicy {
    trust_keys: Vec<OwnedTrustKey>,
    policy: Arc<Mutex<RuntimePolicy>>,
}

impl PluginPolicy {
    /// Load trust keys and the cached policy; returns the startup error for the
    /// host error registry when the cache cannot be trusted.
    pub(crate) fn open_local() -> (Self, Option<String>) {
        let trust_keys = load_trust_keys();
        let (policy, startup_error) =
            runtime_policy_from_cache_result(load_cached_policy(&trust_keys));
        (
            Self {
                trust_keys,
                policy: Arc::new(Mutex::new(policy)),
            },
            startup_error,
        )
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

    pub(crate) fn trust_configured(&self) -> bool {
        !self.trust_keys.is_empty()
    }

    pub(crate) fn policy(&self) -> Result<Option<PolicySnapshot>, String> {
        self.state()?.policy()
    }

    pub(crate) fn state(&self) -> Result<RuntimePolicy, String> {
        self.policy
            .lock()
            .map(|policy| policy.clone())
            .map_err(|_| "plugin catalog policy is unavailable".into())
    }

    pub(crate) fn publish(&self, policy: PolicySnapshot) -> Result<(), String> {
        let mut current = self
            .policy
            .lock()
            .map_err(|_| "plugin catalog policy is unavailable".to_string())?;
        *current = RuntimePolicy::Trusted(policy);
        Ok(())
    }

    pub(crate) fn refresh_from_cache(&self) -> Result<(), String> {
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

    #[cfg(test)]
    pub(crate) fn from_runtime_policy(policy: RuntimePolicy) -> Self {
        Self {
            trust_keys: Vec::new(),
            policy: Arc::new(Mutex::new(policy)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicU64, Ordering};
    use veyrix_plugin_catalog::Availability;

    static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    struct TestDirectory {
        path: PathBuf,
    }

    impl TestDirectory {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "veyrix-plugin-policy-{}-{}",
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

    fn expected_policy_plugin() -> PolicyPlugin {
        PolicyPlugin {
            id: "official.traffic-monitor".into(),
            minimum_version: Version::parse("1.1.0").unwrap(),
            blocked_versions: vec![Version::parse("1.2.0").unwrap()],
            releases: vec![
                PolicyRelease {
                    version: Version::parse("1.1.0").unwrap(),
                    availability: Availability::Available,
                },
                PolicyRelease {
                    version: Version::parse("1.2.0").unwrap(),
                    availability: Availability::Delisted,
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
        availability_changed.plugins[0].releases[1].availability = Availability::Available;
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
        let signed_ids = HashSet::new();
        merge_historical_policy(&mut cached_policy, &signed_ids, &floor);
        assert_eq!(cached_policy.plugins, vec![restricted.clone()]);

        let signed_ids = HashSet::from([restricted.id.clone()]);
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
            plugins: vec![PolicyPlugin {
                id: "official.traffic-monitor".into(),
                minimum_version: Version::parse("1.0.1").unwrap(),
                blocked_versions: vec![Version::parse("1.2.0").unwrap()],
                releases: vec![
                    PolicyRelease {
                        version: Version::parse("1.0.0").unwrap(),
                        availability: Availability::Available,
                    },
                    PolicyRelease {
                        version: Version::parse("1.1.0").unwrap(),
                        availability: Availability::Delisted,
                    },
                    PolicyRelease {
                        version: Version::parse("1.2.0").unwrap(),
                        availability: Availability::Available,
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
    fn builtin_official_trust_key_decodes_valid_p256_coordinates() {
        let keys = load_trust_keys();
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].id, OFFICIAL_TRUST_KEY_ID);
        assert_eq!(keys[0].coordinates.len(), 64);
    }
}
