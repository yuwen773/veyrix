#![cfg(windows)]

use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use semver::Version;
use sha2::{Digest, Sha256};
use std::{
    ffi::c_void,
    io::{Cursor, Write},
    ptr::null_mut,
};
use veyrix_plugin_package::{
    Compatibility, Contribution, ContributionKind, DataContract, Entrypoints, FileRecord,
    Permission, Publisher, Runtime, RuntimeMode,
};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_ECCPUBLIC_BLOB, BCRYPT_ECDSA_P256_ALGORITHM, BCRYPT_ECDSA_PUBLIC_P256_MAGIC,
    BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS, BCryptCloseAlgorithmProvider, BCryptDestroyKey,
    BCryptExportKey, BCryptFinalizeKeyPair, BCryptGenerateKeyPair, BCryptOpenAlgorithmProvider,
    BCryptSignHash,
};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

struct TestSigner {
    algorithm: *mut c_void,
    key: *mut c_void,
    key_id: String,
    coordinates: [u8; 64],
}

impl TestSigner {
    fn new(key_id: &str) -> Self {
        let mut algorithm = null_mut();
        let mut key = null_mut();
        unsafe {
            status(
                BCryptOpenAlgorithmProvider(
                    &mut algorithm,
                    BCRYPT_ECDSA_P256_ALGORITHM,
                    std::ptr::null(),
                    0 as BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS,
                ),
                "open algorithm",
            );
            status(
                BCryptGenerateKeyPair(algorithm, &mut key, 256, 0),
                "generate key",
            );
            status(BCryptFinalizeKeyPair(key, 0), "finalize key");
        }
        let mut size = 0;
        unsafe {
            status(
                BCryptExportKey(
                    key,
                    null_mut(),
                    BCRYPT_ECCPUBLIC_BLOB,
                    null_mut(),
                    0,
                    &mut size,
                    0,
                ),
                "size public key",
            );
        }
        let mut public = vec![0u8; size as usize];
        unsafe {
            status(
                BCryptExportKey(
                    key,
                    null_mut(),
                    BCRYPT_ECCPUBLIC_BLOB,
                    public.as_mut_ptr(),
                    public.len() as u32,
                    &mut size,
                    0,
                ),
                "export public key",
            );
        }
        assert_eq!(public.len(), 72);
        let magic = u32::from_le_bytes(public[..4].try_into().unwrap());
        let key_bytes = u32::from_le_bytes(public[4..8].try_into().unwrap());
        assert_eq!(magic, BCRYPT_ECDSA_PUBLIC_P256_MAGIC);
        assert_eq!(key_bytes, 32);
        let mut coordinates = [0u8; 64];
        coordinates.copy_from_slice(&public[8..]);
        Self {
            algorithm,
            key,
            key_id: key_id.into(),
            coordinates,
        }
    }

    fn trust_key(&self) -> TrustKey<'_> {
        TrustKey {
            id: &self.key_id,
            coordinates: self.coordinates,
        }
    }

    fn envelope(&self, payload: &[u8]) -> Vec<u8> {
        let payload = STANDARD.encode(payload);
        let mut hash = Sha256::new();
        hash.update(b"veyrix-plugin/manifest/v1\0");
        hash.update(self.key_id.as_bytes());
        hash.update([0]);
        hash.update(payload.as_bytes());
        let digest: [u8; 32] = hash.finalize().into();
        let mut size = 0;
        unsafe {
            status(
                BCryptSignHash(
                    self.key,
                    std::ptr::null(),
                    digest.as_ptr(),
                    digest.len() as u32,
                    null_mut(),
                    0,
                    &mut size,
                    0,
                ),
                "size signature",
            );
        }
        let mut signature = vec![0u8; size as usize];
        unsafe {
            status(
                BCryptSignHash(
                    self.key,
                    std::ptr::null(),
                    digest.as_ptr(),
                    digest.len() as u32,
                    signature.as_mut_ptr(),
                    signature.len() as u32,
                    &mut size,
                    0,
                ),
                "sign manifest",
            );
        }
        serde_json::to_vec(&serde_json::json!({
            "key_id": self.key_id,
            "payload": payload,
            "signature": hex(&signature),
        }))
        .unwrap()
    }
}

impl Drop for TestSigner {
    fn drop(&mut self) {
        unsafe {
            if !self.key.is_null() {
                BCryptDestroyKey(self.key);
            }
            if !self.algorithm.is_null() {
                BCryptCloseAlgorithmProvider(self.algorithm, 0);
            }
        }
    }
}

