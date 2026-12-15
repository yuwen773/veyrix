use crate::{
    http_client::{self, HttpPolicy},
    plugin_bridge::PluginBridgeState,
    plugin_issue,
    plugin_manager::{self, PluginRuntimeState, PluginSnapshot, disable_for_policy, host_context},
    plugin_policy::{
        CatalogSecurityFloor, catalog_cache_was_initialized, check_catalog_schema,
        load_catalog_security_floor, local_plugin_cache_root, mark_catalog_initialized,
        policy_restriction, record_catalog_security_floor, require_legacy_restrictions,
        unix_seconds, validate_policy_snapshot, verify_cached_catalog,
    },
    plugin_webview::PluginWebAssets,
};
use semver::Version;
use serde::Serialize;
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tauri::{State, Webview};
use url::Url;
use veyrix_plugin_catalog::{
    Availability, CatalogChannel, CatalogCheckpoint, CatalogError, CatalogRelease, VerifiedCatalog,
};
use veyrix_plugin_catalog_store::{CachedCatalog, PluginCatalogStore, PolicySnapshot, StoreError};
use veyrix_plugin_package::{MAX_ARCHIVE_BYTES, Permission, TrustKey, VerifiedPackage};
use veyrix_proto::PluginIssue;

#[cfg(feature = "plugin-catalog-v2")]
const DEFAULT_CATALOG_BASE_URL: &str =
    "https://raw.githubusercontent.com/yuwen773/veyrix-plugins/main/catalog/v2/stable";
#[cfg(not(feature = "plugin-catalog-v2"))]
const DEFAULT_CATALOG_BASE_URL: &str =
    "https://raw.githubusercontent.com/yuwen773/veyrix-plugins/main/catalog/stable";
const CATALOG_DOCUMENT_LIMIT: usize = 256 * 1024;
const CATALOG_TIMEOUT: Duration = Duration::from_secs(20);
const PACKAGE_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const MAX_REDIRECTS: usize = 3;
const CATALOG_CHECKPOINT_FILE: &str = "checkpoint.json";
const PACKAGE_HOSTS: &[&str] = &[
    "github.com",
    "github-releases.githubusercontent.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];

static DOWNLOAD_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct MarketInstall<'a> {
    plugin_id: &'a str,
    version: &'a Version,
    enable: bool,
}

#[derive(Debug, PartialEq)]
enum CatalogRecovery {
    CleanFirstInstall,
    Current(CatalogCheckpoint),
    Repair(CatalogSecurityFloor),
}

enum CatalogFetchOutcome {
    Persisted {
        cached: CachedCatalog,
        policy: PolicySnapshot,
    },
    PolicyOnly {
        policy: PolicySnapshot,
        error: String,
    },
}

impl CatalogRecovery {
    fn checkpoint(&self) -> Option<&CatalogCheckpoint> {
        match self {
            Self::CleanFirstInstall => None,
            Self::Current(checkpoint) => Some(checkpoint),
            Self::Repair(floor) => Some(floor.checkpoint()),
        }
    }

    fn requires_repair(&self) -> bool {
        matches!(self, Self::Repair(_))
    }
}

struct SelectionContext {
    host: Version,
    protocol: u16,
    architecture: veyrix_plugin_package::Architecture,
    now: u64,
    expired: bool,
}

