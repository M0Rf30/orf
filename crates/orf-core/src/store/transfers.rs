// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Transfers, with slskd's state flags.

use orf_api::TransferState;
use rusqlite::{Row, params};

use super::{FileAttributes, Store, StoreResult, from_db, from_db_opt, to_db, to_db_opt};

/// Which way a transfer goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Download,
    Upload,
}

impl Direction {
    const fn code(self) -> i64 {
        match self {
            Self::Download => 0,
            Self::Upload => 1,
        }
    }

    const fn from_code(code: i64) -> Self {
        if code == 0 {
            Self::Download
        } else {
            Self::Upload
        }
    }
}

/// slskd's `TransferStates`: a set of flags, stored as the same integer slskd stores, so that
/// its API values and its database can be read without translation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct TransferStates(pub u32);

impl TransferStates {
    pub const NONE: Self = Self(0);
    pub const REQUESTED: Self = Self(1);
    pub const QUEUED: Self = Self(2);
    pub const INITIALIZING: Self = Self(4);
    pub const IN_PROGRESS: Self = Self(8);
    pub const COMPLETED: Self = Self(16);
    pub const SUCCEEDED: Self = Self(32);
    pub const CANCELLED: Self = Self(64);
    pub const TIMED_OUT: Self = Self(128);
    pub const ERRORED: Self = Self(256);
    pub const REJECTED: Self = Self(512);
    pub const ABORTED: Self = Self(1024);
    pub const LOCALLY: Self = Self(2048);
    pub const REMOTELY: Self = Self(4096);
    /// Not in slskd: a download the user stopped and can continue from its partial file. Set
    /// with `QUEUED | LOCALLY`, so what only knows slskd's flags sees a transfer waiting here.
    pub const PAUSED: Self = Self(8192);

    /// Whether every flag of `other` is set.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Whether any flag of `other` is set.
    #[must_use]
    pub const fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    /// Whether the transfer is over, successfully or not.
    #[must_use]
    pub const fn is_completed(self) -> bool {
        self.contains(Self::COMPLETED)
    }

    /// Whether the transfer was paused by the user.
    #[must_use]
    pub const fn is_paused(self) -> bool {
        self.contains(Self::PAUSED)
    }

    /// Whether the transfer finished and the file is whole.
    #[must_use]
    pub const fn is_succeeded(self) -> bool {
        self.contains(Self(Self::COMPLETED.0 | Self::SUCCEEDED.0))
    }

    /// Over, and not by success.
    #[must_use]
    pub const fn is_failed(self) -> bool {
        self.is_completed() && !self.contains(Self::SUCCEEDED)
    }

    /// The slskd state a transfer in `state` is in.
    #[must_use]
    pub fn from_api(state: &TransferState) -> Self {
        match state {
            TransferState::Queued | TransferState::Unknown => Self::QUEUED | Self::REMOTELY,
            TransferState::Running { .. } => Self::IN_PROGRESS,
            TransferState::Paused { .. } => Self::QUEUED | Self::LOCALLY | Self::PAUSED,
            TransferState::Completed { .. } => Self::COMPLETED | Self::SUCCEEDED,
            TransferState::Failed { .. } => Self::COMPLETED | Self::ERRORED,
            TransferState::Cancelled => Self::COMPLETED | Self::CANCELLED,
            TransferState::TimedOut => Self::COMPLETED | Self::TIMED_OUT,
        }
    }
}

impl std::ops::BitOr for TransferStates {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

/// A transfer to record.
#[derive(Debug, Clone)]
pub struct NewTransfer {
    pub direction: Direction,
    pub username: String,
    /// The path as the sharing peer names it, with backslash separators.
    pub remote_path: String,
    pub local_path: Option<String>,
    pub size: u64,
    pub start_offset: u64,
    pub state: TransferStates,
    pub attributes: FileAttributes,
    pub batch_id: Option<String>,
    pub requested_at: i64,
}

impl NewTransfer {
    #[must_use]
    pub fn new(direction: Direction, username: &str, remote_path: &str, size: u64) -> Self {
        Self {
            direction,
            username: username.to_owned(),
            remote_path: remote_path.to_owned(),
            local_path: None,
            size,
            start_offset: 0,
            state: TransferStates::REQUESTED,
            attributes: FileAttributes::default(),
            batch_id: None,
            requested_at: super::now(),
        }
    }
}

/// A stored transfer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferRecord {
    pub id: i64,
    pub direction: Direction,
    pub username: String,
    pub remote_path: String,
    pub local_path: Option<String>,
    pub size: u64,
    pub start_offset: u64,
    pub bytes_transferred: u64,
    pub state: TransferStates,
    pub queue_position: Option<u32>,
    /// Bytes per second.
    pub average_speed: u64,
    pub exception: Option<String>,
    pub batch_id: Option<String>,
    pub attributes: FileAttributes,
    pub requested_at: i64,
    pub enqueued_at: Option<i64>,
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
}

