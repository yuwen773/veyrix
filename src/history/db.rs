use std::time::Duration;

use anyhow::{Context, Result, bail};
use chrono::{Local, NaiveDate, TimeDelta, TimeZone, Utc};
use rusqlite::types::Type;
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, params};
use veyrix_proto::{
    Episode, EpisodeCursor, HISTORY_PAGE_SIZE, HistoryAvailability, HistoryDay, HistoryError,
    HistoryQuery, HistoryRange, HistoryResponse, RecoveryStep,
};

use crate::store::Store;

const RETENTION_DAYS: i64 = 14;
const QUERY_LIMIT: i64 = HISTORY_PAGE_SIZE as i64 + 1;
const EPISODE_COLUMNS: &str = "id, started_at_ms, finished_at_ms, elapsed_ms, origin, state";
const ACTIVE_STATES: &str = "('recovering', 'attention_required')";
const RECOVERED_STATES: &str =
    "('recovered_with_guard', 'recovered_observed', 'recovered_with_user_action')";

pub(super) fn open(store: &Store, write: bool) -> Result<Connection> {
    store.verify_history_files()?;
    let flags = if write {
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    } | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let mut db = Connection::open_with_flags(store.history_path(), flags)?;
    db.busy_timeout(Duration::from_millis(100))?;
    db.pragma_update(None, "foreign_keys", "ON")?;
    let now = Utc::now().timestamp_millis();
    let version: i64 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version == 0 && write {
        let tx = db.transaction()?;
        tx.execute_batch(include_str!("schema.sql"))?;
        tx.execute(
            "INSERT INTO history_meta (id, collected_since_ms) VALUES (1, ?1)",
            [now],
        )?;
        tx.commit()?;
    } else if version != 1 {
        bail!("恢复历史版本不受支持");
    }
    if write {
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "FULL")?;
        let tx = db.transaction()?;
        let unfinished = tx
            .prepare(&format!(
                "SELECT started_at_ms FROM recovery_episode WHERE state IN {ACTIVE_STATES}"
            ))?
            .query_map([], |row| row.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for started in unfinished {
            record_gap(&tx, started, now)?;
        }
        tx.execute(
            &format!(
                "UPDATE recovery_episode SET state = 'observation_ended', finished_at_ms = ?1
             WHERE state IN {ACTIVE_STATES}"
            ),
            [now],
        )?;
        tx.commit()?;
    }
    store.verify_history_files()?;
    Ok(db)
}

pub(super) fn record_gap(db: &Connection, first: i64, last: i64) -> Result<()> {
    let now = Local::now().date_naive();
    let retained = now - TimeDelta::days(RETENTION_DAYS - 1);
    let date_of = |ms| {
        Local
            .timestamp_millis_opt(ms)
            .single()
            .map(|date| date.date_naive())
            .context("无效的历史时间戳")
    };
    let mut date = date_of(first.min(last))?.max(retained);
    let end = date_of(first.max(last))?.min(now + TimeDelta::days(RETENTION_DAYS));
    while date <= end {
        db.execute(
            "INSERT OR IGNORE INTO history_gap (date) VALUES (?1)",
            [date.to_string()],
        )?;
        date = date.succ_opt().context("无效的历史日期")?;
    }
    Ok(())
}

pub(super) fn prune(db: &mut Connection, today: NaiveDate) -> Result<()> {
    let retained = today - TimeDelta::days(RETENTION_DAYS - 1);
    let cutoff = midnight(retained)?;
    let tx = db.transaction()?;
    tx.execute(
        &format!(
            "DELETE FROM recovery_episode WHERE started_at_ms < ?1 AND state NOT IN {ACTIVE_STATES}"
        ),
        [cutoff],
    )?;
    tx.execute(
        "DELETE FROM history_gap WHERE date < ?1",
        [retained.to_string()],
    )?;
    tx.commit()?;
    Ok(())
}

