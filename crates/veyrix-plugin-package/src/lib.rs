//! Verification for the signed, nested Veyrix `.vxp` plugin package format.

mod error;
mod manifest;
mod path;

pub use error::PackageError;
pub use manifest::{
    Architecture, Compatibility, Contribution, ContributionKind, DataContract, DataMigration,
    Entrypoints, FileRecord, MANIFEST_PATH, MAX_FILE_BYTES, MAX_FILES, MAX_MANIFEST_BYTES,
    MAX_TOTAL_BYTES, Manifest, OperatingSystem, Permission, Platform, Publisher, Runtime,
    RuntimeMode, SIGNATURE_PATH, valid_launch_scope,
};
pub use veyrix_plugin_signature::{
    MAX_SIGNED_DOCUMENT_BYTES, SignatureError, TrustKey, VerifiedSignedDocument, decode_hex,
    verify_signed_document,
};

use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::{Cursor, Read},
};
use zip::{CompressionMethod, ZipArchive};

pub const MAX_ARCHIVE_BYTES: usize = 512 * 1024 * 1024;
pub const MAX_COMPRESSION_RATIO: u64 = 500;
pub const MAX_SMALL_FILE_RATIO: u64 = 5000;
const SMALL_FILE_BYTES: u64 = 1024 * 1024;
pub const MANIFEST_DOMAIN: &[u8] = b"veyrix-plugin/manifest/v1\0";

#[derive(Debug)]
pub struct VerifiedFile {
    pub path: String,
    pub bytes: Vec<u8>,
    pub sha256: [u8; 32],
}

#[derive(Debug)]
pub struct VerifiedPackage {
    manifest: Manifest,
    files: BTreeMap<String, VerifiedFile>,
}

impl VerifiedPackage {
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    pub fn files(&self) -> impl Iterator<Item = &VerifiedFile> {
        self.files.values()
    }

    pub fn file(&self, path: &str) -> Option<&VerifiedFile> {
        self.files.get(path)
    }

    pub fn into_parts(self) -> (Manifest, BTreeMap<String, VerifiedFile>) {
        (self.manifest, self.files)
    }

