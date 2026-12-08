mod db;

#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use chrono::{Local, NaiveDate, Utc};
use rusqlite::{Connection, Transaction, params};
use veyrix_proto::{
    EpisodeOrigin, EpisodeState, HISTORY_VERSION, HistoryError, HistoryRequest, HistoryResponse,
    StepKind, StepResult,
};

use crate::store::Store;

const QUEUE_CAPACITY: usize = 64;
const NO_GAP: i64 = i64::MAX;

#[derive(Clone, Copy)]
pub enum Event {
    Online,
    Fault {
        initial: bool,
    },
    End,
    Step {
        kind: StepKind,
        result: StepResult,
        cause: Cause,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    None,
    Guard,
    User,
}

#[derive(Clone, Copy)]
struct TimedEvent {
    event: Event,
    wall_ms: i64,
    monotonic: Instant,
    seq: u64,
}

pub struct History {
    tx: SyncSender<TimedEvent>,
    next_seq: u64,
    shared: Arc<Health>,
}

pub struct Writer(JoinHandle<()>);

#[derive(Clone)]
pub struct Reader {
    store: Store,
    shared: Arc<Health>,
}

struct Health {
    online: AtomicBool,
    gap_since: AtomicI64,
    writing_gap: AtomicBool,
}

impl Health {
    fn mark_gap(&self, wall_ms: i64) {
        self.gap_since.fetch_min(wall_ms, Ordering::AcqRel);
    }
}

impl History {
    pub fn start(store: Store) -> Result<(Self, Reader, Writer)> {
        let (tx, rx) = mpsc::sync_channel(QUEUE_CAPACITY);
        let shared = Arc::new(Health {
            online: AtomicBool::new(false),
            gap_since: AtomicI64::new(NO_GAP),
            writing_gap: AtomicBool::new(false),
        });
        let reader = Reader {
            store: store.clone(),
            shared: shared.clone(),
        };
        let health = shared.clone();
        let handle = thread::Builder::new()
            .name("veyrix-history".into())
            .spawn(move || {
                run_writer(&store, &health, &rx);
            })?;
        Ok((
            Self {
                tx,
                next_seq: 0,
                shared,
            },
            reader,
            Writer(handle),
        ))
    }

    pub fn emit(&mut self, event: Event, monotonic: Instant) {
        let wall_ms = Utc::now().timestamp_millis();
        self.next_seq += 1;
        let event = TimedEvent {
            event,
            wall_ms,
            monotonic,
            seq: self.next_seq,
        };
        if self.tx.try_send(event).is_err() {
            self.shared.mark_gap(wall_ms);
        }
    }
}

impl Writer {
    pub fn join(self) {
        let _ = self.0.join();
    }
}

impl Reader {
    pub fn query(&self, request: HistoryRequest) -> HistoryResponse {
        if request.version != HISTORY_VERSION {
            return HistoryResponse::Error {
                code: HistoryError::UnsupportedVersion,
            };
        }
        if self.shared.online.load(Ordering::Acquire) {
            let read = || -> Result<_> {
                let _pins = self.store.pin_storage()?;
                let mut conn = db::open(&self.store, false)?;
                let partial = self.shared.gap_since.load(Ordering::Acquire) != NO_GAP
                    || self.shared.writing_gap.load(Ordering::Acquire);
                db::query(&mut conn, request.query, Local::now().date_naive(), partial)
            };
            if let Ok(response) = read() {
                return response;
            }
        }
        HistoryResponse::Error {
            code: HistoryError::Unavailable,
        }
    }
}

fn run_writer(store: &Store, health: &Health, rx: &Receiver<TimedEvent>) {
    let mut db = None;
    let mut tracker = Tracker::default();
    let mut last_day = None;
    let mut retry_at = Instant::now();
    loop {
        let event = match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(event) => Some(event),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        let now = Utc::now().timestamp_millis();
        if db.is_none() {
            if Instant::now() >= retry_at {
                db = (|| -> Result<_> {
                    let pins = store.pin_storage()?;
                    let conn = db::open(store, true)?;
                    Ok((conn, pins))
                })()
                .ok();
                health.online.store(db.is_some(), Ordering::Release);
                retry_at = Instant::now() + Duration::from_secs(5);
            }
            if db.is_none() {
                if let Some(event) = event {
                    health.mark_gap(event.wall_ms);
                }
                continue;
            }
        }
        let Some((conn, _pins)) = db.as_mut() else {
            continue;
        };
        let gap_since = if health.gap_since.load(Ordering::Acquire) != NO_GAP {
            health.writing_gap.store(true, Ordering::Release);
            health.gap_since.swap(NO_GAP, Ordering::AcqRel)
        } else {
            NO_GAP
        };
        let today = Local::now().date_naive();
        let updated = apply(conn, &tracker, event, today, last_day, gap_since, now);
        match updated {
            Ok(next) => {
                tracker = next;
                last_day = Some(today);
            }
            Err(_) => {
                health.mark_gap(gap_since.min(event.map_or(now, |event| event.wall_ms)));
            }
        }
        health.writing_gap.store(false, Ordering::Release);
    }
    if let Some((mut conn, _pins)) = db {
        let now = Utc::now().timestamp_millis();
        let gap = health.gap_since.load(Ordering::Acquire);
        let _ = conn.transaction().and_then(|tx| {
            if gap != NO_GAP {
                // Best effort close. An interrupted record is also closed during startup.
                let _ = db::record_gap(&tx, gap, now);
            }
            if let Some(active) = tracker.active {
                finish(&tx, &active, EpisodeState::ObservationEnded, now, None)?;
            }
            tx.commit()
        });
    }
    health.online.store(false, Ordering::Release);
}

fn apply(
    conn: &mut Connection,
    tracker: &Tracker,
    event: Option<TimedEvent>,
    today: NaiveDate,
    last_day: Option<NaiveDate>,
    gap_since: i64,
    now: i64,
) -> Result<Tracker> {
    let mut next = tracker.clone();
    if last_day != Some(today) {
        db::prune(conn, today)?;
    }
    if event.is_none() && gap_since == NO_GAP {
        return Ok(next);
    }
    let tx = conn.transaction()?;
    if gap_since != NO_GAP {
        db::record_gap(&tx, gap_since, now)?;
    }
    if let Some(event) = event {
        if event.seq != next.last_seq + 1 {
            next.end(&tx, event.wall_ms)?;
        }
        next.record(&tx, event)?;
        next.last_seq = event.seq;
    }
    tx.commit()?;
    Ok(next)
}

#[derive(Clone, Default)]
struct Tracker {
    online: bool,
    last_seq: u64,
    active: Option<Active>,
}

#[derive(Clone)]
struct Active {
    id: String,
    started: Instant,
    seq: i64,
    cause: Cause,
    attention: bool,
}

impl Tracker {
    fn end(&mut self, tx: &Transaction<'_>, wall_ms: i64) -> rusqlite::Result<()> {
        if let Some(active) = self.active.take() {
            finish(tx, &active, EpisodeState::ObservationEnded, wall_ms, None)?;
        }
        self.online = false;
        Ok(())
    }

