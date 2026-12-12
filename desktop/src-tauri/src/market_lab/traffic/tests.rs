use super::*;

fn db() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("PRAGMA foreign_keys = ON").unwrap();
    create_schema(&db).unwrap();
    db
}

fn app(tx: &Transaction<'_>, minute: i64, bytes: i64) {
    replace_minute(
        tx,
        minute,
        Kind::Application,
        &[Counter {
            target: "magpie.exe",
            upload: bytes,
            download: 0,
            physical: false,
        }],
    )
    .unwrap();
}

#[test]
fn hourly_physical_and_application_totals_have_independent_coverage() {
    let mut db = db();
    let tx = db.transaction().unwrap();
    app(&tx, 100, 40);
    app(&tx, 102, 12);
    replace_minute(
        &tx,
        100,
        Kind::Interface,
        &[
            Counter {
                target: "Wi-Fi",
                upload: 30,
                download: 15,
                physical: true,
            },
            Counter {
                target: "TUN",
                upload: 40,
                download: 0,
                physical: false,
            },
        ],
    )
    .unwrap();
    replace_minute(&tx, 101, Kind::Interface, &[]).unwrap();
    let summary = hours(&tx, 100, 103).unwrap();
    assert_eq!(
        (summary[0].app_minutes, summary[0].interface_minutes),
        (2, 2)
    );
    assert_eq!(
        (summary[0].physical_upload, summary[0].physical_download),
        (30, 15)
    );
    let detail = hour_detail(&tx, 100, 103).unwrap();
    assert_eq!(detail.applications[0].upload, 52);
    assert_eq!(detail.interfaces.len(), 2);
    assert_eq!(detail.interfaces[0].target, "TUN");
    assert!(!detail.interfaces[0].physical);
    assert_eq!(hour_detail(&tx, 103, 104).unwrap().app_minutes, 0);
}

#[test]
fn complete_windows_rearm_once_and_late_corrections_only_change_history() {
    let mut db = db();
    let tx = db.transaction().unwrap();
    rules::add(
        &tx,
        59,
        rules::Scope::Application,
        "magpie.exe",
        rules::Direction::Upload,
        4,
    )
    .unwrap();
    for minute in 0..59 {
        app(&tx, minute, 0);
    }
    app(&tx, 59, 4 * MIB);
    rules::evaluate(&tx, 59).unwrap();
    assert!(rules::alerts(&tx).unwrap().is_empty());
    app(&tx, 60, 5 * MIB);
    rules::evaluate(&tx, 60).unwrap();
    assert_eq!(rules::alerts(&tx).unwrap().len(), 1);
    app(&tx, 60, 7 * MIB);
    rules::evaluate(&tx, 60).unwrap();
    assert_eq!(
        hour_detail(&tx, 60, 61).unwrap().applications[0].upload,
        7 * MIB
    );
    assert_eq!(rules::alerts(&tx).unwrap().len(), 1);

    for minute in 61..121 {
        // Minute 61 is missing. The application latch remains active.
        if minute > 61 {
            app(&tx, minute, 0);
        }
        rules::evaluate(&tx, minute).unwrap();
    }
    assert!(
        tx.query_row("SELECT latched FROM traffic_rules", [], |r| r
            .get::<_, bool>(0))
            .unwrap()
    );
    app(&tx, 121, 0);
    rules::evaluate(&tx, 121).unwrap();
    assert!(
        !tx.query_row("SELECT latched FROM traffic_rules", [], |r| r
            .get::<_, bool>(0))
            .unwrap()
    );
    app(&tx, 122, 5 * MIB);
    app(&tx, 123, 4 * MIB);
    rules::evaluate(&tx, 122).unwrap();
    rules::evaluate(&tx, 123).unwrap();
    assert_eq!(rules::alerts(&tx).unwrap().len(), 2);
}

#[test]
fn interface_rule_uses_its_own_coverage_target_and_direction() {
    let mut db = db();
    let tx = db.transaction().unwrap();
    rules::add(
        &tx,
        59,
        rules::Scope::Interface,
        "Wi-Fi",
        rules::Direction::Download,
        1,
    )
    .unwrap();
    for minute in 0..60 {
        app(&tx, minute, 10 * MIB);
        if minute != 59 {
            replace_minute(&tx, minute, Kind::Interface, &[]).unwrap();
        }
    }
    rules::evaluate(&tx, 59).unwrap();
    assert!(rules::alerts(&tx).unwrap().is_empty());
    replace_minute(
        &tx,
        59,
        Kind::Interface,
        &[
            Counter {
                target: "TUN",
                upload: 0,
                download: 10 * MIB,
                physical: false,
            },
            Counter {
                target: "Wi-Fi",
                upload: 10 * MIB,
                download: 0,
                physical: true,
            },
        ],
    )
    .unwrap();
    replace_minute(
        &tx,
        60,
        Kind::Interface,
        &[Counter {
            target: "Wi-Fi",
            upload: 0,
            download: 2 * MIB,
            physical: true,
        }],
    )
    .unwrap();
    rules::evaluate(&tx, 60).unwrap();
    assert_eq!(rules::alerts(&tx).unwrap().len(), 1);
}

