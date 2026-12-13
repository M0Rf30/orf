// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The state database: SQLite through `rusqlite` (bundled), with numbered migrations.
//!
//! One [`Store`] wraps one connection behind a mutex, so it can be shared between threads; calls
//! are short and blocking, and async callers wrap them in `spawn_blocking`. The schema version is
//! SQLite's `user_version`; a database written by a newer orf is refused rather than guessed at.
//!
//! What lives here, one submodule each: [`transfers`], [`searches`], [`messages`], [`events`],
//! [`users`], [`lists`] (bans, ignores, IP lists), [`wishlist`], [`shares`] and [`automation`] (wants, jobs and their candidates).

mod automation;
mod events;
mod lists;
mod messages;
mod retention;
mod searches;
mod shares;
mod transfers;
mod users;
mod wishlist;

use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::Connection;

pub use automation::{CandidateRecord, Delivery, JobRecord, NewWant, WantRecord};
pub use events::EventRecord;
pub use lists::{ListEntry, ListKind};
pub use messages::{MessageKind, MessageRecord, NewMessage};
pub use searches::{NewSearch, SearchRecord, SearchRetention, SearchScope, StoredResponse};
pub use shares::{PermissionLevel, ShareFileRow, ShareRootRow};
pub use transfers::{Direction, NewTransfer, TransferRecord, TransferStates};
pub use users::UserEntry;
pub use wishlist::WishlistEntry;

/// Why a store call failed.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("cannot create {}: {source}", path.display())]
    Io {
        path: std::path::PathBuf,
        source: std::io::Error,
    },
    #[error("stored JSON is invalid: {0}")]
    Json(#[from] serde_json::Error),
    #[error("the database is at schema version {found}, newer than the {supported} this orf knows")]
    TooNew { found: u32, supported: u32 },
    #[error("invalid stored value: {0}")]
    Invalid(String),
}

pub type StoreResult<T> = Result<T, StoreError>;

/// Audio properties of a file, as shares, transfers and the importers carry them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FileAttributes {
    /// Kbit/s.
    pub bitrate: Option<u32>,
    /// Seconds.
    pub duration: Option<u32>,
    /// Hz.
    pub sample_rate: Option<u32>,
    pub bit_depth: Option<u32>,
    pub vbr: bool,
}

const MIGRATIONS: &[&str] = &[
    include_str!("migrations/001_initial.sql"),
    include_str!("migrations/002_automation.sql"),
    include_str!("migrations/003_loved_wants.sql"),
    include_str!("migrations/004_dismissed_wants.sql"),
];

/// The state database.
pub struct Store {
    conn: Mutex<Connection>,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store").finish_non_exhaustive()
    }
}

