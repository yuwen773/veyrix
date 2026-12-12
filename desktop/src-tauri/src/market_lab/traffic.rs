//! Traffic statistics from completed UTC minute snapshots.
//!
//! The lab supplies deterministic aggregates. A service may supply these
//! same snapshots once its ETW identity and counting semantics are verified.

mod demo;
mod rules;

use super::{Failure, root, store::Store};
use rusqlite::{Connection, Transaction, params};
use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};
use tauri::WebviewWindow;

pub const ID: &str = "traffic-monitor";
const MIB: i64 = 1024 * 1024;
const HOUR: i64 = 60;
const RETENTION_SECONDS: i64 = 14 * 24 * 60 * 60;
const MAX_RANGE: i64 = 8 * 24 * 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Application,
    Interface,
}

impl Kind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Application => "application",
            Self::Interface => "interface",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "application" => Some(Self::Application),
            "interface" => Some(Self::Interface),
            _ => None,
        }
    }
}

struct Counter<'a> {
    target: &'a str,
    upload: i64,
    download: i64,
    physical: bool,
}

#[derive(Default, Serialize)]
struct Hour {
    start: i64,
    end: i64,
    app_minutes: i64,
    interface_minutes: i64,
    physical_upload: i64,
    physical_download: i64,
}

#[derive(Serialize)]
struct TargetTotal {
    target: String,
    upload: i64,
    download: i64,
    physical: bool,
}

#[derive(Serialize)]
pub struct HourDetail {
    app_minutes: i64,
    interface_minutes: i64,
    applications: Vec<TargetTotal>,
    interfaces: Vec<TargetTotal>,
}

#[derive(Serialize)]
pub struct Summary {
    enabled: bool,
    clock: i64,
    hours: Vec<Hour>,
    targets: Vec<demo::Target>,
    rules: Vec<rules::RuleView>,
    alerts: Vec<rules::Alert>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Mutation {
    Sample {
        mode: demo::SampleMode,
    },
    AddRule {
        kind: rules::Scope,
        target: String,
        direction: rules::Direction,
        threshold_mib: u32,
    },
    DeleteRule {
        id: i64,
    },
    Clear,
}

pub(super) fn create_schema(db: &Connection) -> Result<(), Failure> {
    match db.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))? {
        0 => {
            let tx = db.unchecked_transaction()?;
            let has_rules: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'traffic_rules')",
                [],
                |row| row.get(0),
            )?;
            if has_rules {
                tx.execute_batch(
                    "ALTER TABLE traffic_alerts RENAME TO traffic_alerts_previous;
                     ALTER TABLE traffic_rules RENAME TO traffic_rules_previous;",
                )?;
            }
            tx.execute_batch(include_str!("traffic/schema.sql"))?;
            if has_rules {
                tx.execute_batch(
                    "INSERT INTO traffic_rules (id,kind,target,direction,threshold,latched,evaluated_through)
                         SELECT id,kind,target,direction,threshold,latched,evaluated_through FROM traffic_rules_previous;
                     INSERT INTO traffic_alerts (rule_id,minute,bytes)
                         SELECT rule_id,minute,bytes FROM traffic_alerts_previous;
                     DROP TABLE traffic_alerts_previous;
                     DROP TABLE traffic_rules_previous;",
                )?;
            }
            tx.pragma_update(None, "user_version", 1)?;
            tx.commit()?;
            Ok(())
        }
        1 => Ok(()),
        _ => Err(Failure::Storage),
    }
}

fn wall_seconds() -> Result<i64, Failure> {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Failure::Internal)?
            .as_secs(),
    )
    .map_err(|_| Failure::Internal)
}

fn cutoff(seconds: i64) -> i64 {
    // Drop a boundary minute once any part of it exceeds the retention limit.
    (seconds - RETENTION_SECONDS + 59).div_euclid(60)
}

fn prune(tx: &Transaction<'_>, seconds: i64) -> Result<(), Failure> {
    let start = cutoff(seconds);
    tx.execute("DELETE FROM traffic_coverage WHERE minute < ?1", [start])?;
    tx.execute("DELETE FROM traffic_alerts WHERE minute < ?1", [start])?;
    Ok(())
}

