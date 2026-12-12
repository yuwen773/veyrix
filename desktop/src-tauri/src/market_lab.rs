mod catalog;
mod fixtures;
mod package;
mod signature;
mod store;
pub mod traffic;

use catalog::{Architecture, CatalogError, Checkpoint, Permission, VerifiedCatalog};
use package::{Manifest, verify_package};
use semver::Version;
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use store::{Cached, Data, Installed, Store};
use tauri::{Emitter, Manager, WebviewWindow};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scenario {
    Traffic,
    TrafficUpdate,
    TrafficHealthFailed,
    TrafficDownloadFailed,
    TrafficBadPackage,
    TrafficCancelled,
    HostRollback,
    HostUpgrade,
    Empty,
    Base,
    Update,
    Offline,
    Expired,
    BadSignature,
    BadPackage,
    DownloadFailed,
    Cancelled,
    HealthFailed,
    Incompatible,
    Delisted,
    Disabled,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum Freshness {
    Online,
    Offline,
    Expired,
    #[default]
    Unavailable,
}

#[derive(Debug, PartialEq, Eq, Serialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    Offline,
    CatalogExpired,
    CatalogSignature,
    CatalogReplay,
    CatalogInvalid,
    DownloadFailed,
    InvalidPackage,
    Incompatible,
    IncompatibleData,
    AuthorizationCancelled,
    HealthTimeout,
    ServiceConflict,
    Blocked,
    Storage,
    Unavailable,
    Internal,
    Interrupted,
}

