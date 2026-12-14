//! Persistent cache for verified plugin catalogs.
//!
//! Each channel stores the detached `catalog.json` payload and `catalog.sig`
//! envelope byte-for-byte, together with a strict checkpoint and an offline
//! policy snapshot. Catalog signature verification remains an upstream
//! responsibility. This crate verifies that the envelope payload equals the
//! cached payload and that the checkpoint hashes those exact bytes.
//!
//! [`PluginCatalogStore::load`] returns `Ok(None)` only when all catalog files
//! are absent. Corrupt or incomplete state returns [`StoreError::Corrupt`].
//! [`PluginCatalogStore::install_catalog`] refuses corrupt state so checkpoint
//! replay ordering cannot be silently lost. An adapter may call
//! [`PluginCatalogStore::repair_catalog`] after surfacing that corruption and
//! re-verifying a replacement catalog externally.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};
use veyrix_plugin_catalog::{Availability, CatalogChannel, CatalogCheckpoint, VerifiedCatalog};
use veyrix_plugin_package::MAX_ARCHIVE_BYTES;

pub const CHECKPOINT_SCHEMA_VERSION: u16 = 1;
pub const POLICY_SCHEMA_VERSION: u16 = 1;
pub const MAX_CATALOG_BYTES: u64 = 256 * 1024;
pub const MAX_SIGNATURE_BYTES: u64 = 512 * 1024;
pub const MAX_METADATA_BYTES: u64 = 4 * 1024 * 1024;

const CATALOG_FILE: &str = "catalog.json";
const SIGNATURE_FILE: &str = "catalog.sig";
const CHECKPOINT_FILE: &str = "checkpoint.json";
const POLICY_FILE: &str = "policy.json";
const LOCK_FILE: &str = "catalog.lock";
const PACKAGES_DIRECTORY: &str = "packages";
const TRANSACTIONS_DIRECTORY: &str = ".transactions";
const JOURNAL_FILE: &str = ".journal.json";
const COMMIT_FILE: &str = ".commit";
const STAGING_DIRECTORY: &str = ".staged";
const BACKUP_DIRECTORY: &str = ".backup";
const ACTIVE_FILES: [&str; 4] = [CATALOG_FILE, SIGNATURE_FILE, CHECKPOINT_FILE, POLICY_FILE];

