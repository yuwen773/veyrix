use super::catalog::Compatibility;
use super::{Failure, Phase, traffic};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    os::windows::fs::OpenOptionsExt,
    path::Path,
};

const MIB: u64 = 1024 * 1024;

pub struct Store {
    db: Connection,
    _lock: File,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Data {
    pub format: u16,
    sample_amount: u64,
    threshold_mib: u64,
    pub notified: bool,
}

impl Data {
    pub fn new(format: u16) -> Self {
        let mut data = Self {
            format,
            sample_amount: if format == 1 { 4 } else { 4 * MIB },
            threshold_mib: 2,
            notified: false,
        };
        data.record_notification();
        data
    }

    pub fn migrated(mut self, format: u16) -> Result<Self, Failure> {
        match (self.format, format) {
            (1, 1) | (2, 2) => {}
            (1, 2) => self.sample_amount *= MIB,
            _ => return Err(Failure::IncompatibleData),
        }
        self.format = format;
        self.record_notification();
        Ok(self)
    }

    pub fn sample_bytes(&self) -> u64 {
        if self.format == 1 {
            self.sample_amount * MIB
        } else {
            self.sample_amount
        }
    }

    fn record_notification(&mut self) {
        if self.sample_bytes() > self.threshold_mib * MIB {
            self.notified = true;
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Installed {
    pub id: String,
    pub version: String,
    pub enabled: bool,
    pub blocked: bool,
    pub host_stopped: bool,
    pub compat: Option<Compatibility>,
}

pub struct Cached {
    pub signed: Vec<u8>,
    pub sequence: u64,
    pub digest: [u8; 32],
    pub verified_at: i64,
}

impl Store {
    pub fn open(root: &Path) -> Result<(Self, bool), Failure> {
        fs::create_dir_all(root).map_err(|_| Failure::Storage)?;
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .open(root.join("market.lock"))
            .map_err(|error| match error.raw_os_error() {
                Some(32 | 33) => Failure::ServiceConflict,
                _ => Failure::Storage,
            })?;
        let mut db = Connection::open(root.join("market.sqlite"))?;
        db.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             PRAGMA synchronous = FULL;
             CREATE TABLE IF NOT EXISTS cache (
                 slot INTEGER PRIMARY KEY CHECK(slot = 1), signed BLOB NOT NULL,
                 sequence BLOB NOT NULL, digest BLOB NOT NULL, verified_at INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS installed (
                 id TEXT PRIMARY KEY, version TEXT NOT NULL, enabled BOOLEAN NOT NULL,
                 blocked BOOLEAN NOT NULL DEFAULT 0, host_stopped BOOLEAN NOT NULL DEFAULT 0,
                 compat TEXT
             );
             CREATE TABLE IF NOT EXISTS plugin_data (id TEXT PRIMARY KEY, body TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS pending (
                 slot INTEGER PRIMARY KEY CHECK(slot = 1), id TEXT NOT NULL, version TEXT NOT NULL,
                 phase TEXT NOT NULL, migrated TEXT
             );",
        )?;
        // The active rows and the pending row are committed together at the
        // end. A surviving pending row can only reference uncommitted work.
        traffic::create_schema(&db)?;
        // Older builds could commit the two columns separately.
        let columns = {
            let mut query = db.prepare("PRAGMA table_info(installed)")?;
            let names = query.query_map([], |row| row.get::<_, String>(1))?;
            names.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let missing_host_stopped = !columns.iter().any(|name| name == "host_stopped");
        let missing_compat = !columns.iter().any(|name| name == "compat");
        if missing_host_stopped || missing_compat {
            let tx = db.transaction()?;
            if missing_host_stopped {
                tx.execute(
                    "ALTER TABLE installed ADD COLUMN host_stopped BOOLEAN NOT NULL DEFAULT 0",
                    [],
                )?;
            }
            if missing_compat {
                tx.execute("ALTER TABLE installed ADD COLUMN compat TEXT", [])?;
            }
            tx.commit()?;
        }
        let recovered = db.execute("DELETE FROM pending", [])? != 0;
        Ok((Self { db, _lock: lock }, recovered))
    }

    pub fn cache(&self) -> Result<Option<Cached>, Failure> {
        self.db
            .query_row(
                "SELECT signed, sequence, digest, verified_at FROM cache",
                [],
                |row| {
                    Ok(Cached {
                        signed: row.get(0)?,
                        sequence: u64::from_be_bytes(row.get(1)?),
                        digest: row.get(2)?,
                        verified_at: row.get(3)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn accept_cache(
        &mut self,
        cache: &Cached,
        blocked: &[(&str, bool)],
    ) -> Result<(), Failure> {
        let tx = self.db.transaction()?;
        tx.execute(
            "INSERT OR REPLACE INTO cache VALUES (1, ?1, ?2, ?3, ?4)",
            params![
                cache.signed,
                cache.sequence.to_be_bytes(),
                cache.digest,
                cache.verified_at
            ],
        )?;
        for (id, blocked) in blocked {
            tx.execute(
                "UPDATE installed SET blocked = ?1, enabled = enabled AND NOT ?1 WHERE id = ?2",
                params![blocked, id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn installed(&self) -> Result<Vec<Installed>, Failure> {
        let mut query = self.db.prepare(
            "SELECT id, version, enabled, blocked, host_stopped, compat FROM installed ORDER BY id",
        )?;
        let rows = query.query_map([], |row| {
            Ok((
                Installed {
                    id: row.get(0)?,
                    version: row.get(1)?,
                    enabled: row.get(2)?,
                    blocked: row.get(3)?,
                    host_stopped: row.get(4)?,
                    compat: None,
                },
                row.get::<_, Option<String>>(5)?,
            ))
        })?;
        let mut installed = Vec::new();
        for row in rows {
            let (mut item, compat) = row?;
            item.compat = compat
                .map(|text| serde_json::from_str(&text))
                .transpose()
                .map_err(|_| Failure::Storage)?;
            installed.push(item);
        }
        Ok(installed)
    }

    pub fn data(&self, id: &str) -> Result<Option<Data>, Failure> {
        let body: Option<String> = self
            .db
            .query_row("SELECT body FROM plugin_data WHERE id = ?1", [id], |row| {
                row.get(0)
            })
            .optional()?;
        body.map(|body| serde_json::from_str(&body).map_err(|_| Failure::Storage))
            .transpose()
    }

    pub fn begin(&self, id: &str, version: &str) -> Result<(), Failure> {
        self.db.execute(
            "INSERT INTO pending (slot, id, version, phase) VALUES (1, ?1, ?2, ?3)",
            params![id, version, Phase::Staged.as_str()],
        )?;
        Ok(())
    }

    pub fn advance(&self, phase: Phase, data: Option<&Data>) -> Result<(), Failure> {
        let body = data
            .map(serde_json::to_string)
            .transpose()
            .map_err(|_| Failure::Storage)?;
        let changed = self.db.execute(
            "UPDATE pending SET phase = ?1, migrated = COALESCE(?2, migrated) WHERE slot = 1",
            params![phase.as_str(), body],
        )?;
        if changed != 1 {
            return Err(Failure::Storage);
        }
        Ok(())
    }

    pub fn abort(&self) -> Result<(), Failure> {
        self.db.execute("DELETE FROM pending WHERE slot = 1", [])?;
        Ok(())
    }

    pub fn commit(&mut self, enabled: bool, compat: &Compatibility) -> Result<(), Failure> {
        let tx = self.db.transaction()?;
        let (id, version, data): (String, String, String) = tx.query_row(
            "SELECT id, version, migrated FROM pending WHERE slot = 1 AND phase = ?1",
            [Phase::Healthy.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        if id == traffic::ID {
            let was_running: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM installed
                 WHERE id = ?1 AND enabled AND NOT blocked AND NOT host_stopped)",
                [&id],
                |row| row.get(0),
            )?;
            traffic::on_install(&tx, enabled && !was_running)?;
        }
        tx.execute(
            "INSERT OR REPLACE INTO plugin_data VALUES (?1, ?2)",
            params![id, data],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO installed (id, version, enabled, blocked, host_stopped, compat)
             VALUES (?1, ?2, ?3, 0, 0, ?4)",
            params![
                id,
                version,
                enabled,
                serde_json::to_string(compat).map_err(|_| Failure::Storage)?
            ],
        )?;
        tx.execute("DELETE FROM pending WHERE slot = 1", [])?;
        tx.commit()?;
        Ok(())
    }

    pub fn set_host_stopped(&mut self, item: &Installed, stopped: bool) -> Result<(), Failure> {
        let tx = self.db.transaction()?;
        tx.execute(
            "UPDATE installed SET host_stopped = ?1 WHERE id = ?2",
            params![stopped, item.id],
        )?;
        if item.id == traffic::ID && !stopped && item.enabled && !item.blocked {
            traffic::on_resume(&tx)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn set_enabled(&mut self, id: &str, enabled: bool) -> Result<(), Failure> {
        let tx = self.db.transaction()?;
        let changed = tx.execute(
            "UPDATE installed SET enabled = ?1
             WHERE id = ?2 AND (NOT ?1 OR (NOT blocked AND NOT host_stopped))",
            params![enabled, id],
        )?;
        if changed != 1 {
            return Err(Failure::Unavailable);
        }
        if id == traffic::ID && enabled {
            traffic::on_resume(&tx)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn uninstall(&mut self, id: &str, delete_data: bool) -> Result<(), Failure> {
        let tx = self.db.transaction()?;
        if tx.execute("DELETE FROM installed WHERE id = ?1", [id])? != 1 {
            return Err(Failure::Unavailable);
        }
        if delete_data {
            tx.execute("DELETE FROM plugin_data WHERE id = ?1", [id])?;
            if id == traffic::ID {
                traffic::purge(&tx)?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn traffic_db(&mut self) -> Result<(&mut Connection, bool), Failure> {
        let enabled = self
            .db
            .query_row(
                "SELECT enabled FROM installed WHERE id = ?1 AND NOT blocked AND NOT host_stopped",
                [traffic::ID],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(Failure::Unavailable)?;
        Ok((&mut self.db, enabled))
    }
}

impl From<rusqlite::Error> for Failure {
    fn from(_: rusqlite::Error) -> Self {
        Self::Storage
    }
}
