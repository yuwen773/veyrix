use super::*;
use crate::manifest::unsigned_manifest;
use semver::Version;
use sha2::{Digest, Sha256};
use std::io::{Cursor, Write};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

fn file(path: &str, bytes: &[u8]) -> FileRecord {
    FileRecord {
        path: path.into(),
        bytes: bytes.len() as u64,
        sha256: hex(&Sha256::digest(bytes)),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn manifest(files: Vec<FileRecord>) -> Manifest {
    Manifest {
        schema_version: 1,
        id: "official.traffic-monitor".into(),
        version: Version::parse("1.2.3").unwrap(),
        publisher: Publisher {
            id: "official.veyrix".into(),
            name: "Veyrix".into(),
            key_id: "official-v1".into(),
        },
        compatibility: Compatibility {
            min_host: Version::parse("0.4.0").unwrap(),
            max_host_exclusive: Version::parse("0.5.0").unwrap(),
            min_protocol: 1,
            max_protocol: 1,
            platforms: vec![Platform {
                os: OperatingSystem::Windows,
                architecture: Architecture::X86_64,
            }],
        },
        entrypoints: Entrypoints {
            ui: "ui/index.html".into(),
            worker: Some("bin/worker.exe".into()),
            collector: Some("bin/collector.exe".into()),
        },
        runtime: Runtime {
            mode: RuntimeMode::Background,
            start_at_login: true,
            idle_timeout_seconds: None,
        },
        known_apps: vec![],
        permissions: vec![
            Permission::BackgroundRun,
            Permission::WindowsService,
            Permission::NetworkTrafficObserve,
        ],
        contributes: vec![Contribution {
            kind: ContributionKind::Navigation,
            id: "traffic".into(),
            label: "娴侀噺鐩戞帶".into(),
            page: "dashboard".into(),
        }],
        files,
        data: DataContract {
            format: 2,
            migrations: vec![DataMigration { from: 1, to: 2 }],
        },
    }
}

fn base_files() -> Vec<(&'static str, &'static [u8])> {
    vec![
        ("ui/index.html", b"<!doctype html>" as &[u8]),
        ("ui/assets/app.js", b"console.log('ok')" as &[u8]),
        ("bin/worker.exe", b"MZ worker" as &[u8]),
        ("bin/collector.exe", b"MZ collector" as &[u8]),
    ]
}

fn package(manifest: &Manifest, files: &[(&str, &[u8])], extras: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    writer.start_file(MANIFEST_PATH, options).unwrap();
    writer
        .write_all(&serde_json::to_vec(manifest).unwrap())
        .unwrap();
    for (path, bytes) in files.iter().chain(extras) {
        writer.start_file(*path, options).unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn verify_unsigned(bytes: &[u8]) -> Result<VerifiedPackage, PackageError> {
    VerifiedPackage::verify_with(bytes, |manifest_bytes, signature_bytes| {
        if signature_bytes.is_some() {
            return Err(PackageError::ManifestSignature(SignatureError::UnknownKey));
        }
        unsigned_manifest(manifest_bytes)
    })
}

fn valid_package() -> Vec<u8> {
    let files = base_files();
    let records = files
        .iter()
        .map(|(path, bytes)| file(path, bytes))
        .collect();
    package(&manifest(records), &files, &[])
}

#[test]
fn nested_ui_assets_and_binaries_round_trip() {
    let verified = verify_unsigned(&valid_package()).unwrap();
    assert_eq!(verified.manifest().id, "official.traffic-monitor");
    assert_eq!(
        verified.file("ui/index.html").unwrap().bytes,
        b"<!doctype html>"
    );
    assert_eq!(verified.file("bin/worker.exe").unwrap().bytes, b"MZ worker");
    assert_eq!(verified.files().count(), 4);
}

#[test]
fn unsafe_and_windows_special_paths_are_rejected() {
    for path in [
        "../ui/index.html",
        "ui\\index.html",
        "C:/ui/index.html",
        "ui/index.html:stream",
        "ui/nul.html",
        "ui/com1.exe",
    ] {
        let bytes = package(
            &manifest(
                base_files()
                    .iter()
                    .map(|(path, bytes)| file(path, bytes))
                    .collect(),
            ),
            &base_files(),
            &[(path, b"malicious")],
        );
        assert!(
            verify_unsigned(&bytes).is_err(),
            "accepted unsafe path {path:?}"
        );
    }
}

#[test]
fn extra_and_missing_files_do_not_match_the_manifest() {
    let files = base_files();
    let records = files.iter().map(|(p, b)| file(p, b)).collect();
    let with_extra = package(
        &manifest(records),
        &files,
        &[("ui/assets/extra.js", b"extra")],
    );
    assert_eq!(
        verify_unsigned(&with_extra).unwrap_err(),
        PackageError::FileSetMismatch
    );

    let records = files.iter().map(|(p, b)| file(p, b)).collect();
    let missing = package(&manifest(records), &files[..files.len() - 1], &[]);
    assert_eq!(
        verify_unsigned(&missing).unwrap_err(),
        PackageError::FileSetMismatch
    );
}

#[test]
fn case_collisions_are_rejected_in_manifest_and_archive() {
    let files = base_files();
    let mut records = files.iter().map(|(p, b)| file(p, b)).collect::<Vec<_>>();
    records.push(file("UI/INDEX.HTML", b"other"));
    let duplicate = package(&manifest(records), &files, &[("UI/INDEX.HTML", b"other")]);
    assert_eq!(
        verify_unsigned(&duplicate).unwrap_err(),
        PackageError::CaseCollision
    );

    let files = base_files();
    let records = files.iter().map(|(p, b)| file(p, b)).collect();
    let duplicate_entry = package(
        &manifest(records),
        &files,
        &[("UI/INDEX.HTML", b"<!doctype html>")],
    );
    assert_eq!(
        verify_unsigned(&duplicate_entry).unwrap_err(),
        PackageError::CaseCollision
    );
}

#[test]
fn signed_manifest_rejects_an_unknown_key() {
    let envelope = br#"{"key_id":"unknown","payload":"e30=","signature":"00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000"}"#;
    let keys = [TrustKey {
        id: "trusted",
        coordinates: [0; 64],
    }];
    assert_eq!(
        Manifest::open(envelope, &keys).unwrap_err(),
        PackageError::ManifestSignature(SignatureError::UnknownKey)
    );
}

#[test]
fn excessive_compression_ratio_is_rejected() {
    let large = vec![0u8; 2 * 1024 * 1024];
    let files = base_files()
        .into_iter()
        .chain([("ui/assets/zeros.bin", large.as_slice())])
        .collect::<Vec<_>>();
    let records = files.iter().map(|(p, b)| file(p, b)).collect();
    assert_eq!(
        verify_unsigned(&package(&manifest(records), &files, &[])).unwrap_err(),
        PackageError::CompressionRatio
    );
}

#[test]
fn size_and_hash_mismatches_are_rejected() {
    let files = base_files();
    let mut records = files.iter().map(|(p, b)| file(p, b)).collect::<Vec<_>>();
    records[0].bytes += 1;
    let wrong_size = package(&manifest(records), &files, &[]);
    assert_eq!(
        verify_unsigned(&wrong_size).unwrap_err(),
        PackageError::SizeMismatch
    );

    let mut records = files.iter().map(|(p, b)| file(p, b)).collect::<Vec<_>>();
    records[0].sha256 = "00".repeat(32);
    let wrong_hash = package(&manifest(records), &files, &[]);
    assert_eq!(
        verify_unsigned(&wrong_hash).unwrap_err(),
        PackageError::HashMismatch
    );
}

#[test]
fn entrypoint_and_executable_locations_are_restricted() {
    let files = base_files();
    let records = files.iter().map(|(p, b)| file(p, b)).collect();
    let mut invalid = manifest(records);
    invalid.entrypoints.ui = "index.html".into();
    assert_eq!(
        verify_unsigned(&package(&invalid, &files, &[])).unwrap_err(),
        PackageError::Schema
    );

    let files = base_files();
    let mut records = files.iter().map(|(p, b)| file(p, b)).collect::<Vec<_>>();
    records.push(file("assets/worker.exe", b"MZ"));
    assert_eq!(
        verify_unsigned(&package(&manifest(records), &files, &[])).unwrap_err(),
        PackageError::Schema
    );
}

#[test]
fn symlink_entries_are_rejected() {
    let files = base_files();
    let records = files.iter().map(|(p, b)| file(p, b)).collect();
    let regular = package(&manifest(records), &files, &[]);
    let mut source = ZipArchive::new(Cursor::new(regular)).unwrap();
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    for index in 0..source.len() {
        let mut entry = source.by_index(index).unwrap();
        let mode = if index == 1 { 0o120777 } else { 0o100644 };
        let options = SimpleFileOptions::default()
            .compression_method(entry.compression())
            .system(zip::System::Unix)
            .external_attributes(mode << 16);
        writer.start_file(entry.name().unwrap(), options).unwrap();
        std::io::copy(&mut entry, &mut writer).unwrap();
    }
    let bytes = writer.finish().unwrap().into_inner();
    assert_eq!(
        verify_unsigned(&bytes).unwrap_err(),
        PackageError::UnsupportedEntry
    );
}

#[test]
fn launcher_scope_accepts_only_the_foreground_and_supervised_profiles() {
    use crate::manifest::{Permission, valid_launch_scope};
    let id = "official.remote-dev-launcher";
    let apps = vec!["uu-remote".to_owned(), "t3-code".to_owned()];
    let foreground = [Permission::StoragePrivate, Permission::AppsLaunchKnown];
    let supervised = [
        Permission::StoragePrivate,
        Permission::AppsLaunchKnown,
        Permission::BackgroundRun,
    ];
    assert!(valid_launch_scope(id, &foreground, &apps));
    assert!(valid_launch_scope(id, &supervised, &apps));

    // Any extra permission, missing permission, duplicate, wrong app set or
    // different plugin id is rejected.
    assert!(!valid_launch_scope(
        id,
        &[
            Permission::StoragePrivate,
            Permission::AppsLaunchKnown,
            Permission::Notifications,
        ],
        &apps
    ));
    assert!(!valid_launch_scope(
        id,
        &[Permission::AppsLaunchKnown],
        &apps
    ));
    assert!(!valid_launch_scope(
        id,
        &[supervised[0], supervised[0], supervised[1]],
        &apps
    ));
    assert!(!valid_launch_scope(
        id,
        &foreground,
        &["uu-remote".to_owned()]
    ));
    assert!(!valid_launch_scope("official.other", &foreground, &apps));
    assert!(valid_launch_scope(
        "official.traffic-monitor",
        &[Permission::BackgroundRun],
        &[]
    ));
}
