// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Automation: wants, the jobs that run the pipeline for them, and the candidate folders each
//! job ranked. Every step a job takes is written here before it is taken, so a restart picks up
//! where the last run left off.

use std::path::PathBuf;

use orf_api::v1::{CandidateFile, CandidateState, JobStage, ScorePoint, WantKind};
use rusqlite::{OptionalExtension, Row};

use super::{Store, StoreError, StoreResult};

/// Something automation is asked to get.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WantRecord {
    pub id: i64,
    pub kind: WantKind,
    /// The release or artist MBID; the text of a query want.
    pub target: String,
    pub title: String,
    pub artist: String,
    pub date: String,
    pub enabled: bool,
    /// The artist want that added this release want.
    pub parent_id: Option<i64>,
    pub added_at: i64,
    pub checked_at: Option<i64>,
    pub fulfilled_at: Option<i64>,
}

/// A want to add.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewWant {
    pub kind: WantKind,
    pub target: String,
    pub title: String,
    pub artist: String,
    pub date: String,
    pub parent_id: Option<i64>,
    pub added_at: i64,
}

/// One run of the pipeline for a want. `kind`, `title`, `artist` and `date` are the want's,
/// read along with the job and never written by [`Store::save_job`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobRecord {
    pub id: i64,
    pub want_id: i64,
    pub kind: WantKind,
    pub title: String,
    pub artist: String,
    pub date: String,
    pub stage: JobStage,
    /// The rank of the candidate being tried.
    pub candidate: Option<u32>,
    /// The transfers of that candidate's download.
    pub transfer_ids: Vec<i64>,
    /// Where that candidate is downloaded to.
    pub staging_dir: Option<PathBuf>,
    /// Where the release was imported to.
    pub library_dir: Option<PathBuf>,
    pub error: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub finished_at: Option<i64>,
}

/// A folder a job's search found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateRecord {
    /// 1 is the best.
    pub rank: u32,
    pub username: String,
    /// The remote folder, backslash separated.
    pub directory: String,
    pub files: Vec<CandidateFile>,
    pub score: i32,
    pub reasons: Vec<ScorePoint>,
    pub rejected: Option<String>,
    pub state: CandidateState,
    pub failure: Option<String>,
}

/// How a peer's downloads to us went before.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Delivery {
    pub succeeded: u32,
    pub failed: u32,
}

fn invalid(what: &str, value: &str) -> StoreError {
    StoreError::Invalid(format!("unknown {what} '{value}'"))
}

const WANT_COLUMNS: &str = "id, kind, target, title, artist, date, enabled, parent_id, added_at, \
     checked_at, fulfilled_at";

fn want_row(row: &Row<'_>) -> rusqlite::Result<(WantRecord, String)> {
    let kind: String = row.get(1)?;
    Ok((
        WantRecord {
            id: row.get(0)?,
            kind: WantKind::Query,
            target: row.get(2)?,
            title: row.get(3)?,
            artist: row.get(4)?,
            date: row.get(5)?,
            enabled: row.get(6)?,
            parent_id: row.get(7)?,
            added_at: row.get(8)?,
            checked_at: row.get(9)?,
            fulfilled_at: row.get(10)?,
        },
        kind,
    ))
}

fn want_of((mut want, kind): (WantRecord, String)) -> StoreResult<WantRecord> {
    want.kind = WantKind::parse(&kind).ok_or_else(|| invalid("want kind", &kind))?;
    Ok(want)
}

const JOB_COLUMNS: &str = "j.id, j.want_id, w.kind, w.title, w.artist, w.date, j.stage, \
     j.candidate, j.transfer_ids, j.staging_dir, j.library_dir, j.error, j.created_at, \
     j.updated_at, j.finished_at";

/// A job row as SQLite has it, before the text columns are parsed.
struct RawJob {
    record: JobRecord,
    kind: String,
    stage: String,
    transfer_ids: String,
}