#[derive(Clone)]
pub struct PluginMarketState {
    runtime: PluginRuntimeState,
    store: Result<PluginCatalogStore, String>,
    catalog_base_url: String,
    catalog_host: Result<String, String>,
    refresh_lock: Arc<Mutex<()>>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginMarketSnapshot {
    channel: String,
    freshness: String,
    sequence: u64,
    issued_at_unix_ms: u64,
    expires_at_unix_ms: u64,
    checked_at_unix_ms: u64,
    packages: Vec<PluginMarketPackage>,
    errors: Vec<PluginIssue>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginMarketPackage {
    plugin_id: String,
    name: String,
    summary: String,
    description: String,
    publisher: String,
    version: String,
    permissions: Vec<Permission>,
    known_apps: Vec<String>,
    package_bytes: u64,
    package_sha256: String,
    availability: String,
    unavailable_reason: Option<String>,
}

impl PluginMarketState {
    pub fn open(runtime: PluginRuntimeState) -> Self {
        let store = local_plugin_cache_root()
            .and_then(|root| PluginCatalogStore::open(root).map_err(|error| error.to_string()));
        let catalog_base_url = catalog_base_url();
        let catalog_host = Url::parse(&catalog_base_url)
            .ok()
            .and_then(|url| url.host_str().map(str::to_ascii_lowercase))
            .ok_or_else(|| "plugin catalog base URL is invalid".to_string());
        Self {
            runtime,
            store,
            catalog_base_url,
            catalog_host,
            refresh_lock: Arc::new(Mutex::new(())),
        }
    }

    fn snapshot(&self) -> PluginMarketSnapshot {
        match self.load_cached() {
            Ok(Some(cached)) => self.cached_snapshot(&cached, "cached", Vec::new()),
            Ok(None) => unavailable_snapshot("plugin_catalog_cache_empty"),
            Err(error) => unavailable_with_error(error),
        }
    }

    fn refresh(
        &self,
        force: bool,
        webview: &Webview,
        bridge: &PluginBridgeState,
        assets: &PluginWebAssets,
    ) -> PluginMarketSnapshot {
        let Ok(_refresh) = self.refresh_lock.try_lock() else {
            return unavailable_snapshot("plugin_market_refresh_busy");
        };
        if !force {
            return match self.load_cached() {
                Ok(Some(cached)) => self.cached_snapshot(&cached, "cached", Vec::new()),
                Ok(None) => unavailable_snapshot("plugin_catalog_cache_empty"),
                Err(error) => unavailable_with_error(error),
            };
        }
        match self.fetch_and_install_catalog() {
            Ok(CatalogFetchOutcome::Persisted { cached, policy }) => {
                match self.runtime.publish_policy(policy) {
                    Ok(()) => {
                        let errors = self.enforce_runtime_policy(webview, bridge, assets);
                        self.cached_snapshot(&cached, "online", errors)
                    }
                    Err(error) => {
                        let mut errors = self.enforce_runtime_policy(webview, bridge, assets);
                        errors.insert(
                            0,
                            PluginIssue::with_detail("plugin_catalog_policy_publish_failed", error),
                        );
                        self.cached_snapshot(&cached, "unavailable", errors)
                    }
                }
            }
            Ok(CatalogFetchOutcome::PolicyOnly { policy, error }) => {
                let mut errors = match self.runtime.publish_policy(policy) {
                    Ok(()) => self.enforce_runtime_policy(webview, bridge, assets),
                    Err(publish_error) => {
                        let mut errors = self.enforce_runtime_policy(webview, bridge, assets);
                        errors.insert(
                            0,
                            PluginIssue::with_detail(
                                "plugin_catalog_policy_publish_failed",
                                publish_error,
                            ),
                        );
                        errors
                    }
                };
                errors.insert(0, plugin_issue::from_message(&error));
                unavailable_with_errors(errors)
            }
            Err(error) => match self.load_cached() {
                Ok(Some(cached)) => self.cached_snapshot(
                    &cached,
                    "offline",
                    vec![plugin_issue::from_message(&error)],
                ),
                Ok(None) => unavailable_with_error(error),
                Err(cache_error) => unavailable_with_errors(vec![
                    plugin_issue::from_message(&error),
                    plugin_issue::from_message(&cache_error),
                ]),
            },
        }
    }

    fn load_cached(&self) -> Result<Option<CachedCatalog>, String> {
        let store = self.store()?;
        store
            .load(CatalogChannel::Stable)
            .map_err(|error| format!("plugin catalog cache is unavailable: {error}"))
    }

    fn store(&self) -> Result<&PluginCatalogStore, String> {
        self.store.as_ref().map_err(Clone::clone)
    }

    fn fetch_and_install_catalog(&self) -> Result<CatalogFetchOutcome, String> {
        let keys = self.runtime.trust_keys();
        if keys.is_empty() {
            return Err("no trusted plugin catalog signing key is configured".into());
        }
        let cached_checkpoint = self
            .load_cached()
            .map(|cached| cached.map(|cached| cached.checkpoint().clone()));
        let security_floor = load_catalog_security_floor()?;
        let recovery = catalog_recovery_mode(
            cached_checkpoint,
            security_floor.clone(),
            catalog_cache_was_initialized()?,
        )?;
        let catalog_json = self.fetch_catalog_document("catalog.json")?;
        let catalog_sig = self.fetch_catalog_document("catalog.sig")?;
        let verified = VerifiedCatalog::open_detached(
            &catalog_json,
            &catalog_sig,
            &keys,
            recovery.checkpoint(),
            CatalogChannel::Stable,
            unix_seconds(),
        )
        .map_err(|error| format!("plugin catalog verification failed: {}", error.code()))?;
        check_catalog_schema(&verified)?;
        let checkpoint = verified.checkpoint();
        let mut policy = PolicySnapshot::from_verified_catalog(&verified);
        validate_policy_snapshot(&policy, verified.plugins())?;
        if let Some(floor) = &security_floor {
            floor.merge_policy(&mut policy);
        }
        require_legacy_restrictions(&mut policy)?;
        let floor_error = record_catalog_security_floor(&checkpoint, &policy.plugins).err();
        let store = match self.store() {
            Ok(store) => store,
            Err(error) => {
                return Ok(CatalogFetchOutcome::PolicyOnly { policy, error });
            }
        };
        if recovery.requires_repair()
            && let Err(error) = quarantine_catalog_checkpoint(store)
        {
            return Ok(CatalogFetchOutcome::PolicyOnly { policy, error });
        }
        let documents = veyrix_plugin_catalog_store::CatalogDocuments {
            catalog_json: &catalog_json,
            catalog_signature: &catalog_sig,
        };
        if let Err(error) = persist_fetched_catalog(
            store,
            recovery.requires_repair(),
            documents,
            checkpoint,
            policy.clone(),
        ) {
            let error = floor_error.map_or(error.clone(), |floor_error| {
                format!("{floor_error}; {error}")
            });
            return Ok(CatalogFetchOutcome::PolicyOnly { policy, error });
        }
        match self.verified_cached(&keys) {
            Ok((cached, _verified, policy)) => match mark_catalog_initialized() {
                Ok(()) => Ok(CatalogFetchOutcome::Persisted { cached, policy }),
                Err(error) => Ok(CatalogFetchOutcome::PolicyOnly { policy, error }),
            },
            Err(error) => Ok(CatalogFetchOutcome::PolicyOnly { policy, error }),
        }
    }

    fn fetch_catalog_document(&self, file: &str) -> Result<Vec<u8>, String> {
        let host = self.catalog_host.as_ref().map_err(Clone::clone)?;
        let allowed_hosts = [host.as_str()];
        let url = format!(
            "{}/{}",
            self.catalog_base_url.trim_end_matches('/'),
            file.trim_start_matches('/')
        );
        http_client::get_bytes(
            &url,
            &HttpPolicy {
                allowed_hosts: &allowed_hosts,
                max_bytes: CATALOG_DOCUMENT_LIMIT,
                max_redirects: MAX_REDIRECTS,
                timeout: CATALOG_TIMEOUT,
                allow_insecure_loopback: cfg!(debug_assertions),
            },
        )
        .map_err(|error| format!("plugin catalog download failed: {error}"))
    }

    fn cached_snapshot(
        &self,
        cached: &CachedCatalog,
        freshness: &str,
        mut errors: Vec<PluginIssue>,
    ) -> PluginMarketSnapshot {
        let keys = self.runtime.trust_keys();
        let verified = match verify_cached_catalog(cached, &keys) {
            Ok((catalog, _policy)) => catalog,
            Err(error) => {
                errors.push(PluginIssue::with_detail(
                    "plugin_catalog_cache_verification_failed",
                    error,
                ));
                return unavailable_with_errors(errors);
            }
        };
        let now = unix_seconds();
        let expired = verified.is_expired(now);
        let selection = SelectionContext {
            host: host_context().version,
            protocol: host_context().protocol,
            architecture: host_context().architecture,
            now,
            expired,
        };
        let packages = verified
            .plugins()
            .iter()
            .filter_map(|plugin| {
                let release = plugin
                    .releases
                    .iter()
                    .max_by(|left, right| left.version.cmp_precedence(&right.version))?;
                Some(package_view(&verified, plugin, release, &selection))
            })
            .collect();
        PluginMarketSnapshot {
            channel: verified.channel().to_string(),
            freshness: if expired {
                "expired".into()
            } else {
                freshness.into()
            },
            sequence: verified.sequence(),
            issued_at_unix_ms: verified.issued_at_unix_seconds().saturating_mul(1_000),
            expires_at_unix_ms: verified.expires_at_unix_seconds().saturating_mul(1_000),
            checked_at_unix_ms: now.saturating_mul(1_000),
            packages,
            errors,
        }
    }

    fn enforce_runtime_policy(
        &self,
        webview: &Webview,
        bridge: &PluginBridgeState,
        assets: &PluginWebAssets,
    ) -> Vec<PluginIssue> {
        let listing = match self.runtime.snapshot() {
            Ok(snapshot) => snapshot,
            Err(error) => return vec![plugin_issue::from_message(&error)],
        };
        let policy = self.runtime.policy();
        let mut errors = Vec::new();
        if let Err(error) = &policy {
            errors.push(plugin_issue::from_message(error));
        }
        for plugin in listing.plugins {
            let Ok(version) = Version::parse(&plugin.version) else {
                errors.push(PluginIssue::for_plugin(
                    &plugin.id,
                    "plugin_installed_version_invalid",
                    None,
                ));
                continue;
            };
            let restriction = match &policy {
                Ok(policy) => policy_restriction(policy.as_ref(), &plugin.id, &version),
                Err(_) => Some("catalog_policy_unavailable"),
            };
            if let Some(code) = restriction
                && let Err(error) =
                    disable_for_policy(webview, &self.runtime, bridge, assets, &plugin.id)
            {
                errors.push(PluginIssue::for_plugin(&plugin.id, code, Some(error)));
            }
        }
        errors
    }

    fn install(
        &self,
        webview: &Webview,
        runtime: &PluginRuntimeState,
        bridge: &PluginBridgeState,
        assets: &PluginWebAssets,
        selection: MarketInstall<'_>,
    ) -> Result<PluginSnapshot, String> {
        let _install = self
            .refresh_lock
            .try_lock()
            .map_err(|_| "plugin_market_operation_busy".to_string())?;
        let keys = runtime.trust_keys();
        if keys.is_empty() {
            return Err("no trusted official plugin signing key is configured".into());
        }
        let (cached, catalog, _policy) = self.verified_cached(&keys)?;
        let release = catalog
            .select_release(
                selection.plugin_id,
                selection.version,
                &host_context().version,
                host_context().protocol,
                host_context().architecture,
                unix_seconds(),
            )
            .map_err(|error| error.code().to_string())?
            .clone();
        let package_path = self.ensure_package(&release)?;
        let bytes = read_package(&package_path, &release)?;
        let verified = VerifiedPackage::verify(&bytes, &keys).map_err(|error| error.to_string())?;
        catalog
            .validate_manifest(selection.plugin_id, verified.manifest())
            .map_err(|error| error.code().to_string())?;

        let (current, rechecked, _policy) = self.verified_cached(&keys)?;
        let latest = rechecked
            .select_release(
                selection.plugin_id,
                selection.version,
                &host_context().version,
                host_context().protocol,
                host_context().architecture,
                unix_seconds(),
            )
            .map_err(|error| error.code().to_string())?;
        if current.checkpoint() != cached.checkpoint()
            || latest.package_bytes != release.package_bytes
            || latest.package_sha256 != release.package_sha256
        {
            return Err("plugin_catalog_changed_during_download".into());
        }

        let manifest = verified.manifest().clone();
        plugin_manager::install_verified_package(
            webview,
            runtime,
            bridge,
            assets,
            bytes,
            &manifest,
            selection.enable,
        )
    }

    fn verified_cached(
        &self,
        keys: &[TrustKey<'_>],
    ) -> Result<(CachedCatalog, VerifiedCatalog, PolicySnapshot), String> {
        let cached = self
            .load_cached()?
            .ok_or_else(|| "plugin_catalog_cache_empty".to_string())?;
        let (catalog, policy) = verify_cached_catalog(&cached, keys)?;
        Ok((cached, catalog, policy))
    }

    fn ensure_package(&self, release: &CatalogRelease) -> Result<PathBuf, String> {
        let store = self.store()?;
        if let Some(path) = store
            .cached_package(
                CatalogChannel::Stable,
                &release.package_sha256,
                release.package_bytes,
            )
            .map_err(store_error)?
        {
            return Ok(path);
        }

        let mut temporary = TemporaryDownload::new()?;
        let allowed_hosts = PACKAGE_HOSTS;
        http_client::get(
            &release.package_url,
            &HttpPolicy {
                allowed_hosts,
                max_bytes: release.package_bytes as usize,
                max_redirects: MAX_REDIRECTS,
                timeout: PACKAGE_TIMEOUT,
                allow_insecure_loopback: cfg!(debug_assertions),
            },
            |chunk| temporary.file.write_all(chunk),
        )
        .map_err(|error| format!("plugin package download failed: {error}"))?;
        temporary
            .file
            .sync_all()
            .map_err(|error| format!("plugin package download failed: {error}"))?;
        temporary
            .file
            .rewind()
            .map_err(|error| format!("plugin package download failed: {error}"))?;
        store
            .cache_package_from_reader(
                CatalogChannel::Stable,
                &release.package_sha256,
                release.package_bytes,
                &mut temporary.file,
            )
            .map_err(store_error)?;
        store
            .cached_package(
                CatalogChannel::Stable,
                &release.package_sha256,
                release.package_bytes,
            )
            .map_err(store_error)?
            .ok_or_else(|| "plugin_package_cache_missing".into())
    }
}

fn read_package(path: &Path, release: &CatalogRelease) -> Result<Vec<u8>, String> {
    let metadata = fs::metadata(path).map_err(|error| error.to_string())?;
    if !metadata.is_file()
        || metadata.len() != release.package_bytes
        || metadata.len() > MAX_ARCHIVE_BYTES as u64
    {
        return Err("plugin_package_cache_invalid".into());
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    File::open(path)
        .and_then(|file| file.take(release.package_bytes + 1).read_to_end(&mut bytes))
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 != release.package_bytes {
        return Err("plugin_package_cache_invalid".into());
    }
    Ok(bytes)
}

fn catalog_recovery_mode(
    cached: Result<Option<CatalogCheckpoint>, String>,
    floor: Option<CatalogSecurityFloor>,
    initialized: bool,
) -> Result<CatalogRecovery, String> {
    if floor
        .as_ref()
        .is_some_and(|floor| floor.checkpoint().channel != CatalogChannel::Stable)
    {
        return Err("plugin_catalog_security_floor_corrupt".into());
    }
    match cached {
        Ok(Some(current)) => {
            if current.channel != CatalogChannel::Stable {
                return Err("plugin catalog cache failed verification: channel_mismatch".into());
            }
            if floor.is_none() && initialized {
                return Err(
                    "plugin_catalog_recovery_baseline_required: security floor is missing after prior catalog initialization"
                        .into(),
                );
            }
            if let Some(floor) = floor
                && (current.sequence < floor.checkpoint().sequence
                    || (current.sequence == floor.checkpoint().sequence
                        && current.payload_digest != floor.checkpoint().payload_digest))
            {
                return Ok(CatalogRecovery::Repair(floor));
            }
            Ok(CatalogRecovery::Current(current))
        }
        Ok(None) => match floor {
            Some(floor) => Ok(CatalogRecovery::Repair(floor)),
            None if initialized => Err(
                "plugin_catalog_recovery_baseline_required: cache and security floor are missing after prior catalog initialization"
                    .into(),
            ),
            None => Ok(CatalogRecovery::CleanFirstInstall),
        },
        Err(cache_error) => match floor {
            Some(floor) => Ok(CatalogRecovery::Repair(floor)),
            None => Err(format!(
                "plugin_catalog_recovery_baseline_required: cache is corrupt and no trusted checkpoint is available: {cache_error}"
            )),
        },
    }
}

fn persist_fetched_catalog(
    store: &PluginCatalogStore,
    repair: bool,
    documents: veyrix_plugin_catalog_store::CatalogDocuments<'_>,
    checkpoint: CatalogCheckpoint,
    policy: PolicySnapshot,
) -> Result<(), String> {
    let result = if repair {
        store.repair_catalog(CatalogChannel::Stable, documents, checkpoint, policy)
    } else {
        store.install_catalog(CatalogChannel::Stable, documents, checkpoint, policy)
    };
    result.map(|_| ()).map_err(|error| {
        if repair {
            format!("plugin catalog could not be repaired: {error}")
        } else {
            format!("plugin catalog could not be committed: {error}")
        }
    })
}

fn quarantine_catalog_checkpoint(store: &PluginCatalogStore) -> Result<(), String> {
    let directory = store.root().join("stable");
    let checkpoint = directory.join(CATALOG_CHECKPOINT_FILE);
    let sequence = DOWNLOAD_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let quarantine = directory.join(format!(
        "checkpoint.recovery-{}-{}-{sequence}.json",
        std::process::id(),
        unix_seconds()
    ));
    match fs::rename(&checkpoint, &quarantine) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "plugin_catalog_recovery_checkpoint_quarantine_failed: {error}"
        )),
    }
}

fn package_view(
    catalog: &VerifiedCatalog,
    plugin: &veyrix_plugin_catalog::PluginEntry,
    release: &CatalogRelease,
    context: &SelectionContext,
) -> PluginMarketPackage {
    let reason = if context.expired {
        Some(CatalogError::Expired.code())
    } else {
        catalog
            .select_release(
                &plugin.id,
                &release.version,
                &context.host,
                context.protocol,
                context.architecture,
                context.now,
            )
            .err()
            .map(|error| error.code())
    };
    PluginMarketPackage {
        plugin_id: plugin.id.clone(),
        name: plugin.name.clone(),
        summary: plugin.summary.clone(),
        description: plugin.description.clone(),
        publisher: catalog.publisher().id.clone(),
        version: release.version.to_string(),
        permissions: release.permissions.clone(),
        known_apps: release.known_apps.clone(),
        package_bytes: release.package_bytes,
        package_sha256: release.package_sha256.clone(),
        availability: reason.map_or_else(
            || {
                if release.availability == Availability::Available {
                    "available".into()
                } else {
                    "yanked".into()
                }
            },
            |code| code.into(),
        ),
        unavailable_reason: reason.map(str::to_owned),
    }
}

fn catalog_base_url() -> String {
    #[cfg(debug_assertions)]
    if let Ok(value) = std::env::var("VEYRIX_PLUGIN_CATALOG_BASE_URL")
        && !value.trim().is_empty()
    {
        return value;
    }
    option_env!("VEYRIX_PLUGIN_CATALOG_BASE_URL")
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(DEFAULT_CATALOG_BASE_URL)
        .to_owned()
}

fn unavailable_with_error(error: String) -> PluginMarketSnapshot {
    unavailable_with_errors(vec![plugin_issue::from_message(&error)])
}

fn unavailable_snapshot(code: &str) -> PluginMarketSnapshot {
    unavailable_with_errors(vec![PluginIssue::code(code)])
}

fn unavailable_with_errors(errors: Vec<PluginIssue>) -> PluginMarketSnapshot {
    PluginMarketSnapshot {
        channel: "stable".into(),
        freshness: "unavailable".into(),
        sequence: 0,
        issued_at_unix_ms: 0,
        expires_at_unix_ms: 0,
        checked_at_unix_ms: unix_seconds().saturating_mul(1_000),
        packages: Vec::new(),
        errors,
    }
}

fn store_error(error: StoreError) -> String {
    format!("plugin market cache failed: {error}")
}

struct TemporaryDownload {
    path: PathBuf,
    file: File,
}

impl TemporaryDownload {
    fn new() -> Result<Self, String> {
        // 下载临时文件放到本机私有插件缓存根下（与 floor 同 ACL），不用共享
        // %TEMP% 可预测路径，避免预植 junction 重定向与同名目录占用。
        let directory = local_plugin_cache_root()
            .map_err(|error| format!("plugin download directory is unavailable: {error}"))?
            .join("Downloads");
        veyrix_fs::ensure_private_dir(&directory)
            .map_err(|error| format!("plugin download directory is unavailable: {error}"))?;
        let sequence = DOWNLOAD_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = directory.join(format!(
            "{}-{}-{sequence}.vxp.part",
            std::process::id(),
            unix_seconds()
        ));
        let mut options = OpenOptions::new();
        options.create_new(true).write(true).read(true);
        let file = options
            .open(&path)
            .map_err(|error| format!("plugin download file is unavailable: {error}"))?;
        Ok(Self { path, file })
    }
}

impl Drop for TemporaryDownload {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[tauri::command]
pub fn plugin_market_snapshot(
    webview: Webview,
    state: State<'_, PluginMarketState>,
) -> Result<PluginMarketSnapshot, String> {
    require_main(&webview)?;
    Ok(state.snapshot())
}

#[tauri::command(async)]
pub fn plugin_market_refresh(
    webview: Webview,
    state: State<'_, PluginMarketState>,
    bridge: State<'_, PluginBridgeState>,
    assets: State<'_, Arc<PluginWebAssets>>,
    force: bool,
) -> Result<PluginMarketSnapshot, String> {
    require_main(&webview)?;
    Ok(state.refresh(force, &webview, bridge.inner(), assets.inner().as_ref()))
}

#[tauri::command(async)]
#[allow(clippy::too_many_arguments)]
pub fn plugin_market_install(
    webview: Webview,
    runtime: State<'_, PluginRuntimeState>,
    market: State<'_, PluginMarketState>,
    bridge: State<'_, PluginBridgeState>,
    assets: State<'_, Arc<PluginWebAssets>>,
    plugin_id: String,
    version: String,
    enable: bool,
) -> Result<PluginSnapshot, String> {
    require_main(&webview)?;
    let version =
        Version::parse(&version).map_err(|_| "plugin_market_version_invalid".to_string())?;
    market.install(
        &webview,
        runtime.inner(),
        bridge.inner(),
        assets.inner().as_ref(),
        MarketInstall {
            plugin_id: &plugin_id,
            version: &version,
            enable,
        },
    )
}

fn require_main(webview: &Webview) -> Result<(), String> {
    (webview.label() == "main")
        .then_some(())
        .ok_or_else(|| "plugin market is only available from the main window".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::sync::atomic::AtomicU64;

    static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    struct TestDirectory {
        path: PathBuf,
    }

    impl TestDirectory {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "veyrix-plugin-market-{}-{}",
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

    fn checkpoint(sequence: u64, digest: u8) -> CatalogCheckpoint {
        CatalogCheckpoint {
            channel: CatalogChannel::Stable,
            sequence,
            payload_digest: [digest; 32],
        }
    }

    fn security_floor(
        sequence: u64,
        digest: u8,
        plugins: Vec<veyrix_plugin_catalog_store::PolicyPlugin>,
    ) -> CatalogSecurityFloor {
        CatalogSecurityFloor::new(checkpoint(sequence, digest), plugins)
    }

    #[test]
    fn catalog_base_url_has_a_fixed_release_default() {
        assert!(DEFAULT_CATALOG_BASE_URL.starts_with("https://raw.githubusercontent.com/"));
    }

    #[test]
    fn package_allowlist_contains_only_github_release_hosts() {
        assert!(PACKAGE_HOSTS.contains(&"github.com"));
        assert!(PACKAGE_HOSTS.contains(&"release-assets.githubusercontent.com"));
        assert!(!PACKAGE_HOSTS.contains(&"example.com"));
    }

    #[test]
    fn temporary_download_names_are_unique_and_removed_on_drop() {
        let first = TemporaryDownload::new().unwrap();
        let second = TemporaryDownload::new().unwrap();
        assert_ne!(first.path, second.path);
        let first_path = first.path.clone();
        drop(first);
        assert!(!first_path.exists());
    }

    #[test]
    fn corrupt_cache_requires_a_persistent_floor_before_repair() {
        let error =
            catalog_recovery_mode(Err("catalog cache is corrupt".into()), None, false).unwrap_err();
        assert!(error.contains("plugin_catalog_recovery_baseline_required"));

        let floor = security_floor(7, 7, Vec::new());
        assert_eq!(
            catalog_recovery_mode(
                Err("catalog cache is corrupt".into()),
                Some(floor.clone()),
                false
            )
            .unwrap(),
            CatalogRecovery::Repair(floor)
        );
    }

    #[test]
    fn missing_cache_after_initialization_requires_a_persistent_floor() {
        let error = catalog_recovery_mode(Ok(None), None, true).unwrap_err();
        assert!(error.contains("plugin_catalog_recovery_baseline_required"));
        let error = catalog_recovery_mode(Ok(Some(checkpoint(7, 7))), None, true).unwrap_err();
        assert!(error.contains("plugin_catalog_recovery_baseline_required"));
    }

    #[test]
    fn persistent_floor_prevents_cache_rollback_and_allows_newer_remote_catalogs() {
        let floor = security_floor(7, 7, Vec::new());
        assert_eq!(
            catalog_recovery_mode(Ok(Some(checkpoint(6, 6))), Some(floor.clone()), false).unwrap(),
            CatalogRecovery::Repair(floor.clone())
        );
        assert_eq!(
            catalog_recovery_mode(Ok(Some(checkpoint(7, 8))), Some(floor.clone()), false).unwrap(),
            CatalogRecovery::Repair(floor)
        );
        let newer = checkpoint(8, 8);
        assert_eq!(
            catalog_recovery_mode(
                Ok(Some(newer.clone())),
                Some(security_floor(7, 7, Vec::new())),
                false
            )
            .unwrap(),
            CatalogRecovery::Current(newer)
        );
        assert_eq!(
            catalog_recovery_mode(Ok(None), None, false).unwrap(),
            CatalogRecovery::CleanFirstInstall
        );
    }

    #[test]
    fn damaged_four_file_cache_is_rebuilt_after_floor_protected_verification() {
        let directory = TestDirectory::new();
        let store = PluginCatalogStore::open(directory.path.join("cache")).unwrap();
        let stable = store.root().join("stable");
        fs::create_dir_all(&stable).unwrap();
        for file in [
            "catalog.json",
            "catalog.sig",
            "checkpoint.json",
            "policy.json",
        ] {
            fs::write(stable.join(file), b"corrupt").unwrap();
        }
        assert!(store.load(CatalogChannel::Stable).is_err());

        let catalog_json = b"{}".to_vec();
        let catalog_sig = br#"{"key_id":"test-key","payload":"e30=","signature":"00"}"#.to_vec();
        let checkpoint = CatalogCheckpoint {
            channel: CatalogChannel::Stable,
            sequence: 5,
            payload_digest: Sha256::digest(&catalog_json).into(),
        };
        let policy = PolicySnapshot {
            schema_version: 1,
            channel: CatalogChannel::Stable,
            sequence: checkpoint.sequence,
            catalog_payload_digest: checkpoint.payload_digest,
            plugins: Vec::new(),
        };
        persist_fetched_catalog(
            &store,
            true,
            veyrix_plugin_catalog_store::CatalogDocuments {
                catalog_json: &catalog_json,
                catalog_signature: &catalog_sig,
            },
            checkpoint,
            policy,
        )
        .unwrap();

        let repaired = store.load(CatalogChannel::Stable).unwrap().unwrap();
        assert_eq!(repaired.checkpoint().sequence, 5);
        assert_eq!(repaired.catalog_json(), catalog_json);
    }

    #[test]
    fn repaired_catalog_keeps_historical_blocks_for_start_enable_and_open() {
        let historical = veyrix_plugin_catalog_store::PolicyPlugin {
            id: "official.traffic-monitor".into(),
            minimum_version: Version::parse("1.0.0").unwrap(),
            blocked_versions: vec![Version::parse("1.1.0").unwrap()],
            releases: Vec::new(),
        };
        let floor = security_floor(7, 7, vec![historical.clone()]);
        let mut repaired_policy = PolicySnapshot {
            schema_version: 1,
            channel: CatalogChannel::Stable,
            sequence: 8,
            catalog_payload_digest: [8; 32],
            plugins: Vec::new(),
        };
        floor.merge_policy(&mut repaired_policy);
        assert_eq!(repaired_policy.plugins, vec![historical]);
        assert_eq!(
            policy_restriction(
                Some(&repaired_policy),
                "official.traffic-monitor",
                &Version::parse("1.1.0").unwrap()
            ),
            Some("plugin_version_blocked")
        );
    }

    #[test]
    fn repair_quarantines_a_parseable_higher_checkpoint_without_replay_false_positive() {
        let directory = TestDirectory::new();
        let store = PluginCatalogStore::open(directory.path.join("cache")).unwrap();
        let stable = store.root().join("stable");
        fs::create_dir_all(&stable).unwrap();
        fs::write(
            stable.join(CATALOG_CHECKPOINT_FILE),
            br#"{"schemaVersion":1,"channel":"stable","sequence":9,"payloadSha256":"0000000000000000000000000000000000000000000000000000000000000000"}"#,
        )
        .unwrap();
        for file in ["catalog.json", "catalog.sig", "policy.json"] {
            fs::write(stable.join(file), b"corrupt").unwrap();
        }
        assert!(store.load(CatalogChannel::Stable).is_err());

        quarantine_catalog_checkpoint(&store).unwrap();
        let catalog_json = b"{}".to_vec();
        let catalog_sig = br#"{"key_id":"test-key","payload":"e30=","signature":"00"}"#.to_vec();
        let checkpoint = CatalogCheckpoint {
            channel: CatalogChannel::Stable,
            sequence: 8,
            payload_digest: Sha256::digest(&catalog_json).into(),
        };
        let policy = PolicySnapshot {
            schema_version: 1,
            channel: CatalogChannel::Stable,
            sequence: 8,
            catalog_payload_digest: checkpoint.payload_digest,
            plugins: Vec::new(),
        };
        persist_fetched_catalog(
            &store,
            true,
            veyrix_plugin_catalog_store::CatalogDocuments {
                catalog_json: &catalog_json,
                catalog_signature: &catalog_sig,
            },
            checkpoint,
            policy,
        )
        .unwrap();
        assert_eq!(
            store
                .load(CatalogChannel::Stable)
                .unwrap()
                .unwrap()
                .checkpoint()
                .sequence,
            8
        );
    }

    #[test]
    fn repair_quarantines_a_same_sequence_conflicting_checkpoint() {
        let directory = TestDirectory::new();
        let store = PluginCatalogStore::open(directory.path.join("cache")).unwrap();
        let stable = store.root().join("stable");
        fs::create_dir_all(&stable).unwrap();
        fs::write(
            stable.join(CATALOG_CHECKPOINT_FILE),
            br#"{"schemaVersion":1,"channel":"stable","sequence":5,"payloadSha256":"ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"}"#,
        )
        .unwrap();
        for file in ["catalog.json", "catalog.sig", "policy.json"] {
            fs::write(stable.join(file), b"corrupt").unwrap();
        }
        assert!(store.load(CatalogChannel::Stable).is_err());

        quarantine_catalog_checkpoint(&store).unwrap();
        let catalog_json = b"{}".to_vec();
        let catalog_sig = br#"{"key_id":"test-key","payload":"e30=","signature":"00"}"#.to_vec();
        let checkpoint = CatalogCheckpoint {
            channel: CatalogChannel::Stable,
            sequence: 5,
            payload_digest: Sha256::digest(&catalog_json).into(),
        };
        let policy = PolicySnapshot {
            schema_version: 1,
            channel: CatalogChannel::Stable,
            sequence: 5,
            catalog_payload_digest: checkpoint.payload_digest,
            plugins: Vec::new(),
        };
        persist_fetched_catalog(
            &store,
            true,
            veyrix_plugin_catalog_store::CatalogDocuments {
                catalog_json: &catalog_json,
                catalog_signature: &catalog_sig,
            },
            checkpoint,
            policy,
        )
        .unwrap();
        assert_eq!(
            store
                .load(CatalogChannel::Stable)
                .unwrap()
                .unwrap()
                .checkpoint()
                .payload_digest,
            <[u8; 32]>::from(Sha256::digest(&catalog_json))
        );
    }
}