impl TransferRecord {
    /// The state of the row as the engine and the API put it.
    #[must_use]
    pub fn api_state(&self) -> TransferState {
        let states = self.state;
        if states.is_succeeded() {
            TransferState::Completed {
                file: self.local_path.clone().unwrap_or_default(),
            }
        } else if states.is_completed() {
            if states.contains(TransferStates::CANCELLED) {
                TransferState::Cancelled
            } else if states.contains(TransferStates::TIMED_OUT) {
                TransferState::TimedOut
            } else {
                TransferState::Failed {
                    reason: self.exception.clone(),
                }
            }
        } else if states.is_paused() {
            TransferState::Paused {
                bytes: self.bytes_transferred,
                total: self.size,
            }
        } else if states.contains(TransferStates::IN_PROGRESS) {
            TransferState::Running {
                bytes: self.bytes_transferred,
                total: self.size,
                speed: self.average_speed,
            }
        } else {
            TransferState::Queued
        }
    }
}

const COLUMNS: &str = "id, direction, username, remote_path, local_path, size, start_offset, \
    bytes_transferred, state, queue_position, average_speed, exception, batch_id, bitrate, \
    duration, sample_rate, bit_depth, vbr, requested_at, enqueued_at, started_at, ended_at";

fn record(row: &Row<'_>) -> rusqlite::Result<TransferRecord> {
    Ok(TransferRecord {
        id: row.get(0)?,
        direction: Direction::from_code(row.get(1)?),
        username: row.get(2)?,
        remote_path: row.get(3)?,
        local_path: row.get(4)?,
        size: from_db(row.get(5)?),
        start_offset: from_db(row.get(6)?),
        bytes_transferred: from_db(row.get(7)?),
        state: TransferStates(u32::try_from(row.get::<_, i64>(8)?).unwrap_or(0)),
        queue_position: from_db_opt(row.get(9)?),
        average_speed: from_db(row.get(10)?),
        exception: row.get(11)?,
        batch_id: row.get(12)?,
        attributes: FileAttributes {
            bitrate: from_db_opt(row.get(13)?),
            duration: from_db_opt(row.get(14)?),
            sample_rate: from_db_opt(row.get(15)?),
            bit_depth: from_db_opt(row.get(16)?),
            vbr: row.get::<_, i64>(17)? != 0,
        },
        requested_at: row.get(18)?,
        enqueued_at: row.get(19)?,
        started_at: row.get(20)?,
        ended_at: row.get(21)?,
    })
}