fn job_row(row: &Row<'_>) -> rusqlite::Result<RawJob> {
    Ok(RawJob {
        record: JobRecord {
            id: row.get(0)?,
            want_id: row.get(1)?,
            kind: WantKind::Query,
            title: row.get(3)?,
            artist: row.get(4)?,
            date: row.get(5)?,
            stage: JobStage::Queued,
            candidate: row.get(7)?,
            transfer_ids: Vec::new(),
            staging_dir: row.get::<_, Option<String>>(9)?.map(PathBuf::from),
            library_dir: row.get::<_, Option<String>>(10)?.map(PathBuf::from),
            error: row.get(11)?,
            created_at: row.get(12)?,
            updated_at: row.get(13)?,
            finished_at: row.get(14)?,
        },
        kind: row.get(2)?,
        stage: row.get(6)?,
        transfer_ids: row.get(8)?,
    })
}

fn job_of(raw: RawJob) -> StoreResult<JobRecord> {
    let mut job = raw.record;
    job.kind = WantKind::parse(&raw.kind).ok_or_else(|| invalid("want kind", &raw.kind))?;
    job.stage = JobStage::parse(&raw.stage).ok_or_else(|| invalid("job stage", &raw.stage))?;
    job.transfer_ids = serde_json::from_str(&raw.transfer_ids)?;
    Ok(job)
}

fn path_text(path: Option<&PathBuf>) -> Option<String> {
    path.map(|path| path.to_string_lossy().into_owned())
}

impl Store {
    /// Adds a want the user asked for; `None` when one of that kind and target is there
    /// already. Asking for a want the user once removed from a feed lifts the removal.
    pub fn add_want(&self, want: &NewWant) -> StoreResult<Option<i64>> {
        let conn = self.lock();
        conn.execute(
            "DELETE FROM dismissed_wants WHERE kind = ?1 AND target = ?2",
            rusqlite::params![want.kind.as_str(), want.target],
        )?;
        Self::insert_want(&conn, want)
    }

    /// Adds a want a followed artist or user brought; `None` when it is there already or the
    /// user removed it from the feed before.
    pub fn add_feed_want(&self, want: &NewWant) -> StoreResult<Option<i64>> {
        let conn = self.lock();
        let dismissed = conn
            .query_row(
                "SELECT 1 FROM dismissed_wants WHERE kind = ?1 AND target = ?2",
                rusqlite::params![want.kind.as_str(), want.target],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if dismissed {
            return Ok(None);
        }
        Self::insert_want(&conn, want)
    }

    fn insert_want(conn: &rusqlite::Connection, want: &NewWant) -> StoreResult<Option<i64>> {
        let added = conn.execute(
            "INSERT OR IGNORE INTO wants (kind, target, title, artist, date, parent_id, added_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params![
                want.kind.as_str(),
                want.target,
                want.title,
                want.artist,
                want.date,
                want.parent_id,
                want.added_at
            ],
        )?;
        Ok((added > 0).then(|| conn.last_insert_rowid()))
    }

    pub fn want(&self, id: i64) -> StoreResult<Option<WantRecord>> {
        let conn = self.lock();
        let row = conn
            .query_row(
                &format!("SELECT {WANT_COLUMNS} FROM wants WHERE id = ?1"),
                [id],
                want_row,
            )
            .optional()?;
        row.map(want_of).transpose()
    }

    /// The want of that kind and target, if there is one.
    pub fn want_by_target(&self, kind: WantKind, target: &str) -> StoreResult<Option<WantRecord>> {
        let conn = self.lock();
        let row = conn
            .query_row(
                &format!("SELECT {WANT_COLUMNS} FROM wants WHERE kind = ?1 AND target = ?2"),
                rusqlite::params![kind.as_str(), target],
                want_row,
            )
            .optional()?;
        row.map(want_of).transpose()
    }

    /// Every want in the order it was added.
    pub fn wants(&self) -> StoreResult<Vec<WantRecord>> {
        let conn = self.lock();
        let mut statement = conn.prepare_cached(&format!(
            "SELECT {WANT_COLUMNS} FROM wants ORDER BY added_at, id"
        ))?;
        let rows = statement.query_map([], want_row)?;
        rows.map(|row| want_of(row?)).collect()
    }