fn midnight(date: NaiveDate) -> Result<i64> {
    // A timezone transition can change the offset at midnight or skip midnight.
    for minute in 0..24 * 60 {
        let local = date
            .and_hms_opt(minute / 60, minute % 60, 0)
            .context("无效日期")?;
        if let Some(time) = Local.from_local_datetime(&local).earliest() {
            return Ok(time.timestamp_millis());
        }
    }
    bail!("历史日期未出现在本地时区")
}

fn first_day(range: HistoryRange, today: NaiveDate) -> NaiveDate {
    match range {
        HistoryRange::Today => today,
        HistoryRange::Last7Days => today - TimeDelta::days(6),
    }
}

fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

pub(super) fn query(
    db: &mut Connection,
    query: HistoryQuery,
    today: NaiveDate,
    pending_gap: bool,
) -> Result<HistoryResponse> {
    let tx = db.transaction()?;
    let response = match query {
        HistoryQuery::Overview { range } => overview(&tx, range, today, pending_gap)?,
        HistoryQuery::Episodes {
            range,
            date,
            before,
        } => {
            let first = first_day(range, today);
            let window = match date.as_deref() {
                Some(day) => match NaiveDate::parse_from_str(day, "%Y-%m-%d") {
                    Ok(date) if day == date.to_string() && (first..=today).contains(&date) => {
                        (date, date)
                    }
                    _ => {
                        return Ok(HistoryResponse::Error {
                            code: HistoryError::InvalidRequest,
                        });
                    }
                },
                None => (first, today),
            };
            if before.as_ref().is_some_and(|cursor| !valid_id(&cursor.id)) {
                return Ok(HistoryResponse::Error {
                    code: HistoryError::InvalidRequest,
                });
            }
            episodes(
                &tx,
                window,
                before.as_ref(),
                date.is_none(),
                today,
                pending_gap,
            )?
        }
        HistoryQuery::EpisodeDetails { id, after } => {
            if !valid_id(&id) || after.is_some_and(|seq| seq < 1) {
                return Ok(HistoryResponse::Error {
                    code: HistoryError::InvalidRequest,
                });
            }
            details(&tx, &id, after.unwrap_or(0), pending_gap)?
        }
    };
    tx.commit()?;
    Ok(response)
}

fn has_gap(db: &Connection, start: NaiveDate, end: NaiveDate) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM history_gap WHERE date >= ?1 AND date <= ?2)",
        params![start.to_string(), end.to_string()],
        |row| row.get(0),
    )?)
}

fn availability(partial: bool) -> HistoryAvailability {
    if partial {
        HistoryAvailability::Partial
    } else {
        HistoryAvailability::Available
    }
}