static NONCE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
thread_local! {
    static FAIL_AFTER_REPLACEMENTS: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

#[derive(Clone, Copy, Debug)]
pub struct CatalogDocuments<'a> {
    pub catalog_json: &'a [u8],
    pub catalog_signature: &'a [u8],
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CachedCatalog {
    catalog_json: Vec<u8>,
    catalog_signature: Vec<u8>,
    checkpoint: CatalogCheckpoint,
    policy: PolicySnapshot,
}

impl CachedCatalog {
    pub fn catalog_json(&self) -> &[u8] {
        &self.catalog_json
    }

    pub fn catalog_signature(&self) -> &[u8] {
        &self.catalog_signature
    }

    pub fn checkpoint(&self) -> &CatalogCheckpoint {
        &self.checkpoint
    }

    pub fn policy(&self) -> &PolicySnapshot {
        &self.policy
    }

    pub fn into_parts(self) -> (Vec<u8>, Vec<u8>, CatalogCheckpoint, PolicySnapshot) {
        (
            self.catalog_json,
            self.catalog_signature,
            self.checkpoint,
            self.policy,
        )
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PolicySnapshot {
    pub schema_version: u16,
    pub channel: CatalogChannel,
    pub sequence: u64,
    pub catalog_payload_digest: [u8; 32],
    pub plugins: Vec<PolicyPlugin>,
}

impl PolicySnapshot {
    pub fn from_verified_catalog(catalog: &VerifiedCatalog) -> Self {
        let checkpoint = catalog.checkpoint();
        Self {
            schema_version: POLICY_SCHEMA_VERSION,
            channel: checkpoint.channel,
            sequence: checkpoint.sequence,
            catalog_payload_digest: checkpoint.payload_digest,
            plugins: catalog
                .plugins()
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
                .collect(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PolicyPlugin {
    pub id: String,
    pub minimum_version: Version,
    pub blocked_versions: Vec<Version>,
    pub releases: Vec<PolicyRelease>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PolicyRelease {
    pub version: Version,
    pub availability: Availability,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CatalogInstallOutcome {
    Installed,
    Updated,
    Unchanged,
    Repaired,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PackageCacheOutcome {
    Cached,
    Reused,
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("plugin catalog store I/O failed: {0}")]
    Io(#[from] io::Error),
    #[error("plugin catalog store JSON encoding failed: {0}")]
    Json(#[from] serde_json::Error),
    #[error("plugin catalog cache is locked by another operation")]
    Conflict,
    #[error("catalog channel does not match the cache channel")]
    ChannelMismatch,
    #[error("catalog sequence is older than the saved checkpoint")]
    Replay,
    #[error("catalog sequence conflicts with the saved checkpoint digest")]
    SequenceConflict,
    #[error("catalog policy does not match the catalog checkpoint")]
    PolicyMismatch,
    #[error("catalog policy is invalid")]
    InvalidPolicy,
    #[error("catalog cache file {0} is corrupt")]
    Corrupt(&'static str),
    #[error("catalog cache path is unsafe")]
    UnsafePath,
    #[error("catalog cache root must be an absolute path")]
    InvalidRoot,
    #[error("catalog document is too large")]
    CatalogTooLarge,
    #[error("catalog signature envelope does not contain the catalog payload")]
    SignaturePayloadMismatch,
    #[error("package digest must be exactly 64 hexadecimal characters")]
    InvalidSha256,
    #[error("expected package size is outside the supported range")]
    InvalidPackageSize,
    #[error("package length does not match the catalog entry")]
    PackageSizeMismatch,
    #[error("package SHA-256 does not match the catalog entry")]
    PackageDigestMismatch,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PluginCatalogStore {
    root: PathBuf,
}

impl PluginCatalogStore {
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, StoreError> {
        let root = root.into();
        if !root.is_absolute() {
            return Err(StoreError::InvalidRoot);
        }
        ensure_directory(&root)?;
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Loads one internally consistent cached catalog snapshot.
    pub fn load(&self, channel: CatalogChannel) -> Result<Option<CachedCatalog>, StoreError> {
        let _lock = self.acquire_lock(channel)?;
        self.recover_transactions(channel)?;
        self.load_locked(channel)
    }

    /// Installs a verified catalog unless the existing cache is corrupt.
    pub fn install_catalog(
        &self,
        channel: CatalogChannel,
        documents: CatalogDocuments<'_>,
        checkpoint: CatalogCheckpoint,
        policy: PolicySnapshot,
    ) -> Result<CatalogInstallOutcome, StoreError> {
        self.install_catalog_with_recovery(channel, documents, checkpoint, policy, false)
    }

    /// Replaces corrupt or incomplete state after the caller re-verifies it.
    pub fn repair_catalog(
        &self,
        channel: CatalogChannel,
        documents: CatalogDocuments<'_>,
        checkpoint: CatalogCheckpoint,
        policy: PolicySnapshot,
    ) -> Result<CatalogInstallOutcome, StoreError> {
        self.install_catalog_with_recovery(channel, documents, checkpoint, policy, true)
    }

    pub fn cache_package_from_reader(
        &self,
        channel: CatalogChannel,
        expected_sha256: &str,
        expected_bytes: u64,
        reader: &mut impl Read,
    ) -> Result<PackageCacheOutcome, StoreError> {
        let digest = parse_sha256(expected_sha256)?;
        validate_package_size(expected_bytes)?;
        let _lock = self.acquire_lock(channel)?;
        self.recover_transactions(channel)?;
        let packages = self.packages_directory(channel)?;
        let sha256 = encode_hex(&digest);
        let final_path = packages.join(format!("{sha256}.vxp"));
        let part_path = packages.join(format!("{sha256}.part"));

        if path_exists(&final_path)? {
            if validate_package_file(&final_path, digest, expected_bytes).is_ok() {
                remove_file_checked(&part_path)?;
                return Ok(PackageCacheOutcome::Reused);
            }
            remove_file_checked(&final_path)?;
        }

        remove_file_checked(&part_path)?;
        let result = (|| {
            let mut options = OpenOptions::new();
            options.create_new(true).write(true);
            set_write_through(&mut options);
            let mut file = options.open(&part_path)?;
            ensure_regular_file(&file.metadata()?)?;

            let mut hasher = Sha256::new();
            let mut total = 0u64;
            let mut buffer = [0u8; 64 * 1024];
            let limit = expected_bytes.saturating_add(1);
            let mut limited = reader.take(limit);
            loop {
                let read = limited.read(&mut buffer)?;
                if read == 0 {
                    break;
                }
                total = total.saturating_add(read as u64);
                if total > expected_bytes {
                    return Err(StoreError::PackageSizeMismatch);
                }
                hasher.update(&buffer[..read]);
                file.write_all(&buffer[..read])?;
            }
            if total != expected_bytes {
                return Err(StoreError::PackageSizeMismatch);
            }
            if <[u8; 32]>::from(hasher.finalize()) != digest {
                return Err(StoreError::PackageDigestMismatch);
            }
            file.sync_all()?;
            replace_file(&part_path, &final_path)?;
            sync_parent_directory(&packages)?;
            Ok(PackageCacheOutcome::Cached)
        })();
        if result.is_err() {
            let _ = remove_file_checked(&part_path);
        }
        result
    }

    pub fn cached_package(
        &self,
        channel: CatalogChannel,
        expected_sha256: &str,
        expected_bytes: u64,
    ) -> Result<Option<PathBuf>, StoreError> {
        let digest = parse_sha256(expected_sha256)?;
        validate_package_size(expected_bytes)?;
        let _lock = self.acquire_lock(channel)?;
        self.recover_transactions(channel)?;
        let canonical_sha256 = encode_hex(&digest);
        let path = self
            .packages_directory(channel)?
            .join(format!("{canonical_sha256}.vxp"));
        if !path_exists(&path)? {
            return Ok(None);
        }
        validate_package_file(&path, digest, expected_bytes)?;
        Ok(Some(path))
    }

    fn install_catalog_with_recovery(
        &self,
        channel: CatalogChannel,
        documents: CatalogDocuments<'_>,
        checkpoint: CatalogCheckpoint,
        policy: PolicySnapshot,
        allow_repair: bool,
    ) -> Result<CatalogInstallOutcome, StoreError> {
        validate_documents(channel, documents, &checkpoint)?;
        validate_policy(&policy, &checkpoint)?;
        let _lock = self.acquire_lock(channel)?;
        self.recover_transactions(channel)?;

        let existing_checkpoint = match self.read_checkpoint_locked(channel) {
            Ok(checkpoint) => checkpoint,
            Err(StoreError::Corrupt(_)) if allow_repair => None,
            Err(error) => return Err(error),
        };

        let (outcome, previous) = match &existing_checkpoint {
            None => (CatalogInstallOutcome::Installed, None),
            Some(saved) => {
                validate_checkpoint_channel(channel, saved)?;
                if checkpoint.sequence < saved.sequence {
                    return Err(StoreError::Replay);
                }
                if checkpoint.sequence == saved.sequence
                    && checkpoint.payload_digest != saved.payload_digest
                {
                    return Err(StoreError::SequenceConflict);
                }
                if checkpoint.sequence == saved.sequence {
                    match self.load_locked(channel) {
                        Ok(Some(_snapshot)) => {
                            return Ok(CatalogInstallOutcome::Unchanged);
                        }
                        Ok(None) => {
                            if !allow_repair {
                                return Err(StoreError::Corrupt(CHECKPOINT_FILE));
                            }
                            (CatalogInstallOutcome::Repaired, None)
                        }
                        Err(StoreError::Corrupt(_)) if allow_repair => {
                            (CatalogInstallOutcome::Repaired, None)
                        }
                        Err(error) => return Err(error),
                    }
                } else {
                    match self.load_locked(channel) {
                        Ok(previous) => (CatalogInstallOutcome::Updated, previous),
                        Err(StoreError::Corrupt(_)) if allow_repair => {
                            (CatalogInstallOutcome::Repaired, None)
                        }
                        Err(error) => return Err(error),
                    }
                }
            }
        };

        let merged_policy = merge_policy(previous.as_ref(), policy);
        self.commit_catalog(
            channel,
            documents,
            &checkpoint,
            &merged_policy,
            outcome == CatalogInstallOutcome::Updated,
        )?;
        Ok(outcome)
    }

    fn load_locked(&self, channel: CatalogChannel) -> Result<Option<CachedCatalog>, StoreError> {
        let directory = self.channel_directory(channel);
        let catalog_path = directory.join(CATALOG_FILE);
        let signature_path = directory.join(SIGNATURE_FILE);
        let checkpoint_path = directory.join(CHECKPOINT_FILE);
        let policy_path = directory.join(POLICY_FILE);

        let catalog = read_bounded_file(&catalog_path, MAX_CATALOG_BYTES)?;
        let signature = read_bounded_file(&signature_path, MAX_SIGNATURE_BYTES)?;
        let checkpoint = read_bounded_file(&checkpoint_path, MAX_METADATA_BYTES)?;
        let policy = read_bounded_file(&policy_path, MAX_METADATA_BYTES)?;

        if catalog.is_none() && signature.is_none() && checkpoint.is_none() && policy.is_none() {
            return Ok(None);
        }
        let (Some(catalog), Some(signature), Some(checkpoint), Some(policy)) =
            (catalog, signature, checkpoint, policy)
        else {
            return Err(StoreError::Corrupt("catalog cache is incomplete"));
        };

        let checkpoint = parse_checkpoint_document(&checkpoint)?;
        validate_checkpoint_channel(channel, &checkpoint)?;
        let catalog_digest: [u8; 32] = Sha256::digest(&catalog).into();
        if checkpoint.payload_digest != catalog_digest {
            return Err(StoreError::Corrupt(CHECKPOINT_FILE));
        }
        verify_signature_payload(&signature, &catalog)?;
        let policy = parse_policy_document(&policy, channel, &checkpoint)?;
        Ok(Some(CachedCatalog {
            catalog_json: catalog,
            catalog_signature: signature,
            checkpoint,
            policy,
        }))
    }

    fn read_checkpoint_locked(
        &self,
        channel: CatalogChannel,
    ) -> Result<Option<CatalogCheckpoint>, StoreError> {
        let directory = self.channel_directory(channel);
        let checkpoint_path = directory.join(CHECKPOINT_FILE);
        let bytes = read_bounded_file(&checkpoint_path, MAX_METADATA_BYTES)?;
        if let Some(bytes) = bytes {
            let checkpoint = parse_checkpoint_document(&bytes)?;
            validate_checkpoint_channel(channel, &checkpoint)?;
            return Ok(Some(checkpoint));
        }

        let any_other_file = [CATALOG_FILE, SIGNATURE_FILE, POLICY_FILE]
            .into_iter()
            .try_fold(false, |found, name| {
                Ok::<_, StoreError>(found || path_exists(&directory.join(name))?)
            })?;
        if any_other_file {
            Err(StoreError::Corrupt("catalog cache is incomplete"))
        } else {
            Ok(None)
        }
    }

    fn commit_catalog(
        &self,
        channel: CatalogChannel,
        documents: CatalogDocuments<'_>,
        checkpoint: &CatalogCheckpoint,
        policy: &PolicySnapshot,
        preserve_existing: bool,
    ) -> Result<(), StoreError> {
        self.ensure_channel_directories(channel)?;
        let transactions = self.transactions_directory(channel)?;
        let transaction = transactions.join(format!("tx-{}", unique_nonce()));
        fs::create_dir(&transaction)?;
        ensure_directory(&transaction)?;
        let staging = transaction.join(STAGING_DIRECTORY);
        let backup = transaction.join(BACKUP_DIRECTORY);
        fs::create_dir(&staging)?;
        fs::create_dir(&backup)?;
        ensure_directory(&staging)?;
        ensure_directory(&backup)?;

        let checkpoint_document = CheckpointDocument::from(checkpoint);
        let policy_document = PolicyDocument::from(policy);
        let staged = [
            (CATALOG_FILE, documents.catalog_json.to_vec()),
            (SIGNATURE_FILE, documents.catalog_signature.to_vec()),
            (CHECKPOINT_FILE, serde_json::to_vec(&checkpoint_document)?),
            (POLICY_FILE, serde_json::to_vec(&policy_document)?),
        ];
        for (name, bytes) in &staged {
            write_new_file_sync(&staging.join(name), bytes)?;
        }

        let active = self.channel_directory(channel);
        let mut previous = [false; ACTIVE_FILES.len()];
        for (index, name) in ACTIVE_FILES.iter().enumerate() {
            let source = active.join(name);
            if preserve_existing && path_exists(&source)? {
                let bytes = read_regular_file(&source, file_size_limit(name))?;
                write_new_file_sync(&backup.join(name), &bytes)?;
                previous[index] = true;
            }
        }
        let journal = TransactionJournal {
            schema_version: 1,
            previous,
        };
        write_new_file_sync(
            &transaction.join(JOURNAL_FILE),
            &serde_json::to_vec(&journal)?,
        )?;
        sync_parent_directory(&transaction)?;

        let result = (|| {
            for (index, name) in ACTIVE_FILES.iter().enumerate() {
                replace_file(&staging.join(name), &active.join(name))?;
                sync_parent_directory(&active)?;
                maybe_fail_after_replacement(index)?;
            }
            write_new_file_sync(&transaction.join(COMMIT_FILE), b"{\"schemaVersion\":1}")?;
            sync_parent_directory(&transaction)?;
            Ok(())
        })();

        if let Err(error) = result {
            if transaction.join(COMMIT_FILE).exists() {
                return Err(error);
            }
            rollback_transaction(&active, &transaction, &journal)?;
            let _ = remove_tree_checked(&transaction);
            return Err(error);
        }
        // The commit marker makes the new snapshot durable. Cleanup is
        // recoverable housekeeping and must not turn a committed install into
        // a reported failure.
        let _ = remove_tree_checked(&transaction);
        Ok(())
    }

    fn recover_transactions(&self, channel: CatalogChannel) -> Result<(), StoreError> {
        let transactions = self.transactions_directory(channel)?;
        for entry in fs::read_dir(&transactions)? {
            let entry = entry?;
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path)?;
            if !metadata.is_dir()
                || metadata.file_type().is_symlink()
                || is_reparse_point(&metadata)
            {
                return Err(StoreError::UnsafePath);
            }
            ensure_tree_has_no_reparse_points(&path)?;
            let commit = path.join(COMMIT_FILE);
            if path_exists(&commit)? {
                let _ = remove_tree_checked(&path);
                continue;
            }
            let journal_path = path.join(JOURNAL_FILE);
            let journal_bytes = read_bounded_file(&journal_path, MAX_METADATA_BYTES)?;
            if let Some(bytes) = journal_bytes {
                let journal: TransactionJournal = serde_json::from_slice(&bytes)
                    .map_err(|_| StoreError::Corrupt(JOURNAL_FILE))?;
                if journal.schema_version != 1 {
                    return Err(StoreError::Corrupt(JOURNAL_FILE));
                }
                rollback_transaction(&self.channel_directory(channel), &path, &journal)?;
            }
            let _ = remove_tree_checked(&path);
        }
        Ok(())
    }

    fn acquire_lock(&self, channel: CatalogChannel) -> Result<ChannelLock, StoreError> {
        self.ensure_channel_directories(channel)?;
        let path = self.channel_directory(channel).join(LOCK_FILE);
        let mut options = OpenOptions::new();
        options.create(true).read(true).write(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;

            options
                .share_mode(0)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        }
        let file = options.open(&path).map_err(|error| {
            if matches!(error.raw_os_error(), Some(5 | 32 | 33)) {
                StoreError::Conflict
            } else {
                StoreError::Io(error)
            }
        })?;
        ensure_regular_file(&file.metadata()?)?;
        Ok(ChannelLock { _file: file })
    }

    fn channel_directory(&self, channel: CatalogChannel) -> PathBuf {
        self.root.join(channel.as_str())
    }

    fn ensure_channel_directories(&self, channel: CatalogChannel) -> Result<(), StoreError> {
        let channel_directory = self.channel_directory(channel);
        ensure_directory(&channel_directory)?;
        ensure_directory(&channel_directory.join(PACKAGES_DIRECTORY))?;
        ensure_directory(&channel_directory.join(TRANSACTIONS_DIRECTORY))?;
        Ok(())
    }

    fn packages_directory(&self, channel: CatalogChannel) -> Result<PathBuf, StoreError> {
        self.ensure_channel_directories(channel)?;
        let path = self.channel_directory(channel).join(PACKAGES_DIRECTORY);
        ensure_directory(&path)?;
        Ok(path)
    }

    fn transactions_directory(&self, channel: CatalogChannel) -> Result<PathBuf, StoreError> {
        self.ensure_channel_directories(channel)?;
        let path = self.channel_directory(channel).join(TRANSACTIONS_DIRECTORY);
        ensure_directory(&path)?;
        Ok(path)
    }
}

struct ChannelLock {
    _file: File,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CheckpointDocument {
    schema_version: u16,
    channel: CatalogChannel,
    sequence: u64,
    payload_sha256: String,
}

impl From<&CatalogCheckpoint> for CheckpointDocument {
    fn from(checkpoint: &CatalogCheckpoint) -> Self {
        Self {
            schema_version: CHECKPOINT_SCHEMA_VERSION,
            channel: checkpoint.channel,
            sequence: checkpoint.sequence,
            payload_sha256: encode_hex(&checkpoint.payload_digest),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PolicyDocument {
    schema_version: u16,
    channel: CatalogChannel,
    sequence: u64,
    catalog_payload_sha256: String,
    plugins: Vec<PolicyPlugin>,
}

impl From<&PolicySnapshot> for PolicyDocument {
    fn from(policy: &PolicySnapshot) -> Self {
        Self {
            schema_version: policy.schema_version,
            channel: policy.channel,
            sequence: policy.sequence,
            catalog_payload_sha256: encode_hex(&policy.catalog_payload_digest),
            plugins: policy.plugins.clone(),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TransactionJournal {
    schema_version: u16,
    previous: [bool; ACTIVE_FILES.len()],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SignatureEnvelope {
    #[serde(rename = "key_id")]
    _key_id: String,
    payload: String,
    #[serde(rename = "signature")]
    _signature: String,
}

fn validate_documents(
    channel: CatalogChannel,
    documents: CatalogDocuments<'_>,
    checkpoint: &CatalogCheckpoint,
) -> Result<(), StoreError> {
    if documents.catalog_json.is_empty() || documents.catalog_json.len() as u64 > MAX_CATALOG_BYTES
    {
        return Err(StoreError::CatalogTooLarge);
    }
    if documents.catalog_signature.is_empty()
        || documents.catalog_signature.len() as u64 > MAX_SIGNATURE_BYTES
    {
        return Err(StoreError::Corrupt(SIGNATURE_FILE));
    }
    validate_checkpoint_channel(channel, checkpoint)?;
    let digest: [u8; 32] = Sha256::digest(documents.catalog_json).into();
    if digest != checkpoint.payload_digest {
        return Err(StoreError::PolicyMismatch);
    }
    verify_signature_payload(documents.catalog_signature, documents.catalog_json)
}

fn validate_checkpoint_channel(
    channel: CatalogChannel,
    checkpoint: &CatalogCheckpoint,
) -> Result<(), StoreError> {
    if checkpoint.channel != channel {
        return Err(StoreError::ChannelMismatch);
    }
    Ok(())
}

fn validate_policy(
    policy: &PolicySnapshot,
    checkpoint: &CatalogCheckpoint,
) -> Result<(), StoreError> {
    if policy.schema_version != POLICY_SCHEMA_VERSION
        || policy.channel != checkpoint.channel
        || policy.sequence != checkpoint.sequence
        || policy.catalog_payload_digest != checkpoint.payload_digest
    {
        return Err(StoreError::PolicyMismatch);
    }
    validate_policy_plugins(&policy.plugins)
}

fn validate_policy_plugins(plugins: &[PolicyPlugin]) -> Result<(), StoreError> {
    if plugins.len() > veyrix_plugin_catalog::MAX_CATALOG_PLUGINS {
        return Err(StoreError::InvalidPolicy);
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
            return Err(StoreError::InvalidPolicy);
        }
        let mut blocked = HashSet::new();
        if plugin
            .blocked_versions
            .iter()
            .any(|version| !version.build.is_empty() || !blocked.insert(version))
        {
            return Err(StoreError::InvalidPolicy);
        }
        let mut releases = HashSet::new();
        if plugin
            .releases
            .iter()
            .any(|release| !release.version.build.is_empty() || !releases.insert(&release.version))
        {
            return Err(StoreError::InvalidPolicy);
        }
    }
    Ok(())
}

fn parse_checkpoint_document(bytes: &[u8]) -> Result<CatalogCheckpoint, StoreError> {
    let document: CheckpointDocument =
        serde_json::from_slice(bytes).map_err(|_| StoreError::Corrupt(CHECKPOINT_FILE))?;
    if document.schema_version != CHECKPOINT_SCHEMA_VERSION || document.sequence == 0 {
        return Err(StoreError::Corrupt(CHECKPOINT_FILE));
    }
    let payload_digest =
        decode_hex(&document.payload_sha256).ok_or(StoreError::Corrupt(CHECKPOINT_FILE))?;
    Ok(CatalogCheckpoint {
        channel: document.channel,
        sequence: document.sequence,
        payload_digest,
    })
}

fn parse_policy_document(
    bytes: &[u8],
    channel: CatalogChannel,
    checkpoint: &CatalogCheckpoint,
) -> Result<PolicySnapshot, StoreError> {
    let document: PolicyDocument =
        serde_json::from_slice(bytes).map_err(|_| StoreError::Corrupt(POLICY_FILE))?;
    let catalog_payload_digest =
        decode_hex(&document.catalog_payload_sha256).ok_or(StoreError::Corrupt(POLICY_FILE))?;
    let policy = PolicySnapshot {
        schema_version: document.schema_version,
        channel: document.channel,
        sequence: document.sequence,
        catalog_payload_digest,
        plugins: document.plugins,
    };
    validate_policy(&policy, checkpoint).map_err(|_| StoreError::Corrupt(POLICY_FILE))?;
    if policy.channel != channel {
        return Err(StoreError::Corrupt(POLICY_FILE));
    }
    Ok(policy)
}

fn verify_signature_payload(signature_bytes: &[u8], catalog_json: &[u8]) -> Result<(), StoreError> {
    let envelope: SignatureEnvelope =
        serde_json::from_slice(signature_bytes).map_err(|_| StoreError::Corrupt(SIGNATURE_FILE))?;
    let payload = STANDARD
        .decode(envelope.payload)
        .map_err(|_| StoreError::Corrupt(SIGNATURE_FILE))?;
    if payload != catalog_json {
        return Err(StoreError::SignaturePayloadMismatch);
    }
    Ok(())
}

fn merge_policy(previous: Option<&CachedCatalog>, incoming: PolicySnapshot) -> PolicySnapshot {
    let Some(previous) = previous else {
        return incoming;
    };
    let incoming_ids = incoming
        .plugins
        .iter()
        .map(|plugin| plugin.id.clone())
        .collect::<HashSet<_>>();
    let mut merged = incoming;
    merged.plugins.extend(
        previous
            .policy
            .plugins
            .iter()
            .filter(|plugin| !incoming_ids.contains(&plugin.id))
            .cloned(),
    );
    merged
}

fn parse_sha256(value: &str) -> Result<[u8; 32], StoreError> {
    decode_hex(value).ok_or(StoreError::InvalidSha256)
}

fn validate_package_size(expected_bytes: u64) -> Result<(), StoreError> {
    if expected_bytes == 0 || expected_bytes > MAX_ARCHIVE_BYTES as u64 {
        return Err(StoreError::InvalidPackageSize);
    }
    Ok(())
}

fn validate_package_file(
    path: &Path,
    expected_digest: [u8; 32],
    expected_bytes: u64,
) -> Result<(), StoreError> {
    let metadata = fs::symlink_metadata(path)?;
    ensure_regular_file(&metadata)?;
    if metadata.len() != expected_bytes {
        return Err(StoreError::PackageSizeMismatch);
    }
    let mut file = open_regular_file(path)?;
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        total = total.saturating_add(read as u64);
        if total > expected_bytes {
            return Err(StoreError::PackageSizeMismatch);
        }
        hasher.update(&buffer[..read]);
    }
    if total != expected_bytes {
        return Err(StoreError::PackageSizeMismatch);
    }
    if <[u8; 32]>::from(hasher.finalize()) != expected_digest {
        return Err(StoreError::PackageDigestMismatch);
    }
    Ok(())
}

fn file_size_limit(name: &str) -> u64 {
    match name {
        CATALOG_FILE => MAX_CATALOG_BYTES,
        SIGNATURE_FILE => MAX_SIGNATURE_BYTES,
        _ => MAX_METADATA_BYTES,
    }
}

fn rollback_transaction(
    active: &Path,
    transaction: &Path,
    journal: &TransactionJournal,
) -> Result<(), StoreError> {
    let backup = transaction.join(BACKUP_DIRECTORY);
    for (index, name) in ACTIVE_FILES.iter().enumerate() {
        let destination = active.join(name);
        if journal.previous[index] {
            let bytes = read_regular_file(&backup.join(name), file_size_limit(name))?;
            write_atomic_bytes(&destination, &bytes)?;
        } else {
            remove_file_checked(&destination)?;
        }
    }
    sync_parent_directory(active)
}

fn read_bounded_file(path: &Path, maximum: u64) -> Result<Option<Vec<u8>>, StoreError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    ensure_regular_file(&metadata)?;
    if metadata.len() > maximum {
        return Err(StoreError::Corrupt("catalog cache file is too large"));
    }
    let file = open_regular_file(path)?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(maximum.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > maximum {
        return Err(StoreError::Corrupt("catalog cache file is too large"));
    }
    Ok(Some(bytes))
}

fn read_regular_file(path: &Path, maximum: u64) -> Result<Vec<u8>, StoreError> {
    read_bounded_file(path, maximum)?.ok_or(StoreError::UnsafePath)
}

fn write_atomic_bytes(path: &Path, bytes: &[u8]) -> Result<(), StoreError> {
    let parent = path.parent().ok_or(StoreError::UnsafePath)?;
    ensure_directory(parent)?;
    if path_exists(path)? {
        let metadata = fs::symlink_metadata(path)?;
        ensure_regular_file(&metadata)?;
    }
    let temporary = parent.join(format!(".tmp-{}", unique_nonce()));
    let result = (|| {
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        set_write_through(&mut options);
        let mut file = options.open(&temporary)?;
        ensure_regular_file(&file.metadata()?)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        replace_file(&temporary, path)?;
        sync_parent_directory(parent)
    })();
    if result.is_err() {
        let _ = remove_file_checked(&temporary);
    }
    result
}

fn write_new_file_sync(path: &Path, bytes: &[u8]) -> Result<(), StoreError> {
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    set_write_through(&mut options);
    let mut file = options.open(path)?;
    ensure_regular_file(&file.metadata()?)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

fn open_regular_file(path: &Path) -> Result<File, StoreError> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;

        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    ensure_regular_file(&file.metadata()?)?;
    Ok(file)
}

fn ensure_directory(path: &Path) -> Result<(), StoreError> {
    if path.exists() {
        let metadata = fs::symlink_metadata(path)?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() || is_reparse_point(&metadata) {
            return Err(StoreError::UnsafePath);
        }
    } else {
        fs::create_dir_all(path)?;
        let metadata = fs::symlink_metadata(path)?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() || is_reparse_point(&metadata) {
            return Err(StoreError::UnsafePath);
        }
    }
    Ok(())
}

fn ensure_regular_file(metadata: &fs::Metadata) -> Result<(), StoreError> {
    if !metadata.is_file() || metadata.file_type().is_symlink() || is_reparse_point(metadata) {
        Err(StoreError::UnsafePath)
    } else {
        Ok(())
    }
}

fn ensure_tree_has_no_reparse_points(path: &Path) -> Result<(), StoreError> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let metadata = fs::symlink_metadata(entry.path())?;
        if metadata.file_type().is_symlink() || is_reparse_point(&metadata) {
            return Err(StoreError::UnsafePath);
        }
        if metadata.is_dir() {
            ensure_tree_has_no_reparse_points(&entry.path())?;
        } else if !metadata.is_file() {
            return Err(StoreError::UnsafePath);
        }
    }
    Ok(())
}

fn remove_file_checked(path: &Path) -> Result<(), StoreError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure_regular_file(&metadata)?;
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

fn remove_tree_checked(path: &Path) -> Result<(), StoreError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if !metadata.is_dir()
                || metadata.file_type().is_symlink()
                || is_reparse_point(&metadata)
            {
                return Err(StoreError::UnsafePath);
            }
            ensure_tree_has_no_reparse_points(path)?;
            fs::remove_dir_all(path)?;
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn path_exists(path: &Path) -> Result<bool, StoreError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || is_reparse_point(&metadata) {
                return Err(StoreError::UnsafePath);
            }
            Ok(true)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 0x0f) as usize] as char);
    }
    output
}

fn decode_hex(value: &str) -> Option<[u8; 32]> {
    let input = value.as_bytes();
    if input.len() != 64 || !input.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let mut output = [0u8; 32];
    for (byte, pair) in output.iter_mut().zip(input.as_chunks::<2>().0) {
        *byte = (hex_nibble(pair[0])? << 4) | hex_nibble(pair[1])?;
    }
    Some(output)
}

fn hex_nibble(value: u8) -> Option<u8> {
    match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'a'..=b'f' => Some(value - b'a' + 10),
        b'A'..=b'F' => Some(value - b'A' + 10),
        _ => None,
    }
}

fn unique_nonce() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let sequence = NONCE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("{now:032x}-{:016x}-{:016x}", std::process::id(), sequence)
}

#[cfg(test)]
fn fail_after_replacements(count: usize) {
    FAIL_AFTER_REPLACEMENTS.with(|slot| slot.set(Some(count)));
}

#[cfg(test)]
fn maybe_fail_after_replacement(index: usize) -> Result<(), StoreError> {
    FAIL_AFTER_REPLACEMENTS.with(|slot| {
        if slot.get() == Some(index) {
            slot.set(None);
            Err(io::Error::other("injected catalog commit failure").into())
        } else {
            Ok(())
        }
    })
}

#[cfg(not(test))]
fn maybe_fail_after_replacement(_index: usize) -> Result<(), StoreError> {
    Ok(())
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

fn set_write_through(options: &mut OpenOptions) {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_WRITE_THROUGH;

        options.custom_flags(FILE_FLAG_WRITE_THROUGH);
    }
}

#[cfg(windows)]
fn replace_file(source: &Path, destination: &Path) -> Result<(), StoreError> {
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
        Err(io::Error::last_os_error().into())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn replace_file(source: &Path, destination: &Path) -> Result<(), StoreError> {
    fs::rename(source, destination)?;
    Ok(())
}

#[cfg(windows)]
fn sync_parent_directory(_path: &Path) -> Result<(), StoreError> {
    // MoveFileExW with MOVEFILE_WRITE_THROUGH flushes the rename.
    Ok(())
}

#[cfg(not(windows))]
fn sync_parent_directory(path: &Path) -> Result<(), StoreError> {
    OpenOptions::new().read(true).open(path)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests;