    pub fn set_want_enabled(&self, id: i64, enabled: bool) -> StoreResult<bool> {
        Ok(self.lock().execute(
            "UPDATE wants SET enabled = ?2 WHERE id = ?1",
            rusqlite::params![id, enabled],
        )? > 0)
    }

    /// Records what MusicBrainz says the want is.
    pub fn set_want_details(
        &self,
        id: i64,
        title: &str,
        artist: &str,
        date: &str,
    ) -> StoreResult<bool> {
        Ok(self.lock().execute(
            "UPDATE wants SET title = ?2, artist = ?3, date = ?4 WHERE id = ?1",
            rusqlite::params![id, title, artist, date],
        )? > 0)
    }

    /// Records when a followed artist was last checked for new releases.
    pub fn set_want_checked(&self, id: i64, at: i64) -> StoreResult<bool> {
        Ok(self.lock().execute(
            "UPDATE wants SET checked_at = ?2 WHERE id = ?1",
            rusqlite::params![id, at],
        )? > 0)
    }

    /// Marks the want fulfilled at `at`, or not fulfilled for `None`.
    pub fn set_want_fulfilled(&self, id: i64, at: Option<i64>) -> StoreResult<bool> {
        Ok(self.lock().execute(
            "UPDATE wants SET fulfilled_at = ?2 WHERE id = ?1",
            rusqlite::params![id, at],
        )? > 0)
    }

    /// Removes a want with its jobs and their candidates. Release wants a followed artist added
    /// stay, without a parent. A want a feed added is remembered as removed, so the feed does
    /// not add it again.
    pub fn remove_want(&self, id: i64) -> StoreResult<bool> {
        let conn = self.lock();
        conn.execute(
            "INSERT OR IGNORE INTO dismissed_wants (kind, target) \
             SELECT kind, target FROM wants WHERE id = ?1 AND parent_id IS NOT NULL",
            [id],
        )?;
        Ok(conn.execute("DELETE FROM wants WHERE id = ?1", [id])? > 0)
    }

    /// Starts a job for `want_id`, queued.
    pub fn insert_job(&self, want_id: i64, at: i64) -> StoreResult<i64> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO automation_jobs (want_id, stage, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?3)",
            rusqlite::params![want_id, JobStage::Queued.as_str(), at],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn job(&self, id: i64) -> StoreResult<Option<JobRecord>> {
        let conn = self.lock();
        let row = conn
            .query_row(
                &format!(
                    "SELECT {JOB_COLUMNS} FROM automation_jobs j JOIN wants w ON w.id = j.want_id \
                     WHERE j.id = ?1"
                ),
                [id],
                job_row,
            )
            .optional()?;
        row.map(job_of).transpose()
    }

    /// The most recent jobs first, at most `limit` of them (zero for all).
    pub fn jobs(&self, limit: u32) -> StoreResult<Vec<JobRecord>> {
        let conn = self.lock();
        let mut statement = conn.prepare_cached(&format!(
            "SELECT {JOB_COLUMNS} FROM automation_jobs j JOIN wants w ON w.id = j.want_id \
             ORDER BY j.created_at DESC, j.id DESC LIMIT ?1"
        ))?;
        let limit = if limit == 0 { -1 } else { i64::from(limit) };
        let rows = statement.query_map([limit], job_row)?;
        rows.map(|row| job_of(row?)).collect()
    }

    /// The jobs of a want, the most recent first.
    pub fn jobs_of_want(&self, want_id: i64) -> StoreResult<Vec<JobRecord>> {
        let conn = self.lock();
        let mut statement = conn.prepare_cached(&format!(
            "SELECT {JOB_COLUMNS} FROM automation_jobs j JOIN wants w ON w.id = j.want_id \
             WHERE j.want_id = ?1 ORDER BY j.created_at DESC, j.id DESC"
        ))?;
        let rows = statement.query_map([want_id], job_row)?;
        rows.map(|row| job_of(row?)).collect()
    }

