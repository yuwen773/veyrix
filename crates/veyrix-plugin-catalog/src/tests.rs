#![cfg(windows)]

use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use semver::Version;
use serde_json::{Value, json};
use std::{
    ffi::c_void,
    ptr::{null, null_mut},
};
use veyrix_plugin_package::{
    Contribution, ContributionKind, DataContract, Entrypoints, FileRecord, MANIFEST_DOMAIN,
    Publisher, Runtime, RuntimeMode,
};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_ECCPUBLIC_BLOB, BCRYPT_ECDSA_P256_ALGORITHM, BCRYPT_ECDSA_PUBLIC_P256_MAGIC,
    BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS, BCryptCloseAlgorithmProvider, BCryptDestroyKey,
    BCryptExportKey, BCryptFinalizeKeyPair, BCryptGenerateKeyPair, BCryptOpenAlgorithmProvider,
    BCryptSignHash,
};

const KEY_ID: &str = "official-v1";
const PLUGIN_ID: &str = "official.traffic-monitor";
const PUBLISHER_ID: &str = "official.veyrix";
const NOW: u64 = 1_800_000_000;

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
                    null(),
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
        assert_eq!(
            u32::from_le_bytes(public[..4].try_into().unwrap()),
            BCRYPT_ECDSA_PUBLIC_P256_MAGIC
        );
        assert_eq!(u32::from_le_bytes(public[4..8].try_into().unwrap()), 32);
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

    fn envelope(&self, payload: &[u8], domain: &[u8]) -> Vec<u8> {
        let payload = STANDARD.encode(payload);
        let mut hash = Sha256::new();
        hash.update(domain);
        hash.update(self.key_id.as_bytes());
        hash.update([0]);
        hash.update(payload.as_bytes());
        let digest: [u8; 32] = hash.finalize().into();

        let mut size = 0;
        unsafe {
            status(
                BCryptSignHash(
                    self.key,
                    null(),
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
                    null(),
                    digest.as_ptr(),
                    digest.len() as u32,
                    signature.as_mut_ptr(),
                    signature.len() as u32,
                    &mut size,
                    0,
                ),
                "sign document",
            );
        }
        serde_json::to_vec(&json!({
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

fn version(value: &str) -> Version {
    Version::parse(value).unwrap()
}

fn x86_64_compatibility() -> Compatibility {
    Compatibility {
        min_host: version("0.4.0"),
        max_host_exclusive: version("0.5.0"),
        min_protocol: 1,
        max_protocol: 2,
        platforms: vec![Platform {
            os: OperatingSystem::Windows,
            architecture: Architecture::X86_64,
        }],
    }
}

fn release(
    version_text: &str,
    availability: Availability,
    compatibility: Compatibility,
) -> CatalogRelease {
    let release_version = version(version_text);
    CatalogRelease {
        version: release_version.clone(),
        availability,
        compatibility,
        known_apps: vec![],
        permissions: vec![Permission::BackgroundRun],
        package_url: format!(
            "https://plugins.veyrix.dev/official/traffic-monitor-{release_version}.vxp"
        ),
        package_bytes: 1024,
        package_sha256: "ab".repeat(32),
    }
}

fn plugin() -> PluginEntry {
    let mut incompatible = x86_64_compatibility();
    incompatible.platforms = vec![Platform {
        os: OperatingSystem::Windows,
        architecture: Architecture::Aarch64,
    }];
    PluginEntry {
        id: PLUGIN_ID.into(),
        name: "Traffic Monitor".into(),
        summary: "Observes network traffic.".into(),
        description: "Official Veyrix network traffic monitor.".into(),
        minimum_version: version("1.0.0"),
        blocked_versions: vec![version("1.0.1"), version("1.0.4"), version("1.0.6")],
        releases: vec![
            release("0.9.0", Availability::Available, x86_64_compatibility()),
            release("1.0.0", Availability::Available, x86_64_compatibility()),
            release("1.0.1", Availability::Available, x86_64_compatibility()),
            release("1.0.2", Availability::Available, incompatible.clone()),
            release("1.0.3", Availability::Delisted, x86_64_compatibility()),
            release("1.0.4", Availability::Available, x86_64_compatibility()),
            release("1.0.5", Availability::Available, x86_64_compatibility()),
            release("1.0.6", Availability::Available, x86_64_compatibility()),
            release("1.0.7", Availability::Available, incompatible),
            release("1.0.8", Availability::Delisted, x86_64_compatibility()),
            release("1.0.9", Availability::Available, x86_64_compatibility()),
        ],
    }
}

fn catalog() -> Catalog {
    Catalog {
        schema_version: CATALOG_SCHEMA_VERSION,
        channel: CatalogChannel::Stable,
        sequence: 42,
        issued_at_unix_seconds: NOW - 60,
        expires_at_unix_seconds: NOW + 3600,
        publisher: CatalogPublisher {
            id: PUBLISHER_ID.into(),
            key_id: KEY_ID.into(),
        },
        plugins: vec![plugin()],
    }
}

fn catalog_json(catalog: &Catalog) -> Vec<u8> {
    serde_json::to_vec(catalog).unwrap()
}

fn signed_catalog(signer: &TestSigner, catalog: &Catalog) -> Vec<u8> {
    signer.envelope(&catalog_json(catalog), CATALOG_DOMAIN)
}

fn open_catalog(
    signer: &TestSigner,
    catalog: &Catalog,
    saved: Option<&CatalogCheckpoint>,
    expected_channel: CatalogChannel,
    now: u64,
) -> Result<VerifiedCatalog, CatalogError> {
    VerifiedCatalog::open(
        &signed_catalog(signer, catalog),
        &[signer.trust_key()],
        saved,
        expected_channel,
        now,
    )
}

fn verified_catalog(signer: &TestSigner) -> VerifiedCatalog {
    open_catalog(signer, &catalog(), None, CatalogChannel::Stable, NOW).unwrap()
}

fn assert_catalog_schema_error(signer: &TestSigner, catalog: &Catalog) {
    assert_eq!(
        open_catalog(signer, catalog, None, CatalogChannel::Stable, NOW).unwrap_err(),
        CatalogError::Schema
    );
}

#[test]
fn valid_signed_catalog_opens_with_a_stable_checkpoint() {
    let signer = TestSigner::new(KEY_ID);
    let bytes = catalog_json(&catalog());
    let verified = open_catalog(&signer, &catalog(), None, CatalogChannel::Stable, NOW).unwrap();

    assert_eq!(verified.channel(), CatalogChannel::Stable);
    assert_eq!(verified.sequence(), 42);
    assert_eq!(verified.publisher().id, PUBLISHER_ID);
    assert_eq!(verified.plugins().len(), 1);
    assert_eq!(
        verified.checkpoint().payload_digest.as_slice(),
        Sha256::digest(&bytes).as_slice()
    );
}

#[test]
fn detached_catalog_requires_byte_exact_signed_payload() {
    let signer = TestSigner::new(KEY_ID);
    let payload = catalog_json(&catalog());
    let envelope = signer.envelope(&payload, CATALOG_DOMAIN);

    let verified = VerifiedCatalog::open_detached(
        &payload,
        &envelope,
        &[signer.trust_key()],
        None,
        CatalogChannel::Stable,
        NOW,
    )
    .unwrap();
    assert_eq!(verified.sequence(), 42);

    let replayed = CatalogCheckpoint {
        channel: CatalogChannel::Stable,
        sequence: 43,
        payload_digest: [0; 32],
    };
    assert_eq!(
        VerifiedCatalog::open_detached(
            &payload,
            &envelope,
            &[signer.trust_key()],
            Some(&replayed),
            CatalogChannel::Stable,
            NOW,
        )
        .unwrap_err(),
        CatalogError::Replay
    );

    let mut different_payload = payload;
    different_payload.push(b'\n');
    assert_eq!(
        VerifiedCatalog::open_detached(
            &different_payload,
            &envelope,
            &[signer.trust_key()],
            None,
            CatalogChannel::Stable,
            NOW,
        )
        .unwrap_err(),
        CatalogError::InvalidSignature
    );
}

#[test]
fn unknown_trust_key_is_rejected_before_payload_parsing() {
    let signer = TestSigner::new(KEY_ID);
    let other = TestSigner::new("other-v1");

    assert_eq!(
        VerifiedCatalog::open(
            &signed_catalog(&signer, &catalog()),
            &[other.trust_key()],
            None,
            CatalogChannel::Stable,
            NOW,
        )
        .unwrap_err(),
        CatalogError::UnknownKey
    );
}

#[test]
fn payload_and_signature_tampering_are_rejected() {
    let signer = TestSigner::new(KEY_ID);
    let signed = signed_catalog(&signer, &catalog());

    let mut different_catalog = catalog();
    different_catalog.plugins[0].summary = "Changed after signing".into();
    let mut payload_tampered: Value = serde_json::from_slice(&signed).unwrap();
    payload_tampered["payload"] = STANDARD.encode(catalog_json(&different_catalog)).into();
    assert_eq!(
        VerifiedCatalog::open(
            &serde_json::to_vec(&payload_tampered).unwrap(),
            &[signer.trust_key()],
            None,
            CatalogChannel::Stable,
            NOW,
        )
        .unwrap_err(),
        CatalogError::InvalidSignature
    );

    let mut signature_tampered: Value = serde_json::from_slice(&signed).unwrap();
    let signature = signature_tampered["signature"].as_str().unwrap();
    let replacement = if signature.ends_with('0') { "1" } else { "0" };
    signature_tampered["signature"] =
        format!("{}{replacement}", &signature[..signature.len() - 1]).into();
    assert_eq!(
        VerifiedCatalog::open(
            &serde_json::to_vec(&signature_tampered).unwrap(),
            &[signer.trust_key()],
            None,
            CatalogChannel::Stable,
            NOW,
        )
        .unwrap_err(),
        CatalogError::InvalidSignature
    );
}

#[test]
fn manifest_domain_cannot_be_reused_for_a_catalog() {
    let signer = TestSigner::new(KEY_ID);
    let signed = signer.envelope(&catalog_json(&catalog()), MANIFEST_DOMAIN);

    assert_eq!(
        VerifiedCatalog::open(
            &signed,
            &[signer.trust_key()],
            None,
            CatalogChannel::Stable,
            NOW,
        )
        .unwrap_err(),
        CatalogError::InvalidSignature
    );
}

#[test]
fn signed_envelope_must_name_the_catalog_publisher_key() {
    let signer = TestSigner::new(KEY_ID);
    let mut claimed_catalog = catalog();
    claimed_catalog.publisher.key_id = "other-v1".into();

    assert_catalog_schema_error(&signer, &claimed_catalog);
}

#[test]
fn unknown_payload_and_envelope_fields_are_rejected() {
    let signer = TestSigner::new(KEY_ID);
    let mut unknown_payload = serde_json::to_value(catalog()).unwrap();
    unknown_payload["extra"] = true.into();
    let payload = serde_json::to_vec(&unknown_payload).unwrap();
    assert_eq!(
        VerifiedCatalog::open(
            &signer.envelope(&payload, CATALOG_DOMAIN),
            &[signer.trust_key()],
            None,
            CatalogChannel::Stable,
            NOW,
        )
        .unwrap_err(),
        CatalogError::DocumentEncoding
    );

    let signed = signed_catalog(&signer, &catalog());
    let mut unknown_envelope: Value = serde_json::from_slice(&signed).unwrap();
    unknown_envelope["extra"] = true.into();
    assert_eq!(
        VerifiedCatalog::open(
            &serde_json::to_vec(&unknown_envelope).unwrap(),
            &[signer.trust_key()],
            None,
            CatalogChannel::Stable,
            NOW,
        )
        .unwrap_err(),
        CatalogError::DocumentEncoding
    );
}

#[test]
fn duplicate_plugins_releases_and_blocked_versions_are_rejected() {
    let signer = TestSigner::new(KEY_ID);

    let mut duplicate_plugin = catalog();
    duplicate_plugin
        .plugins
        .push(duplicate_plugin.plugins[0].clone());
    assert_catalog_schema_error(&signer, &duplicate_plugin);

    let mut duplicate_release = catalog();
    duplicate_release.plugins[0].releases[2].version = version("1.0.0");
    assert_catalog_schema_error(&signer, &duplicate_release);

    let mut duplicate_block = catalog();
    duplicate_block.plugins[0]
        .blocked_versions
        .push(version("1.0.1"));
    assert_catalog_schema_error(&signer, &duplicate_block);
}

#[test]
fn future_lifetime_and_expired_catalogs_are_enforced() {
    let signer = TestSigner::new(KEY_ID);

    let mut future = catalog();
    future.issued_at_unix_seconds = NOW + MAX_CLOCK_SKEW_SECONDS + 1;
    future.expires_at_unix_seconds = future.issued_at_unix_seconds + 3600;
    assert_eq!(
        open_catalog(&signer, &future, None, CatalogChannel::Stable, NOW).unwrap_err(),
        CatalogError::NotYetValid
    );

    let mut too_long = catalog();
    too_long.issued_at_unix_seconds = NOW;
    too_long.expires_at_unix_seconds = NOW + MAX_CATALOG_LIFETIME_SECONDS + 1;
    assert_catalog_schema_error(&signer, &too_long);

    let verified = verified_catalog(&signer);
    let expires_at = verified.expires_at_unix_seconds();
    assert_eq!(
        verified
            .select_release(
                PLUGIN_ID,
                &version("1.0.0"),
                &version("0.4.2"),
                1,
                Architecture::X86_64,
                expires_at,
            )
            .unwrap_err(),
        CatalogError::Expired
    );
    assert_eq!(
        verified
            .preferred_update(
                PLUGIN_ID,
                &version("1.0.0"),
                &version("0.4.2"),
                1,
                Architecture::X86_64,
                expires_at,
            )
            .unwrap_err(),
        CatalogError::Expired
    );
}

#[test]
fn sequence_replay_and_same_sequence_conflicts_are_rejected() {
    let signer = TestSigner::new(KEY_ID);
    let replayed = CatalogCheckpoint {
        channel: CatalogChannel::Stable,
        sequence: 43,
        payload_digest: [0; 32],
    };
    assert_eq!(
        open_catalog(
            &signer,
            &catalog(),
            Some(&replayed),
            CatalogChannel::Stable,
            NOW,
        )
        .unwrap_err(),
        CatalogError::Replay
    );

    let conflicting = CatalogCheckpoint {
        channel: CatalogChannel::Stable,
        sequence: 42,
        payload_digest: [1; 32],
    };
    assert_eq!(
        open_catalog(
            &signer,
            &catalog(),
            Some(&conflicting),
            CatalogChannel::Stable,
            NOW,
        )
        .unwrap_err(),
        CatalogError::SequenceConflict
    );
}

#[test]
fn expected_and_checkpoint_channels_cannot_be_mixed() {
    let signer = TestSigner::new(KEY_ID);
    let mut beta = catalog();
    beta.channel = CatalogChannel::Beta;
    assert_eq!(
        open_catalog(&signer, &beta, None, CatalogChannel::Stable, NOW).unwrap_err(),
        CatalogError::ChannelMismatch
    );

    let beta_checkpoint = CatalogCheckpoint {
        channel: CatalogChannel::Beta,
        sequence: 0,
        payload_digest: [0; 32],
    };
    assert_eq!(
        open_catalog(
            &signer,
            &catalog(),
            Some(&beta_checkpoint),
            CatalogChannel::Stable,
            NOW,
        )
        .unwrap_err(),
        CatalogError::ChannelMismatch
    );
}

#[test]
fn package_urls_reject_ip_credentials_query_fragment_http_and_ports() {
    let signer = TestSigner::new(KEY_ID);
    for package_url in [
        "https://127.0.0.1/official/traffic-monitor.vxp",
        "https://[::1]/official/traffic-monitor.vxp",
        "https://plugins.veyrix.dev/official/traffic-monitor.vxp?download=1",
        "https://plugins.veyrix.dev/official/traffic-monitor.vxp#fragment",
        "https://user@plugins.veyrix.dev/official/traffic-monitor.vxp",
        "https://user:password@plugins.veyrix.dev/official/traffic-monitor.vxp",
        "http://plugins.veyrix.dev/official/traffic-monitor.vxp",
    ] {
        let mut invalid = catalog();
        invalid.plugins[0].releases[1].package_url = package_url.into();
        assert_eq!(
            open_catalog(&signer, &invalid, None, CatalogChannel::Stable, NOW).unwrap_err(),
            CatalogError::InvalidPackageUrl,
            "URL should be rejected: {package_url}"
        );
    }
}

#[test]
fn release_selection_checks_host_protocol_and_architecture() {
    let signer = TestSigner::new(KEY_ID);
    let verified = verified_catalog(&signer);
    let select = |host: &Version, protocol: u16, architecture: Architecture| {
        verified.select_release(
            PLUGIN_ID,
            &version("1.0.0"),
            host,
            protocol,
            architecture,
            NOW,
        )
    };

    for (host, protocol, architecture) in [
        (version("0.3.9"), 1, Architecture::X86_64),
        (version("0.5.0"), 1, Architecture::X86_64),
        (version("0.4.2"), 0, Architecture::X86_64),
        (version("0.4.2"), 3, Architecture::X86_64),
        (version("0.4.2"), 1, Architecture::Aarch64),
    ] {
        assert_eq!(
            select(&host, protocol, architecture).unwrap_err(),
            CatalogError::Incompatible
        );
    }

    assert!(select(&version("0.4.0"), 1, Architecture::X86_64).is_ok());
    assert!(select(&version("0.4.999"), 2, Architecture::X86_64).is_ok());
}

#[test]
fn explicit_release_selection_reports_blocked_delisted_and_below_minimum() {
    let signer = TestSigner::new(KEY_ID);
    let verified = verified_catalog(&signer);
    let select = |selected: &str| {
        verified.select_release(
            PLUGIN_ID,
            &version(selected),
            &version("0.4.2"),
            1,
            Architecture::X86_64,
            NOW,
        )
    };

    assert_eq!(select("1.0.1").unwrap_err(), CatalogError::VersionBlocked);
    assert_eq!(select("1.0.3").unwrap_err(), CatalogError::PluginDelisted);
    assert_eq!(
        select("0.9.0").unwrap_err(),
        CatalogError::VersionBelowMinimum
    );
}

#[test]
fn preferred_update_chooses_the_highest_eligible_release() {
    let signer = TestSigner::new(KEY_ID);
    let verified = verified_catalog(&signer);
    let preferred = verified
        .preferred_update(
            PLUGIN_ID,
            &version("0.9.0"),
            &version("0.4.2"),
            2,
            Architecture::X86_64,
            NOW,
        )
        .unwrap()
        .unwrap();
    assert_eq!(preferred.version, version("1.0.9"));

    assert!(
        verified
            .preferred_update(
                PLUGIN_ID,
                &version("1.0.9"),
                &version("0.4.2"),
                2,
                Architecture::X86_64,
                NOW,
            )
            .unwrap()
            .is_none()
    );
    assert_eq!(
        verified
            .preferred_update(
                PLUGIN_ID,
                &version("1.0.0"),
                &version("0.4.2"),
                2,
                Architecture::Aarch64,
                NOW,
            )
            .unwrap()
            .unwrap()
            .version,
        version("1.0.7")
    );
    assert!(
        verified
            .preferred_update(
                PLUGIN_ID,
                &version("1.0.0"),
                &version("0.4.2"),
                3,
                Architecture::X86_64,
                NOW,
            )
            .unwrap()
            .is_none()
    );
}

fn manifest_for(release: &CatalogRelease) -> Manifest {
    let html = b"<!doctype html>";
    Manifest {
        schema_version: 1,
        id: PLUGIN_ID.into(),
        version: release.version.clone(),
        publisher: Publisher {
            id: PUBLISHER_ID.into(),
            name: "Veyrix".into(),
            key_id: KEY_ID.into(),
        },
        compatibility: release.compatibility.clone(),
        entrypoints: Entrypoints {
            ui: "ui/index.html".into(),
            worker: None,
            collector: None,
        },
        runtime: Runtime {
            mode: RuntimeMode::OnDemand,
            start_at_login: false,
            idle_timeout_seconds: None,
        },
        known_apps: vec![],
        permissions: release.permissions.clone(),
        contributes: vec![Contribution {
            kind: ContributionKind::Navigation,
            id: "traffic".into(),
            label: "Traffic Monitor".into(),
            page: "traffic".into(),
        }],
        files: vec![FileRecord {
            path: "ui/index.html".into(),
            bytes: html.len() as u64,
            sha256: hex(&Sha256::digest(html)),
        }],
        data: DataContract {
            format: 1,
            migrations: Vec::new(),
        },
    }
}

fn assert_manifest_mismatch(catalog: &VerifiedCatalog, manifest: &Manifest) {
    let error = catalog.validate_manifest(PLUGIN_ID, manifest).unwrap_err();
    assert_eq!(error, CatalogError::ManifestMismatch);
    assert_eq!(error.code(), "plugin_manifest_mismatch");
}

#[test]
fn manifest_identity_version_publisher_compatibility_and_permissions_must_match() {
    let signer = TestSigner::new(KEY_ID);
    let catalog = verified_catalog(&signer);
    let release = catalog
        .select_release(
            PLUGIN_ID,
            &version("1.0.0"),
            &version("0.4.2"),
            1,
            Architecture::X86_64,
            NOW,
        )
        .unwrap();

    let valid = manifest_for(release);
    assert_eq!(
        catalog
            .validate_manifest(PLUGIN_ID, &valid)
            .unwrap()
            .version,
        version("1.0.0")
    );

    let mut wrong_identity = manifest_for(release);
    wrong_identity.id = "official.other-plugin".into();
    assert_manifest_mismatch(&catalog, &wrong_identity);

    let mut wrong_version = manifest_for(release);
    wrong_version.version = version("1.0.5");
    wrong_version.compatibility = catalog.plugins()[0].releases[6].compatibility.clone();
    wrong_version.permissions = catalog.plugins()[0].releases[6].permissions.clone();
    assert!(catalog.validate_manifest(PLUGIN_ID, &wrong_version).is_ok());
    wrong_version.version = version("9.9.9");
    assert_manifest_mismatch(&catalog, &wrong_version);

    let mut wrong_publisher_id = manifest_for(release);
    wrong_publisher_id.publisher.id = "official.other".into();
    assert_manifest_mismatch(&catalog, &wrong_publisher_id);

    let mut wrong_publisher_key = manifest_for(release);
    wrong_publisher_key.publisher.key_id = "other-v1".into();
    assert_manifest_mismatch(&catalog, &wrong_publisher_key);

    let mut wrong_compatibility = manifest_for(release);
    wrong_compatibility.compatibility.min_host = version("0.4.1");
    assert_manifest_mismatch(&catalog, &wrong_compatibility);

    let mut wrong_permissions = manifest_for(release);
    wrong_permissions
        .permissions
        .push(Permission::Notifications);
    assert_manifest_mismatch(&catalog, &wrong_permissions);

    let mut different_display_name = manifest_for(release);
    different_display_name.publisher.name = "Veyrix Official".into();
    assert!(
        catalog
            .validate_manifest(PLUGIN_ID, &different_display_name)
            .is_ok()
    );

    assert_eq!(
        catalog
            .validate_manifest("official.missing", &valid)
            .unwrap_err(),
        CatalogError::PluginUnavailable
    );
}

#[test]
fn launch_scope_is_v2_only_and_cannot_expand() {
    let signer = TestSigner::new(KEY_ID);
    let mut data = catalog();
    let mut launcher = plugin();
    launcher.id = "official.remote-dev-launcher".into();
    launcher.releases.truncate(1);
    launcher.releases[0].permissions =
        vec![Permission::StoragePrivate, Permission::AppsLaunchKnown];
    launcher.releases[0].known_apps = vec!["uu-remote".into(), "t3-code".into()];
    data.plugins.push(launcher);
    assert_catalog_schema_error(&signer, &data);
    data.schema_version = 2;
    let verified = open_catalog(&signer, &data, None, CatalogChannel::Stable, NOW).unwrap();
    assert_eq!(verified.plugins().len(), 2);
    data.plugins[1].releases[0].known_apps.push("other".into());
    assert_catalog_schema_error(&signer, &data);
}

#[test]
fn supervised_launch_profile_is_accepted_in_a_v2_catalog() {
    let signer = TestSigner::new(KEY_ID);
    let mut data = catalog();
    let mut launcher = plugin();
    launcher.id = "official.remote-dev-launcher".into();
    launcher.releases.truncate(1);
    launcher.releases[0].permissions = vec![
        Permission::StoragePrivate,
        Permission::AppsLaunchKnown,
        Permission::BackgroundRun,
    ];
    launcher.releases[0].known_apps = vec!["uu-remote".into(), "t3-code".into()];
    data.plugins.push(launcher);
    data.schema_version = 2;
    let verified = open_catalog(&signer, &data, None, CatalogChannel::Stable, NOW).unwrap();
    assert_eq!(verified.plugins().len(), 2);

    // Background execution without the reviewed app adapters is still invalid.
    data.plugins[1].releases[0]
        .permissions
        .retain(|permission| *permission != Permission::AppsLaunchKnown);
    assert_catalog_schema_error(&signer, &data);
}
