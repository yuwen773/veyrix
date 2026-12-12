use super::*;
use std::{
    fs,
    os::windows::process::CommandExt,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const ID: &str = "fixture-worker";

struct Directory(PathBuf);

impl Directory {
    fn new() -> Self {
        let mut nonce = [0; 8];
        getrandom::fill(&mut nonce).unwrap();
        let path = std::env::temp_dir().join(format!(
            "veyrix-market-test-{:016x}",
            u64::from_le_bytes(nonce),
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn open(&self) -> Market {
        Market::open(&self.0, fixtures::build_host()).unwrap()
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        for file in [
            "market.sqlite-wal",
            "market.sqlite-shm",
            "market.sqlite",
            "market.lock",
            "phase-ready",
        ] {
            let _ = fs::remove_file(self.0.join(file));
        }
        let _ = fs::remove_dir(&self.0);
    }
}

fn install() -> Action {
    Action::Install {
        id: ID.into(),
        version: Version::new(0, 2, 0),
    }
}

fn update() -> Action {
    Action::Update {
        id: ID.into(),
        version: Version::new(0, 3, 0),
    }
}

fn enabled(enabled: bool) -> Action {
    Action::SetEnabled {
        id: ID.into(),
        enabled,
    }
}

fn uninstall(delete_data: bool) -> Action {
    Action::Uninstall {
        id: ID.into(),
        delete_data,
    }
}

fn apply(market: &mut Market, scenario: Scenario, action: Action) -> Result<Snapshot, Failure> {
    let feed = market.refresh(scenario)?;
    market.apply(&feed, scenario, action, &mut |_| true)?;
    market.snapshot(feed)
}

#[test]
fn signed_market_lifecycle_preserves_pause_and_retains_or_deletes_data() {
    let directory = Directory::new();
    let mut market = directory.open();
    let empty = market.refresh(Scenario::Empty).unwrap();
    assert!(market.snapshot(empty).unwrap().offers.is_empty());
    let installed = apply(&mut market, Scenario::Base, install()).unwrap();
    assert_eq!(installed.installed[0].current.version, "0.2.0");
    assert!(installed.installed[0].current.enabled);
    let paused = apply(&mut market, Scenario::Offline, enabled(false)).unwrap();
    assert_eq!(paused.freshness, Freshness::Offline);
    assert!(paused.checked_at.is_some());
    assert!(!paused.installed[0].current.enabled);
    assert!(matches!(
        apply(&mut market, Scenario::Offline, update()),
        Err(Failure::Offline)
    ));
    let updated = apply(&mut market, Scenario::Update, update()).unwrap();
    assert_eq!(updated.installed[0].current.version, "0.3.0");
    assert!(!updated.installed[0].current.enabled);
    assert_eq!(
        updated.installed[0].sample_bytes,
        installed.installed[0].sample_bytes
    );
    assert!(updated.installed[0].notified);
    let prior = market.store.data(ID).unwrap();
    apply(&mut market, Scenario::Update, update()).unwrap();
    assert_eq!(market.store.data(ID).unwrap(), prior);
    let removed = apply(&mut market, Scenario::Expired, uninstall(false)).unwrap();
    assert!(removed.installed.is_empty());
    assert_eq!(market.store.data(ID).unwrap(), prior);
    let installed = apply(
        &mut market,
        Scenario::Update,
        Action::Install {
            id: ID.into(),
            version: Version::new(0, 3, 0),
        },
    )
    .unwrap();
    assert!(installed.installed[0].current.enabled);
    apply(&mut market, Scenario::Offline, uninstall(true)).unwrap();
    assert_eq!(market.store.data(ID).unwrap(), None);
}

#[test]
fn distinct_failures_leave_the_previous_version_and_data_retryable() {
    let directory = Directory::new();
    let mut market = directory.open();
    apply(&mut market, Scenario::Base, install()).unwrap();
    let old_data = market.store.data(ID).unwrap();
    let old_installation = market.store.installed().unwrap();
    for (scenario, error) in [
        (Scenario::DownloadFailed, Failure::DownloadFailed),
        (Scenario::BadPackage, Failure::InvalidPackage),
        (Scenario::Cancelled, Failure::AuthorizationCancelled),
        (Scenario::HealthFailed, Failure::HealthTimeout),
        (Scenario::BadSignature, Failure::CatalogSignature),
        (Scenario::Expired, Failure::CatalogExpired),
    ] {
        assert!(matches!(apply(&mut market, scenario, update()), Err(actual) if actual == error));
        assert_eq!(market.store.data(ID).unwrap(), old_data);
        assert_eq!(market.store.installed().unwrap(), old_installation);
    }
    drop(market);
    let mut recovered = directory.open();
    assert!(!recovered.recovered);
    assert_eq!(
        apply(&mut recovered, Scenario::Update, update())
            .unwrap()
            .installed[0]
            .current
            .version,
        "0.3.0"
    );
}

#[test]
fn every_persisted_upgrade_phase_recovers_after_process_termination() {
    for interrupted in [
        Phase::Staged,
        Phase::Verified,
        Phase::Stopped,
        Phase::BackedUp,
        Phase::Switched,
        Phase::Healthy,
    ] {
        let directory = Directory::new();
        let mut market = directory.open();
        apply(&mut market, Scenario::Base, install()).unwrap();
        apply(&mut market, Scenario::Base, enabled(false)).unwrap();
        let prior_data = market.store.data(ID).unwrap();
        let prior = market.store.installed().unwrap();
        drop(market);
        let ready = directory.0.join("phase-ready");
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "market_lab::tests::subprocess_wait_after_phase",
            ])
            .env("VEYRIX_MARKET_INTERRUPTION_FIXTURE", &directory.0)
            .env("VEYRIX_MARKET_INTERRUPTION_PHASE", interrupted.as_str())
            .stdin(Stdio::null())
            .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready.is_file() && Instant::now() < deadline && child.try_wait().unwrap().is_none() {
            thread::sleep(Duration::from_millis(15));
        }
        let reached = ready.is_file();
        if child.try_wait().unwrap().is_none() {
            child.kill().unwrap();
        }
        let exit = child.wait().unwrap();
        assert!(
            reached && !exit.success(),
            "child did not stop at {interrupted:?}: {exit}"
        );
        let mut recovered = directory.open();
        assert!(recovered.recovered);
        assert_eq!(recovered.store.installed().unwrap(), prior);
        assert_eq!(recovered.store.data(ID).unwrap(), prior_data);
        apply(&mut recovered, Scenario::Update, update()).unwrap();
        drop(recovered);
        let settled = directory.open();
        assert!(!settled.recovered);
        assert_eq!(settled.store.installed().unwrap()[0].version, "0.3.0");
    }
}

#[test]
#[ignore = "launched by every_persisted_upgrade_phase_recovers_after_process_termination"]
fn subprocess_wait_after_phase() {
    let Some(root) = std::env::var_os("VEYRIX_MARKET_INTERRUPTION_FIXTURE") else {
        return;
    };
    let root = PathBuf::from(root);
    let target = std::env::var("VEYRIX_MARKET_INTERRUPTION_PHASE").unwrap();
    let mut market = Market::open(&root, fixtures::build_host()).unwrap();
    let feed = market.refresh(Scenario::Update).unwrap();
    market
        .apply(&feed, Scenario::Update, update(), &mut |phase| {
            if phase.as_str() == target {
                fs::write(root.join("phase-ready"), []).unwrap();
                // The parent terminates this process without dropping the DB or lock.
                thread::sleep(Duration::from_secs(20));
                return false;
            }
            true
        })
        .unwrap_err();
}

#[test]
fn discovery_offers_the_latest_compatible_release() {
    let directory = Directory::new();
    let mut market = directory.open();
    let feed = market.refresh(Scenario::Incompatible).unwrap();
    let offers = market.snapshot(feed).unwrap().offers;
    assert_eq!(offers.len(), 1);
    assert_eq!(offers[0].version, "0.2.0");
    assert!(offers[0].compatible);
    assert_eq!(offers[0].action, Some("install"));
    apply(&mut market, Scenario::Incompatible, install()).unwrap();
    let feed = market.refresh(Scenario::Incompatible).unwrap();
    let offers = market.snapshot(feed).unwrap().offers;
    assert_eq!(offers[0].action, None);
}

#[test]
fn incompatible_delisted_and_emergency_stopped_versions_are_distinct() {
    let directory = Directory::new();
    let mut market = directory.open();
    apply(&mut market, Scenario::Base, install()).unwrap();
    let feed = market.refresh(Scenario::Incompatible).unwrap();
    let incompatible = market.snapshot(feed).unwrap();
    assert_eq!(incompatible.offers[0].version, "0.2.0");
    assert_eq!(incompatible.offers[0].action, None);
    assert!(matches!(
        apply(&mut market, Scenario::Incompatible, update()),
        Err(Failure::Incompatible)
    ));
    let feed = market.refresh(Scenario::Delisted).unwrap();
    let delisted = market.snapshot(feed).unwrap();
    assert!(delisted.offers.is_empty());
    assert!(delisted.installed[0].current.enabled);
    assert!(matches!(
        apply(&mut market, Scenario::Base, update()),
        Err(Failure::CatalogReplay)
    ));
    let feed = market.refresh(Scenario::Disabled).unwrap();
    let disabled = market.snapshot(feed).unwrap();
    assert!(!disabled.installed[0].current.enabled);
    assert!(disabled.installed[0].current.blocked);
    drop(market);
    let mut market = directory.open();
    assert!(matches!(
        apply(&mut market, Scenario::Offline, enabled(true)),
        Err(Failure::Blocked)
    ));
}

#[test]
fn separate_stores_isolate_fixture_data_and_serialization_rejects_overlap() {
    let first = Directory::new();
    let second = Directory::new();
    let mut user_a = first.open();
    let mut user_b = second.open();
    apply(&mut user_a, Scenario::Base, install()).unwrap();
    assert!(matches!(
        Market::open(&first.0, fixtures::build_host()),
        Err(Failure::ServiceConflict)
    ));
    assert!(user_b.store.installed().unwrap().is_empty());
    assert_eq!(user_b.store.data(ID).unwrap(), None);
    let offline = user_b.refresh(Scenario::Offline).unwrap();
    assert_eq!(offline.freshness, Freshness::Unavailable);
    assert!(offline.checked_at.is_none());
}

#[test]
fn installed_view_and_pause_use_the_local_checkpoint_until_refresh() {
    let directory = Directory::new();
    let mut market = directory.open();
    apply(&mut market, Scenario::Base, install()).unwrap();
    let before = market.store.cache().unwrap().unwrap();
    let from_disk = market.local_feed(Scenario::Disabled).unwrap();
    assert_eq!(from_disk.freshness, Freshness::Offline);
    assert_eq!(from_disk.warning, None);
    market
        .apply(&from_disk, Scenario::Disabled, enabled(false), &mut |_| {
            true
        })
        .unwrap();
    let local = market.snapshot(from_disk).unwrap();
    assert!(!local.installed[0].current.enabled);
    assert!(!local.installed[0].current.blocked);
    assert_eq!(
        market.store.cache().unwrap().unwrap().sequence,
        before.sequence
    );
    let refreshed = market.refresh(Scenario::Disabled).unwrap();
    assert!(
        market.snapshot(refreshed).unwrap().installed[0]
            .current
            .blocked
    );
}

#[test]
fn legacy_compatibility_migration_recovers_after_the_first_column_was_added() {
    for existing_column in [
        "",
        ", host_stopped BOOLEAN NOT NULL DEFAULT 0",
        ", compat TEXT",
    ] {
        let directory = Directory::new();
        let db = rusqlite::Connection::open(directory.0.join("market.sqlite")).unwrap();
        db.execute_batch(&format!(
            "CREATE TABLE installed (
                 id TEXT PRIMARY KEY, version TEXT NOT NULL, enabled BOOLEAN NOT NULL,
                 blocked BOOLEAN NOT NULL DEFAULT 0{existing_column}
             );
             INSERT INTO installed (id,version,enabled) VALUES ('fixture-worker','0.2.0',1);",
        ))
        .unwrap();
        drop(db);

        for _ in 0..2 {
            let market = directory.open();
            let items = market.store.installed().unwrap();
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].version, "0.2.0");
            assert!(items[0].enabled);
            assert!(items[0].host_stopped);
            assert_eq!(market.host_state(&items[0]), HostState::Unverified);
        }
    }
}