fn overview(
    db: &Connection,
    range: HistoryRange,
    today: NaiveDate,
    pending_gap: bool,
) -> Result<HistoryResponse> {
    let collected_since: i64 = db.query_row(
        "SELECT collected_since_ms FROM history_meta WHERE id = 1",
        [],
        |row| row.get(0),
    )?;
    let mut days = Vec::new();
    let mut partial = pending_gap;
    for date in first_day(range, today)
        .iter_days()
        .take_while(|date| *date <= today)
    {
        let start = midnight(date)?;
        let end = midnight(date + TimeDelta::days(1))?;
        let gap = has_gap(db, date, date)?;
        partial |= gap;
        let (interruptions, confirmed_recoveries) = if end <= collected_since || gap || pending_gap
        {
            (None, None)
        } else {
            let sql = format!(
                "SELECT COUNT(*), COUNT(CASE WHEN state IN {RECOVERED_STATES} THEN 1 END)
                 FROM recovery_episode WHERE started_at_ms >= ?1 AND started_at_ms < ?2
                 AND origin = 'observed_transition'"
            );
            db.query_row(&sql, params![start, end], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?
        };
        days.push(HistoryDay {
            date: date.to_string(),
            interruptions,
            confirmed_recoveries,
        });
    }
    Ok(HistoryResponse::Overview {
        availability: availability(partial),
        days,
    })
}

fn episodes(
    db: &Connection,
    window: (NaiveDate, NaiveDate),
    before: Option<&EpisodeCursor>,
    include_overdue: bool,
    today: NaiveDate,
    pending_gap: bool,
) -> Result<HistoryResponse> {
    let (first, last) = window;
    let sql = format!(
        "SELECT {EPISODE_COLUMNS} FROM recovery_episode
         WHERE (started_at_ms >= ?1 AND started_at_ms < ?2
                OR ?6 AND state IN {ACTIVE_STATES} AND started_at_ms < ?7)
         AND (?3 IS NULL OR (started_at_ms, id) < (?3, ?4))
         ORDER BY started_at_ms DESC, id DESC LIMIT ?5"
    );
    let mut statement = db.prepare(&sql)?;
    let mut items = statement
        .query_map(
            params![
                midnight(first)?,
                midnight(last + TimeDelta::days(1))?,
                before.map(|cursor| cursor.started_at_ms),
                before.map(|cursor| &cursor.id),
                QUERY_LIMIT,
                include_overdue,
                midnight(today - TimeDelta::days(RETENTION_DAYS - 1))?,
            ],
            episode_row,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let has_more = items.len() > HISTORY_PAGE_SIZE;
    items.truncate(HISTORY_PAGE_SIZE);
    let next = items.last().filter(|_| has_more).map(|item| EpisodeCursor {
        started_at_ms: item.started_at_ms,
        id: item.id.clone(),
    });
    let partial = pending_gap || has_gap(db, first, last)?;
    Ok(HistoryResponse::Episodes {
        availability: availability(partial),
        episodes: items,
        next,
    })
}

fn details(db: &Connection, id: &str, after: i64, pending_gap: bool) -> Result<HistoryResponse> {
    let episode = db
        .query_row(
            &format!("SELECT {EPISODE_COLUMNS} FROM recovery_episode WHERE id = ?1"),
            [id],
            episode_row,
        )
        .optional()?;
    let Some(episode) = episode else {
        return Ok(HistoryResponse::Error {
            code: HistoryError::NotFound,
        });
    };
    let mut statement = db.prepare(
        "SELECT seq, happened_at_ms, kind, result FROM recovery_step
         WHERE episode_id = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3",
    )?;
    let mut steps = statement
        .query_map(params![id, after, QUERY_LIMIT], |row| {
            Ok(RecoveryStep {
                seq: row.get(0)?,
                happened_at_ms: row.get(1)?,
                kind: fixed_code(row, 2)?,
                result: fixed_code(row, 3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let has_more = steps.len() > HISTORY_PAGE_SIZE;
    steps.truncate(HISTORY_PAGE_SIZE);
    let next = steps.last().filter(|_| has_more).map(|step| step.seq);
    let date = Local
        .timestamp_millis_opt(episode.started_at_ms)
        .single()
        .context("恢复记录时间无效")?
        .date_naive();
    let partial = pending_gap || has_gap(db, date, date)?;
    Ok(HistoryResponse::EpisodeDetails {
        availability: availability(partial),
        episode,
        steps,
        next,
    })
}

fn episode_row(row: &Row<'_>) -> rusqlite::Result<Episode> {
    Ok(Episode {
        id: row.get(0)?,
        started_at_ms: row.get(1)?,
        finished_at_ms: row.get(2)?,
        elapsed_ms: row.get(3)?,
        origin: fixed_code(row, 4)?,
        state: fixed_code(row, 5)?,
    })
}

fn fixed_code<T: std::str::FromStr>(row: &Row<'_>, index: usize) -> rusqlite::Result<T> {
    row.get_ref(index)?
        .as_str()?
        .parse()
        .map_err(|_| rusqlite::Error::InvalidColumnType(index, "history code".into(), Type::Text))
}
