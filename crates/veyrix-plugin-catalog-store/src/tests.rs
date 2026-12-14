use super::*;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Cursor,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TestDirectory {
    path: PathBuf,
}

impl TestDirectory {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "veyrix-catalog-store-{}-{}",
            std::process::id(),
            TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn test_store() -> (TestDirectory, PluginCatalogStore) {
    let directory = TestDirectory::new();
    let store = PluginCatalogStore::open(directory.path.join("cache")).unwrap();
    (directory, store)
}

fn catalog_input(
    channel: CatalogChannel,
    sequence: u64,
    marker: &str,
    plugins: Vec<PolicyPlugin>,
) -> (Vec<u8>, Vec<u8>, CatalogCheckpoint, PolicySnapshot) {
    let catalog_json =
        format!("{{\"channel\":\"{channel}\",\"sequence\":{sequence},\"marker\":\"{marker}\"}}")
            .into_bytes();
    let payload = STANDARD.encode(&catalog_json);
    let catalog_signature = format!(
        "{{\"key_id\":\"test-key\",\"payload\":\"{payload}\",\"signature\":\"{}\"}}",
        "00".repeat(64)
    )
    .into_bytes();
    let digest: [u8; 32] = Sha256::digest(&catalog_json).into();
    let checkpoint = CatalogCheckpoint {
        channel,
        sequence,
        payload_digest: digest,
    };
    let policy = PolicySnapshot {
        schema_version: POLICY_SCHEMA_VERSION,
        channel,
        sequence,
        catalog_payload_digest: digest,
        plugins,
    };
    (catalog_json, catalog_signature, checkpoint, policy)
}

fn plugin_policy(id: &str, blocked: &str, delisted: &str) -> PolicyPlugin {
    PolicyPlugin {
        id: id.to_owned(),
        minimum_version: Version::parse("1.0.0").unwrap(),
        blocked_versions: vec![Version::parse(blocked).unwrap()],
        releases: vec![PolicyRelease {
            version: Version::parse(delisted).unwrap(),
            availability: Availability::Delisted,
        }],
    }
}

fn install(
    store: &PluginCatalogStore,
    channel: CatalogChannel,
    sequence: u64,
    marker: &str,
    plugins: Vec<PolicyPlugin>,
) -> Result<CatalogInstallOutcome, StoreError> {
    let (catalog, signature, checkpoint, policy) =
        catalog_input(channel, sequence, marker, plugins);
    store.install_catalog(
        channel,
        CatalogDocuments {
            catalog_json: &catalog,
            catalog_signature: &signature,
        },
        checkpoint,
        policy,
    )
}

#[test]
fn first_catalog_is_persisted_as_detached_documents() {
    let (_directory, store) = test_store();
    assert_eq!(
        install(
            &store,
            CatalogChannel::Stable,
            1,
            "first",
            vec![plugin_policy("demo.plugin", "1.1.0", "1.2.0")]
        )
        .unwrap(),
        CatalogInstallOutcome::Installed
    );

    let cached = store.load(CatalogChannel::Stable).unwrap().unwrap();
    assert_eq!(cached.checkpoint().sequence, 1);
    assert_eq!(cached.policy().plugins[0].id, "demo.plugin");
    assert!(
        cached
            .catalog_json()
            .windows(5)
            .any(|value| value == b"first")
    );
    assert!(
        cached
            .catalog_signature()
            .windows(b"payload".len())
            .any(|value| value == b"payload")
    );
    assert!(store.root().join("stable").join(CATALOG_FILE).is_file());
    assert!(store.root().join("stable").join(SIGNATURE_FILE).is_file());
    assert!(
        !store
            .root()
            .join("stable")
            .join("catalog.signed.json")
            .exists()
    );
}

#[test]
fn same_sequence_and_digest_is_idempotent() {
    let (_directory, store) = test_store();
    assert_eq!(
        install(&store, CatalogChannel::Stable, 7, "same", Vec::new()).unwrap(),
        CatalogInstallOutcome::Installed
    );
    assert_eq!(
        install(&store, CatalogChannel::Stable, 7, "same", Vec::new()).unwrap(),
        CatalogInstallOutcome::Unchanged
    );
}

#[test]
fn replay_and_same_sequence_conflict_are_rejected() {
    let (_directory, store) = test_store();
    install(&store, CatalogChannel::Stable, 7, "current", Vec::new()).unwrap();
    assert!(matches!(
        install(&store, CatalogChannel::Stable, 6, "old", Vec::new()),
        Err(StoreError::Replay)
    ));
    assert!(matches!(
        install(&store, CatalogChannel::Stable, 7, "conflict", Vec::new()),
        Err(StoreError::SequenceConflict)
    ));
}

#[test]
fn failed_multi_file_commit_keeps_the_previous_snapshot() {
    let (_directory, store) = test_store();
    install(&store, CatalogChannel::Stable, 1, "old", Vec::new()).unwrap();
    let (catalog, signature, checkpoint, policy) =
        catalog_input(CatalogChannel::Stable, 2, "new", Vec::new());

    fail_after_replacements(1);
    assert!(
        store
            .install_catalog(
                CatalogChannel::Stable,
                CatalogDocuments {
                    catalog_json: &catalog,
                    catalog_signature: &signature,
                },
                checkpoint,
                policy,
            )
            .is_err()
    );

    let cached = store.load(CatalogChannel::Stable).unwrap().unwrap();
    assert_eq!(cached.checkpoint().sequence, 1);
    assert!(
        cached
            .catalog_json()
            .windows(3)
            .any(|value| value == b"old")
    );
}

#[test]
fn corrupt_checkpoint_requires_explicit_repair() {
    let (_directory, store) = test_store();
    install(&store, CatalogChannel::Stable, 3, "good", Vec::new()).unwrap();
    fs::write(
        store.root().join("stable").join(CHECKPOINT_FILE),
        b"{\"schemaVersion\":1,\"unexpected\":true}",
    )
    .unwrap();

    assert!(matches!(
        store.load(CatalogChannel::Stable),
        Err(StoreError::Corrupt(CHECKPOINT_FILE))
    ));
    assert!(matches!(
        install(&store, CatalogChannel::Stable, 4, "next", Vec::new()),
        Err(StoreError::Corrupt(CHECKPOINT_FILE))
    ));

    let (catalog, signature, checkpoint, policy) =
        catalog_input(CatalogChannel::Stable, 5, "repaired", Vec::new());
    assert_eq!(
        store
            .repair_catalog(
                CatalogChannel::Stable,
                CatalogDocuments {
                    catalog_json: &catalog,
                    catalog_signature: &signature,
                },
                checkpoint,
                policy,
            )
            .unwrap(),
        CatalogInstallOutcome::Installed
    );
    assert_eq!(
        store
            .load(CatalogChannel::Stable)
            .unwrap()
            .unwrap()
            .checkpoint()
            .sequence,
        5
    );
}

#[test]
fn corrupt_policy_is_not_treated_as_an_empty_policy() {
    let (_directory, store) = test_store();
    install(
        &store,
        CatalogChannel::Stable,
        1,
        "policy",
        vec![plugin_policy("demo.plugin", "1.1.0", "1.2.0")],
    )
    .unwrap();
    fs::write(
        store.root().join("stable").join(POLICY_FILE),
        b"{\"schemaVersion\":1}",
    )
    .unwrap();
    assert!(matches!(
        store.load(CatalogChannel::Stable),
        Err(StoreError::Corrupt(POLICY_FILE))
    ));
}

#[test]
fn detached_signature_payload_and_checkpoint_digest_must_match_catalog_bytes() {
    let (_directory, store) = test_store();
    let (catalog, mut signature, checkpoint, policy) =
        catalog_input(CatalogChannel::Stable, 1, "catalog", Vec::new());
    let other = STANDARD.encode(b"different");
    let text = String::from_utf8(signature).unwrap();
    signature = text
        .replace(&STANDARD.encode(&catalog), &other)
        .into_bytes();
    assert!(matches!(
        store.install_catalog(
            CatalogChannel::Stable,
            CatalogDocuments {
                catalog_json: &catalog,
                catalog_signature: &signature,
            },
            checkpoint,
            policy,
        ),
        Err(StoreError::SignaturePayloadMismatch)
    ));

    let (catalog, signature, mut checkpoint, policy) =
        catalog_input(CatalogChannel::Stable, 2, "digest", Vec::new());
    checkpoint.payload_digest[0] ^= 0xff;
    assert!(matches!(
        store.install_catalog(
            CatalogChannel::Stable,
            CatalogDocuments {
                catalog_json: &catalog,
                catalog_signature: &signature,
            },
            checkpoint,
            policy,
        ),
        Err(StoreError::PolicyMismatch)
    ));
}

#[test]
fn stable_and_beta_catalogs_and_packages_are_isolated() {
    let (_directory, store) = test_store();
    install(&store, CatalogChannel::Stable, 10, "stable", Vec::new()).unwrap();
    install(&store, CatalogChannel::Beta, 10, "beta", Vec::new()).unwrap();

    let stable = store.load(CatalogChannel::Stable).unwrap().unwrap();
    let beta = store.load(CatalogChannel::Beta).unwrap().unwrap();
    assert!(
        stable
            .catalog_json()
            .windows(6)
            .any(|value| value == b"stable")
    );
    assert!(beta.catalog_json().windows(4).any(|value| value == b"beta"));

    let bytes = b"stable package";
    let sha = encode_hex(&Sha256::digest(bytes));
    store
        .cache_package_from_reader(
            CatalogChannel::Stable,
            &sha,
            bytes.len() as u64,
            &mut Cursor::new(bytes),
        )
        .unwrap();
    assert!(
        store
            .cached_package(CatalogChannel::Stable, &sha, bytes.len() as u64)
            .unwrap()
            .is_some()
    );
    assert!(
        store
            .cached_package(CatalogChannel::Beta, &sha, bytes.len() as u64)
            .unwrap()
            .is_none()
    );
}

#[test]
fn removed_plugin_policy_is_retained_for_offline_safety() {
    let (_directory, store) = test_store();
    install(
        &store,
        CatalogChannel::Stable,
        1,
        "with-plugin",
        vec![plugin_policy("demo.plugin", "1.1.0", "1.2.0")],
    )
    .unwrap();
    install(
        &store,
        CatalogChannel::Stable,
        2,
        "without-plugin",
        Vec::new(),
    )
    .unwrap();

    let cached = store.load(CatalogChannel::Stable).unwrap().unwrap();
    let policy = cached
        .policy()
        .plugins
        .iter()
        .find(|plugin| plugin.id == "demo.plugin")
        .unwrap();
    assert_eq!(
        policy.blocked_versions,
        vec![Version::parse("1.1.0").unwrap()]
    );
    assert_eq!(policy.releases[0].availability, Availability::Delisted);
    assert_eq!(cached.policy().sequence, 2);
}

#[test]
fn package_is_verified_then_atomically_renamed() {
    let (_directory, store) = test_store();
    let bytes = b"verified plugin package";
    let sha = encode_hex(&Sha256::digest(bytes));
    assert_eq!(
        store
            .cache_package_from_reader(
                CatalogChannel::Stable,
                &sha,
                bytes.len() as u64,
                &mut Cursor::new(bytes),
            )
            .unwrap(),
        PackageCacheOutcome::Cached
    );

    let packages = store.root().join("stable").join(PACKAGES_DIRECTORY);
    assert!(packages.join(format!("{sha}.vxp")).is_file());
    assert!(!packages.join(format!("{sha}.part")).exists());
    assert_eq!(
        store
            .cache_package_from_reader(
                CatalogChannel::Stable,
                &sha.to_ascii_uppercase(),
                bytes.len() as u64,
                &mut Cursor::new(b"not read"),
            )
            .unwrap(),
        PackageCacheOutcome::Reused
    );
}

#[test]
fn package_size_or_digest_failure_leaves_no_committed_artifact() {
    let (_directory, store) = test_store();
    let bytes = b"package";
    let sha = encode_hex(&Sha256::digest(bytes));
    assert!(matches!(
        store.cache_package_from_reader(
            CatalogChannel::Stable,
            &sha,
            (bytes.len() + 1) as u64,
            &mut Cursor::new(bytes),
        ),
        Err(StoreError::PackageSizeMismatch)
    ));
    assert!(matches!(
        store.cache_package_from_reader(
            CatalogChannel::Stable,
            &"00".repeat(32),
            bytes.len() as u64,
            &mut Cursor::new(bytes),
        ),
        Err(StoreError::PackageDigestMismatch)
    ));
    let packages = store.root().join("stable").join(PACKAGES_DIRECTORY);
    assert!(!packages.join(format!("{sha}.vxp")).exists());
    assert!(!packages.join(format!("{sha}.part")).exists());
}

#[test]
fn channel_lock_conflict_is_reported() {
    let (_directory, store) = test_store();
    let bytes = b"package";
    let sha = encode_hex(&Sha256::digest(bytes));
    let (started_sender, started_receiver) = std::sync::mpsc::channel();
    let (release_sender, release_receiver) = std::sync::mpsc::channel();
    let mut reader = BlockingReader {
        started: started_sender,
        release: release_receiver,
        delivered: false,
    };
    let blocking_store = store.clone();
    let blocking_sha = sha.clone();
    let worker = std::thread::spawn(move || {
        blocking_store.cache_package_from_reader(
            CatalogChannel::Stable,
            &blocking_sha,
            bytes.len() as u64,
            &mut reader,
        )
    });
    started_receiver.recv().unwrap();
    assert!(matches!(
        install(&store, CatalogChannel::Stable, 1, "busy", Vec::new()),
        Err(StoreError::Conflict)
    ));
    release_sender.send(()).unwrap();
    worker.join().unwrap().unwrap();
}

#[test]
fn invalid_digest_and_channel_mismatch_fail_before_touching_paths() {
    let (_directory, store) = test_store();
    assert!(matches!(
        store.cached_package(CatalogChannel::Stable, "../escape", 1),
        Err(StoreError::InvalidSha256)
    ));
    let (catalog, signature, mut checkpoint, mut policy) =
        catalog_input(CatalogChannel::Stable, 1, "stable", Vec::new());
    checkpoint.channel = CatalogChannel::Beta;
    policy.channel = CatalogChannel::Beta;
    assert!(matches!(
        store.install_catalog(
            CatalogChannel::Stable,
            CatalogDocuments {
                catalog_json: &catalog,
                catalog_signature: &signature,
            },
            checkpoint,
            policy,
        ),
        Err(StoreError::ChannelMismatch)
    ));
}

#[test]
fn abandoned_staging_directory_is_never_loaded_as_a_snapshot() {
    let (_directory, store) = test_store();
    let transaction = store
        .root()
        .join("stable")
        .join(TRANSACTIONS_DIRECTORY)
        .join("abandoned");
    fs::create_dir_all(transaction.join(STAGING_DIRECTORY)).unwrap();
    fs::write(
        transaction.join(STAGING_DIRECTORY).join(CATALOG_FILE),
        b"{}",
    )
    .unwrap();
    assert!(store.load(CatalogChannel::Stable).unwrap().is_none());
    assert!(!transaction.exists());
}

struct BlockingReader {
    started: std::sync::mpsc::Sender<()>,
    release: std::sync::mpsc::Receiver<()>,
    delivered: bool,
}

impl Read for BlockingReader {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if !self.delivered {
            self.delivered = true;
            let _ = self.started.send(());
            self.release.recv().unwrap();
            output[..7].copy_from_slice(b"package");
            Ok(7)
        } else {
            Ok(0)
        }
    }
}

#[allow(dead_code)]
fn _assert_store_is_send_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<PluginCatalogStore>();
}