    pub fn verify(bytes: &[u8], keys: &[TrustKey<'_>]) -> Result<Self, PackageError> {
        Self::verify_with(
            bytes,
            |manifest_bytes, signature_bytes| match signature_bytes {
                Some(signature_bytes) => {
                    Manifest::open_signed_payload(manifest_bytes, signature_bytes, keys)
                }
                None => Manifest::open(manifest_bytes, keys),
            },
        )
    }

    fn verify_with(
        bytes: &[u8],
        decode_manifest: impl FnOnce(&[u8], Option<&[u8]>) -> Result<Manifest, PackageError>,
    ) -> Result<Self, PackageError> {
        if bytes.is_empty() || bytes.len() > MAX_ARCHIVE_BYTES {
            return Err(PackageError::ArchiveTooLarge);
        }
        let mut archive =
            ZipArchive::new(Cursor::new(bytes)).map_err(|_| PackageError::ArchiveInvalid)?;
        if archive.len() > MAX_FILES + 2 {
            return Err(PackageError::EntryLimit);
        }

        let mut metadata = HashMap::<String, EntryMetadata>::new();
        let mut canonical_names = HashMap::<String, String>::new();
        let mut manifest_bytes = None;
        let mut signature_bytes = None;
        let mut total_declared = 0u64;
        let mut total_compressed = 0u64;

        for index in 0..archive.len() {
            let file = archive
                .by_index(index)
                .map_err(|_| PackageError::ArchiveInvalid)?;
            if file.is_dir() || !file.is_file() || file.encrypted() {
                return Err(PackageError::UnsupportedEntry);
            }
            if !matches!(
                file.compression(),
                CompressionMethod::Stored | CompressionMethod::Deflated
            ) {
                return Err(PackageError::UnsupportedEntry);
            }
            let raw_name =
                std::str::from_utf8(file.name_raw()).map_err(|_| PackageError::UnsafePath)?;
            let path = path::validate_path(raw_name)?;
            if path != raw_name {
                return Err(PackageError::UnsafePath);
            }
            if let Some(previous) = canonical_names.insert(path::collision_key(&path), path.clone())
                && previous != path
            {
                return Err(PackageError::CaseCollision);
            }
            if metadata.contains_key(&path) {
                return Err(PackageError::CaseCollision);
            }
            let uncompressed = file.size();
            let compressed = file.compressed_size();
            total_declared = total_declared
                .checked_add(uncompressed)
                .ok_or(PackageError::SizeLimit)?;
            total_compressed = total_compressed
                .checked_add(compressed.max(1))
                .ok_or(PackageError::SizeLimit)?;
            if total_declared > MAX_TOTAL_BYTES {
                return Err(PackageError::SizeLimit);
            }
            check_ratio(uncompressed, compressed)?;
            metadata.insert(
                path.clone(),
                EntryMetadata {
                    index,
                    size: uncompressed,
                },
            );
        }
        check_total_ratio(total_declared, total_compressed)?;

        for (path, entry) in &metadata {
            if path == MANIFEST_PATH {
                if manifest_bytes.is_some() {
                    return Err(PackageError::ManifestDuplicate);
                }
                if entry.size > MAX_MANIFEST_BYTES {
                    return Err(PackageError::ManifestTooLarge);
                }
                let file = archive
                    .by_index(entry.index)
                    .map_err(|_| PackageError::ArchiveInvalid)?;
                manifest_bytes = Some(read_bounded(file, MAX_MANIFEST_BYTES as usize)?);
            } else if path == SIGNATURE_PATH {
                if signature_bytes.is_some() {
                    return Err(PackageError::ManifestDuplicate);
                }
                if entry.size > MAX_MANIFEST_BYTES {
                    return Err(PackageError::ManifestTooLarge);
                }
                let file = archive
                    .by_index(entry.index)
                    .map_err(|_| PackageError::ArchiveInvalid)?;
                signature_bytes = Some(read_bounded(file, MAX_MANIFEST_BYTES as usize)?);
            }
        }
        let manifest_bytes = manifest_bytes.ok_or(PackageError::ManifestMissing)?;
        let manifest = decode_manifest(&manifest_bytes, signature_bytes.as_deref())?;
        let expected = manifest
            .files
            .iter()
            .map(|file| (file.path.clone(), file))
            .collect::<HashMap<_, _>>();
        let actual = metadata
            .keys()
            .filter(|path| !matches!(path.as_str(), MANIFEST_PATH | SIGNATURE_PATH))
            .collect::<HashSet<_>>();
        let expected_paths = expected.keys().collect::<HashSet<_>>();
        if actual != expected_paths {
            return Err(PackageError::FileSetMismatch);
        }

        let mut files = BTreeMap::new();
        for (path, record) in expected {
            let entry = metadata.get(&path).ok_or(PackageError::FileSetMismatch)?;
            if record.bytes != entry.size {
                return Err(PackageError::SizeMismatch);
            }
            let file = archive
                .by_index(entry.index)
                .map_err(|_| PackageError::ArchiveInvalid)?;
            let content = read_bounded(file, record.bytes as usize)?;
            let digest: [u8; 32] = Sha256::digest(&content).into();
            let expected_hash = decode_hex::<32>(&record.sha256).ok_or(PackageError::Schema)?;
            if digest != expected_hash {
                return Err(PackageError::HashMismatch);
            }
            files.insert(
                path.clone(),
                VerifiedFile {
                    path,
                    bytes: content,
                    sha256: digest,
                },
            );
        }
        Ok(Self { manifest, files })
    }
}

struct EntryMetadata {
    index: usize,
    size: u64,
}

fn read_bounded(mut file: impl Read, limit: usize) -> Result<Vec<u8>, PackageError> {
    let mut bytes = Vec::with_capacity(limit.min(64 * 1024));
    file.by_ref()
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| PackageError::ArchiveInvalid)?;
    if bytes.len() > limit {
        return Err(PackageError::SizeLimit);
    }
    Ok(bytes)
}

fn check_ratio(size: u64, compressed: u64) -> Result<(), PackageError> {
    if size == 0 {
        return Ok(());
    }
    let ratio = size.div_ceil(compressed.max(1));
    let limit = if size < SMALL_FILE_BYTES {
        MAX_SMALL_FILE_RATIO
    } else {
        MAX_COMPRESSION_RATIO
    };
    if ratio > limit {
        return Err(PackageError::CompressionRatio);
    }
    Ok(())
}

fn check_total_ratio(size: u64, compressed: u64) -> Result<(), PackageError> {
    if size > SMALL_FILE_BYTES && size.div_ceil(compressed.max(1)) > MAX_COMPRESSION_RATIO {
        return Err(PackageError::CompressionRatio);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