impl Store {
    /// Records a transfer and returns its id.
    pub fn insert_transfer(&self, transfer: &NewTransfer) -> StoreResult<i64> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO transfers (direction, username, remote_path, local_path, size, \
             start_offset, bytes_transferred, state, bitrate, duration, sample_rate, bit_depth, \
             vbr, batch_id, requested_at, ended_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, \
             CASE WHEN ?7 & 16 THEN ?14 END)",
            params![
                transfer.direction.code(),
                transfer.username,
                transfer.remote_path,
                transfer.local_path,
                to_db(transfer.size),
                to_db(transfer.start_offset),
                i64::from(transfer.state.0),
                to_db_opt(transfer.attributes.bitrate),
                to_db_opt(transfer.attributes.duration),
                to_db_opt(transfer.attributes.sample_rate),
                to_db_opt(transfer.attributes.bit_depth),
                transfer.attributes.vbr,
                transfer.batch_id,
                transfer.requested_at,
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn transfer(&self, id: i64) -> StoreResult<Option<TransferRecord>> {
        let conn = self.lock();
        let mut statement =
            conn.prepare_cached(&format!("SELECT {COLUMNS} FROM transfers WHERE id = ?1"))?;
        let mut rows = statement.query_map([id], record)?;
        Ok(rows.next().transpose()?)
    }

    /// The transfers of one direction, oldest first; `states` keeps those with any of its flags.
    pub fn transfers(
        &self,
        direction: Direction,
        states: Option<TransferStates>,
    ) -> StoreResult<Vec<TransferRecord>> {
        let conn = self.lock();
        let mut statement = conn.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM transfers WHERE direction = ?1 AND (?2 IS NULL OR state & ?2 != 0) \
             ORDER BY id"
        ))?;
        let rows = statement.query_map(
            params![direction.code(), states.map(|states| i64::from(states.0))],
            record,
        )?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Moves a transfer to `state`. Entering a completed state stamps `ended_at` and an in
    /// progress state stamps `started_at` (once); queueing stamps `enqueued_at` (once).
    pub fn set_transfer_state(
        &self,
        id: i64,
        state: TransferStates,
        exception: Option<&str>,
        at: i64,
    ) -> StoreResult<bool> {
        let changed = self.lock().execute(
            "UPDATE transfers SET state = ?2, exception = ?3, \
             enqueued_at = CASE WHEN ?2 & 2 THEN COALESCE(enqueued_at, ?4) ELSE enqueued_at END, \
             started_at = CASE WHEN ?2 & 8 THEN COALESCE(started_at, ?4) ELSE started_at END, \
             ended_at = CASE WHEN ?2 & 16 THEN ?4 ELSE NULL END \
             WHERE id = ?1",
            params![id, i64::from(state.0), exception, at],
        )?;
        Ok(changed > 0)
    }

    /// Records how far a transfer has got.
    pub fn set_transfer_progress(
        &self,
        id: i64,
        bytes: u64,
        average_speed: u64,
        queue_position: Option<u32>,
    ) -> StoreResult<bool> {
        let changed = self.lock().execute(
            "UPDATE transfers SET bytes_transferred = ?2, average_speed = ?3, queue_position = ?4 \
             WHERE id = ?1",
            params![
                id,
                to_db(bytes),
                to_db(average_speed),
                to_db_opt(queue_position)
            ],
        )?;
        Ok(changed > 0)
    }

    /// Corrects the size of a transfer once the peer has said what it is.
    pub fn set_transfer_size(&self, id: i64, size: u64) -> StoreResult<bool> {
        let changed = self.lock().execute(
            "UPDATE transfers SET size = ?2 WHERE id = ?1",
            params![id, to_db(size)],
        )?;
        Ok(changed > 0)
    }

    /// Where the downloaded file is (or will be).
    pub fn set_transfer_local_path(&self, id: i64, path: &str) -> StoreResult<bool> {
        let changed = self.lock().execute(
            "UPDATE transfers SET local_path = ?2 WHERE id = ?1",
            params![id, path],
        )?;
        Ok(changed > 0)
    }

    pub fn remove_transfer(&self, id: i64) -> StoreResult<bool> {
        Ok(self
            .lock()
            .execute("DELETE FROM transfers WHERE id = ?1", [id])?
            > 0)
    }