#[test]
fn traffic_resume_after_reinstall_or_host_recovery_skips_the_uncollected_minutes() {
    fn current_minute() -> i64 {
        (SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
            / 60)
            .try_into()
            .unwrap()
    }

    let minimum = current_minute();
    let stale = minimum - 90;
    let install = || Action::Install {
        id: traffic::ID.into(),
        version: Version::new(0, 1, 0),
    };
    for recover_host in [false, true] {
        let directory = Directory::new();
        let mut market = directory.open();
        apply(&mut market, Scenario::Traffic, install()).unwrap();
        let (db, _) = market.store.traffic_db().unwrap();
        db.execute("DELETE FROM traffic_coverage WHERE minute >= ?1", [stale])
            .unwrap();
        db.execute(
            "UPDATE traffic_clock SET minute = ?1 WHERE slot = 1",
            [stale],
        )
        .unwrap();

        let mut market = if recover_host {
            drop(market);
            let stopped =
                Market::open(&directory.0, fixtures::host(Scenario::HostRollback)).unwrap();
            assert!(stopped.store.installed().unwrap()[0].host_stopped);
            drop(stopped);
            directory.open()
        } else {
            apply(
                &mut market,
                Scenario::Traffic,
                Action::Uninstall {
                    id: traffic::ID.into(),
                    delete_data: false,
                },
            )
            .unwrap();
            apply(&mut market, Scenario::Traffic, install()).unwrap();
            market
        };
        let (db, running) = market.store.traffic_db().unwrap();
        assert!(running);
        let minute: i64 = db
            .query_row("SELECT minute FROM traffic_clock WHERE slot = 1", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(
            minute >= minimum,
            "recover_host={recover_host}, minute={minute}"
        );
        let gap_records: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM traffic_coverage WHERE minute >= ?1",
                [stale],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(gap_records, 0);
    }
}

#[test]
fn traffic_market_install_retains_and_purges_the_plugin_database() {
    let directory = Directory::new();
    let mut market = directory.open();
    let id = traffic::ID;
    let install = || Action::Install {
        id: id.into(),
        version: Version::new(0, 1, 0),
    };
    let uninstall = |delete_data| Action::Uninstall {
        id: id.into(),
        delete_data,
    };
    assert!(matches!(
        market.store.traffic_db(),
        Err(Failure::Unavailable)
    ));
    let feed = market.refresh(Scenario::Traffic).unwrap();
    let offers = market.snapshot(feed).unwrap().offers;
    assert_eq!(offers[0].name, "流量监控");
    assert_eq!(
        offers[0].permissions,
        [
            catalog::Permission::BackgroundService,
            catalog::Permission::SystemTraffic,
        ]
    );
    apply(&mut market, Scenario::Traffic, install()).unwrap();
    let (db, running) = market.store.traffic_db().unwrap();
    assert!(running);
    let count: i64 = db
        .query_row("SELECT COUNT(*) FROM traffic_coverage", [], |r| r.get(0))
        .unwrap();
    assert!(count > 0);
    db.execute(
        "INSERT INTO traffic_rules (kind,target,direction,threshold,latched,evaluated_through)
         VALUES ('application','magpie.exe','upload',1048576,1,0)",
        [],
    )
    .unwrap();
    apply(&mut market, Scenario::Traffic, uninstall(false)).unwrap();
    assert!(matches!(
        market.store.traffic_db(),
        Err(Failure::Unavailable)
    ));
    drop(market);
    let mut market = directory.open();
    apply(&mut market, Scenario::Traffic, install()).unwrap();
    let (db, _) = market.store.traffic_db().unwrap();
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM traffic_coverage", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        count
    );
    assert!(
        db.query_row("SELECT latched FROM traffic_rules", [], |r| r
            .get::<_, bool>(0))
            .unwrap()
    );
    apply(&mut market, Scenario::Traffic, uninstall(true)).unwrap();
    apply(&mut market, Scenario::Traffic, install()).unwrap();
    let (db, _) = market.store.traffic_db().unwrap();
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM traffic_rules", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn traffic_update_is_retryable_and_preserves_history_and_rules() {
    let directory = Directory::new();
    let mut market = directory.open();
    let id = traffic::ID;
    apply(
        &mut market,
        Scenario::Traffic,
        Action::Install {
            id: id.into(),
            version: Version::new(0, 1, 0),
        },
    )
    .unwrap();
    let (db, _) = market.store.traffic_db().unwrap();
    let recorded: i64 = db
        .query_row("SELECT COUNT(*) FROM traffic_coverage", [], |r| r.get(0))
        .unwrap();
    db.execute(
        "INSERT INTO traffic_rules (kind,target,direction,threshold,latched,evaluated_through)
         VALUES ('physical_total','','total',1048576,1,0)",
        [],
    )
    .unwrap();
    let update = || Action::Update {
        id: id.into(),
        version: Version::new(0, 2, 0),
    };
    assert!(matches!(
        apply(&mut market, Scenario::TrafficHealthFailed, update()),
        Err(Failure::HealthTimeout)
    ));
    assert_eq!(market.store.installed().unwrap()[0].version, "0.1.0");
    assert_eq!(market.store.data(id).unwrap().unwrap().format, 1);
    apply(&mut market, Scenario::TrafficUpdate, update()).unwrap();
    assert_eq!(market.store.installed().unwrap()[0].version, "0.2.0");
    assert_eq!(market.store.data(id).unwrap().unwrap().format, 2);
    let (db, _) = market.store.traffic_db().unwrap();
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM traffic_coverage", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        recorded
    );
    assert!(
        db.query_row("SELECT latched FROM traffic_rules", [], |r| r
            .get::<_, bool>(0))
            .unwrap()
    );
}