#[test]
fn retention_and_clear_remove_records_but_preserve_rule_state() {
    let mut db = db();
    let tx = db.transaction().unwrap();
    app(&tx, 100, 0);
    app(&tx, 101, 0);
    rules::add(
        &tx,
        100,
        rules::Scope::Application,
        "magpie.exe",
        rules::Direction::Upload,
        2,
    )
    .unwrap();
    prune(&tx, RETENTION_SECONDS + 100 * 60 + 1).unwrap();
    assert_eq!(hour_detail(&tx, 100, 101).unwrap().app_minutes, 0);
    assert_eq!(hour_detail(&tx, 101, 102).unwrap().app_minutes, 1);
    clear(&tx).unwrap();
    assert_eq!(hour_detail(&tx, 101, 102).unwrap().app_minutes, 0);
    assert_eq!(rules::list(&tx).unwrap().len(), 1);
}

#[test]
fn physical_total_combines_both_directions_without_adding_virtual_or_app_traffic() {
    let mut db = db();
    let tx = db.transaction().unwrap();
    rules::add(
        &tx,
        59,
        rules::Scope::PhysicalTotal,
        "",
        rules::Direction::Total,
        5,
    )
    .unwrap();
    for minute in 0..59 {
        app(&tx, minute, 100 * MIB);
        replace_minute(
            &tx,
            minute,
            Kind::Interface,
            &[Counter {
                target: "TUN",
                upload: 50 * MIB,
                download: 50 * MIB,
                physical: false,
            }],
        )
        .unwrap();
    }
    let (counter, cables) = (
        Counter {
            target: "Wi-Fi",
            upload: 2 * MIB,
            download: MIB,
            physical: true,
        },
        Counter {
            target: "Ethernet",
            upload: MIB,
            download: 2 * MIB,
            physical: true,
        },
    );
    replace_minute(&tx, 59, Kind::Interface, &[counter, cables]).unwrap();
    rules::evaluate(&tx, 59).unwrap();
    let count: i64 = tx
        .query_row("SELECT bytes FROM traffic_alerts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 6 * MIB);
    rules::evaluate(&tx, 60).unwrap();
    assert_eq!(rules::alerts(&tx).unwrap().len(), 1);
    assert!(
        tx.query_row("SELECT latched FROM traffic_rules", [], |r| r
            .get::<_, bool>(0))
            .unwrap()
    );
}

#[test]
fn existing_database_keeps_rules_alerts_and_evaluation_cursor_after_migration() {
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch("PRAGMA foreign_keys = ON").unwrap();
    let previous = include_str!("schema.sql")
        .replace(", 'physical_total'", "")
        .replace(", 'total'", "");
    db.execute_batch(&previous).unwrap();
    db.execute_batch(
        "INSERT INTO traffic_rules VALUES (8,'application','magpie.exe','upload',1048576,1,110);
         INSERT INTO traffic_alerts VALUES (8,109,2097152);",
    )
    .unwrap();
    create_schema(&db).unwrap();
    create_schema(&db).unwrap();
    let tx = db.transaction().unwrap();
    let existing = tx
        .query_row(
            "SELECT kind,target,direction,latched,evaluated_through FROM traffic_rules WHERE id=8",
            [],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, bool>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(
        existing,
        (
            "application".into(),
            "magpie.exe".into(),
            "upload".into(),
            true,
            110
        )
    );
    assert_eq!(rules::alerts(&tx).unwrap().len(), 1);
    rules::add(
        &tx,
        111,
        rules::Scope::PhysicalTotal,
        "",
        rules::Direction::Total,
        100,
    )
    .unwrap();
    assert_eq!(rules::list(&tx).unwrap().len(), 2);
    assert_eq!(
        tx.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| r
            .get::<_, i64>(
            0
        ))
        .unwrap(),
        0
    );
}
