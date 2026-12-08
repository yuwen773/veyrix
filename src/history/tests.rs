use super::*;

use chrono::{TimeDelta, TimeZone};
use veyrix_proto::{HistoryAvailability, HistoryQuery, HistoryRange};

fn memory_db(wall_ms: i64) -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    conn.pragma_update(None, "foreign_keys", "ON").unwrap();
    conn.execute_batch(include_str!("schema.sql")).unwrap();
    conn.execute(
        "INSERT INTO history_meta (id, collected_since_ms) VALUES (1, ?1)",
        [wall_ms],
    )
    .unwrap();
    conn
}

fn record(conn: &mut Connection, tracker: &mut Tracker, input: Event, wall_ms: i64, at: Instant) {
    let tx = conn.transaction().unwrap();
    tracker
        .record(
            &tx,
            TimedEvent {
                event: input,
                wall_ms,
                monotonic: at,
                seq: 0,
            },
        )
        .unwrap();
    tx.commit().unwrap();
}

fn noon(date: NaiveDate) -> i64 {
    Local
        .from_local_datetime(&date.and_hms_opt(12, 0, 0).unwrap())
        .single()
        .unwrap()
        .timestamp_millis()
}

#[test]
fn multiple_actions_stay_in_one_episode_and_count_on_its_start_day() {
    let today = Local::now().date_naive();
    let yesterday = today - TimeDelta::days(1);
    let started = Instant::now();
    let mut conn = memory_db(noon(yesterday));
    let mut tracker = Tracker::default();
    record(
        &mut conn,
        &mut tracker,
        Event::Online,
        noon(yesterday),
        started,
    );
    record(
        &mut conn,
        &mut tracker,
        Event::Fault { initial: false },
        noon(yesterday),
        started,
    );
    let id = tracker.active.as_ref().unwrap().id.clone();
    for (kind, result, cause) in [
        (StepKind::WifiReconnect, StepResult::Issued, Cause::Guard),
        (StepKind::PortalAuth, StepResult::Accepted, Cause::Guard),
        (
            StepKind::PortalRecheck,
            StepResult::LoginRequired,
            Cause::None,
        ),
    ] {
        record(
            &mut conn,
            &mut tracker,
            Event::Step {
                kind,
                result,
                cause,
            },
            noon(today),
            started,
        );
    }
    record(
        &mut conn,
        &mut tracker,
        Event::Online,
        noon(today),
        started + Duration::from_secs(5),
    );
    let response = db::query(
        &mut conn,
        HistoryQuery::Overview {
            range: HistoryRange::Last7Days,
        },
        today,
        false,
    )
    .unwrap();
    let HistoryResponse::Overview { availability, days } = response else {
        panic!("unexpected response");
    };
    assert_eq!(availability, HistoryAvailability::Available);
    assert_eq!(days[5].interruptions, Some(1));
    assert_eq!(days[5].confirmed_recoveries, Some(1));
    assert_eq!(days[6].interruptions, Some(0));
    assert_eq!(days[0].interruptions, None);
    let response = db::query(
        &mut conn,
        HistoryQuery::EpisodeDetails { id, after: None },
        today,
        false,
    )
    .unwrap();
    let HistoryResponse::EpisodeDetails { episode, steps, .. } = response else {
        panic!("missing episode");
    };
    assert_eq!(episode.state, EpisodeState::RecoveredWithGuard);
    assert_eq!(episode.elapsed_ms, Some(5000));
    assert_eq!(steps.len(), 4);
    assert_eq!(steps[3].kind, StepKind::InternetVerified);
}

#[test]
fn initial_fault_is_listed_without_counting_and_uses_monotonic_elapsed() {
    let today = Local::now().date_naive();
    let wall = noon(today);
    let at = Instant::now();
    let mut conn = memory_db(wall);
    let mut tracker = Tracker::default();
    record(
        &mut conn,
        &mut tracker,
        Event::Fault { initial: false },
        wall,
        at,
    );
    assert!(tracker.active.is_none());
    record(
        &mut conn,
        &mut tracker,
        Event::Fault { initial: true },
        wall,
        at,
    );
    record(
        &mut conn,
        &mut tracker,
        Event::Online,
        wall - 500,
        at + Duration::from_secs(2),
    );
    let response = db::query(
        &mut conn,
        HistoryQuery::Overview {
            range: HistoryRange::Today,
        },
        today,
        false,
    )
    .unwrap();
    let HistoryResponse::Overview { days, .. } = response else {
        panic!("unexpected response");
    };
    assert_eq!(days[0].interruptions, Some(0));
    assert_eq!(days[0].confirmed_recoveries, Some(0));
    let response = db::query(
        &mut conn,
        HistoryQuery::Episodes {
            range: HistoryRange::Last7Days,
            date: Some(today.to_string()),
            before: None,
        },
        today,
        false,
    )
    .unwrap();
    let HistoryResponse::Episodes { episodes, .. } = response else {
        panic!("missing episodes");
    };
    assert_eq!(episodes.len(), 1);
    assert_eq!(episodes[0].origin, EpisodeOrigin::InitialFault);
    assert_eq!(episodes[0].state, EpisodeState::RecoveredObserved);
    assert_eq!(episodes[0].finished_at_ms, Some(wall - 500));
    assert_eq!(episodes[0].elapsed_ms, Some(2000));
}