    /// Removes the transfers of one direction that have any of the `states` flags and, when
    /// `ended_before` is given, ended before it. Returns how many went. This is both the
    /// "clear finished" action and the retention sweep.
    pub fn clear_transfers(
        &self,
        direction: Direction,
        states: TransferStates,
        ended_before: Option<i64>,
    ) -> StoreResult<usize> {
        Ok(self.lock().execute(
            "DELETE FROM transfers WHERE direction = ?1 AND state & ?2 != 0 \
             AND (?3 IS NULL OR ended_at < ?3)",
            params![direction.code(), i64::from(states.0), ended_before],
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn download(store: &Store, path: &str) -> i64 {
        store
            .insert_transfer(&NewTransfer::new(Direction::Download, "alice", path, 1000))
            .unwrap()
    }

    #[test]
    fn states_combine_like_slskds_flags() {
        let done = TransferStates::COMPLETED | TransferStates::SUCCEEDED;
        assert_eq!(done.0, 48);
        assert!(done.is_succeeded() && !done.is_failed());
        let cancelled =
            TransferStates::COMPLETED | TransferStates::CANCELLED | TransferStates::LOCALLY;
        assert!(cancelled.is_failed() && !cancelled.is_succeeded());
        assert!(!TransferStates::IN_PROGRESS.is_completed());
        assert!(cancelled.intersects(TransferStates::LOCALLY | TransferStates::REMOTELY));
    }

    #[test]
    fn api_states_map_to_their_slskd_flags() {
        use TransferState as S;
        assert_eq!(TransferStates::from_api(&S::Queued).0, 2 | 4096);
        assert_eq!(
            TransferStates::from_api(&S::Running {
                bytes: 1,
                total: 2,
                speed: 3
            }),
            TransferStates::IN_PROGRESS
        );
        assert!(
            TransferStates::from_api(&S::Completed {
                file: String::new()
            })
            .is_succeeded()
        );
        assert!(TransferStates::from_api(&S::Failed { reason: None }).is_failed());
        assert!(TransferStates::from_api(&S::TimedOut).contains(TransferStates::TIMED_OUT));
        let paused = TransferStates::from_api(&S::Paused { bytes: 1, total: 2 });
        assert!(paused.is_paused() && !paused.is_completed());
    }

    #[test]
    fn a_stored_row_reads_back_as_the_state_that_was_put_in() {
        use TransferState as S;
        let store = Store::open_in_memory().unwrap();
        let id = download(&store, "m\\a.flac");
        let cases = [
            S::Queued,
            S::Running {
                bytes: 300,
                total: 1000,
                speed: 50,
            },
            S::Paused {
                bytes: 300,
                total: 1000,
            },
            S::Failed {
                reason: Some("nope".into()),
            },
            S::Cancelled,
            S::TimedOut,
        ];
        for state in cases {
            let reason = match &state {
                S::Failed { reason } => reason.clone(),
                _ => None,
            };
            store
                .set_transfer_state(id, TransferStates::from_api(&state), reason.as_deref(), 5)
                .unwrap();
            let (bytes, speed) = match state {
                S::Running { bytes, speed, .. } => (bytes, speed),
                S::Paused { bytes, .. } => (bytes, 0),
                _ => (0, 0),
            };
            store.set_transfer_progress(id, bytes, speed, None).unwrap();
            let row = store.transfer(id).unwrap().unwrap();
            assert_eq!(row.api_state(), state);
        }
        store.set_transfer_local_path(id, "/m/a.flac").unwrap();
        store
            .set_transfer_state(
                id,
                TransferStates::COMPLETED | TransferStates::SUCCEEDED,
                None,
                6,
            )
            .unwrap();
        assert_eq!(
            store.transfer(id).unwrap().unwrap().api_state(),
            S::Completed {
                file: "/m/a.flac".into()
            }
        );
    }

    #[test]
    fn a_transfer_round_trips_with_its_attributes() {
        let store = Store::open_in_memory().unwrap();
        let mut new = NewTransfer::new(Direction::Download, "alice", "m\\a\\one.flac", 5_000);
        new.attributes = FileAttributes {
            bitrate: Some(900),
            duration: Some(210),
            sample_rate: Some(44_100),
            bit_depth: Some(16),
            vbr: true,
        };
        new.batch_id = Some("batch".into());
        new.start_offset = 100;
        let id = store.insert_transfer(&new).unwrap();
        let got = store.transfer(id).unwrap().unwrap();
        assert_eq!(got.attributes, new.attributes);
        assert_eq!(got.size, 5_000);
        assert_eq!((got.start_offset, got.bytes_transferred), (100, 100));
        assert_eq!(got.batch_id.as_deref(), Some("batch"));
        assert_eq!(got.state, TransferStates::REQUESTED);
        assert!(store.transfer(id + 1).unwrap().is_none());
    }

    #[test]
    fn state_changes_stamp_the_times_once() {
        let store = Store::open_in_memory().unwrap();
        let id = download(&store, "a");
        store
            .set_transfer_state(
                id,
                TransferStates::QUEUED | TransferStates::REMOTELY,
                None,
                10,
            )
            .unwrap();
        store
            .set_transfer_state(id, TransferStates::IN_PROGRESS, None, 20)
            .unwrap();
        store
            .set_transfer_state(id, TransferStates::IN_PROGRESS, None, 25)
            .unwrap();
        let running = store.transfer(id).unwrap().unwrap();
        assert_eq!(
            (running.enqueued_at, running.started_at, running.ended_at),
            (Some(10), Some(20), None)
        );
        store
            .set_transfer_state(
                id,
                TransferStates::COMPLETED | TransferStates::ERRORED,
                Some("boom"),
                30,
            )
            .unwrap();
        let failed = store.transfer(id).unwrap().unwrap();
        assert_eq!(failed.ended_at, Some(30));
        assert_eq!(failed.exception.as_deref(), Some("boom"));
        // Retrying clears the end.
        store
            .set_transfer_state(id, TransferStates::QUEUED, None, 40)
            .unwrap();
        let retried = store.transfer(id).unwrap().unwrap();
        assert_eq!((retried.ended_at, retried.exception), (None, None));
        assert!(
            !store
                .set_transfer_state(id + 9, TransferStates::QUEUED, None, 1)
                .unwrap()
        );
    }

    #[test]
    fn progress_and_listing_by_direction_and_state() {
        let store = Store::open_in_memory().unwrap();
        let a = download(&store, "a");
        let b = download(&store, "b");
        store
            .insert_transfer(&NewTransfer::new(Direction::Upload, "bob", "c", 1))
            .unwrap();
        store.set_transfer_progress(a, 400, 50, Some(3)).unwrap();
        store
            .set_transfer_state(
                b,
                TransferStates::COMPLETED | TransferStates::SUCCEEDED,
                None,
                5,
            )
            .unwrap();
        let a = store.transfer(a).unwrap().unwrap();
        assert_eq!(
            (a.bytes_transferred, a.average_speed, a.queue_position),
            (400, 50, Some(3))
        );
        assert_eq!(store.transfers(Direction::Download, None).unwrap().len(), 2);
        assert_eq!(store.transfers(Direction::Upload, None).unwrap().len(), 1);
        let done = store
            .transfers(Direction::Download, Some(TransferStates::SUCCEEDED))
            .unwrap();
        assert_eq!(
            done.iter()
                .map(|t| t.remote_path.as_str())
                .collect::<Vec<_>>(),
            ["b"]
        );
    }

    #[test]
    fn clearing_honours_the_direction_the_flags_and_the_age() {
        let store = Store::open_in_memory().unwrap();
        let old = download(&store, "old");
        let recent = download(&store, "recent");
        let live = download(&store, "live");
        let upload = store
            .insert_transfer(&NewTransfer::new(Direction::Upload, "bob", "u", 1))
            .unwrap();
        let ok = TransferStates::COMPLETED | TransferStates::SUCCEEDED;
        for (id, at) in [(old, 100), (recent, 900), (upload, 100)] {
            store.set_transfer_state(id, ok, None, at).unwrap();
        }
        store
            .set_transfer_state(live, TransferStates::IN_PROGRESS, None, 100)
            .unwrap();
        let cleared = store
            .clear_transfers(Direction::Download, TransferStates::SUCCEEDED, Some(500))
            .unwrap();
        assert_eq!(cleared, 1);
        assert!(store.transfer(old).unwrap().is_none());
        for id in [recent, live, upload] {
            assert!(store.transfer(id).unwrap().is_some());
        }
        assert_eq!(
            store
                .clear_transfers(Direction::Download, TransferStates::COMPLETED, None)
                .unwrap(),
            1
        );
        assert!(store.remove_transfer(live).unwrap());
        assert!(!store.remove_transfer(live).unwrap());
    }

    #[test]
    fn a_transfer_inserted_as_finished_has_an_end_time() {
        let store = Store::open_in_memory().unwrap();
        let mut new = NewTransfer::new(Direction::Download, "a", "p", 1);
        new.state = TransferStates::COMPLETED | TransferStates::SUCCEEDED;
        new.requested_at = 77;
        let id = store.insert_transfer(&new).unwrap();
        assert_eq!(store.transfer(id).unwrap().unwrap().ended_at, Some(77));
    }
}