    /// Jobs that are neither done, failed nor cancelled, the oldest first.
    pub fn active_jobs(&self) -> StoreResult<Vec<JobRecord>> {
        let conn = self.lock();
        let mut statement = conn.prepare_cached(&format!(
            "SELECT {JOB_COLUMNS} FROM automation_jobs j JOIN wants w ON w.id = j.want_id \
             WHERE j.stage NOT IN ('done', 'failed', 'cancelled') ORDER BY j.created_at, j.id"
        ))?;
        let rows = statement.query_map([], job_row)?;
        rows.map(|row| job_of(row?)).collect()
    }

    /// Writes the job's own columns (not the want's); false when the job is gone.
    pub fn save_job(&self, job: &JobRecord) -> StoreResult<bool> {
        let transfer_ids = serde_json::to_string(&job.transfer_ids)?;
        Ok(self.lock().execute(
            "UPDATE automation_jobs SET stage = ?2, candidate = ?3, transfer_ids = ?4, \
             staging_dir = ?5, library_dir = ?6, error = ?7, updated_at = ?8, finished_at = ?9 \
             WHERE id = ?1",
            rusqlite::params![
                job.id,
                job.stage.as_str(),
                job.candidate,
                transfer_ids,
                path_text(job.staging_dir.as_ref()),
                path_text(job.library_dir.as_ref()),
                job.error,
                job.updated_at,
                job.finished_at
            ],
        )? > 0)
    }

    pub fn remove_job(&self, id: i64) -> StoreResult<bool> {
        Ok(self
            .lock()
            .execute("DELETE FROM automation_jobs WHERE id = ?1", [id])?
            > 0)
    }

    /// Deletes the finished jobs that ended before `before`, except the latest job of each
    /// want (it tells when a failed want is due another try). Returns how many went.
    pub fn prune_jobs(&self, before: i64) -> StoreResult<usize> {
        Ok(self.lock().execute(
            "DELETE FROM automation_jobs \
             WHERE stage IN ('done', 'failed', 'cancelled') \
               AND COALESCE(finished_at, updated_at) < ?1 \
               AND id NOT IN (SELECT MAX(id) FROM automation_jobs GROUP BY want_id)",
            [before],
        )?)
    }