#[test]
fn full_history_queue_marks_gap_without_waiting_for_writer() {
    let (tx, rx) = mpsc::sync_channel(1);
    let health = Arc::new(Health {
        online: AtomicBool::new(true),
        gap_since: AtomicI64::new(NO_GAP),
        writing_gap: AtomicBool::new(false),
    });
    let mut history = History {
        tx,
        next_seq: 0,
        shared: health.clone(),
    };
    history.emit(Event::Online, Instant::now());
    history.emit(Event::Fault { initial: false }, Instant::now());
    assert_ne!(health.gap_since.load(Ordering::Acquire), NO_GAP);
    assert_eq!(rx.try_recv().unwrap().seq, 1);
    history.emit(Event::Online, Instant::now());
    assert_eq!(rx.try_recv().unwrap().seq, 3);
}

#[test]
fn sqlite_full_and_pending_gap_hide_incomplete_daily_counts() {
    let today = Local::now().date_naive();
    let wall = noon(today);
    let mut conn = memory_db(wall);
    let pages: i64 = conn
        .pragma_query_value(None, "page_count", |row| row.get(0))
        .unwrap();
    conn.pragma_update(None, "max_page_count", pages).unwrap();
    let error = conn
        .execute("CREATE TABLE causes_full (payload BLOB)", [])
        .unwrap_err();
    assert_eq!(
        error.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DiskFull)
    );
    let response = db::query(
        &mut conn,
        HistoryQuery::Overview {
            range: HistoryRange::Today,
        },
        today,
        true,
    )
    .unwrap();
    let HistoryResponse::Overview { days, availability } = response else {
        panic!("missing stats");
    };
    assert_eq!(availability, HistoryAvailability::Partial);
    assert_eq!(days[0].interruptions, None);
    db::record_gap(&conn, wall, wall).unwrap();
    let response = db::query(
        &mut conn,
        HistoryQuery::Overview {
            range: HistoryRange::Today,
        },
        today,
        false,
    )
    .unwrap();
    let HistoryResponse::Overview { days, availability } = response else {
        panic!("missing stats");
    };
    assert_eq!(availability, HistoryAvailability::Partial);
    assert_eq!(days[0].confirmed_recoveries, None);
}

#[test]
fn sqlite_write_lock_defers_history_without_extending_the_write_budget() {
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).unwrap();
    let root = std::env::temp_dir().join(format!(
        "veyrix-history-lock-{:032x}",
        u128::from_be_bytes(random)
    ));
    let store = Store::at(root);
    store.ensure_dirs().unwrap();
    let mut writer = db::open(&store, true).unwrap();
    let blocker = Connection::open(store.history_path()).unwrap();
    blocker.execute_batch("BEGIN IMMEDIATE").unwrap();

    let today = Local::now().date_naive();
    let wall_ms = noon(today);
    let input = TimedEvent {
        event: Event::Fault { initial: true },
        wall_ms,
        monotonic: Instant::now(),
        seq: 1,
    };
    let tracker = Tracker::default();
    let outcome = apply(
        &mut writer,
        &tracker,
        Some(input),
        today,
        Some(today),
        NO_GAP,
        wall_ms,
    );
    assert!(outcome.is_err());
    assert_eq!(tracker.last_seq, 0);
    assert!(tracker.active.is_none());

    blocker.execute_batch("ROLLBACK").unwrap();
    let next = apply(
        &mut writer,
        &tracker,
        Some(input),
        today,
        Some(today),
        wall_ms,
        wall_ms,
    )
    .unwrap();
    assert!(next.active.is_some());
    assert_eq!(next.last_seq, 1);

    drop(blocker);
    drop(writer);
    let mut writer = db::open(&store, true).unwrap();
    let response = db::query(
        &mut writer,
        HistoryQuery::Episodes {
            range: HistoryRange::Today,
            date: None,
            before: None,
        },
        today,
        false,
    )
    .unwrap();
    let HistoryResponse::Episodes {
        availability,
        episodes,
        ..
    } = response
    else {
        panic!("missing episodes");
    };
    assert_eq!(availability, HistoryAvailability::Partial);
    assert_eq!(episodes[0].state, EpisodeState::ObservationEnded);
    assert_eq!(episodes[0].elapsed_ms, None);
    drop(writer);
    std::fs::remove_dir_all(store.root()).unwrap();
}