pub(super) fn on_resume(tx: &Transaction<'_>) -> Result<(), Failure> {
    let wall = wall_seconds()?;
    tx.execute(
        "UPDATE traffic_clock SET minute = MAX(minute, ?1) WHERE slot = 1",
        [wall.div_euclid(60)],
    )?;
    prune(tx, wall)
}

pub(super) fn on_install(tx: &Transaction<'_>, resume: bool) -> Result<(), Failure> {
    let seconds = wall_seconds()?;
    let minute = seconds.div_euclid(60);
    if tx.execute(
        "INSERT OR IGNORE INTO traffic_clock VALUES (1, ?1)",
        [minute],
    )? != 0
    {
        demo::seed(tx, minute)?;
    } else if resume {
        return on_resume(tx);
    }
    prune(tx, seconds)
}

pub(super) fn purge(tx: &Transaction<'_>) -> Result<(), Failure> {
    clear(tx)?;
    tx.execute("DELETE FROM traffic_rules", [])?;
    tx.execute("DELETE FROM traffic_clock", [])?;
    Ok(())
}

fn clear(tx: &Transaction<'_>) -> Result<(), Failure> {
    tx.execute("DELETE FROM traffic_coverage", [])?;
    tx.execute("DELETE FROM traffic_alerts", [])?;
    Ok(())
}

fn fixture_minute(tx: &Transaction<'_>) -> Result<i64, Failure> {
    Ok(
        tx.query_row("SELECT minute FROM traffic_clock WHERE slot = 1", [], |r| {
            r.get(0)
        })?,
    )
}