#[test]
fn traffic_update_faults_are_distinct_and_keep_the_previous_release_running() {
    let directory = Directory::new();
    let mut market = directory.open();
    let id = traffic::ID;
    apply(
        &mut market,
        Scenario::Traffic,
        Action::Install {
            id: id.into(),
            version: Version::new(0, 1, 0),
        },
    )
    .unwrap();
    let (db, _) = market.store.traffic_db().unwrap();
    db.execute(
        "INSERT INTO traffic_rules (kind,target,direction,threshold,latched,evaluated_through)
         VALUES ('physical_total','','total',1048576,1,0)",
        [],
    )
    .unwrap();
    let rules: i64 = db
        .query_row("SELECT COUNT(*) FROM traffic_rules", [], |r| r.get(0))
        .unwrap();
    let prior = market.store.installed().unwrap();
    let prior_data = market.store.data(id).unwrap();
    let update = || Action::Update {
        id: id.into(),
        version: Version::new(0, 2, 0),
    };
    for (scenario, error) in [
        (Scenario::TrafficDownloadFailed, Failure::DownloadFailed),
        (Scenario::TrafficBadPackage, Failure::InvalidPackage),
        (Scenario::TrafficCancelled, Failure::AuthorizationCancelled),
        (Scenario::TrafficHealthFailed, Failure::HealthTimeout),
        (Scenario::BadSignature, Failure::CatalogSignature),
        (Scenario::Expired, Failure::CatalogExpired),
    ] {
        assert!(matches!(apply(&mut market, scenario, update()), Err(actual) if actual == error));
        assert_eq!(market.store.installed().unwrap(), prior);
        assert_eq!(market.store.data(id).unwrap(), prior_data);
        let (db, running) = market.store.traffic_db().unwrap();
        assert!(running);
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM traffic_rules", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            rules
        );
    }
    assert_eq!(
        apply(&mut market, Scenario::TrafficUpdate, update())
            .unwrap()
            .installed[0]
            .current
            .version,
        "0.2.0"
    );
}