    /// Replaces a job's candidates.
    pub fn set_candidates(&self, job_id: i64, candidates: &[CandidateRecord]) -> StoreResult<()> {
        let mut conn = self.lock();
        let transaction = conn.transaction()?;
        transaction.execute(
            "DELETE FROM automation_candidates WHERE job_id = ?1",
            [job_id],
        )?;
        {
            let mut insert = transaction.prepare_cached(
                "INSERT INTO automation_candidates (job_id, rank, username, directory, files, \
                 score, reasons, rejected, state, failure) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            )?;
            for candidate in candidates {
                insert.execute(rusqlite::params![
                    job_id,
                    candidate.rank,
                    candidate.username,
                    candidate.directory,
                    serde_json::to_string(&candidate.files)?,
                    candidate.score,
                    serde_json::to_string(&candidate.reasons)?,
                    candidate.rejected,
                    candidate.state.as_str(),
                    candidate.failure
                ])?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    /// A job's candidates by rank.
    pub fn candidates(&self, job_id: i64) -> StoreResult<Vec<CandidateRecord>> {
        let conn = self.lock();
        let mut statement = conn.prepare_cached(
            "SELECT rank, username, directory, files, score, reasons, rejected, state, failure \
             FROM automation_candidates WHERE job_id = ?1 ORDER BY rank",
        )?;
        let rows = statement.query_map([job_id], |row| {
            Ok((
                row.get::<_, u32>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i32>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, Option<String>>(6)?,
                row.get::<_, String>(7)?,
                row.get::<_, Option<String>>(8)?,
            ))
        })?;
        rows.map(|row| {
            let (rank, username, directory, files, score, reasons, rejected, state, failure) = row?;
            Ok(CandidateRecord {
                rank,
                username,
                directory,
                files: serde_json::from_str(&files)?,
                score,
                reasons: serde_json::from_str(&reasons)?,
                rejected,
                state: CandidateState::parse(&state)
                    .ok_or_else(|| invalid("candidate state", &state))?,
                failure,
            })
        })
        .collect()
    }

    /// Moves a candidate on; false when the job has no candidate of that rank.
    pub fn set_candidate_state(
        &self,
        job_id: i64,
        rank: u32,
        state: CandidateState,
        failure: Option<&str>,
    ) -> StoreResult<bool> {
        Ok(self.lock().execute(
            "UPDATE automation_candidates SET state = ?3, failure = ?4 \
             WHERE job_id = ?1 AND rank = ?2",
            rusqlite::params![job_id, rank, state.as_str(), failure],
        )? > 0)
    }

    /// How the downloads from `username` the store still remembers went.
    pub fn delivery(&self, username: &str) -> StoreResult<Delivery> {
        use super::TransferStates;
        let conn = self.lock();
        let mut statement = conn
            .prepare_cached("SELECT state FROM transfers WHERE direction = 0 AND username = ?1")?;
        let rows = statement.query_map([username], |row| row.get::<_, u32>(0))?;
        let mut delivery = Delivery::default();
        for state in rows {
            let state = TransferStates(state?);
            if state.is_succeeded() {
                delivery.succeeded += 1;
            } else if state.is_failed() && !state.contains(TransferStates::CANCELLED) {
                delivery.failed += 1;
            }
        }
        Ok(delivery)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Direction, NewTransfer, TransferStates};

    fn new_want(kind: WantKind, target: &str) -> NewWant {
        NewWant {
            kind,
            target: target.into(),
            title: "Title".into(),
            artist: "Artist".into(),
            date: "1999".into(),
            parent_id: None,
            added_at: 10,
        }
    }

    #[test]
    fn a_feed_does_not_re_add_a_want_the_user_removed() {
        let store = Store::open_in_memory().unwrap();
        let feed = store
            .add_want(&new_want(WantKind::Artist, "artist"))
            .unwrap()
            .unwrap();
        let mut child = new_want(WantKind::Release, "album");
        child.parent_id = Some(feed);
        let id = store.add_feed_want(&child).unwrap().unwrap();
        assert!(store.remove_want(id).unwrap());
        assert_eq!(store.add_feed_want(&child).unwrap(), None);
        // Asking for it by hand lifts the removal.
        assert!(store.add_want(&child).unwrap().is_some());
    }

    #[test]
    fn wants_are_unique_per_kind_and_target() {
        let store = Store::open_in_memory().unwrap();
        let id = store
            .add_want(&new_want(WantKind::Release, "mbid"))
            .unwrap()
            .unwrap();
        assert_eq!(
            store
                .add_want(&new_want(WantKind::Release, "mbid"))
                .unwrap(),
            None
        );
        assert!(
            store
                .add_want(&new_want(WantKind::Artist, "mbid"))
                .unwrap()
                .is_some()
        );
        store.set_want_enabled(id, false).unwrap();
        store.set_want_fulfilled(id, Some(20)).unwrap();
        let want = store
            .want_by_target(WantKind::Release, "mbid")
            .unwrap()
            .unwrap();
        assert_eq!(want.id, id);
        assert!(!want.enabled);
        assert_eq!(want.fulfilled_at, Some(20));
        assert_eq!(store.wants().unwrap().len(), 2);
    }

    #[test]
    fn old_finished_jobs_go_but_the_latest_of_a_want_and_active_ones_stay() {
        let store = Store::open_in_memory().unwrap();
        let one = store
            .add_want(&new_want(WantKind::Release, "one"))
            .unwrap()
            .unwrap();
        let two = store
            .add_want(&new_want(WantKind::Release, "two"))
            .unwrap()
            .unwrap();
        let finish = |want: i64, stage: JobStage, at: i64| {
            let id = store.insert_job(want, at).unwrap();
            let mut job = store.job(id).unwrap().unwrap();
            job.stage = stage;
            job.finished_at = stage.is_final().then_some(at);
            job.updated_at = at;
            store.save_job(&job).unwrap();
            id
        };
        let old_failed = finish(one, JobStage::Failed, 100);
        let latest_of_one = finish(one, JobStage::Failed, 200);
        let old_done = finish(two, JobStage::Done, 100);
        let running = finish(two, JobStage::Downloading, 150);
        assert_eq!(store.prune_jobs(1_000).unwrap(), 2);
        assert!(store.job(old_failed).unwrap().is_none());
        assert!(store.job(old_done).unwrap().is_none());
        assert!(store.job(latest_of_one).unwrap().is_some());
        assert!(store.job(running).unwrap().is_some());
    }

    #[test]
    fn a_job_round_trips_and_goes_with_its_want() {
        let store = Store::open_in_memory().unwrap();
        let want = store
            .add_want(&new_want(WantKind::Release, "mbid"))
            .unwrap()
            .unwrap();
        let id = store.insert_job(want, 100).unwrap();
        let mut job = store.job(id).unwrap().unwrap();
        assert_eq!(job.stage, JobStage::Queued);
        assert_eq!(job.title, "Title");
        job.stage = JobStage::Downloading;
        job.candidate = Some(2);
        job.transfer_ids = vec![7, 8];
        job.staging_dir = Some(PathBuf::from("/tmp/stage"));
        job.updated_at = 120;
        assert!(store.save_job(&job).unwrap());
        assert_eq!(store.job(id).unwrap().unwrap(), job);
        assert_eq!(store.active_jobs().unwrap(), vec![job.clone()]);

        let candidate = CandidateRecord {
            rank: 1,
            username: "peer".into(),
            directory: "Music\\Album".into(),
            files: vec![CandidateFile {
                path: "Music\\Album\\01.flac".into(),
                size: 10,
                bitrate: None,
                duration: Some(200),
                sample_rate: Some(44_100),
                bit_depth: Some(16),
            }],
            score: 42,
            reasons: vec![ScorePoint {
                criterion: "format".into(),
                points: 30,
                detail: "FLAC".into(),
            }],
            rejected: None,
            state: CandidateState::Pending,
            failure: None,
        };
        store
            .set_candidates(id, std::slice::from_ref(&candidate))
            .unwrap();
        assert!(
            store
                .set_candidate_state(id, 1, CandidateState::Failed, Some("timed out"))
                .unwrap()
        );
        let stored = store.candidates(id).unwrap();
        assert_eq!(stored[0].state, CandidateState::Failed);
        assert_eq!(stored[0].failure.as_deref(), Some("timed out"));
        assert_eq!(stored[0].files, candidate.files);

        job.stage = JobStage::Done;
        store.save_job(&job).unwrap();
        assert!(store.active_jobs().unwrap().is_empty());

        assert!(store.remove_want(want).unwrap());
        assert_eq!(store.job(id).unwrap(), None);
        assert!(store.candidates(id).unwrap().is_empty());
    }

    #[test]
    fn delivery_counts_finished_downloads_only() {
        let store = Store::open_in_memory().unwrap();
        for state in [
            TransferStates::COMPLETED | TransferStates::SUCCEEDED,
            TransferStates::COMPLETED | TransferStates::SUCCEEDED,
            TransferStates::COMPLETED | TransferStates::ERRORED,
            TransferStates::QUEUED,
        ] {
            let mut new = NewTransfer::new(Direction::Download, "peer", "a\\b.flac", 1);
            new.state = state;
            store.insert_transfer(&new).unwrap();
        }
        assert_eq!(
            store.delivery("peer").unwrap(),
            Delivery {
                succeeded: 2,
                failed: 1
            }
        );
        assert_eq!(store.delivery("other").unwrap(), Delivery::default());
    }
}