    fn record(&mut self, tx: &Transaction<'_>, input: TimedEvent) -> Result<()> {
        let TimedEvent {
            event,
            wall_ms,
            monotonic,
            ..
        } = input;
        match event {
            Event::Online => {
                if let Some(mut active) = self.active.take() {
                    active.step(tx, wall_ms, StepKind::InternetVerified, StepResult::Online)?;
                    let state = match active.cause {
                        Cause::None => EpisodeState::RecoveredObserved,
                        Cause::Guard => EpisodeState::RecoveredWithGuard,
                        Cause::User => EpisodeState::RecoveredWithUserAction,
                    };
                    let elapsed_ms = monotonic
                        .checked_duration_since(active.started)
                        .and_then(|elapsed| i64::try_from(elapsed.as_millis()).ok());
                    finish(tx, &active, state, wall_ms, elapsed_ms)?;
                }
                self.online = true;
            }
            Event::Fault { initial } if self.active.is_none() && (self.online || initial) => {
                let mut bytes = [0u8; 16];
                if getrandom::fill(&mut bytes).is_err() {
                    bail!("历史记录随机编号生成失败");
                }
                let id = u128::from_be_bytes(bytes);
                let id = format!("{id:032x}");
                let origin = if self.online {
                    EpisodeOrigin::ObservedTransition
                } else {
                    EpisodeOrigin::InitialFault
                };
                tx.execute(
                    "INSERT INTO recovery_episode (id, started_at_ms, origin, state)
                     VALUES (?1, ?2, ?3, 'recovering')",
                    params![id, wall_ms, origin.as_str()],
                )?;
                self.active = Some(Active {
                    id,
                    started: monotonic,
                    seq: 0,
                    cause: Cause::None,
                    attention: false,
                });
                self.online = false;
            }
            Event::Fault { .. } => {}
            Event::End => self.end(tx, wall_ms)?,
            Event::Step {
                kind,
                result,
                cause,
            } => {
                if let Some(active) = self.active.as_mut() {
                    if kind == StepKind::SafetyPaused {
                        if active.attention {
                            return Ok(());
                        }
                        tx.execute(
                            "UPDATE recovery_episode SET state = 'attention_required' WHERE id = ?1",
                            [&active.id],
                        )?;
                        active.attention = true;
                    }
                    active.step(tx, wall_ms, kind, result)?;
                    if cause == Cause::User || active.cause == Cause::None {
                        active.cause = cause;
                    }
                }
            }
        }
        Ok(())
    }
}

impl Active {
    fn step(
        &mut self,
        tx: &Transaction<'_>,
        wall_ms: i64,
        kind: StepKind,
        result: StepResult,
    ) -> rusqlite::Result<()> {
        self.seq += 1;
        tx.execute(
            "INSERT INTO recovery_step (episode_id, seq, happened_at_ms, kind, result)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![self.id, self.seq, wall_ms, kind.as_str(), result.as_str()],
        )?;
        Ok(())
    }
}

fn finish(
    tx: &Transaction<'_>,
    active: &Active,
    state: EpisodeState,
    wall_ms: i64,
    elapsed_ms: Option<i64>,
) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE recovery_episode SET state = ?1, finished_at_ms = ?2, elapsed_ms = ?3
         WHERE id = ?4 AND finished_at_ms IS NULL",
        params![state.as_str(), wall_ms, elapsed_ms, active.id],
    )?;
    Ok(())
}
