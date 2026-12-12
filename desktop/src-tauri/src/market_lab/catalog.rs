use super::signature::{DocumentError, DocumentKind, TrustKey, decode_hex, verify};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::HashSet;

pub const MAX_PACKAGE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_CATALOG_LIFETIME: u64 = 7 * 24 * 60 * 60;

#[derive(Debug, PartialEq, Eq)]
pub enum CatalogError {
    Document(DocumentError),
    Schema,
    Future,
    Expired,
    Replay,
    SequenceConflict,
    Unavailable,
    Disabled,
    BelowMinimum,
    Incompatible,
}

#[derive(Debug, Clone, Copy)]
pub struct Checkpoint {
    pub sequence: u64,
    pub digest: [u8; 32],
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    schema: u16,
    sequence: u64,
    issued_at: u64,
    expires_at: u64,
    plugins: Vec<Plugin>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Plugin {
    pub id: String,
    pub name: String,
    pub description: String,
    minimum_version: Version,
    blocked_versions: Vec<Version>,
    pub releases: Vec<Release>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Release {
    pub version: Version,
    pub availability: Availability,
    pub compatibility: Compatibility,
    pub permissions: Vec<Permission>,
    package_url: String,
    pub package_bytes: u64,
    pub package_sha256: String,
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Availability {
    Available,
    Delisted,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Compatibility {
    pub min_host: Version,
    pub max_host_exclusive: Version,
    pub min_protocol: u16,
    pub max_protocol: u16,
    pub architecture: Architecture,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Architecture {
    X86_64,
    Aarch64,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    BackgroundService,
    SystemTraffic,
}

#[derive(Debug)]
pub struct VerifiedCatalog {
    catalog: Catalog,
    pub checkpoint: Checkpoint,
}

impl VerifiedCatalog {
    #[cfg(feature = "market-lab")]
    pub(crate) fn plugins(&self) -> &[Plugin] {
        &self.catalog.plugins
    }

    #[cfg(feature = "market-lab")]
    pub(crate) fn is_expired(&self, now: u64) -> bool {
        now >= self.catalog.expires_at
    }

    #[cfg(feature = "market-lab")]
    pub(crate) fn is_blocked(&self, id: &str, version: &Version) -> bool {
        self.catalog
            .plugins
            .iter()
            .any(|plugin| plugin.id == id && plugin.blocked_versions.contains(version))
    }

    pub fn open(
        bytes: &[u8],
        keys: &[TrustKey<'_>],
        saved: Option<Checkpoint>,
        now: u64,
    ) -> Result<Self, CatalogError> {
        let raw = verify(bytes, DocumentKind::Catalog, keys).map_err(CatalogError::Document)?;
        let catalog: Catalog = serde_json::from_str(&raw).map_err(|_| CatalogError::Schema)?;
        if catalog.schema != 1
            || catalog.sequence == 0
            || !(1..=MAX_CATALOG_LIFETIME)
                .contains(&catalog.expires_at.saturating_sub(catalog.issued_at))
        {
            return Err(CatalogError::Schema);
        }
        let mut ids = HashSet::new();
        for plugin in &catalog.plugins {
            if !valid_id(&plugin.id)
                || !ids.insert(&plugin.id)
                || !valid_label(&plugin.name, 80)
                || !valid_label(&plugin.description, 500)
                || !plugin.minimum_version.build.is_empty()
                || !unique_versions(plugin.blocked_versions.iter())
                || !unique_versions(plugin.releases.iter().map(|release| &release.version))
            {
                return Err(CatalogError::Schema);
            }
            for release in &plugin.releases {
                if !valid_release(&plugin.id, release) {
                    return Err(CatalogError::Schema);
                }
            }
        }
        let checkpoint = Checkpoint {
            sequence: catalog.sequence,
            digest: Sha256::digest(raw.as_bytes()).into(),
        };
        if let Some(saved) = saved {
            if checkpoint.sequence < saved.sequence {
                return Err(CatalogError::Replay);
            }
            if checkpoint.sequence == saved.sequence && checkpoint.digest != saved.digest {
                return Err(CatalogError::SequenceConflict);
            }
        }
        if now < catalog.issued_at {
            return Err(CatalogError::Future);
        }
        Ok(Self {
            catalog,
            checkpoint,
        })
    }

    pub fn select_for_install(
        &self,
        id: &str,
        version: &Version,
        host: &Version,
        protocol: u16,
        architecture: Architecture,
        now: u64,
    ) -> Result<&Release, CatalogError> {
        if now < self.catalog.issued_at {
            return Err(CatalogError::Future);
        }
        if now >= self.catalog.expires_at {
            return Err(CatalogError::Expired);
        }
        let plugin = self
            .catalog
            .plugins
            .iter()
            .find(|plugin| plugin.id == id)
            .ok_or(CatalogError::Unavailable)?;
        plugin.check_version(version)?;
        let release = plugin
            .releases
            .iter()
            .find(|release| {
                &release.version == version && release.availability == Availability::Available
            })
            .ok_or(CatalogError::Unavailable)?;
        let limits = &release.compatibility;
        if !limits.supports(host, protocol, architecture) {
            return Err(CatalogError::Incompatible);
        }
        Ok(release)
    }
}

impl Plugin {
    fn check_version(&self, version: &Version) -> Result<(), CatalogError> {
        if self.blocked_versions.contains(version) {
            return Err(CatalogError::Disabled);
        }
        if version < &self.minimum_version {
            return Err(CatalogError::BelowMinimum);
        }
        Ok(())
    }

    #[cfg(feature = "market-lab")]
    pub(crate) fn preferred_offer(
        &self,
        host: &Version,
        protocol: u16,
        architecture: Architecture,
    ) -> Option<&Release> {
        self.releases
            .iter()
            .filter(|release| {
                release.availability == Availability::Available
                    && self.check_version(&release.version).is_ok()
            })
            .max_by_key(|release| {
                (
                    release.compatibility.supports(host, protocol, architecture),
                    &release.version,
                )
            })
    }
}

impl Compatibility {
    pub(crate) fn supports(
        &self,
        host: &Version,
        protocol: u16,
        architecture: Architecture,
    ) -> bool {
        !host.cmp_precedence(&self.min_host).is_lt()
            && host.cmp_precedence(&self.max_host_exclusive).is_lt()
            && (self.min_protocol..=self.max_protocol).contains(&protocol)
            && self.architecture == architecture
    }
}

pub fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

fn valid_label(label: &str, max: usize) -> bool {
    !label.trim().is_empty() && label.chars().count() <= max && !label.chars().any(char::is_control)
}

fn unique_versions<'a>(versions: impl Iterator<Item = &'a Version>) -> bool {
    let mut seen = HashSet::new();
    versions
        .into_iter()
        .all(|version| version.build.is_empty() && seen.insert(version))
}

fn valid_release(id: &str, release: &Release) -> bool {
    let compatibility = &release.compatibility;
    let asset = format!("{id}-{}.vpx", release.version);
    let url = format!(
        "https://github.com/yuwen773/veyrix/releases/download/{id}-v{}/{asset}",
        release.version,
    );
    (1..=MAX_PACKAGE_BYTES).contains(&release.package_bytes)
        && decode_hex::<32>(&release.package_sha256).is_some()
        && release.package_url == url
        && compatibility.min_host.build.is_empty()
        && compatibility.max_host_exclusive.build.is_empty()
        && compatibility.min_host < compatibility.max_host_exclusive
        && compatibility.min_protocol != 0
        && compatibility.min_protocol <= compatibility.max_protocol
        && release.permissions.iter().collect::<HashSet<_>>().len() == release.permissions.len()
}