impl From<CatalogError> for Failure {
    fn from(error: CatalogError) -> Self {
        match error {
            CatalogError::Document(_) => Self::CatalogSignature,
            CatalogError::Replay | CatalogError::SequenceConflict => Self::CatalogReplay,
            CatalogError::Expired => Self::CatalogExpired,
            CatalogError::Incompatible | CatalogError::BelowMinimum => Self::Incompatible,
            CatalogError::Disabled => Self::Blocked,
            CatalogError::Unavailable => Self::Unavailable,
            CatalogError::Future | CatalogError::Schema => Self::CatalogInvalid,
        }
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum HostState {
    Compatible,
    HostTooOld,
    HostUnsupported,
    Unverified,
}

#[derive(Debug, PartialEq, Eq, Serialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Downloading,
    Staged,
    Verified,
    Stopped,
    BackedUp,
    Switched,
    Healthy,
    Committed,
}

impl Phase {
    fn as_str(self) -> &'static str {
        match self {
            Self::Downloading => "downloading",
            Self::Staged => "staged",
            Self::Verified => "verified",
            Self::Stopped => "stopped",
            Self::BackedUp => "backed_up",
            Self::Switched => "switched",
            Self::Healthy => "healthy",
            Self::Committed => "committed",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type", deny_unknown_fields)]
pub enum Action {
    Install { id: String, version: Version },
    Update { id: String, version: Version },
    SetEnabled { id: String, enabled: bool },
    Uninstall { id: String, delete_data: bool },
}

#[derive(Debug, Serialize)]
struct Offer {
    id: String,
    name: String,
    description: String,
    version: String,
    min_host: String,
    max_host_exclusive: String,
    permissions: Vec<Permission>,
    compatible: bool,
    action: Option<&'static str>,
}

#[derive(Debug, Serialize)]
struct InstalledView {
    #[serde(flatten)]
    current: Installed,
    sample_bytes: u64,
    notified: bool,
    host_state: HostState,
}

#[derive(Debug, Serialize)]
pub struct Snapshot {
    host: String,
    freshness: Freshness,
    checked_at: Option<i64>,
    warning: Option<Failure>,
    recovered: bool,
    offers: Vec<Offer>,
    installed: Vec<InstalledView>,
}

struct Feed {
    catalog: Option<VerifiedCatalog>,
    freshness: Freshness,
    checked_at: Option<i64>,
    warning: Option<Failure>,
}

struct Market {
    store: Store,
    host: Version,
    recovered: bool,
}

const PROTOCOL: u16 = 1;
const ARCHITECTURE: Architecture = if cfg!(target_arch = "aarch64") {
    Architecture::Aarch64
} else {
    Architecture::X86_64
};

impl Market {
    fn open(root: &Path, host: Version) -> Result<Self, Failure> {
        let (store, recovered) = Store::open(root)?;
        let mut market = Self {
            store,
            host,
            recovered,
        };
        market.reconcile_host()?;
        Ok(market)
    }

    fn host_state(&self, item: &Installed) -> HostState {
        match &item.compat {
            None => HostState::Unverified,
            Some(compat) if compat.supports(&self.host, PROTOCOL, ARCHITECTURE) => {
                HostState::Compatible
            }
            Some(compat) if self.host.cmp_precedence(&compat.min_host).is_lt() => {
                HostState::HostTooOld
            }
            Some(_) => HostState::HostUnsupported,
        }
    }

    /// Keep a plugin that the running host cannot run from starting. Its
    /// records stay in place and it resumes once the host supports it again.
    fn reconcile_host(&mut self) -> Result<(), Failure> {
        for item in self.store.installed()? {
            let stopped = self.host_state(&item) != HostState::Compatible;
            if stopped != item.host_stopped {
                self.store.set_host_stopped(&item, stopped)?;
            }
        }
        Ok(())
    }

    fn refresh(&mut self, scenario: Scenario) -> Result<Feed, Failure> {
        let saved = self.store.cache()?;
        let checkpoint = saved.as_ref().map(|cache| Checkpoint {
            sequence: cache.sequence,
            digest: cache.digest,
        });
        let now = fixtures::now(scenario);
        let keys = fixtures::keys();
        let online = fixtures::catalog(scenario).and_then(|signed| {
            let catalog = VerifiedCatalog::open(signed, &keys, checkpoint, now)?;
            if catalog.is_expired(now) {
                return Err(Failure::CatalogExpired);
            }
            Ok((signed, catalog))
        });
        match online {
            Ok((signed, catalog)) => {
                let seconds = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_err(|_| Failure::Internal)?
                    .as_secs();
                let cache = Cached {
                    signed: signed.to_vec(),
                    sequence: catalog.checkpoint.sequence,
                    digest: catalog.checkpoint.digest,
                    verified_at: i64::try_from(seconds).map_err(|_| Failure::Internal)?,
                };
                let installed = self.store.installed()?;
                let blocked = installed
                    .iter()
                    .map(|item| {
                        let version =
                            Version::parse(&item.version).map_err(|_| Failure::Storage)?;
                        let has_entry = catalog.plugins().iter().any(|plugin| plugin.id == item.id);
                        let blocked = if has_entry {
                            catalog.is_blocked(&item.id, &version)
                        } else {
                            item.blocked
                        };
                        Ok((item.id.as_str(), blocked))
                    })
                    .collect::<Result<Vec<_>, Failure>>()?;
                self.store.accept_cache(&cache, &blocked)?;
                Ok(Feed {
                    catalog: Some(catalog),
                    freshness: Freshness::Online,
                    checked_at: Some(cache.verified_at),
                    warning: None,
                })
            }
            Err(warning) => Ok(Self::cached_feed(saved, now, Some(warning))),
        }
    }

    fn cached_feed(saved: Option<Cached>, now: u64, warning: Option<Failure>) -> Feed {
        let verified = saved.and_then(|cache| {
            let checkpoint = Checkpoint {
                sequence: cache.sequence,
                digest: cache.digest,
            };
            let catalog =
                VerifiedCatalog::open(&cache.signed, &fixtures::keys(), Some(checkpoint), now)
                    .ok()?;
            (catalog.checkpoint.sequence == checkpoint.sequence)
                .then_some((catalog, cache.verified_at))
        });
        let (catalog, freshness, checked_at) = match verified {
            Some((catalog, checked_at)) => {
                let freshness = if catalog.is_expired(now) {
                    Freshness::Expired
                } else {
                    Freshness::Offline
                };
                (Some(catalog), freshness, Some(checked_at))
            }
            None => (None, Freshness::Unavailable, None),
        };
        Feed {
            catalog,
            freshness,
            checked_at,
            warning,
        }
    }

    fn local_feed(&self, scenario: Scenario) -> Result<Feed, Failure> {
        Ok(Self::cached_feed(
            self.store.cache()?,
            fixtures::now(scenario),
            None,
        ))
    }

    fn snapshot(&self, feed: Feed) -> Result<Snapshot, Failure> {
        let installed = self.store.installed()?;
        let mut offers = Vec::new();
        if let Some(catalog) = &feed.catalog {
            for plugin in catalog.plugins() {
                let release = plugin.preferred_offer(&self.host, PROTOCOL, ARCHITECTURE);
                if let Some(release) = release {
                    let current = installed.iter().find(|item| item.id == plugin.id);
                    let action = match current {
                        None => Some("install"),
                        Some(item)
                            if Version::parse(&item.version).map_err(|_| Failure::Storage)?
                                < release.version =>
                        {
                            Some("update")
                        }
                        Some(_) => None,
                    };
                    offers.push(Offer {
                        id: plugin.id.clone(),
                        name: plugin.name.clone(),
                        description: plugin.description.clone(),
                        version: release.version.to_string(),
                        min_host: release.compatibility.min_host.to_string(),
                        max_host_exclusive: release.compatibility.max_host_exclusive.to_string(),
                        permissions: release.permissions.clone(),
                        compatible: release.compatibility.supports(
                            &self.host,
                            PROTOCOL,
                            ARCHITECTURE,
                        ),
                        action,
                    });
                }
            }
        }
        let installed = installed
            .into_iter()
            .map(|current| {
                let data = self.store.data(&current.id)?;
                Ok(InstalledView {
                    sample_bytes: data.as_ref().map_or(0, Data::sample_bytes),
                    notified: data.is_some_and(|data| data.notified),
                    host_state: self.host_state(&current),
                    current,
                })
            })
            .collect::<Result<_, Failure>>()?;
        Ok(Snapshot {
            host: self.host.to_string(),
            freshness: feed.freshness,
            checked_at: feed.checked_at,
            warning: feed.warning,
            recovered: self.recovered,
            offers,
            installed,
        })
    }

    fn apply(
        &mut self,
        feed: &Feed,
        scenario: Scenario,
        action: Action,
        progress: &mut impl FnMut(Phase) -> bool,
    ) -> Result<(), Failure> {
        let installed = self.store.installed()?;
        match action {
            Action::SetEnabled { id, enabled } => {
                if enabled && installed.iter().any(|item| item.id == id && item.blocked) {
                    return Err(Failure::Blocked);
                }
                if enabled
                    && installed
                        .iter()
                        .any(|item| item.id == id && item.host_stopped)
                {
                    return Err(Failure::Incompatible);
                }
                self.store.set_enabled(&id, enabled)
            }
            Action::Uninstall { id, delete_data } => {
                if installed.iter().any(|item| item.id == id) {
                    self.store.uninstall(&id, delete_data)?;
                }
                Ok(())
            }
            install => {
                let (id, version, update) = match install {
                    Action::Install { id, version } => (id, version, false),
                    Action::Update { id, version } => (id, version, true),
                    _ => unreachable!(),
                };
                if feed.freshness != Freshness::Online {
                    return Err(if feed.freshness == Freshness::Expired {
                        Failure::CatalogExpired
                    } else {
                        feed.warning.unwrap_or(Failure::Offline)
                    });
                }
                let catalog = feed.catalog.as_ref().ok_or(Failure::Unavailable)?;
                let release = catalog.select_for_install(
                    &id,
                    &version,
                    &self.host,
                    PROTOCOL,
                    ARCHITECTURE,
                    fixtures::now(scenario),
                )?;
                let current = installed.iter().find(|item| item.id == id);
                if current.is_some_and(|item| item.version == version.to_string()) {
                    return Ok(());
                }
                if current.is_some() != update {
                    return Err(Failure::Unavailable);
                }
                if let Some(current) = current
                    && Version::parse(&current.version).map_err(|_| Failure::Storage)? >= version
                {
                    return Err(Failure::Incompatible);
                }
                let result = self.install(
                    scenario,
                    &id,
                    release,
                    current.is_none_or(|item| item.enabled),
                    progress,
                );
                if result.is_err() && result != Err(Failure::Interrupted) {
                    self.store.abort()?;
                }
                result
            }
        }
    }

    fn install(
        &mut self,
        scenario: Scenario,
        id: &str,
        release: &catalog::Release,
        enabled: bool,
        progress: &mut impl FnMut(Phase) -> bool,
    ) -> Result<(), Failure> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Payload {
            format: u16,
        }

        report(progress, Phase::Downloading)?;
        let (bytes, signed_manifest) =
            fixtures::fetch(scenario, id, &release.version, release.package_bytes)?;
        self.store.begin(id, &release.version.to_string())?;
        report(progress, Phase::Staged)?;
        verify_package(&bytes, release).map_err(|_| Failure::InvalidPackage)?;
        let manifest = Manifest::open(signed_manifest, &fixtures::keys(), id, release)
            .map_err(|_| Failure::InvalidPackage)?;
        manifest
            .verify_files(&[(manifest.entrypoint(), &bytes)])
            .map_err(|_| Failure::InvalidPackage)?;
        let payload: Payload =
            serde_json::from_slice(&bytes).map_err(|_| Failure::InvalidPackage)?;
        if !matches!(payload.format, 1 | 2) {
            return Err(Failure::InvalidPackage);
        }
        self.store.advance(Phase::Verified, None)?;
        report(progress, Phase::Verified)?;
        if matches!(scenario, Scenario::Cancelled | Scenario::TrafficCancelled) {
            return Err(Failure::AuthorizationCancelled);
        }
        self.store.advance(Phase::Stopped, None)?;
        report(progress, Phase::Stopped)?;
        let data = match self.store.data(id)? {
            Some(data) => data.migrated(payload.format)?,
            None => Data::new(payload.format),
        };
        self.store.advance(Phase::BackedUp, Some(&data))?;
        report(progress, Phase::BackedUp)?;
        self.store.advance(Phase::Switched, None)?;
        report(progress, Phase::Switched)?;
        if matches!(
            scenario,
            Scenario::HealthFailed | Scenario::TrafficHealthFailed
        ) {
            return Err(Failure::HealthTimeout);
        }
        self.store.advance(Phase::Healthy, None)?;
        report(progress, Phase::Healthy)?;
        self.store.commit(enabled, &release.compatibility)?;
        let _ = progress(Phase::Committed);
        Ok(())
    }
}

fn report(progress: &mut impl FnMut(Phase) -> bool, phase: Phase) -> Result<(), Failure> {
    if progress(phase) {
        Ok(())
    } else {
        Err(Failure::Interrupted)
    }
}

fn root(window: &WebviewWindow) -> Result<PathBuf, Failure> {
    if window.label() != "main" {
        return Err(Failure::Unavailable);
    }
    window
        .app_handle()
        .path()
        .app_local_data_dir()
        .map(|path| path.join("market-lab"))
        .map_err(|_| Failure::Storage)
}

#[tauri::command]
pub async fn market_catalog(
    window: WebviewWindow,
    scenario: Scenario,
) -> Result<Snapshot, Failure> {
    let root = root(&window)?;
    tauri::async_runtime::spawn_blocking(move || {
        let mut market = Market::open(&root, fixtures::host(scenario))?;
        let feed = market.refresh(scenario)?;
        market.snapshot(feed)
    })
    .await
    .map_err(|_| Failure::Internal)?
}

#[tauri::command]
pub async fn market_installed(
    window: WebviewWindow,
    scenario: Scenario,
) -> Result<Snapshot, Failure> {
    let root = root(&window)?;
    tauri::async_runtime::spawn_blocking(move || {
        let market = Market::open(&root, fixtures::host(scenario))?;
        market.snapshot(market.local_feed(scenario)?)
    })
    .await
    .map_err(|_| Failure::Internal)?
}

#[tauri::command]
pub async fn market_apply(
    window: WebviewWindow,
    scenario: Scenario,
    action: Action,
) -> Result<Snapshot, Failure> {
    let root = root(&window)?;
    tauri::async_runtime::spawn_blocking(move || {
        let mut market = Market::open(&root, fixtures::host(scenario))?;
        let feed = match &action {
            Action::Install { .. } | Action::Update { .. } => market.refresh(scenario)?,
            Action::SetEnabled { .. } | Action::Uninstall { .. } => market.local_feed(scenario)?,
        };
        market.apply(&feed, scenario, action, &mut |phase| {
            let _ = window.emit("market-progress", phase);
            true
        })?;
        market.snapshot(feed)
    })
    .await
    .map_err(|_| Failure::Internal)?
}

#[cfg(test)]
mod tests;
