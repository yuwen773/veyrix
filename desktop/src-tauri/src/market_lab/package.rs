use super::catalog::{Compatibility, MAX_PACKAGE_BYTES, Permission, Release};
use super::signature::{DocumentError, DocumentKind, TrustKey, decode_hex, verify};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::HashSet;

#[derive(Debug, PartialEq, Eq)]
pub enum PackageError {
    Document(DocumentError),
    Schema,
    CatalogMismatch,
    UnsafeFilename,
    Size,
    Files,
    Hash,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    schema: u16,
    id: String,
    version: Version,
    compatibility: Compatibility,
    permissions: Vec<Permission>,
    entrypoint: String,
    files: Vec<File>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    name: String,
    bytes: u64,
    sha256: String,
}

impl Manifest {
    #[cfg(feature = "market-lab")]
    pub(crate) fn entrypoint(&self) -> &str {
        &self.entrypoint
    }

    pub fn open(
        bytes: &[u8],
        keys: &[TrustKey<'_>],
        id: &str,
        release: &Release,
    ) -> Result<Self, PackageError> {
        let raw = verify(bytes, DocumentKind::Manifest, keys).map_err(PackageError::Document)?;
        let manifest: Self = serde_json::from_str(&raw).map_err(|_| PackageError::Schema)?;
        if manifest.schema != 1
            || manifest.files.is_empty()
            || manifest.files.len() > 32
            || !manifest.entrypoint.ends_with(".exe")
        {
            return Err(PackageError::Schema);
        }
        if manifest.id != id
            || manifest.version != release.version
            || manifest.compatibility != release.compatibility
            || manifest.permissions != release.permissions
        {
            return Err(PackageError::CatalogMismatch);
        }
        let mut names = HashSet::new();
        let mut bytes = 0;
        for file in &manifest.files {
            if !safe_filename(&file.name) || !names.insert(file.name.as_str()) {
                return Err(PackageError::UnsafeFilename);
            }
            if file.bytes == 0 || file.bytes > MAX_PACKAGE_BYTES {
                return Err(PackageError::Size);
            }
            bytes += file.bytes;
            if decode_hex::<32>(&file.sha256).is_none() {
                return Err(PackageError::Schema);
            }
        }
        if bytes > MAX_PACKAGE_BYTES {
            return Err(PackageError::Size);
        }
        if !names.contains(manifest.entrypoint.as_str()) {
            return Err(PackageError::Files);
        }
        Ok(manifest)
    }

    /// Verify the bytes of a decoded fixture without writing or executing them.
    pub fn verify_files(&self, files: &[(&str, &[u8])]) -> Result<(), PackageError> {
        if files.len() != self.files.len() {
            return Err(PackageError::Files);
        }
        let mut seen = HashSet::new();
        for &(name, bytes) in files {
            if !safe_filename(name) || !seen.insert(name) {
                return Err(PackageError::UnsafeFilename);
            }
            let spec = self
                .files
                .iter()
                .find(|file| file.name == name)
                .ok_or(PackageError::Files)?;
            check_bytes(bytes, spec.bytes, &spec.sha256)?;
        }
        Ok(())
    }
}

pub fn verify_package(bytes: &[u8], release: &Release) -> Result<(), PackageError> {
    check_bytes(bytes, release.package_bytes, &release.package_sha256)
}

fn check_bytes(bytes: &[u8], expected_bytes: u64, hash: &str) -> Result<(), PackageError> {
    if bytes.len() as u64 != expected_bytes {
        return Err(PackageError::Size);
    }
    if Some(Sha256::digest(bytes).into()) != decode_hex::<32>(hash) {
        return Err(PackageError::Hash);
    }
    Ok(())
}

fn safe_filename(name: &str) -> bool {
    let base = name.split('.').next().unwrap_or_default();
    (1..=64).contains(&name.len())
        && name.split('.').all(|segment| {
            !segment.is_empty()
                && segment.bytes().all(|byte| {
                    byte.is_ascii_lowercase()
                        || byte.is_ascii_digit()
                        || matches!(byte, b'-' | b'_')
                })
        })
        && !matches!(base, "con" | "prn" | "aux" | "nul")
        && !["com", "lpt"].iter().any(|prefix| {
            base.strip_prefix(prefix).is_some_and(|suffix| {
                suffix.len() == 1 && suffix.bytes().all(|b| b.is_ascii_digit())
            })
        })
}

#[test]
fn flat_filenames_reject_ambiguous_windows_names() {
    assert!(safe_filename("fixture-worker.exe"));
    for name in [
        "../worker.exe",
        "/worker.exe",
        "c:/worker.exe",
        "c:\\worker.exe",
        "worker.exe:alternate",
        "worker.exe.",
        " worker.exe",
        "Worker.exe",
        "nul.txt",
        "com1.exe",
        "lpt9",
        "dir/worker.exe",
        "worker..exe",
    ] {
        assert!(!safe_filename(name), "accepted {name:?}");
    }
}
