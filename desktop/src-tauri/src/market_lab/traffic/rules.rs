use super::{Failure, HOUR, Kind, MIB, demo};
use rusqlite::{Transaction, params};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    PhysicalTotal,
    Application,
    Interface,
}

impl Scope {
    fn as_str(self) -> &'static str {
        match self {
            Self::PhysicalTotal => "physical_total",
            Self::Application => "application",
            Self::Interface => "interface",
        }
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Upload,
    Download,
    Total,
}

impl Direction {
    fn as_str(self) -> &'static str {
        match self {
            Self::Upload => "upload",
            Self::Download => "download",
            Self::Total => "total",
        }
    }
}

#[derive(Serialize)]
pub struct RuleView {
    id: i64,
    kind: String,
    target: String,
    direction: String,
    threshold_mib: i64,
    latched: bool,
}

#[derive(Serialize)]
pub struct Alert {
    rule_id: i64,
    minute: i64,
    bytes: i64,
    kind: String,
    target: String,
    direction: String,
}

pub fn add(
    tx: &Transaction<'_>,
    now: i64,
    kind: Scope,
    target: &str,
    direction: Direction,
    threshold_mib: u32,
) -> Result<(), Failure> {
    let known_target = match kind {
        Scope::PhysicalTotal => target.is_empty(),
        Scope::Application => demo::has_target(Kind::Application, target),
        Scope::Interface => demo::has_target(Kind::Interface, target),
    };
    if threshold_mib == 0 || !known_target {
        return Err(Failure::Unavailable);
    }
    tx.execute(
        "INSERT INTO traffic_rules (kind,target,direction,threshold,evaluated_through) VALUES (?1,?2,?3,?4,?5)",
        params![kind.as_str(), target, direction.as_str(), i64::from(threshold_mib) * MIB, now - 1],
    )?;
    Ok(())
}

pub fn delete(tx: &Transaction<'_>, id: i64) -> Result<(), Failure> {
    tx.execute("DELETE FROM traffic_rules WHERE id = ?1", [id])?;
    Ok(())
}

pub fn list(tx: &Transaction<'_>) -> Result<Vec<RuleView>, Failure> {
    let mut stmt = tx.prepare(
        "SELECT id,kind,target,direction,threshold,latched FROM traffic_rules ORDER BY id",
    )?;
    let result = stmt.query_map([], |row| {
        Ok(RuleView {
            id: row.get(0)?,
            kind: row.get(1)?,
            target: row.get(2)?,
            direction: row.get(3)?,
            threshold_mib: row.get::<_, i64>(4)? / MIB,
            latched: row.get(5)?,
        })
    })?;
    result.collect::<rusqlite::Result<_>>().map_err(Into::into)
}

pub fn alerts(tx: &Transaction<'_>) -> Result<Vec<Alert>, Failure> {
    let mut stmt = tx.prepare(
        "SELECT a.rule_id, a.minute, a.bytes, r.kind, r.target, r.direction FROM traffic_alerts a
         JOIN traffic_rules r ON r.id = a.rule_id ORDER BY a.minute DESC, a.rule_id DESC LIMIT 20",
    )?;
    let result = stmt.query_map([], |row| {
        Ok(Alert {
            rule_id: row.get(0)?,
            minute: row.get(1)?,
            bytes: row.get(2)?,
            kind: row.get(3)?,
            target: row.get(4)?,
            direction: row.get(5)?,
        })
    })?;
    result.collect::<rusqlite::Result<_>>().map_err(Into::into)
}

pub fn evaluate(tx: &Transaction<'_>, through: i64) -> Result<(), Failure> {
    let start = through - HOUR + 1;
    let mut pending = tx.prepare(
        "SELECT id, kind, target, direction, threshold, latched FROM traffic_rules
         WHERE evaluated_through < ?1",
    )?;
    let items = pending
        .query_map([through], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, bool>(5)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    for (id, kind, target, direction, threshold, mut latched) in items {
        let physical_total = kind == Scope::PhysicalTotal.as_str();
        let source = if physical_total {
            Kind::Interface.as_str()
        } else {
            &kind
        };
        let count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM traffic_coverage WHERE kind = ?1 AND minute BETWEEN ?2 AND ?3",
            params![source, start, through],
            |r| r.get(0),
        )?;
        if count == HOUR {
            let bytes: i64 = tx.query_row(
                "SELECT COALESCE(SUM(CASE ?1 WHEN 'upload' THEN upload
                            WHEN 'download' THEN download ELSE upload + download END), 0)
                 FROM traffic_counters WHERE kind = ?2 AND minute BETWEEN ?3 AND ?4
                 AND ((?5 AND physical) OR (NOT ?5 AND target = ?6))",
                params![direction, source, start, through, physical_total, target],
                |r| r.get(0),
            )?;
            if bytes > threshold && !latched {
                tx.execute(
                    "INSERT INTO traffic_alerts VALUES (?1,?2,?3)",
                    params![id, through, bytes],
                )?;
            }
            latched = bytes > threshold;
        }
        // Incomplete windows advance the cursor without changing the latch.
        // A late correction to an evaluated minute updates history only.
        tx.execute(
            "UPDATE traffic_rules SET latched = ?1, evaluated_through = ?2 WHERE id = ?3",
            params![latched, through, id],
        )?;
    }
    Ok(())
}