#[test]
fn host_rollback_stops_the_plugin_keeps_data_and_resumes_after_upgrade() {
    let directory = Directory::new();
    let mut market = directory.open();
    let id = traffic::ID;
    apply(
        &mut market,
        Scenario::Traffic,
        Action::Install {
            id: id.into(),
            version: Version::new(0, 1, 0),
        },
    )
    .unwrap();
    apply(
        &mut market,
        Scenario::Traffic,
        Action::SetEnabled {
            id: id.into(),
            enabled: false,
        },
    )
    .unwrap();
    let prior = market.store.installed().unwrap();
    let prior_data = market.store.data(id).unwrap();
    drop(market);

    for (host, state) in [
        (Version::new(0, 3, 0), HostState::HostTooOld),
        (Version::new(0, 5, 0), HostState::HostUnsupported),
    ] {
        let mut market = Market::open(&directory.0, host.clone()).unwrap();
        let feed = market.refresh(Scenario::HostRollback).unwrap();
        let snapshot = market.snapshot(feed).unwrap();
        assert_eq!(snapshot.host, host.to_string());
        assert_eq!(snapshot.installed[0].host_state, state);
        assert!(snapshot.installed[0].current.host_stopped);
        assert!(!snapshot.offers[0].compatible);
        assert!(matches!(
            market.store.traffic_db(),
            Err(Failure::Unavailable)
        ));
        assert!(matches!(
            apply(
                &mut market,
                Scenario::HostRollback,
                Action::SetEnabled {
                    id: id.into(),
                    enabled: true,
                },
            ),
            Err(Failure::Incompatible)
        ));
        assert!(matches!(
            apply(
                &mut market,
                Scenario::HostRollback,
                Action::Update {
                    id: id.into(),
                    version: Version::new(0, 2, 0),
                },
            ),
            Err(Failure::Incompatible)
        ));
        assert_eq!(market.store.data(id).unwrap(), prior_data);
        assert!(!market.store.installed().unwrap()[0].enabled);
    }

    let mut market = directory.open();
    let feed = market.refresh(Scenario::TrafficUpdate).unwrap();
    let snapshot = market.snapshot(feed).unwrap();
    assert_eq!(snapshot.installed[0].host_state, HostState::Compatible);
    assert!(!snapshot.installed[0].current.host_stopped);
    assert_eq!(market.store.installed().unwrap(), prior);
    assert_eq!(market.store.data(id).unwrap(), prior_data);
    apply(
        &mut market,
        Scenario::TrafficUpdate,
        Action::SetEnabled {
            id: id.into(),
            enabled: true,
        },
    )
    .unwrap();
    assert!(market.store.traffic_db().unwrap().1);
}