fn status(value: i32, operation: &str) {
    assert!(value >= 0, "{operation} failed with NTSTATUS {value:#x}");
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn digest(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn manifest(version: &str) -> Manifest {
    Manifest {
        schema_version: 1,
        id: "official.traffic-monitor".into(),
        version: Version::parse(version).unwrap(),
        publisher: Publisher {
            id: "official.veyrix".into(),
            name: "Veyrix".into(),
            key_id: "installer-test-key".into(),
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
        files: Vec::new(),
        data: DataContract {
            format: 1,
            migrations: Vec::new(),
        },
    }
}

fn package(version: &str, signer: &TestSigner) -> Vec<u8> {
    package_with_manifest(&mut manifest(version), signer)
}

fn package_with_split_signature(version: &str, signer: &TestSigner) -> Vec<u8> {
    let mut manifest = manifest(version);
    let files = [
        (
            "ui/index.html",
            format!("<!doctype html><title>Traffic {version}</title>").into_bytes(),
        ),
        ("ui/assets/app.js", b"window.plugin = true;".to_vec()),
        ("bin/worker.exe", b"MZ signed worker".to_vec()),
        ("bin/collector.exe", b"MZ signed collector".to_vec()),
    ];
    manifest.publisher.key_id = signer.key_id.clone();
    manifest.files = files
        .iter()
        .map(|(path, bytes)| FileRecord {
            path: (*path).into(),
            bytes: bytes.len() as u64,
            sha256: digest(bytes),
        })
        .collect();
    let payload = serde_json::to_vec(&manifest).unwrap();
    let signature = signer.envelope(&payload);

    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    writer.start_file("manifest.json", options).unwrap();
    writer.write_all(&payload).unwrap();
    writer.start_file("manifest.sig", options).unwrap();
    writer.write_all(&signature).unwrap();
    for (path, bytes) in files {
        writer.start_file(path, options).unwrap();
        writer.write_all(&bytes).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn package_with_manifest(manifest: &mut Manifest, signer: &TestSigner) -> Vec<u8> {
    let files = [
        (
            "ui/index.html",
            format!("<!doctype html><title>Traffic {}</title>", manifest.version).into_bytes(),
        ),
        ("ui/assets/app.js", b"window.plugin = true;".to_vec()),
        ("bin/worker.exe", b"MZ signed worker".to_vec()),
        ("bin/collector.exe", b"MZ signed collector".to_vec()),
    ];
    manifest.publisher.key_id = signer.key_id.clone();
    manifest.files = files
        .iter()
        .map(|(path, bytes)| FileRecord {
            path: (*path).into(),
            bytes: bytes.len() as u64,
            sha256: digest(bytes),
        })
        .collect();
    let payload = serde_json::to_vec(manifest).unwrap();
    let signed_manifest = signer.envelope(&payload);

    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    writer.start_file("manifest.json", options).unwrap();
    writer.write_all(&signed_manifest).unwrap();
    for (path, bytes) in files {
        writer.start_file(path, options).unwrap();
        writer.write_all(&bytes).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn temp_root() -> PathBuf {
    std::env::temp_dir().join(format!(
        "veyrix-plugin-installer-{}-{}",
        std::process::id(),
        unique_nonce()
    ))
}

fn new_manager(root: &Path) -> PluginManager {
    new_manager_with_version(root, "0.4.0")
}

fn new_manager_with_version(root: &Path, version: &str) -> PluginManager {
    PluginManager::new(root, host_with_version(version)).unwrap()
}

fn new_manager_result(root: &Path) -> Result<PluginManager, InstallerError> {
    PluginManager::new(root, host())
}

fn host() -> HostContext {
    host_with_version("0.4.0")
}

fn host_with_version(version: &str) -> HostContext {
    host_with_compatibility(version, 1, Architecture::X86_64)
}

fn host_with_compatibility(
    version: &str,
    protocol: u16,
    architecture: Architecture,
) -> HostContext {
    HostContext {
        version: Version::parse(version).unwrap(),
        protocol,
        architecture,
    }
}

fn write_pending_install(
    manager: &PluginManager,
    root: &Path,
    with_staging: bool,
    with_destination: bool,
) {
    let transaction_id = transaction_id();
    if with_staging {
        let staging = root
            .join(STAGING_DIRECTORY)
            .join(&transaction_id)
            .join("ui");
        fs::create_dir_all(&staging).unwrap();
        fs::write(staging.join("index.html"), b"staged").unwrap();
    }
    if with_destination {
        let destination = root
            .join("official.traffic-monitor")
            .join(VERSIONS_DIRECTORY)
            .join("2.0.0")
            .join("ui");
        fs::create_dir_all(&destination).unwrap();
        fs::write(destination.join("index.html"), b"renamed").unwrap();
    }
    manager
        .write_journal(&TransactionJournal {
            schema: TRANSACTION_SCHEMA,
            transaction_id,
            action: TransactionAction::Install,
            plugin_id: "official.traffic-monitor".into(),
            version: Some(Version::parse("2.0.0").unwrap()),
            destination_existed: false,
            delete_data: false,
        })
        .unwrap();
}

fn transaction_count(root: &Path) -> usize {
    fs::read_dir(root.join(TRANSACTIONS_DIRECTORY))
        .unwrap()
        .count()
}

#[test]
fn signed_package_installs_into_the_user_layout_and_round_trips_when_toggled() {
    let root = temp_root();
    let signer = TestSigner::new("installer-test-key");
    let manager = new_manager(&root);
    let bytes = package("1.0.0", &signer);

    let outcome = manager
        .install_bytes(&bytes, &[signer.trust_key()], true)
        .unwrap();
    assert_eq!(outcome.previous_version, None);
    assert_eq!(outcome.plugin.version, Version::parse("1.0.0").unwrap());

    let installed = manager.get("official.traffic-monitor").unwrap();
    assert!(installed.enabled);
    assert_eq!(
        installed.program_directory,
        root.join("official.traffic-monitor")
            .join("versions")
            .join("1.0.0")
    );
    assert!(installed.ui_entry.is_file());
    assert!(installed.worker.unwrap().is_file());
    assert!(installed.collector.unwrap().is_file());
    assert!(installed.data_directory.is_dir());
    assert!(installed.config_directory.is_dir());

    let paused = manager
        .set_enabled("official.traffic-monitor", false)
        .unwrap();
    assert!(!paused.enabled);
    assert!(paused.paused_at_unix_ms.is_some());
    assert!(
        manager
            .set_enabled("official.traffic-monitor", true)
            .unwrap()
            .enabled
    );
    assert_eq!(manager.list().unwrap().len(), 1);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn preflight_uses_exact_semver_prerelease_compatibility() {
    let signer = TestSigner::new("installer-test-key");
    let mut prerelease = manifest("1.0.0");
    prerelease.compatibility.min_host = Version::parse("0.4.0-rc.2").unwrap();
    let bytes = package_with_manifest(&mut prerelease, &signer);

    let accepted_root = temp_root();
    let accepted = new_manager_with_version(&accepted_root, "0.4.0-rc.2")
        .preflight_bytes(&bytes, &[signer.trust_key()])
        .unwrap();
    assert_eq!(accepted.id, "official.traffic-monitor");
    assert_eq!(accepted.version, Version::parse("1.0.0").unwrap());
    fs::remove_dir_all(accepted_root).unwrap();

    let rejected_root = temp_root();
    assert!(matches!(
        new_manager_with_version(&rejected_root, "0.4.0-rc.1")
            .preflight_bytes(&bytes, &[signer.trust_key()]),
        Err(InstallerError::Incompatible(_))
    ));
    fs::remove_dir_all(rejected_root).unwrap();

    let stable_root = temp_root();
    let mut stable = manifest("1.0.0");
    stable.compatibility.min_host = Version::parse("0.4.0").unwrap();
    let stable_bytes = package_with_manifest(&mut stable, &signer);
    assert!(
        new_manager_with_version(&stable_root, "0.4.0")
            .preflight_bytes(&stable_bytes, &[signer.trust_key()])
            .is_ok()
    );
    fs::remove_dir_all(stable_root).unwrap();
}

#[test]
fn preflight_reports_current_state_without_installing_or_writing_runtime_state() {
    let root = temp_root();
    let signer = TestSigner::new("installer-test-key");
    let manager = new_manager(&root);
    manager
        .install_bytes(&package("1.0.0", &signer), &[signer.trust_key()], true)
        .unwrap();

    let preflight = manager
        .preflight_bytes(&package("2.0.0", &signer), &[signer.trust_key()])
        .unwrap();
    assert_eq!(
        preflight.active_version,
        Some(Version::parse("1.0.0").unwrap())
    );
    assert_eq!(preflight.previous_version, None);
    assert_eq!(preflight.enabled, Some(true));
    assert!(
        !root
            .join("official.traffic-monitor/versions/2.0.0")
            .exists()
    );
    assert_eq!(
        manager.get("official.traffic-monitor").unwrap().version,
        Version::parse("1.0.0").unwrap()
    );
    assert!(matches!(
        manager.preflight_bytes(&package("1.0.0", &signer), &[signer.trust_key()]),
        Err(InstallerError::VersionConflict)
    ));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn damaged_plugin_state_does_not_hide_healthy_plugins() {
    let root = temp_root();
    let signer = TestSigner::new("installer-test-key");
    let manager = new_manager(&root);
    manager
        .install_bytes(&package("1.0.0", &signer), &[signer.trust_key()], true)
        .unwrap();

    let damaged = root.join("acme.damaged");
    fs::create_dir_all(&damaged).unwrap();
    fs::write(damaged.join(STATE_FILE), b"{not-json").unwrap();

    let listing = manager.list_with_errors().unwrap();
    assert_eq!(listing.plugins.len(), 1);
    assert_eq!(listing.plugins[0].id, "official.traffic-monitor");
    assert_eq!(listing.errors.len(), 1);
    assert_eq!(listing.errors[0].plugin_id.as_deref(), Some("acme.damaged"));
    assert!(matches!(&listing.errors[0].error, InstallerError::Json(_)));
    assert_eq!(manager.list().unwrap().len(), 1);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn rollback_preflight_distinguishes_missing_corrupt_and_ready_state() {
    let root = temp_root();
    let signer = TestSigner::new("installer-test-key");
    let manager = new_manager(&root);
    manager
        .install_bytes(&package("1.0.0", &signer), &[signer.trust_key()], true)
        .unwrap();
    assert!(matches!(
        manager.rollback_preflight("official.traffic-monitor"),
        Err(InstallerError::NotFound)
    ));

    manager
        .install_bytes(&package("2.0.0", &signer), &[signer.trust_key()], true)
        .unwrap();
    let ready = manager
        .rollback_preflight("official.traffic-monitor")
        .unwrap();
    assert_eq!(ready.current_version, Version::parse("2.0.0").unwrap());
    assert_eq!(ready.target_version, Version::parse("1.0.0").unwrap());
    assert!(ready.enabled);

    let previous_ui = root.join("official.traffic-monitor/versions/1.0.0/ui/index.html");
    fs::remove_file(&previous_ui).unwrap();
    fs::create_dir(&previous_ui).unwrap();
    assert!(matches!(
        manager.rollback_preflight("official.traffic-monitor"),
        Err(InstallerError::InvalidState(_))
    ));

    fs::write(
        root.join("official.traffic-monitor/state.json"),
        b"{not-json",
    )
    .unwrap();
    assert!(matches!(
        manager.rollback_preflight("official.traffic-monitor"),
        Err(InstallerError::Json(_))
    ));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn installed_manifests_are_revalidated_after_a_host_upgrade() {
    let root = temp_root();
    let signer = TestSigner::new("installer-test-key");
    let manager = new_manager(&root);
    manager
        .install_bytes(&package("1.0.0", &signer), &[signer.trust_key()], true)
        .unwrap();
    manager
        .install_bytes(&package("2.0.0", &signer), &[signer.trust_key()], true)
        .unwrap();

    let upgraded = PluginManager::new(&root, host_with_version("0.5.0")).unwrap();
    let listed = upgraded.list().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(
        listed[0].compatibility_restriction,
        Some("plugin_host_too_new")
    );
    assert_eq!(
        upgraded
            .get("official.traffic-monitor")
            .unwrap()
            .compatibility_restriction,
        Some("plugin_host_too_new")
    );
    assert!(matches!(
        upgraded.set_enabled("official.traffic-monitor", true),
        Err(InstallerError::Incompatible(_))
    ));
    assert!(matches!(
        upgraded.rollback_preflight("official.traffic-monitor"),
        Err(InstallerError::Incompatible(_))
    ));
    assert!(matches!(
        upgraded.rollback("official.traffic-monitor"),
        Err(InstallerError::Incompatible(_))
    ));
    assert_eq!(
        upgraded.get("official.traffic-monitor").unwrap().version,
        Version::parse("2.0.0").unwrap()
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn rollback_rejects_an_incompatible_target_even_when_the_current_version_is_compatible() {
    let root = temp_root();
    let signer = TestSigner::new("installer-test-key");
    let manager = new_manager(&root);
    manager
        .install_bytes(&package("1.0.0", &signer), &[signer.trust_key()], true)
        .unwrap();

    let upgraded = PluginManager::new(&root, host_with_version("0.5.0")).unwrap();
    let mut current_manifest = manifest("2.0.0");
    current_manifest.compatibility.min_host = Version::parse("0.5.0").unwrap();
    current_manifest.compatibility.max_host_exclusive = Version::parse("0.6.0").unwrap();
    upgraded
        .install_bytes(
            &package_with_manifest(&mut current_manifest, &signer),
            &[signer.trust_key()],
            true,
        )
        .unwrap();

    let current = upgraded.get("official.traffic-monitor").unwrap();
    assert_eq!(current.version, Version::parse("2.0.0").unwrap());
    assert_eq!(current.compatibility_restriction, None);
    assert!(matches!(
        upgraded.rollback_preflight("official.traffic-monitor"),
        Err(InstallerError::Incompatible(_))
    ));
    assert!(matches!(
        upgraded.rollback("official.traffic-monitor"),
        Err(InstallerError::Incompatible(_))
    ));
    assert_eq!(
        upgraded.get("official.traffic-monitor").unwrap().version,
        Version::parse("2.0.0").unwrap()
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn installed_compatibility_revalidation_covers_protocol_and_architecture() {
    let root = temp_root();
    let signer = TestSigner::new("installer-test-key");
    let manager = new_manager(&root);
    manager
        .install_bytes(&package("1.0.0", &signer), &[signer.trust_key()], true)
        .unwrap();

    let minimum = PluginManager::new(&root, host_with_version("0.3.0")).unwrap();
    assert_eq!(
        minimum
            .get("official.traffic-monitor")
            .unwrap()
            .compatibility_restriction,
        Some("plugin_host_too_old")
    );
    let protocol = PluginManager::new(
        &root,
        host_with_compatibility("0.4.0", 2, Architecture::X86_64),
    )
    .unwrap();
    assert_eq!(
        protocol
            .get("official.traffic-monitor")
            .unwrap()
            .compatibility_restriction,
        Some("plugin_protocol_incompatible")
    );
    let architecture = PluginManager::new(
        &root,
        host_with_compatibility("0.4.0", 1, Architecture::Aarch64),
    )
    .unwrap();
    assert_eq!(
        architecture
            .get("official.traffic-monitor")
            .unwrap()
            .compatibility_restriction,
        Some("plugin_platform_incompatible")
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn split_manifest_signature_is_verified_and_installable() {
    let root = temp_root();
    let manager = PluginManager::new(&root, host()).unwrap();
    let signer = TestSigner::new("split-signature-key");
    let installed = manager
        .install_bytes(
            &package_with_split_signature("1.0.0", &signer),
            &[signer.trust_key()],
            true,
        )
        .unwrap()
        .plugin;

    assert_eq!(installed.id, "official.traffic-monitor");
    assert_eq!(installed.version, Version::parse("1.0.0").unwrap());
    assert!(installed.enabled);
    assert!(
        manager
            .get("official.traffic-monitor")
            .unwrap()
            .ui_entry
            .is_file()
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_failed_update_keeps_the_previous_version_active() {
    let root = temp_root();
    let signer = TestSigner::new("installer-test-key");
    let manager = new_manager(&root);
    manager
        .install_bytes(&package("1.0.0", &signer), &[signer.trust_key()], true)
        .unwrap();
    let failure = manager.install_bytes_with_hook(
        &package("2.0.0", &signer),
        &[signer.trust_key()],
        true,
        |phase| {
            if phase == InstallPhase::VersionRenamed {
                Err(InstallerError::Conflict)
            } else {
                Ok(())
            }
        },
    );

    assert!(failure.is_err());
    assert_eq!(
        manager.get("official.traffic-monitor").unwrap().version,
        Version::parse("1.0.0").unwrap()
    );
    assert!(
        !root
            .join("official.traffic-monitor/versions/2.0.0")
            .exists()
    );
    let pending = fs::read_dir(root.join(TRANSACTIONS_DIRECTORY))
        .unwrap()
        .count();
    assert_eq!(pending, 0);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn successful_updates_switch_state_and_keep_the_previous_program_for_rollback() {
    let root = temp_root();
    let signer = TestSigner::new("installer-test-key");
    let manager = new_manager(&root);
    manager
        .install_bytes(&package("1.0.0", &signer), &[signer.trust_key()], true)
        .unwrap();
    let outcome = manager
        .install_bytes(&package("2.0.0", &signer), &[signer.trust_key()], true)
        .unwrap();

    assert_eq!(
        outcome.previous_version,
        Some(Version::parse("1.0.0").unwrap())
    );
    assert_eq!(
        manager.get("official.traffic-monitor").unwrap().version,
        Version::parse("2.0.0").unwrap()
    );
    assert!(
        root.join("official.traffic-monitor/versions/1.0.0")
            .is_dir()
    );

    let rolled_back = manager.rollback("official.traffic-monitor").unwrap();
    assert_eq!(rolled_back.version, Version::parse("1.0.0").unwrap());
    assert!(
        !root
            .join("official.traffic-monitor/versions/2.0.0")
            .exists()
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn update_recovery_before_rename_removes_only_staging_and_keeps_previous_version() {
    let root = temp_root();
    let signer = TestSigner::new("installer-test-key");
    let manager = new_manager(&root);
    manager
        .install_bytes(&package("1.0.0", &signer), &[signer.trust_key()], true)
        .unwrap();
    write_pending_install(&manager, &root, true, false);
    drop(manager);

    let recovered = new_manager(&root);
    assert_eq!(
        recovered.get("official.traffic-monitor").unwrap().version,
        Version::parse("1.0.0").unwrap()
    );
    assert_eq!(transaction_count(&root), 0);
    assert_eq!(
        fs::read_dir(root.join(STAGING_DIRECTORY)).unwrap().count(),
        0
    );
    assert!(
        root.join("official.traffic-monitor/versions/1.0.0")
            .is_dir()
    );
    assert!(
        !root
            .join("official.traffic-monitor/versions/2.0.0")
            .exists()
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn update_recovery_after_rename_before_state_removes_new_version_and_keeps_previous() {
    let root = temp_root();
    let signer = TestSigner::new("installer-test-key");
    let manager = new_manager(&root);
    manager
        .install_bytes(&package("1.0.0", &signer), &[signer.trust_key()], true)
        .unwrap();
    write_pending_install(&manager, &root, false, true);
    drop(manager);

    let recovered = new_manager(&root);
    assert_eq!(
        recovered.get("official.traffic-monitor").unwrap().version,
        Version::parse("1.0.0").unwrap()
    );
    assert_eq!(transaction_count(&root), 0);
    assert!(
        root.join("official.traffic-monitor/versions/1.0.0")
            .is_dir()
    );
    assert!(
        !root
            .join("official.traffic-monitor/versions/2.0.0")
            .exists()
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn update_recovery_after_state_commit_keeps_new_and_previous_versions_rollbackable() {
    let root = temp_root();
    let signer = TestSigner::new("installer-test-key");
    let manager = new_manager(&root);
    manager
        .install_bytes(&package("1.0.0", &signer), &[signer.trust_key()], true)
        .unwrap();
    let failed = manager.install_bytes_with_hook(
        &package("2.0.0", &signer),
        &[signer.trust_key()],
        true,
        |phase| {
            if phase == InstallPhase::StateCommitted {
                Err(InstallerError::Conflict)
            } else {
                Ok(())
            }
        },
    );
    assert!(failed.is_err());
    assert_eq!(transaction_count(&root), 1);
    drop(manager);

    let recovered = new_manager(&root);
    assert_eq!(
        recovered.get("official.traffic-monitor").unwrap().version,
        Version::parse("2.0.0").unwrap()
    );
    assert_eq!(transaction_count(&root), 0);
    assert!(
        root.join("official.traffic-monitor/versions/1.0.0")
            .is_dir()
    );
    assert!(
        root.join("official.traffic-monitor/versions/2.0.0")
            .is_dir()
    );
    assert_eq!(
        recovered
            .rollback_preflight("official.traffic-monitor")
            .unwrap()
            .target_version,
        Version::parse("1.0.0").unwrap()
    );
    assert_eq!(
        recovered
            .rollback("official.traffic-monitor")
            .unwrap()
            .version,
        Version::parse("1.0.0").unwrap()
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn ambiguous_install_recovery_preserves_files_when_active_state_is_corrupt() {
    let root = temp_root();
    let signer = TestSigner::new("installer-test-key");
    let manager = new_manager(&root);
    manager
        .install_bytes(&package("1.0.0", &signer), &[signer.trust_key()], true)
        .unwrap();
    write_pending_install(&manager, &root, false, true);
    fs::write(
        root.join("official.traffic-monitor/state.json"),
        b"{not-json",
    )
    .unwrap();
    drop(manager);

    assert!(matches!(
        new_manager_result(&root),
        Err(InstallerError::Json(_))
    ));
    assert!(
        root.join("official.traffic-monitor/versions/1.0.0")
            .is_dir()
    );
    assert!(
        root.join("official.traffic-monitor/versions/2.0.0")
            .is_dir()
    );
    assert_eq!(transaction_count(&root), 1);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn uninstall_recovery_converges_from_every_pre_journal_cleanup_boundary() {
    for phase in [
        UninstallPhase::StateBefore,
        UninstallPhase::StateAfter,
        UninstallPhase::VersionsBefore,
        UninstallPhase::VersionsAfter,
        UninstallPhase::DataBefore,
        UninstallPhase::DataAfter,
        UninstallPhase::ConfigBefore,
        UninstallPhase::ConfigAfter,
        UninstallPhase::JournalBefore,
    ] {
        let root = temp_root();
        let signer = TestSigner::new("installer-test-key");
        let manager = new_manager(&root);
        manager
            .install_bytes(&package("1.0.0", &signer), &[signer.trust_key()], true)
            .unwrap();
        let data = root.join("official.traffic-monitor/data/retained.bin");
        let config = root.join("official.traffic-monitor/config/retained.bin");
        fs::write(&data, b"data").unwrap();
        fs::write(&config, b"config").unwrap();

        let interrupted =
            manager.uninstall_with_hook("official.traffic-monitor", true, |current| {
                if current == phase {
                    Err(InstallerError::Conflict)
                } else {
                    Ok(())
                }
            });
        assert!(interrupted.is_err(), "phase {phase:?}");
        assert_eq!(transaction_count(&root), 1, "phase {phase:?}");
        drop(manager);

        let recovered = new_manager(&root);
        assert!(matches!(
            recovered.get("official.traffic-monitor"),
            Err(InstallerError::NotFound)
        ));
        assert_eq!(transaction_count(&root), 0, "phase {phase:?}");
        assert!(
            !root.join("official.traffic-monitor/versions").exists(),
            "phase {phase:?}"
        );
        assert!(!data.exists(), "phase {phase:?}");
        assert!(!config.exists(), "phase {phase:?}");
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn missing_plugin_has_a_stable_not_found_error() {
    let root = temp_root();
    let manager = new_manager(&root);

    assert!(matches!(
        manager.get("official.traffic-monitor"),
        Err(InstallerError::NotFound)
    ));
}

#[test]
fn interrupted_uninstall_without_data_deletion_retains_user_data_after_recovery() {
    let root = temp_root();
    let signer = TestSigner::new("installer-test-key");
    let manager = new_manager(&root);
    manager
        .install_bytes(&package("1.0.0", &signer), &[signer.trust_key()], true)
        .unwrap();
    let data = root.join("official.traffic-monitor/data/retained.bin");
    let config = root.join("official.traffic-monitor/config/retained.bin");
    fs::write(&data, b"data").unwrap();
    fs::write(&config, b"config").unwrap();
    assert!(
        manager
            .uninstall_with_hook("official.traffic-monitor", false, |phase| {
                if phase == UninstallPhase::VersionsBefore {
                    Err(InstallerError::Conflict)
                } else {
                    Ok(())
                }
            },)
            .is_err()
    );
    drop(manager);

    let recovered = new_manager(&root);
    assert!(matches!(
        recovered.get("official.traffic-monitor"),
        Err(InstallerError::NotFound)
    ));
    assert_eq!(transaction_count(&root), 0);
    assert!(data.is_file());
    assert!(config.is_file());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn uninstall_preserves_or_deletes_plugin_data_as_requested() {
    let root = temp_root();
    let signer = TestSigner::new("installer-test-key");
    let manager = new_manager(&root);
    let bytes = package("1.0.0", &signer);

    manager
        .install_bytes(&bytes, &[signer.trust_key()], true)
        .unwrap();
    let data = root.join("official.traffic-monitor/data/history.sqlite3");
    fs::write(&data, b"retained").unwrap();
    manager
        .uninstall("official.traffic-monitor", false)
        .unwrap();
    assert!(data.is_file());
    assert!(matches!(
        manager.get("official.traffic-monitor"),
        Err(InstallerError::NotFound)
    ));

    manager
        .install_bytes(&bytes, &[signer.trust_key()], true)
        .unwrap();
    assert!(data.is_file());
    manager.uninstall("official.traffic-monitor", true).unwrap();
    assert!(!data.exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn invalid_signature_and_incompatible_host_leave_no_installed_state() {
    let root = temp_root();
    let signer = TestSigner::new("installer-test-key");
    let other = TestSigner::new("installer-test-key");
    let manager = new_manager(&root);
    assert!(matches!(
        manager.install_bytes(&package("1.0.0", &signer), &[other.trust_key()], true),
        Err(InstallerError::Package(_))
    ));
    assert!(manager.list().unwrap().is_empty());

    let mut incompatible = manifest("1.0.0");
    incompatible.compatibility.min_host = Version::parse("0.5.0").unwrap();
    incompatible.compatibility.max_host_exclusive = Version::parse("0.6.0").unwrap();
    let bytes = package_with_manifest(&mut incompatible, &signer);
    assert!(matches!(
        manager.install_bytes(&bytes, &[signer.trust_key()], true),
        Err(InstallerError::Incompatible(_))
    ));
    assert!(manager.list().unwrap().is_empty());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn package_path_install_requires_vxp_and_persists_no_transaction_on_success() {
    let root = temp_root();
    let signer = TestSigner::new("installer-test-key");
    let manager = new_manager(&root);
    let source = temp_root().with_extension("vxp");
    fs::write(&source, package("1.0.0", &signer)).unwrap();

    manager
        .install_package(&source, &[signer.trust_key()], true)
        .unwrap();
    assert_eq!(manager.list().unwrap().len(), 1);
    assert_eq!(
        fs::read_dir(root.join(TRANSACTIONS_DIRECTORY))
            .unwrap()
            .count(),
        0
    );

    let wrong_extension = source.with_extension("zip");
    fs::rename(&source, &wrong_extension).unwrap();
    assert!(matches!(
        manager.install_package(&wrong_extension, &[signer.trust_key()], true),
        Err(InstallerError::InvalidRoot(_))
    ));
    fs::remove_file(wrong_extension).unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_committed_transaction_journal_is_cleared_without_removing_the_new_version() {
    let root = temp_root();
    let signer = TestSigner::new("installer-test-key");
    let manager = new_manager(&root);
    let error = manager.install_bytes_with_hook(
        &package("1.0.0", &signer),
        &[signer.trust_key()],
        true,
        |phase| {
            if phase == InstallPhase::StateCommitted {
                Err(InstallerError::Conflict)
            } else {
                Ok(())
            }
        },
    );
    assert!(error.is_err());

    let recovered = new_manager(&root);
    assert_eq!(
        recovered.get("official.traffic-monitor").unwrap().version,
        Version::parse("1.0.0").unwrap()
    );
    assert!(
        root.join("official.traffic-monitor/versions/1.0.0")
            .is_dir()
    );
    assert_eq!(
        fs::read_dir(root.join(TRANSACTIONS_DIRECTORY))
            .unwrap()
            .count(),
        0
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn state_acl_grants_only_the_current_user_and_system() {
    assert_eq!(
        veyrix_fs::private_acl_sddl("S-1-5-21-1-2-3-1001"),
        "D:P(A;OICI;FA;;;S-1-5-21-1-2-3-1001)(A;OICI;FA;;;SY)"
    );
}

fn launcher_manifest(version: &str, background: bool) -> Manifest {
    let mut manifest = manifest(version);
    manifest.id = "official.remote-dev-launcher".into();
    manifest.schema_version = 2;
    manifest.known_apps = vec!["uu-remote".into(), "t3-code".into()];
    manifest.entrypoints.collector = None;
    manifest.contributes[0].id = "remote-dev".into();
    manifest.contributes[0].page = "remote-dev".into();
    if background {
        manifest.runtime = Runtime {
            mode: RuntimeMode::Background,
            start_at_login: true,
            idle_timeout_seconds: None,
        };
        manifest.permissions = vec![
            Permission::StoragePrivate,
            Permission::AppsLaunchKnown,
            Permission::BackgroundRun,
        ];
    } else {
        manifest.runtime = Runtime {
            mode: RuntimeMode::OnDemand,
            start_at_login: false,
            idle_timeout_seconds: None,
        };
        manifest.permissions = vec![Permission::StoragePrivate, Permission::AppsLaunchKnown];
    }
    manifest
}

fn launcher_package(version: &str, background: bool, signer: &TestSigner) -> Vec<u8> {
    let mut manifest = launcher_manifest(version, background);
    let files = [
        (
            "ui/index.html",
            format!("<!doctype html><title>Launcher {version}</title>").into_bytes(),
        ),
        ("bin/worker.exe", b"MZ signed worker".to_vec()),
    ];
    manifest.publisher.key_id = signer.key_id.clone();
    manifest.files = files
        .iter()
        .map(|(path, bytes)| FileRecord {
            path: (*path).into(),
            bytes: bytes.len() as u64,
            sha256: digest(bytes),
        })
        .collect();
    let payload = serde_json::to_vec(&manifest).unwrap();
    let signed_manifest = signer.envelope(&payload);
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    writer.start_file("manifest.json", options).unwrap();
    writer.write_all(&signed_manifest).unwrap();
    for (path, bytes) in files {
        writer.start_file(path, options).unwrap();
        writer.write_all(&bytes).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

#[test]
fn background_permission_expansion_requires_a_fresh_enable() {
    let signer = TestSigner::new("installer-test-key");
    let root = temp_root();
    let manager = new_manager(&root);
    let id = "official.remote-dev-launcher";

    manager
        .install_bytes(
            &launcher_package("0.1.0", false, &signer),
            &[signer.trust_key()],
            true,
        )
        .unwrap();
    assert!(manager.get(id).unwrap().enabled);

    // Upgrading to a package that asks for background execution must not carry
    // the foreground enabled state into automatic scheduling.
    manager
        .install_bytes(
            &launcher_package("0.1.1", true, &signer),
            &[signer.trust_key()],
            true,
        )
        .unwrap();
    let plugin = manager.get(id).unwrap();
    assert!(!plugin.enabled);
    assert!(plugin.paused_at_unix_ms.is_some());
    assert!(
        plugin
            .manifest
            .permissions
            .contains(&Permission::BackgroundRun)
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn rollback_to_a_background_manifest_requires_a_fresh_enable() {
    let signer = TestSigner::new("installer-test-key");
    let root = temp_root();
    let manager = new_manager(&root);
    let id = "official.remote-dev-launcher";

    manager
        .install_bytes(
            &launcher_package("0.1.0", true, &signer),
            &[signer.trust_key()],
            true,
        )
        .unwrap();
    manager
        .install_bytes(
            &launcher_package("0.1.1", false, &signer),
            &[signer.trust_key()],
            true,
        )
        .unwrap();
    assert!(manager.get(id).unwrap().enabled);

    let rolled_back = manager.rollback(id).unwrap();
    assert_eq!(rolled_back.version.to_string(), "0.1.0");
    assert!(!rolled_back.enabled);
    let state = manager.get(id).unwrap();
    assert!(state.paused_at_unix_ms.is_some());
    assert!(
        state
            .manifest
            .permissions
            .contains(&Permission::BackgroundRun)
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_stale_version_directory_is_reclaimed_before_reinstall() {
    let signer = TestSigner::new("installer-test-key");
    let root = temp_root();
    let manager = new_manager(&root);
    let id = "official.remote-dev-launcher";

    manager
        .install_bytes(
            &launcher_package("0.1.0", true, &signer),
            &[signer.trust_key()],
            true,
        )
        .unwrap();
    // Simulate a rollback that committed but could not delete its failed
    // version directory (for example because a Worker still held an image).
    let stale = root.join(id).join("versions").join("0.1.1");
    fs::create_dir_all(&stale).unwrap();
    fs::write(stale.join("leftover.bin"), b"stale").unwrap();

    manager
        .install_bytes(
            &launcher_package("0.1.1", true, &signer),
            &[signer.trust_key()],
            true,
        )
        .unwrap();
    assert_eq!(manager.get(id).unwrap().version.to_string(), "0.1.1");
    assert!(!stale.join("leftover.bin").exists());
    let _ = fs::remove_dir_all(root);
}
