use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, fmt, str::FromStr};
use url::{Host, Url};
use veyrix_plugin_package::{
    Architecture, Compatibility, MAX_ARCHIVE_BYTES, Manifest, OperatingSystem, Permission,
    Platform, TrustKey, decode_hex,
};
use veyrix_plugin_protocol::valid_plugin_id;
use veyrix_plugin_signature::{SignatureError, verify_signed_document};

pub const CATALOG_DOMAIN: &[u8] = b"veyrix-plugin/catalog/v1\0";
pub const CATALOG_SCHEMA_VERSION: u16 = 1;
pub const MAX_CATALOG_PLUGINS: usize = 256;
pub const MAX_RELEASES_PER_PLUGIN: usize = 64;
pub const MAX_BLOCKED_VERSIONS_PER_PLUGIN: usize = 256;
pub const MAX_CATALOG_LIFETIME_SECONDS: u64 = 7 * 24 * 60 * 60;
pub const MAX_CLOCK_SKEW_SECONDS: u64 = 5 * 60;
pub const MAX_PACKAGE_URL_BYTES: usize = 2048;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CatalogChannel {
    Stable,
    Beta,
}

impl CatalogChannel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Beta => "beta",
        }
    }
}

impl fmt::Display for CatalogChannel {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for CatalogChannel {
    type Err = CatalogError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "stable" => Ok(Self::Stable),
            "beta" => Ok(Self::Beta),
            _ => Err(CatalogError::ChannelMismatch),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Catalog {
    schema_version: u16,
    channel: CatalogChannel,
    sequence: u64,
    issued_at_unix_seconds: u64,
    expires_at_unix_seconds: u64,
    publisher: CatalogPublisher,
    plugins: Vec<PluginEntry>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CatalogPublisher {
    pub id: String,
    pub key_id: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginEntry {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub description: String,
    pub minimum_version: Version,
    pub blocked_versions: Vec<Version>,
    pub releases: Vec<CatalogRelease>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CatalogRelease {
    pub version: Version,
    pub availability: Availability,
    pub compatibility: Compatibility,
    pub permissions: Vec<Permission>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub known_apps: Vec<String>,
    pub package_url: String,
    pub package_bytes: u64,
    pub package_sha256: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Availability {
    Available,
    Delisted,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CatalogCheckpoint {
    pub channel: CatalogChannel,
    pub sequence: u64,
    pub payload_digest: [u8; 32],
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CatalogPolicy {
    pub schema_version: u16,
    pub sequence: u64,
    pub plugins: Vec<CatalogPolicyPlugin>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CatalogPolicyPlugin {
    pub id: String,
    pub minimum_version: Version,
    pub blocked_versions: Vec<Version>,
}

#[derive(Debug)]
pub struct VerifiedCatalog {
    catalog: Catalog,
    checkpoint: CatalogCheckpoint,
}

#[derive(Debug, Eq, PartialEq)]
pub enum CatalogError {
    DocumentTooLarge,
    DocumentEncoding,
    UnknownKey,
    InvalidSignature,
    Cryptography(i32),
    Schema,
    NotYetValid,
    Expired,
    ChannelMismatch,
    Replay,
    SequenceConflict,
    InvalidPackageUrl,
    PluginUnavailable,
    PluginDelisted,
    VersionBelowMinimum,
    VersionBlocked,
    Incompatible,
    ManifestMismatch,
}

impl CatalogError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::DocumentTooLarge => "catalog_document_too_large",
            Self::DocumentEncoding => "catalog_document_encoding",
            Self::UnknownKey => "catalog_unknown_key",
            Self::InvalidSignature => "catalog_signature_invalid",
            Self::Cryptography(_) => "catalog_signature_unavailable",
            Self::Schema => "catalog_schema_invalid",
            Self::NotYetValid => "catalog_not_yet_valid",
            Self::Expired => "catalog_expired",
            Self::ChannelMismatch => "catalog_channel_mismatch",
            Self::Replay => "catalog_replay",
            Self::SequenceConflict => "catalog_sequence_conflict",
            Self::InvalidPackageUrl => "catalog_package_url_invalid",
            Self::PluginUnavailable => "plugin_unavailable",
            Self::PluginDelisted => "plugin_delisted",
            Self::VersionBelowMinimum => "plugin_version_below_minimum",
            Self::VersionBlocked => "plugin_version_blocked",
            Self::Incompatible => "plugin_incompatible",
            Self::ManifestMismatch => "plugin_manifest_mismatch",
        }
    }
}

impl fmt::Display for CatalogError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.code())
    }
}

impl std::error::Error for CatalogError {}

impl From<SignatureError> for CatalogError {
    fn from(error: SignatureError) -> Self {
        match error {
            SignatureError::Size => Self::DocumentTooLarge,
            SignatureError::Encoding => Self::DocumentEncoding,
            SignatureError::UnknownKey => Self::UnknownKey,
            SignatureError::Cryptography(status) => Self::Cryptography(status),
            SignatureError::InvalidSignature => Self::InvalidSignature,
        }
    }
}

impl VerifiedCatalog {
    pub fn open(
        signed_bytes: &[u8],
        keys: &[TrustKey<'_>],
        saved: Option<&CatalogCheckpoint>,
        expected_channel: CatalogChannel,
        now_unix_seconds: u64,
    ) -> Result<Self, CatalogError> {
        let document = verify_signed_document(signed_bytes, CATALOG_DOMAIN, keys)?;
        let signature_key_id = document.key_id.clone();
        let payload = document.payload_bytes()?;
        Self::open_verified_payload(
            &payload,
            &signature_key_id,
            saved,
            expected_channel,
            now_unix_seconds,
        )
    }

    pub fn open_detached(
        payload_bytes: &[u8],
        signed_envelope_bytes: &[u8],
        keys: &[TrustKey<'_>],
        saved: Option<&CatalogCheckpoint>,
        expected_channel: CatalogChannel,
        now_unix_seconds: u64,
    ) -> Result<Self, CatalogError> {
        let document = verify_signed_document(signed_envelope_bytes, CATALOG_DOMAIN, keys)?;
        let signature_key_id = document.key_id.clone();
        if document.payload_bytes()? != payload_bytes {
            return Err(CatalogError::InvalidSignature);
        }
        Self::open_verified_payload(
            payload_bytes,
            &signature_key_id,
            saved,
            expected_channel,
            now_unix_seconds,
        )
    }

    fn open_verified_payload(
        payload: &[u8],
        signature_key_id: &str,
        saved: Option<&CatalogCheckpoint>,
        expected_channel: CatalogChannel,
        now_unix_seconds: u64,
    ) -> Result<Self, CatalogError> {
        let catalog: Catalog =
            serde_json::from_slice(payload).map_err(|_| CatalogError::DocumentEncoding)?;
        catalog.validate(expected_channel, now_unix_seconds)?;
        if catalog.publisher.key_id != signature_key_id {
            return Err(CatalogError::Schema);
        }

        let checkpoint = CatalogCheckpoint {
            channel: catalog.channel,
            sequence: catalog.sequence,
            payload_digest: Sha256::digest(payload).into(),
        };
        if let Some(saved) = saved {
            if saved.channel != checkpoint.channel {
                return Err(CatalogError::ChannelMismatch);
            }
            if checkpoint.sequence < saved.sequence {
                return Err(CatalogError::Replay);
            }
            if checkpoint.sequence == saved.sequence
                && checkpoint.payload_digest != saved.payload_digest
            {
                return Err(CatalogError::SequenceConflict);
            }
        }
        Ok(Self {
            catalog,
            checkpoint,
        })
    }

    pub fn checkpoint(&self) -> CatalogCheckpoint {
        self.checkpoint.clone()
    }

    pub fn schema_version(&self) -> u16 {
        self.catalog.schema_version
    }

    pub fn channel(&self) -> CatalogChannel {
        self.catalog.channel
    }

    pub fn sequence(&self) -> u64 {
        self.catalog.sequence
    }

    pub fn issued_at_unix_seconds(&self) -> u64 {
        self.catalog.issued_at_unix_seconds
    }

    pub fn expires_at_unix_seconds(&self) -> u64 {
        self.catalog.expires_at_unix_seconds
    }

    pub fn publisher(&self) -> &CatalogPublisher {
        &self.catalog.publisher
    }

    pub fn plugins(&self) -> &[PluginEntry] {
        &self.catalog.plugins
    }

    pub fn is_expired(&self, now_unix_seconds: u64) -> bool {
        now_unix_seconds >= self.catalog.expires_at_unix_seconds
    }

    pub fn policy(&self) -> CatalogPolicy {
        CatalogPolicy {
            schema_version: 1,
            sequence: self.catalog.sequence,
            plugins: self
                .catalog
                .plugins
                .iter()
                .map(|plugin| CatalogPolicyPlugin {
                    id: plugin.id.clone(),
                    minimum_version: plugin.minimum_version.clone(),
                    blocked_versions: plugin.blocked_versions.clone(),
                })
                .collect(),
        }
    }

    pub fn policy_for(&self, plugin_id: &str) -> Option<&PluginEntry> {
        self.catalog
            .plugins
            .iter()
            .find(|plugin| plugin.id == plugin_id)
    }

    pub fn validate_manifest(
        &self,
        plugin_id: &str,
        manifest: &Manifest,
    ) -> Result<&CatalogRelease, CatalogError> {
        let plugin = self
            .policy_for(plugin_id)
            .ok_or(CatalogError::PluginUnavailable)?;
        if manifest.id != plugin_id {
            return Err(CatalogError::ManifestMismatch);
        }
        let release = plugin
            .releases
            .iter()
            .find(|release| release.version == manifest.version)
            .ok_or(CatalogError::ManifestMismatch)?;
        if manifest.publisher.id != self.catalog.publisher.id
            || manifest.publisher.key_id != self.catalog.publisher.key_id
            || !compatibility_matches(&release.compatibility, &manifest.compatibility)
            || release.permissions != manifest.permissions
            || release.known_apps != manifest.known_apps
        {
            return Err(CatalogError::ManifestMismatch);
        }
        Ok(release)
    }

    pub fn select_release(
        &self,
        plugin_id: &str,
        version: &Version,
        host: &Version,
        protocol: u16,
        architecture: Architecture,
        now_unix_seconds: u64,
    ) -> Result<&CatalogRelease, CatalogError> {
        if self.is_expired(now_unix_seconds) {
            return Err(CatalogError::Expired);
        }
        let plugin = self
            .policy_for(plugin_id)
            .ok_or(CatalogError::PluginUnavailable)?;
        check_version(plugin, version)?;
        let release = plugin
            .releases
            .iter()
            .find(|release| &release.version == version)
            .ok_or(CatalogError::PluginUnavailable)?;
        if release.availability != Availability::Available {
            return Err(CatalogError::PluginDelisted);
        }
        if !compatibility_supports(&release.compatibility, host, protocol, architecture) {
            return Err(CatalogError::Incompatible);
        }
        Ok(release)
    }

    pub fn preferred_update(
        &self,
        plugin_id: &str,
        current: &Version,
        host: &Version,
        protocol: u16,
        architecture: Architecture,
        now_unix_seconds: u64,
    ) -> Result<Option<&CatalogRelease>, CatalogError> {
        if self.is_expired(now_unix_seconds) {
            return Err(CatalogError::Expired);
        }
        let plugin = self
            .policy_for(plugin_id)
            .ok_or(CatalogError::PluginUnavailable)?;
        Ok(plugin
            .releases
            .iter()
            .filter(|release| {
                release.availability == Availability::Available
                    && release.version > *current
                    && check_version(plugin, &release.version).is_ok()
                    && compatibility_supports(&release.compatibility, host, protocol, architecture)
            })
            .max_by(|left, right| left.version.cmp_precedence(&right.version)))
    }
}

impl Catalog {
    fn validate(
        &self,
        expected_channel: CatalogChannel,
        now_unix_seconds: u64,
    ) -> Result<(), CatalogError> {
        if self.channel != expected_channel {
            return Err(CatalogError::ChannelMismatch);
        }
        if !matches!(self.schema_version, CATALOG_SCHEMA_VERSION | 2)
            || self.sequence == 0
            || self.issued_at_unix_seconds == 0
            || self.issued_at_unix_seconds >= self.expires_at_unix_seconds
            || self.expires_at_unix_seconds - self.issued_at_unix_seconds
                > MAX_CATALOG_LIFETIME_SECONDS
            || self.plugins.len() > MAX_CATALOG_PLUGINS
            || !valid_plugin_id(&self.publisher.id)
            || !valid_key_id(&self.publisher.key_id)
        {
            return Err(CatalogError::Schema);
        }
        if self.issued_at_unix_seconds > now_unix_seconds.saturating_add(MAX_CLOCK_SKEW_SECONDS) {
            return Err(CatalogError::NotYetValid);
        }

        let mut plugin_ids = HashSet::new();
        for plugin in &self.plugins {
            if !valid_plugin_id(&plugin.id)
                || !plugin_ids.insert(plugin.id.as_str())
                || !valid_label(&plugin.name, 100)
                || !valid_label(&plugin.summary, 200)
                || !valid_label(&plugin.description, 500)
                || !plugin.minimum_version.build.is_empty()
                || plugin.blocked_versions.len() > MAX_BLOCKED_VERSIONS_PER_PLUGIN
                || plugin.releases.len() > MAX_RELEASES_PER_PLUGIN
                || !unique_versions(&plugin.blocked_versions)
                || !unique_versions(
                    &plugin
                        .releases
                        .iter()
                        .map(|release| release.version.clone())
                        .collect::<Vec<_>>(),
                )
            {
                return Err(CatalogError::Schema);
            }
            for release in &plugin.releases {
                if (self.schema_version == 1 && !release.known_apps.is_empty())
                    || !veyrix_plugin_package::valid_launch_scope(
                        &plugin.id,
                        &release.permissions,
                        &release.known_apps,
                    )
                {
                    return Err(CatalogError::Schema);
                }
                validate_release(release)?;
            }
        }
        Ok(())
    }
}

fn validate_release(release: &CatalogRelease) -> Result<(), CatalogError> {
    if !release.version.build.is_empty()
        || release.package_bytes == 0
        || release.package_bytes > MAX_ARCHIVE_BYTES as u64
        || decode_hex::<32>(&release.package_sha256).is_none()
        || !unique_permissions(&release.permissions)
    {
        return Err(CatalogError::Schema);
    }
    validate_compatibility(&release.compatibility)?;
    validate_package_url(&release.package_url)
}

fn validate_compatibility(compatibility: &Compatibility) -> Result<(), CatalogError> {
    if !compatibility.min_host.build.is_empty()
        || !compatibility.max_host_exclusive.build.is_empty()
        || compatibility
            .min_host
            .cmp_precedence(&compatibility.max_host_exclusive)
            .is_ge()
        || compatibility.min_protocol == 0
        || compatibility.min_protocol > compatibility.max_protocol
        || compatibility.platforms.is_empty()
    {
        return Err(CatalogError::Schema);
    }
    let platforms = compatibility.platforms.iter().collect::<HashSet<_>>();
    if platforms.len() != compatibility.platforms.len()
        || compatibility
            .platforms
            .iter()
            .any(|platform| platform.os != OperatingSystem::Windows)
    {
        return Err(CatalogError::Schema);
    }
    Ok(())
}

fn validate_package_url(value: &str) -> Result<(), CatalogError> {
    if value.is_empty() || value.len() > MAX_PACKAGE_URL_BYTES {
        return Err(CatalogError::InvalidPackageUrl);
    }
    let url = Url::parse(value).map_err(|_| CatalogError::InvalidPackageUrl)?;
    if url.scheme() != "https"
        || url.host().is_none()
        || matches!(url.host(), Some(Host::Ipv4(_) | Host::Ipv6(_)))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url.query().is_some()
        || url.port().is_some()
    {
        return Err(CatalogError::InvalidPackageUrl);
    }
    Ok(())
}

fn check_version(plugin: &PluginEntry, version: &Version) -> Result<(), CatalogError> {
    if plugin.blocked_versions.contains(version) {
        return Err(CatalogError::VersionBlocked);
    }
    if version.cmp_precedence(&plugin.minimum_version).is_lt() {
        return Err(CatalogError::VersionBelowMinimum);
    }
    Ok(())
}

fn compatibility_supports(
    compatibility: &Compatibility,
    host: &Version,
    protocol: u16,
    architecture: Architecture,
) -> bool {
    !host.cmp_precedence(&compatibility.min_host).is_lt()
        && host
            .cmp_precedence(&compatibility.max_host_exclusive)
            .is_lt()
        && (compatibility.min_protocol..=compatibility.max_protocol).contains(&protocol)
        && compatibility.platforms.contains(&Platform {
            os: OperatingSystem::Windows,
            architecture,
        })
}

fn compatibility_matches(catalog: &Compatibility, manifest: &Compatibility) -> bool {
    catalog.min_host == manifest.min_host
        && catalog.max_host_exclusive == manifest.max_host_exclusive
        && catalog.min_protocol == manifest.min_protocol
        && catalog.max_protocol == manifest.max_protocol
        && catalog.platforms == manifest.platforms
}

fn unique_versions(versions: &[Version]) -> bool {
    let mut seen = HashSet::new();
    versions
        .iter()
        .all(|version| version.build.is_empty() && seen.insert(version))
}

fn unique_permissions(permissions: &[Permission]) -> bool {
    permissions.iter().copied().collect::<HashSet<_>>().len() == permissions.len()
}

fn valid_label(value: &str, maximum_characters: usize) -> bool {
    !value.trim().is_empty()
        && value.chars().count() <= maximum_characters
        && !value.chars().any(char::is_control)
}

fn valid_key_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 100
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_' | b'-')
        })
        && value
            .as_bytes()
            .last()
            .is_some_and(u8::is_ascii_alphanumeric)
}

#[cfg(test)]
mod tests;
