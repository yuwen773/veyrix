//! Phase-1 market protocol experiment. No installation or network access.

#[path = "../src/market_lab/catalog.rs"]
mod catalog;
#[path = "../src/market_lab/package.rs"]
mod package;
#[path = "../src/market_lab/signature.rs"]
mod signature;

use catalog::{Architecture, CatalogError, Checkpoint, VerifiedCatalog};
use package::{Manifest, PackageError, verify_package};
use semver::Version;
use signature::{DocumentError, TrustKey, decode_hex};

const CATALOG: &[u8] = include_bytes!("market_spike/fixtures/catalog.signed.json");
const MANIFEST: &[u8] = include_bytes!("market_spike/fixtures/manifest.signed.json");
const PACKAGE: &[u8] = include_bytes!("market_spike/fixtures/fixture-worker.vpx");
const WORKER: &[u8] = b"Veyrix market fixture. This is not an executable.\n";
const ID: &str = "fixture-worker";
const ISSUED: u64 = 1_800_000_000;
const EXPIRES: u64 = ISSUED + 3600;

fn version(text: &str) -> Version {
    Version::parse(text).unwrap()
}

fn fixture_keys() -> [TrustKey<'static>; 1] {
    let coordinates = include_str!("market_spike/fixtures/public-key.hex").trim();
    [TrustKey {
        id: "local-fixture",
        coordinates: decode_hex(coordinates).unwrap(),
    }]
}

fn catalog() -> VerifiedCatalog {
    VerifiedCatalog::open(CATALOG, &fixture_keys(), None, ISSUED).unwrap()
}

fn select<'a>(
    catalog: &'a VerifiedCatalog,
    requested: &str,
    now: u64,
) -> Result<&'a catalog::Release, CatalogError> {
    catalog.select_for_install(
        ID,
        &version(requested),
        &version("0.4.0-rc.2"),
        1,
        Architecture::X86_64,
        now,
    )
}

#[test]
fn signed_catalog_and_manifest_bind_package_and_file_bytes() {
    let catalog = catalog();
    let release = select(&catalog, "0.2.0", ISSUED).unwrap();
    verify_package(PACKAGE, release).unwrap();
    let manifest = Manifest::open(MANIFEST, &fixture_keys(), ID, release).unwrap();
    #[cfg(feature = "market-lab")]
    assert_eq!(manifest.entrypoint(), "fixture-worker.exe");
    manifest
        .verify_files(&[("fixture-worker.exe", WORKER)])
        .unwrap();
    assert_eq!(
        Manifest::open(MANIFEST, &fixture_keys(), "different-id", release).unwrap_err(),
        PackageError::CatalogMismatch,
    );
    assert_eq!(
        Manifest::open(CATALOG, &fixture_keys(), ID, release).unwrap_err(),
        PackageError::Document(DocumentError::InvalidSignature),
    );

    let mut bad_package = PACKAGE.to_vec();
    bad_package[0] ^= 1;
    assert_eq!(
        verify_package(&bad_package, release),
        Err(PackageError::Hash)
    );
    assert_eq!(
        verify_package(&PACKAGE[1..], release),
        Err(PackageError::Size)
    );
    let mut bad_file = WORKER.to_vec();
    bad_file[0] ^= 1;
    assert_eq!(
        manifest.verify_files(&[("fixture-worker.exe", &bad_file)]),
        Err(PackageError::Hash)
    );
    assert_eq!(manifest.verify_files(&[]), Err(PackageError::Files));
    assert_eq!(
        manifest.verify_files(&[("fixture-worker.exe:stream", WORKER)]),
        Err(PackageError::UnsafeFilename),
    );
}

#[test]
fn invalid_catalog_signatures_and_untrusted_keys_fail_closed() {
    let mut envelope: serde_json::Value = serde_json::from_slice(CATALOG).unwrap();
    let payload = envelope["payload"].as_str().unwrap();
    envelope["payload"] = format!("{payload} ").into();
    let modified = serde_json::to_vec(&envelope).unwrap();
    assert_eq!(
        VerifiedCatalog::open(&modified, &fixture_keys(), None, ISSUED).unwrap_err(),
        CatalogError::Document(DocumentError::InvalidSignature),
    );
    assert_eq!(
        VerifiedCatalog::open(CATALOG, &[], None, ISSUED).unwrap_err(),
        CatalogError::Document(DocumentError::UnknownKey),
    );
    assert_eq!(
        VerifiedCatalog::open(&vec![b' '; (256 * 1024) + 1], &fixture_keys(), None, ISSUED)
            .unwrap_err(),
        CatalogError::Document(DocumentError::Size),
    );
}

#[test]
fn prior_checkpoint_rejects_replay_and_sequence_reuse() {
    let checkpoint = catalog().checkpoint;
    VerifiedCatalog::open(CATALOG, &fixture_keys(), Some(checkpoint), ISSUED).unwrap();
    let newer = Checkpoint {
        sequence: checkpoint.sequence + 1,
        ..checkpoint
    };
    assert_eq!(
        VerifiedCatalog::open(CATALOG, &fixture_keys(), Some(newer), ISSUED).unwrap_err(),
        CatalogError::Replay,
    );
    let mut conflicting = checkpoint;
    conflicting.digest[0] ^= 1;
    assert_eq!(
        VerifiedCatalog::open(CATALOG, &fixture_keys(), Some(conflicting), ISSUED).unwrap_err(),
        CatalogError::SequenceConflict,
    );
}

#[test]
fn signed_catalog_checks_listing_status_and_compatibility() {
    let catalog = catalog();
    #[cfg(feature = "market-lab")]
    {
        assert_eq!(catalog.plugins().len(), 1);
        assert!(catalog.is_expired(EXPIRES));
        assert!(catalog.is_blocked(ID, &version("0.1.5")));
        let offer = catalog.plugins()[0]
            .preferred_offer(&version("0.4.0-rc.2"), 1, Architecture::X86_64)
            .unwrap();
        assert_eq!(offer.version, version("0.2.0"));
    }
    assert_eq!(
        select(&catalog, "0.0.1", ISSUED).unwrap_err(),
        CatalogError::BelowMinimum
    );
    assert_eq!(
        select(&catalog, "0.1.0", ISSUED).unwrap_err(),
        CatalogError::Unavailable
    );
    assert_eq!(
        select(&catalog, "0.1.5", ISSUED).unwrap_err(),
        CatalogError::Disabled
    );
    assert_eq!(
        select(&catalog, "0.3.0", ISSUED).unwrap_err(),
        CatalogError::Disabled
    );
    assert_eq!(
        select(&catalog, "0.2.0", EXPIRES).unwrap_err(),
        CatalogError::Expired
    );
    assert_eq!(
        VerifiedCatalog::open(CATALOG, &fixture_keys(), None, ISSUED - 1).unwrap_err(),
        CatalogError::Future,
    );
    for (host, protocol, arch) in [
        ("0.4.0-rc.1", 1, Architecture::X86_64),
        ("0.5.0", 1, Architecture::X86_64),
        ("0.4.0", 2, Architecture::X86_64),
        ("0.4.0", 1, Architecture::Aarch64),
    ] {
        assert_eq!(
            catalog
                .select_for_install(
                    ID,
                    &version("0.2.0"),
                    &version(host),
                    protocol,
                    arch,
                    ISSUED
                )
                .unwrap_err(),
            CatalogError::Incompatible,
        );
    }
}