impl Store {
    /// Opens (creating if needed) the database at `path` and brings its schema up to date.
    pub fn open(path: &Path) -> StoreResult<Self> {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent).map_err(|source| StoreError::Io {
                path: parent.to_owned(),
                source,
            })?;
        }
        Self::from_connection(Connection::open(path)?, MIGRATIONS)
    }

    /// A database that lives and dies with this value; for tests and dry runs.
    pub fn open_in_memory() -> StoreResult<Self> {
        Self::from_connection(Connection::open_in_memory()?, MIGRATIONS)
    }

    fn from_connection(mut conn: Connection, migrations: &[&str]) -> StoreResult<Self> {
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "foreign_keys", true)?;
        // WAL keeps readers (the UI, the API) from blocking the engine's writes. An in-memory
        // database answers "memory", which is fine.
        let _mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        migrate(&mut conn, migrations)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// The schema version of the open database.
    pub fn schema_version(&self) -> StoreResult<u32> {
        schema_version(&self.lock())
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        // A panic while holding the lock cannot leave the connection half-written: every
        // multi-statement change runs in a transaction.
        self.conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

fn schema_version(conn: &Connection) -> StoreResult<u32> {
    Ok(conn.query_row("PRAGMA user_version", [], |row| row.get(0))?)
}

/// Applies the migrations above the database's version, each in its own transaction.
fn migrate(conn: &mut Connection, migrations: &[&str]) -> StoreResult<()> {
    let current = schema_version(conn)?;
    let supported = u32::try_from(migrations.len()).unwrap_or(u32::MAX);
    if current > supported {
        return Err(StoreError::TooNew {
            found: current,
            supported,
        });
    }
    if current == supported {
        return Ok(());
    }
    // A migration that rebuilds a table must not cascade through the rows that point at it, and
    // the pragma does nothing inside a transaction.
    conn.pragma_update(None, "foreign_keys", false)?;
    let applied = apply(conn, migrations, current);
    conn.pragma_update(None, "foreign_keys", true)?;
    applied
}

fn apply(conn: &mut Connection, migrations: &[&str], current: u32) -> StoreResult<()> {
    for (index, sql) in migrations.iter().enumerate().skip(current as usize) {
        let transaction = conn.transaction()?;
        transaction.execute_batch(sql)?;
        transaction.pragma_update(
            None,
            "user_version",
            i64::try_from(index + 1).unwrap_or(i64::MAX),
        )?;
        transaction.commit()?;
    }
    Ok(())
}

/// Seconds since the epoch, as every timestamp in the store is kept.
#[must_use]
pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

fn to_db(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn from_db(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

fn to_db_opt(value: Option<u32>) -> Option<i64> {
    value.map(i64::from)
}

fn from_db_opt(value: Option<i64>) -> Option<u32> {
    value.and_then(|value| u32::try_from(value).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_database_is_at_the_latest_version() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(store.schema_version().unwrap() as usize, MIGRATIONS.len());
    }

    #[test]
    fn reopening_a_file_database_keeps_its_rows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("orf.db");
        {
            let store = Store::open(&path).unwrap();
            store.add_wish("aphex twin").unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(store.wishlist().unwrap().len(), 1);
    }

    #[test]
    fn migrations_apply_in_order_and_only_once() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn, &["CREATE TABLE a (x)"]).unwrap();
        conn.execute("INSERT INTO a VALUES (1)", []).unwrap();
        // Version 1 is not re-applied (CREATE TABLE would fail); version 2 is.
        migrate(
            &mut conn,
            &["CREATE TABLE a (x)", "ALTER TABLE a ADD COLUMN y DEFAULT 7"],
        )
        .unwrap();
        assert_eq!(schema_version(&conn).unwrap(), 2);
        let y: i64 = conn
            .query_row("SELECT y FROM a", [], |row| row.get(0))
            .unwrap();
        assert_eq!(y, 7);
    }

    #[test]
    fn a_failing_migration_leaves_the_database_at_its_old_version() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn, &["CREATE TABLE a (x)"]).unwrap();
        let result = migrate(
            &mut conn,
            &[
                "CREATE TABLE a (x)",
                "CREATE TABLE b (y); SELECT nonsense FROM nowhere",
            ],
        );
        assert!(result.is_err());
        assert_eq!(schema_version(&conn).unwrap(), 1);
        // The half-applied statements were rolled back.
        assert!(conn.execute("CREATE TABLE b (y)", []).is_ok());
    }

    #[test]
    fn widening_the_want_kinds_keeps_the_jobs_of_existing_wants() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        migrate(&mut conn, &MIGRATIONS[..2]).unwrap();
        conn.execute(
            "INSERT INTO wants (kind, target, added_at) VALUES ('query', 'some song', 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO automation_jobs (want_id, stage, created_at, updated_at) \
             VALUES (1, 'failed', 1, 1)",
            [],
        )
        .unwrap();
        migrate(&mut conn, MIGRATIONS).unwrap();
        let jobs: i64 = conn
            .query_row("SELECT COUNT(*) FROM automation_jobs", [], |row| row.get(0))
            .unwrap();
        assert_eq!(jobs, 1);
        conn.execute(
            "INSERT INTO wants (kind, target, added_at) VALUES ('lastfm', 'someone', 2)",
            [],
        )
        .unwrap();
        // Foreign keys are on again afterwards, and the jobs still follow their want.
        let on: i64 = conn
            .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
            .unwrap();
        assert_eq!(on, 1);
        conn.execute("DELETE FROM wants WHERE id = 1", []).unwrap();
        let jobs: i64 = conn
            .query_row("SELECT COUNT(*) FROM automation_jobs", [], |row| row.get(0))
            .unwrap();
        assert_eq!(jobs, 0);
    }

    #[test]
    fn a_database_from_a_newer_orf_is_refused() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "user_version", 99).unwrap();
        assert!(matches!(
            migrate(&mut conn, MIGRATIONS),
            Err(StoreError::TooNew {
                found: 99,
                supported
            }) if supported as usize == MIGRATIONS.len()
        ));
    }
}
