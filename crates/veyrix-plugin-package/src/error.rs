use veyrix_plugin_signature::SignatureError;

#[derive(Debug, PartialEq, Eq)]
pub enum PackageError {
    ArchiveTooLarge,
    ArchiveInvalid,
    ManifestMissing,
    ManifestDuplicate,
    ManifestTooLarge,
    ManifestEncoding,
    ManifestSignature(SignatureError),
    Schema,
    UnsafePath,
    CaseCollision,
    EntryLimit,
    UnsupportedEntry,
    CompressionRatio,
    SizeLimit,
    FileSetMismatch,
    SizeMismatch,
    HashMismatch,
}

impl std::fmt::Display for PackageError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::ArchiveTooLarge => "plugin package exceeds the archive size limit",
            Self::ArchiveInvalid => "plugin package is not a valid ZIP archive",
            Self::ManifestMissing => "plugin package has no root manifest.json",
            Self::ManifestDuplicate => "plugin package has multiple root manifests",
            Self::ManifestTooLarge => "plugin manifest exceeds the size limit",
            Self::ManifestEncoding => "plugin manifest is not valid UTF-8 JSON",
            Self::ManifestSignature(_) => "plugin manifest signature is invalid",
            Self::Schema => "plugin manifest violates the schema",
            Self::UnsafePath => "plugin package contains an unsafe path",
            Self::CaseCollision => "plugin package contains case-insensitive duplicate paths",
            Self::EntryLimit => "plugin package contains too many entries",
            Self::UnsupportedEntry => "plugin package contains an unsupported entry type",
            Self::CompressionRatio => "plugin package exceeds the compression ratio limit",
            Self::SizeLimit => "plugin package exceeds an uncompressed size limit",
            Self::FileSetMismatch => "plugin manifest and archive file sets differ",
            Self::SizeMismatch => "plugin file size differs from the manifest",
            Self::HashMismatch => "plugin file hash differs from the manifest",
        })
    }
}

impl std::error::Error for PackageError {}