fn replace_minute(
    tx: &Transaction<'_>,
    minute: i64,
    kind: Kind,
    rows: &[Counter<'_>],
) -> Result<(), Failure> {
    // An empty snapshot is a covered minute with zero traffic.
    tx.execute(
        "INSERT OR IGNORE INTO traffic_coverage VALUES (?1, ?2)",
        params![minute, kind.as_str()],
    )?;
    tx.execute(
        "DELETE FROM traffic_counters WHERE minute = ?1 AND kind = ?2",
        params![minute, kind.as_str()],
    )?;
    let mut insert =
        tx.prepare_cached("INSERT INTO traffic_counters VALUES (?1, ?2, ?3, ?4, ?5, ?6)")?;
    for row in rows {
        insert.execute(params![
            minute,
            kind.as_str(),
            row.target,
            row.upload,
            row.download,
            row.physical
        ])?;
    }
    Ok(())
}

fn hours(tx: &Transaction<'_>, start: i64, end: i64) -> Result<Vec<Hour>, Failure> {
    let mut hours = (start..end)
        .step_by(HOUR as usize)
        .map(|start| Hour {
            start,
            end: (start + HOUR).min(end),
            ..Hour::default()
        })
        .collect::<Vec<_>>();
    let mut coverage = tx.prepare(
        "SELECT (minute - ?1) / 60, kind, COUNT(*) FROM traffic_coverage
         WHERE minute >= ?1 AND minute < ?2 GROUP BY 1, 2",
    )?;
    let mut rows = coverage.query(params![start, end])?;
    while let Some(row) = rows.next()? {
        let hour = hours
            .get_mut(usize::from(row.get::<_, u16>(0)?))
            .ok_or(Failure::Storage)?;
        match Kind::parse(&row.get::<_, String>(1)?).ok_or(Failure::Storage)? {
            Kind::Application => hour.app_minutes = row.get(2)?,
            Kind::Interface => hour.interface_minutes = row.get(2)?,
        }
    }
    let mut traffic = tx.prepare(
        "SELECT (minute - ?1) / 60, SUM(upload), SUM(download) FROM traffic_counters
         WHERE minute >= ?1 AND minute < ?2 AND kind = 'interface' AND physical GROUP BY 1",
    )?;
    let mut rows = traffic.query(params![start, end])?;
    while let Some(row) = rows.next()? {
        let hour = hours
            .get_mut(usize::from(row.get::<_, u16>(0)?))
            .ok_or(Failure::Storage)?;
        hour.physical_upload = row.get(1)?;
        hour.physical_download = row.get(2)?;
    }
    Ok(hours)
}

fn hour_detail(tx: &Transaction<'_>, start: i64, end: i64) -> Result<HourDetail, Failure> {
    let counts = hours(tx, start, end)?;
    let mut detail = HourDetail {
        app_minutes: counts.first().map_or(0, |hour| hour.app_minutes),
        interface_minutes: counts.first().map_or(0, |hour| hour.interface_minutes),
        applications: Vec::new(),
        interfaces: Vec::new(),
    };
    let mut totals = tx.prepare(
        "SELECT kind, target, SUM(upload), SUM(download), MAX(physical) FROM traffic_counters
         WHERE minute >= ?1 AND minute < ?2 GROUP BY kind, target ORDER BY SUM(upload) DESC, target",
    )?;
    let mut rows = totals.query(params![start, end])?;
    while let Some(row) = rows.next()? {
        let total = TargetTotal {
            target: row.get(1)?,
            upload: row.get(2)?,
            download: row.get(3)?,
            physical: row.get(4)?,
        };
        match Kind::parse(&row.get::<_, String>(0)?).ok_or(Failure::Storage)? {
            Kind::Application => detail.applications.push(total),
            Kind::Interface => detail.interfaces.push(total),
        }
    }
    Ok(detail)
}

fn with_store<T>(
    path: PathBuf,
    op: impl FnOnce(&Transaction<'_>, bool, i64) -> Result<T, Failure>,
) -> Result<T, Failure> {
    let (mut store, _) = Store::open(&path)?;
    let (db, enabled) = store.traffic_db()?;
    let tx = db.transaction()?;
    let wall = wall_seconds()?;
    prune(&tx, wall)?;
    let time = wall.max(fixture_minute(&tx)? * 60);
    let result = op(&tx, enabled, time)?;
    tx.commit()?;
    Ok(result)
}

#[tauri::command]
pub async fn traffic_summary(window: WebviewWindow, start: i64) -> Result<Summary, Failure> {
    let path = root(&window)?;
    tauri::async_runtime::spawn_blocking(move || {
        with_store(path, |tx, enabled, seconds| {
            let clock = seconds.div_euclid(60);
            if start <= 0 || start > clock || clock - start > MAX_RANGE {
                return Err(Failure::Unavailable);
            }
            Ok(Summary {
                enabled,
                clock,
                hours: hours(tx, start, clock)?,
                targets: demo::targets(),
                rules: rules::list(tx)?,
                alerts: rules::alerts(tx)?,
            })
        })
    })
    .await
    .map_err(|_| Failure::Internal)?
}

#[tauri::command]
pub async fn traffic_hour(
    window: WebviewWindow,
    start: i64,
    end: i64,
) -> Result<HourDetail, Failure> {
    let path = root(&window)?;
    tauri::async_runtime::spawn_blocking(move || {
        with_store(path, |tx, _, seconds| {
            let now = seconds.div_euclid(60);
            if start < now - MAX_RANGE || end > now || start >= end || end - start > HOUR {
                return Err(Failure::Unavailable);
            }
            hour_detail(tx, start, end)
        })
    })
    .await
    .map_err(|_| Failure::Internal)?
}

#[tauri::command]
pub async fn traffic_change(window: WebviewWindow, mutation: Mutation) -> Result<(), Failure> {
    let path = root(&window)?;
    tauri::async_runtime::spawn_blocking(move || {
        with_store(path, |tx, enabled, _| {
            let wall = wall_seconds()?;
            let saved = fixture_minute(tx)?;
            // The explicit simulator advances its own cursor. Wall time still
            // determines which history expires and where a resumed run starts.
            let minute = if saved < cutoff(wall) {
                wall.div_euclid(60)
            } else {
                saved
            };
            match mutation {
                Mutation::Sample { mode } if enabled => demo::step(tx, minute, mode),
                Mutation::Sample { .. } => Err(Failure::Unavailable),
                Mutation::AddRule {
                    kind,
                    target,
                    direction,
                    threshold_mib,
                } => rules::add(tx, minute, kind, &target, direction, threshold_mib),
                Mutation::DeleteRule { id } => rules::delete(tx, id),
                Mutation::Clear => clear(tx),
            }
        })
    })
    .await
    .map_err(|_| Failure::Internal)?
}

#[cfg(test)]
mod tests;
