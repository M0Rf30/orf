// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! One job through the stages, from wherever the store says it is.
//!
//! - `queued`/`searching`: each query template (a query want: its text), with the excluded
//!   phrases as `-word`, waits for the global search limit, then [`Host::search`]; the first
//!   template whose results [`rank`](crate::rank::rank) to a usable candidate wins.
//!   No usable candidate: the job fails ("nothing found").
//! - `ranking`: the candidates are stored ([`Store::set_candidates`]).
//! - `downloading`: the best pending candidate is downloaded into
//!   `<staging>/<job id>/<rank>` through [`Host::download`] (a candidate of several remote
//!   folders, like a release shared as `CD1` and `CD2`, one call per folder into a
//!   subfolder of that name, so files with the same name on different discs do not
//!   collide); its transfer rows, all folders' together, are polled
//!   until every file succeeded, one failed for good, or none moved for `stall_minutes`.
//!   A file that fails in a way that may pass (the connection dropped, the peer went
//!   offline, the daemon restarted) is not the end of the candidate: after a pause, and once
//!   the engine is logged in, [`Host::retry`] continues it from its partial file, up to
//!   [`MAX_RETRIES`] times per file; the files that succeeded are never downloaded again.
//!   A refusal by the peer (not shared, too many files or megabytes, banned) or a transfer
//!   we cancelled fails the candidate at once, and so does a file that still fails after its
//!   last retry. The retries are counted in memory, so a restart gives each file its full
//!   number again. A failed candidate is cancelled, its staged files deleted, marked `failed` with the reason, and
//!   the next is tried, up to `max_candidates` tries.
//! - `verifying`, `tagging`, `importing`, `notifying`: [`verify`](crate::verify::verify) (a
//!   failure fails the candidate and goes back to `downloading`), [`tag`](crate::tag::tag),
//!   [`import`](crate::import::import), [`library::notify`]
//!   (failures are logged on the job, not fatal); then `done`, the want fulfilled and the
//!   staging folder removed.
//!
//! Each stage change is saved and emitted before the stage runs.
//!
//! A job found in the store at any stage carries on from there: `downloading` with its
//! transfers keeps following them; `verifying`, `tagging` and `importing` start over from the
//! files in the staging folder and its subfolders (tagging and importing are safe to repeat); `notifying` goes
//! on from the imported folder. A cancel is honoured until the files start moving into the
//! library; from `importing` on the job runs to its end.
//!
//! [`Host::search`]: crate::Host::search
//! [`Host::download`]: crate::Host::download
//! [`Host::retry`]: crate::Host::retry
//! [`Store::set_candidates`]: orf_core::Store::set_candidates

use std::collections::HashMap;
use std::io;
use std::mem;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use orf_api::SearchResponse;
use orf_api::v1::{CandidateFile, CandidateState, JobStage, WantKind};
use orf_core::settings::AutomationSettings;
use orf_core::store::{
    CandidateRecord, JobRecord, StoreError, StoreResult, TransferRecord, TransferStates,
    WantRecord, now,
};
use tagcore::{CoverImage, Metadata, Release};
use tokio::sync::watch;
use tokio::time::Instant;

use crate::replaygain::ReplayGain;
use crate::runner::Core;
use crate::verify::Checked;
use crate::{
    Error, Event, Expected, Result, convert, import, library, musicbrainz, rank, tag, verify,
};
use tagcore::naming::Script;

/// How often a downloading job reads its transfers.
const POLL_INTERVAL: Duration = Duration::from_secs(2);
/// How often a job that needs the server checks whether it is logged in again.
const CONNECT_POLL: Duration = Duration::from_secs(1);
/// How many times one file of a candidate is started again after a failure that may pass,
/// before the candidate is given up.
pub(crate) const MAX_RETRIES: u32 = 4;
/// How long a failed file waits before it is started again.
/// The pauses before each new try of an import that failed to move files.
const IMPORT_BACKOFF: [Duration; 2] = [Duration::from_secs(3), Duration::from_secs(15)];

const RETRY_BACKOFF: Duration = Duration::from_secs(15);

/// Runs `work` on the blocking pool: the store, MusicBrainz, the file work.
pub(crate) async fn blocking<T, F>(work: F) -> Result<T>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    Ok(tokio::task::spawn_blocking(work).await?)
}

/// What the API calls say to a job that is running: cancel it, skip its candidate. Also tells
/// them when it is over.
pub(crate) struct JobControl {
    cancel: watch::Sender<bool>,
    /// Counts the skips asked for.
    skip: watch::Sender<u32>,
    /// Counts the skips carried out.
    skipped: watch::Sender<u32>,
    finished: watch::Sender<bool>,
}

impl JobControl {
    pub(crate) fn new() -> Self {
        Self {
            cancel: watch::channel(false).0,
            skip: watch::channel(0).0,
            skipped: watch::channel(0).0,
            finished: watch::channel(false).0,
        }
    }

    pub(crate) fn request_cancel(&self) {
        self.cancel.send_replace(true);
    }

    fn is_cancelled(&self) -> bool {
        *self.cancel.borrow()
    }

    async fn cancelled(&self) {
        let mut cancel = self.cancel.subscribe();
        let _ = cancel.wait_for(|cancelled| *cancelled).await;
    }

    pub(crate) fn mark_finished(&self) {
        self.finished.send_replace(true);
    }

    /// Returns once the job's task is over.
    pub(crate) async fn wait_finished(&self) {
        let mut finished = self.finished.subscribe();
        let _ = finished.wait_for(|finished| *finished).await;
    }

    /// Asks the job to give up its candidate and waits (a few seconds at most) until it has.
    /// False when it did not get to it in time.
    pub(crate) async fn request_skip(&self) -> bool {
        let mut done = self.skipped.subscribe();
        self.skip
            .send_modify(|count| *count = count.wrapping_add(1));
        tokio::time::timeout(Duration::from_secs(5), done.changed())
            .await
            .is_ok_and(|changed| changed.is_ok())
    }

    fn skip_requests(&self) -> watch::Receiver<u32> {
        self.skip.subscribe()
    }

    fn acknowledge_skip(&self) {
        self.skipped
            .send_modify(|count| *count = count.wrapping_add(1));
    }
}

/// What stopped a stage short of its end.
enum Stop {
    /// The job was cancelled.
    Cancelled,
    /// The job or its want was removed.
    Gone,
    /// This candidate does not work (why); the next one is tried.
    Candidate(String),
    /// The job cannot go on (why).
    Job(String),
    /// Something broke that is not about the job's content.
    Error(Error),
}

type Step<T> = std::result::Result<T, Stop>;

impl From<Error> for Stop {
    fn from(error: Error) -> Self {
        Self::Error(error)
    }
}

impl From<StoreError> for Stop {
    fn from(error: StoreError) -> Self {
        Self::Error(error.into())
    }
}

/// The MusicBrainz release of a release want; nothing for a query want.
#[derive(Clone)]
struct Loaded {
    release: Option<Arc<Release>>,
    expected: Arc<Expected>,
}

/// One job being run: its record and what the stages hand to each other in memory.
struct Run {
    core: Arc<Core>,
    control: Arc<JobControl>,
    job: JobRecord,
    want: Option<WantRecord>,
    /// MusicBrainz is asked once per run.
    loaded: Option<Loaded>,
    /// Ranked by the search, stored by the `ranking` stage.
    ranked: Option<Vec<CandidateRecord>>,
    checked: Vec<Checked>,
    tagged: Vec<(PathBuf, Metadata)>,
    cover: Option<CoverImage>,
    /// The last `(bytes, total)` shown for the download.
    shown: Option<(u64, u64)>,
    /// A skip is being carried out and its caller waits for it.
    skip_pending: bool,
    /// Skip requests since the last download started: one that comes while the download is
    /// still being prepared is seen when it starts.
    skips: watch::Receiver<u32>,
    /// How many times each transfer of the current candidate was started again.
    retries: HashMap<i64, u32>,
}

/// Runs the job `job_id` from its stored stage until it is over, cancelled, or its want is
/// gone. An `Err` is a store or task failure; the job stays as it was saved.
pub(crate) async fn drive(core: Arc<Core>, control: Arc<JobControl>, job_id: i64) -> Result<()> {
    let store = core.store.clone();
    let found = blocking(move || -> StoreResult<_> {
        let Some(job) = store.job(job_id)? else {
            return Ok(None);
        };
        Ok(store.want(job.want_id)?.map(|want| (job, want)))
    })
    .await??;
    let Some((job, want)) = found else {
        return Ok(());
    };
    if job.stage.is_final() {
        return Ok(());
    }
    Run::new(core, control, job, Some(want)).go().await
}

/// Cancels a job that has no task of its own running: its downloads, its staged files, its
/// stage.
pub(crate) async fn cancel(core: Arc<Core>, control: Arc<JobControl>, job_id: i64) -> Result<()> {
    let store = core.store.clone();
    let job = blocking(move || store.job(job_id)).await??;
    let Some(job) = job.filter(|job| !job.stage.is_final()) else {
        return Ok(());
    };
    Run::new(core, control, job, None).stop().await
}

impl Run {
    fn new(
        core: Arc<Core>,
        control: Arc<JobControl>,
        job: JobRecord,
        want: Option<WantRecord>,
    ) -> Self {
        Self {
            skips: control.skip_requests(),
            core,
            control,
            job,
            want,
            loaded: None,
            ranked: None,
            checked: Vec::new(),
            tagged: Vec::new(),
            cover: None,
            shown: None,
            skip_pending: false,
            retries: HashMap::new(),
        }
    }

    async fn go(&mut self) -> Result<()> {
        match self.stages().await {
            Ok(()) | Err(Stop::Gone) => Ok(()),
            Err(Stop::Cancelled) => self.stop().await,
            Err(Stop::Error(error)) => Err(error),
            // `stages` deals with these itself.
            Err(Stop::Candidate(reason) | Stop::Job(reason)) => Err(Error::Task(reason)),
        }
    }

    /// Cancels the job: what it downloaded and staged goes, then it is `cancelled`.
    async fn stop(&mut self) -> Result<()> {
        self.clean_up().await;
        self.job.stage = JobStage::Cancelled;
        self.job.error = None;
        self.job.finished_at = Some(now());
        self.job.transfer_ids.clear();
        match self.save().await {
            Ok(()) | Err(Stop::Gone) => Ok(()),
            Err(Stop::Error(error)) => Err(error),
            Err(Stop::Cancelled | Stop::Candidate(_) | Stop::Job(_)) => Ok(()),
        }
    }

    /// Takes the stages one after the other until the job is over.
    async fn stages(&mut self) -> Step<()> {
        loop {
            match self.step().await {
                Ok(()) => {}
                Err(Stop::Candidate(reason)) => {
                    self.fail_candidate(reason).await?;
                    if mem::take(&mut self.skip_pending) {
                        self.control.acknowledge_skip();
                    }
                }
                Err(Stop::Job(error)) => self.fail_job(error).await?,
                Err(other) => return Err(other),
            }
            if self.job.stage.is_final() {
                return Ok(());
            }
        }
    }

    /// Runs the stage the job is in.
    async fn step(&mut self) -> Step<()> {
        let committed = matches!(self.job.stage, JobStage::Importing | JobStage::Notifying);
        if !committed && self.control.is_cancelled() {
            return Err(Stop::Cancelled);
        }
        match self.job.stage {
            JobStage::Queued => self.begin().await,
            JobStage::Searching => self.search().await,
            JobStage::Ranking => self.store_ranking().await,
            JobStage::Downloading => self.download().await,
            JobStage::Verifying => self.verify().await,
            // Found in these stages after a restart, the tags and files are not in memory.
            JobStage::Tagging if self.checked.is_empty() => self.enter(JobStage::Verifying).await,
            JobStage::Tagging => self.tag().await,
            JobStage::Importing if self.tagged.is_empty() => self.resume_import().await,
            JobStage::Importing => self.import().await,
            JobStage::Notifying if self.job.library_dir.is_none() => {
                self.enter(JobStage::Verifying).await
            }
            JobStage::Notifying => self.notify().await,
            JobStage::Done | JobStage::Failed | JobStage::Cancelled => Ok(()),
        }
    }

    /// Moves the job to `stage`, saved and announced before the stage runs.
    async fn enter(&mut self, stage: JobStage) -> Step<()> {
        self.job.stage = stage;
        self.save().await
    }

    /// Writes the job and tells the host. `Stop::Gone` when the job was removed meanwhile.
    async fn save(&mut self) -> Step<()> {
        self.job.updated_at = now();
        let core = self.core.clone();
        let job = self.job.clone();
        let (saved, bytes, total) = blocking(move || -> StoreResult<_> {
            let saved = core.store.save_job(&job)?;
            let (bytes, total) = convert::progress(&core.store, &job)?;
            Ok((saved, bytes, total))
        })
        .await??;
        if !saved {
            return Err(Stop::Gone);
        }
        self.shown = Some((bytes, total));
        self.core.host.emit(Event::Job {
            job: self.job.clone(),
            bytes,
            total,
        });
        Ok(())
    }

    /// Runs `future`, unless the job is cancelled first.
    async fn unless_cancelled<T>(&self, future: impl Future<Output = T>) -> Step<T> {
        tokio::select! {
            biased;
            () = self.control.cancelled() => Err(Stop::Cancelled),
            value = future => Ok(value),
        }
    }

    /// Waits until the engine is logged in; nothing goes out before.
    async fn connected(&self) -> Step<()> {
        while !self.core.host.is_connected() {
            self.unless_cancelled(tokio::time::sleep(CONNECT_POLL))
                .await?;
        }
        Ok(())
    }

    /// The release a release want is about, as MusicBrainz has it.
    async fn loaded(&mut self) -> Step<Loaded> {
        if let Some(loaded) = &self.loaded {
            return Ok(loaded.clone());
        }
        let loaded = if self.job.kind == WantKind::Release {
            let Some(want) = &self.want else {
                return Err(Stop::Job("the want is gone".to_owned()));
            };
            let mbid = want.target.clone();
            let settings = self.core.settings.clone();
            match blocking(move || musicbrainz::release(&mbid, &settings)).await? {
                Ok((release, expected)) => Loaded {
                    release: Some(Arc::new(release)),
                    expected: Arc::new(expected),
                },
                Err(error) => return Err(Stop::Job(format!("MusicBrainz: {error}"))),
            }
        } else {
            Loaded {
                release: None,
                expected: Arc::new(Expected::default()),
            }
        };
        self.loaded = Some(loaded.clone());
        Ok(loaded)
    }

    // ---- searching and ranking ----

    async fn search(&mut self) -> Step<()> {
        let loaded = self.loaded().await?;
        let queries = queries(
            self.job.kind,
            &self.job.title,
            &self.job.artist,
            &self.job.date,
            &self.core.settings,
        );
        if queries.is_empty() {
            return Err(Stop::Job("there is nothing to search for".to_owned()));
        }
        // The first ranking that found folders but none usable, shown if nothing else works.
        let mut rejected: Option<Vec<CandidateRecord>> = None;
        let mut last_error = None;
        for query in &queries {
            let responses = match self.search_once(query).await? {
                Ok(responses) => responses,
                Err(error) => {
                    tracing::warn!(job = self.job.id, query, %error, "automation search failed");
                    last_error = Some(error);
                    continue;
                }
            };
            let ranked = self
                .rank_responses(responses, loaded.expected.clone())
                .await?;
            if ranked.iter().any(|candidate| candidate.rejected.is_none()) {
                self.ranked = Some(ranked);
                return self.enter(JobStage::Ranking).await;
            }
            if rejected.is_none() && !ranked.is_empty() {
                rejected = Some(ranked);
            }
        }
        let error = match (&rejected, last_error) {
            (Some(candidates), _) => format!(
                "nothing usable found: {}",
                candidates
                    .iter()
                    .find_map(|candidate| candidate.rejected.clone())
                    .unwrap_or_else(|| "every folder was rejected".to_owned())
            ),
            (None, Some(error)) => format!("the search failed: {error}"),
            (None, None) => "nothing found".to_owned(),
        };
        if let Some(candidates) = rejected {
            self.store_candidates(candidates).await?;
        }
        Err(Stop::Job(error))
    }

    /// One automation search, once the global limit lets it go out.
    async fn search_once(
        &self,
        query: &str,
    ) -> Step<std::result::Result<Vec<SearchResponse>, String>> {
        let timeout = Duration::from_secs(self.core.settings.search_timeout_secs.max(1));
        loop {
            self.connected().await?;
            let slot = self
                .core
                .limiter
                .reserve(self.core.settings.search_interval());
            self.unless_cancelled(tokio::time::sleep_until(slot.at()))
                .await?;
            drop(slot);
            if !self.core.host.is_connected() {
                continue;
            }
            return self
                .unless_cancelled(self.core.host.search(query, timeout))
                .await;
        }
    }

    async fn rank_responses(
        &self,
        responses: Vec<SearchResponse>,
        expected: Arc<Expected>,
    ) -> Step<Vec<CandidateRecord>> {
        let core = self.core.clone();
        Ok(blocking(move || {
            let history = |user: &str| core.store.delivery(user).unwrap_or_default();
            rank::rank(&responses, &expected, &core.settings, &history)
        })
        .await?)
    }

    async fn store_candidates(&self, candidates: Vec<CandidateRecord>) -> Step<()> {
        let core = self.core.clone();
        let job_id = self.job.id;
        let candidates = blocking(move || -> StoreResult<_> {
            core.store.set_candidates(job_id, &candidates)?;
            Ok(candidates)
        })
        .await??;
        self.core
            .host
            .emit(Event::Candidates { job_id, candidates });
        Ok(())
    }

    async fn candidates(&self) -> Step<Vec<CandidateRecord>> {
        let core = self.core.clone();
        let job_id = self.job.id;
        Ok(blocking(move || core.store.candidates(job_id)).await??)
    }

    /// Moves one candidate to `state` and announces the job's candidates.
    async fn mark(&self, rank: u32, state: CandidateState, failure: Option<String>) -> Step<()> {
        let core = self.core.clone();
        let job_id = self.job.id;
        let candidates = blocking(move || -> StoreResult<_> {
            core.store
                .set_candidate_state(job_id, rank, state, failure.as_deref())?;
            core.store.candidates(job_id)
        })
        .await??;
        self.core
            .host
            .emit(Event::Candidates { job_id, candidates });
        Ok(())
    }

    /// The `ranking` stage: the candidates the search ranked are stored.
    async fn store_ranking(&mut self) -> Step<()> {
        if let Some(ranked) = self.ranked.take() {
            self.store_candidates(ranked).await?;
        }
        let usable = self
            .candidates()
            .await?
            .iter()
            .any(|candidate| candidate.rejected.is_none());
        // A job found here after a restart without candidates searches again.
        let next = if usable {
            JobStage::Downloading
        } else {
            JobStage::Searching
        };
        self.enter(next).await
    }

    // ---- downloading ----

    /// Where the staged files of this job go.
    fn job_dir(&self) -> PathBuf {
        self.core
            .settings
            .staging_dir(&self.core.download_dir)
            .join(self.job.id.to_string())
    }

    async fn download(&mut self) -> Step<()> {
        let candidates = self.candidates().await?;
        let tries = usize::try_from(self.core.settings.max_candidates)
            .unwrap_or(usize::MAX)
            .max(1);
        let failed = candidates
            .iter()
            .filter(|candidate| candidate.state == CandidateState::Failed)
            .count();
        let resumed = candidates
            .iter()
            .find(|candidate| candidate.state == CandidateState::Downloading)
            .cloned();
        let candidate = match &resumed {
            Some(candidate) => candidate.clone(),
            None => {
                let next = candidates.iter().find(|candidate| {
                    candidate.state == CandidateState::Pending && candidate.rejected.is_none()
                });
                match next {
                    Some(candidate) if failed < tries => candidate.clone(),
                    _ => return Err(Stop::Job(exhausted(&candidates, failed))),
                }
            }
        };
        let following = resumed.is_some()
            && self.job.candidate == Some(candidate.rank)
            && !self.job.transfer_ids.is_empty();
        if !following {
            self.start_download(&candidate).await?;
        }
        match self.follow().await? {
            Ok(()) => self.enter(JobStage::Verifying).await,
            Err(reason) => Err(Stop::Candidate(reason)),
        }
    }

    /// Queues the candidate's files with the host, into a clean folder of its own: one host
    /// call for a candidate that is one remote folder, one call per remote folder, each into a
    /// subfolder named like it, for a set of disc folders.
    async fn start_download(&mut self, candidate: &CandidateRecord) -> Step<()> {
        let dir = self.job_dir().join(candidate.rank.to_string());
        let parts = by_folder(&candidate.files, &dir);
        let prepared = {
            let dirs: Vec<PathBuf> = parts.iter().map(|part| part.dir.clone()).collect();
            let dir = dir.clone();
            blocking(move || -> io::Result<()> {
                remove_dir(&dir)?;
                std::fs::create_dir_all(&dir)?;
                dirs.iter().try_for_each(std::fs::create_dir_all)
            })
            .await?
        };
        if let Err(error) = prepared {
            return Err(Stop::Candidate(format!(
                "cannot prepare {}: {error}",
                dir.display()
            )));
        }
        self.job.candidate = Some(candidate.rank);
        self.job.staging_dir = Some(dir.clone());
        self.job.transfer_ids.clear();
        self.retries.clear();
        self.mark(candidate.rank, CandidateState::Downloading, None)
            .await?;
        self.save().await?;
        self.connected().await?;
        for part in &parts {
            // Not cancellable: the host has queued the transfers by the time it answers, and
            // their ids are the only way to cancel them. Kept as they come, so a folder that
            // fails to queue still has the ones before it cancelled with the candidate.
            let queued = self
                .core
                .host
                .download(&candidate.username, &part.files, &part.dir)
                .await;
            match queued {
                Ok(ids) if !ids.is_empty() => {
                    self.job.transfer_ids.extend(ids);
                    self.save().await?;
                }
                Ok(_) => return Err(Stop::Candidate("the host queued no files".to_owned())),
                Err(error) => {
                    return Err(Stop::Candidate(format!(
                        "the download could not start: {error}"
                    )));
                }
            }
        }
        Ok(())
    }

    /// Follows the candidate's transfers until they all succeed (`Ok(Ok)`), one fails or they
    /// stall (`Ok(Err(reason))`).
    async fn follow(&mut self) -> Step<std::result::Result<(), String>> {
        let stall = match self.core.settings.stall_minutes {
            0 => None,
            minutes => Some(Duration::from_secs(minutes.saturating_mul(60))),
        };
        let mut skips = mem::replace(&mut self.skips, self.control.skip_requests());
        let mut last_move = Instant::now();
        let mut seen: Option<Vec<(u64, u32)>> = None;
        loop {
            let rows = self.transfers().await?;
            match judge(&rows) {
                Judgement::Succeeded => return Ok(Ok(())),
                Judgement::Failed(reason) => return Ok(Err(reason)),
                Judgement::Retry(failures) => {
                    if let Some(reason) = self.retry_failed(&failures, &mut skips).await? {
                        return Ok(Err(reason));
                    }
                    // The rows are read again after the usual pause, once the host has
                    // written them; the files that went on meanwhile count as moving.
                    last_move = Instant::now();
                    seen = None;
                }
                Judgement::Waiting {
                    bytes,
                    total,
                    signature,
                } => {
                    if seen.as_ref() != Some(&signature) {
                        seen = Some(signature);
                        last_move = Instant::now();
                    }
                    if self.shown != Some((bytes, total)) {
                        self.shown = Some((bytes, total));
                        self.core.host.emit(Event::Job {
                            job: self.job.clone(),
                            bytes,
                            total,
                        });
                    }
                    if let Some(limit) = stall
                        && last_move.elapsed() >= limit
                    {
                        return Ok(Err(format!(
                            "no progress for {} minutes",
                            limit.as_secs() / 60
                        )));
                    }
                }
            }
            tokio::select! {
                biased;
                () = self.control.cancelled() => return Err(Stop::Cancelled),
                skipped = skips.changed() => {
                    if skipped.is_ok() {
                        self.skip_pending = true;
                        return Ok(Err("skipped".to_owned()));
                    }
                }
                () = tokio::time::sleep(POLL_INTERVAL) => {}
            }
        }
    }

    /// Starts the files in `failures` (their position in the job's transfers and why each
    /// failed) again, after a pause. Returns the reason to give the candidate up instead: a
    /// file that is out of retries, a host that cannot restart one, or a skip asked for during
    /// the pause.
    async fn retry_failed(
        &mut self,
        failures: &[(usize, String)],
        skips: &mut watch::Receiver<u32>,
    ) -> Step<Option<String>> {
        for (index, reason) in failures {
            let used = self
                .job
                .transfer_ids
                .get(*index)
                .and_then(|id| self.retries.get(id))
                .copied()
                .unwrap_or(0);
            if used >= MAX_RETRIES {
                return Ok(Some(format!(
                    "{reason} (failed again after {used} retries)"
                )));
            }
        }
        tracing::info!(
            job = self.job.id,
            files = failures.len(),
            "automation download retried"
        );
        tokio::select! {
            biased;
            () = self.control.cancelled() => return Err(Stop::Cancelled),
            skipped = skips.changed() => {
                if skipped.is_ok() {
                    self.skip_pending = true;
                    return Ok(Some("skipped".to_owned()));
                }
            }
            () = tokio::time::sleep(RETRY_BACKOFF) => {}
        }
        self.connected().await?;
        let mut moved = false;
        for (index, reason) in failures {
            let Some(id) = self.job.transfer_ids.get(*index).copied() else {
                continue;
            };
            let used = self.retries.remove(&id).unwrap_or(0);
            match self.core.host.retry(id).await {
                Ok(new_id) => {
                    self.retries.insert(new_id, used + 1);
                    if new_id != id
                        && let Some(slot) = self.job.transfer_ids.get_mut(*index)
                    {
                        *slot = new_id;
                        moved = true;
                    }
                }
                Err(error) => {
                    return Ok(Some(format!("{reason} (it could not be retried: {error})")));
                }
            }
        }
        if moved {
            self.save().await?;
        }
        Ok(None)
    }

    /// The job's transfer rows, in the order of its files; `None` for one that is gone.
    async fn transfers(&self) -> Step<Vec<Option<TransferRecord>>> {
        let core = self.core.clone();
        let ids = self.job.transfer_ids.clone();
        Ok(blocking(move || -> StoreResult<_> {
            ids.iter().map(|id| core.store.transfer(*id)).collect()
        })
        .await??)
    }

    /// Gives up on the candidate being tried and goes back to `downloading` for the next one.
    async fn fail_candidate(&mut self, reason: String) -> Step<()> {
        tracing::info!(job = self.job.id, rank = ?self.job.candidate, %reason, "automation candidate failed");
        self.clean_up().await;
        self.checked.clear();
        self.tagged.clear();
        self.cover = None;
        self.job.transfer_ids.clear();
        if let Some(rank) = self.job.candidate {
            self.mark(rank, CandidateState::Failed, Some(reason.clone()))
                .await?;
        }
        self.job.error = Some(reason);
        self.job.stage = JobStage::Downloading;
        self.save().await
    }

    async fn fail_job(&mut self, error: String) -> Step<()> {
        tracing::info!(job = self.job.id, %error, "automation job failed");
        self.clean_up().await;
        self.job.transfer_ids.clear();
        self.job.stage = JobStage::Failed;
        self.job.error = Some(error);
        self.job.finished_at = Some(now());
        self.save().await
    }

    /// Cancels the transfers still going and deletes what the job staged. Transfers that
    /// are over stay, as the host's record of how the peer delivered.
    async fn clean_up(&mut self) {
        let core = self.core.clone();
        let ids = mem::take(&mut self.job.transfer_ids);
        let unfinished = blocking(move || -> StoreResult<Vec<i64>> {
            let mut unfinished = Vec::new();
            for id in ids {
                if core
                    .store
                    .transfer(id)?
                    .is_some_and(|row| !row.state.is_completed())
                {
                    unfinished.push(id);
                }
            }
            Ok(unfinished)
        })
        .await;
        match unfinished {
            Ok(Ok(unfinished)) if !unfinished.is_empty() => {
                self.core.host.cancel(&unfinished).await;
            }
            Ok(Ok(_)) => {}
            Ok(Err(error)) => {
                tracing::warn!(job = self.job.id, %error, "cannot read the transfers");
            }
            Err(error) => tracing::warn!(job = self.job.id, %error, "cannot read the transfers"),
        }
        self.remove_staging().await;
    }

    async fn remove_staging(&mut self) {
        let dir = self.job_dir();
        match blocking(move || remove_dir(&dir)).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::warn!(job = self.job.id, %error, "cannot delete the staged files");
            }
            Err(error) => {
                tracing::warn!(job = self.job.id, %error, "cannot delete the staged files");
            }
        }
        self.job.staging_dir = None;
    }

    // ---- verifying, tagging, importing, notifying ----

    /// The files the candidate's transfers left in the staging folder and its subfolders, in
    /// file order.
    async fn staged_files(&self) -> Step<Vec<PathBuf>> {
        let core = self.core.clone();
        let ids = self.job.transfer_ids.clone();
        let dir = self.job.staging_dir.clone();
        Ok(blocking(move || -> StoreResult<Vec<PathBuf>> {
            let mut paths = Vec::new();
            let mut complete = !ids.is_empty();
            for id in &ids {
                match core.store.transfer(*id)?.and_then(|row| row.local_path) {
                    Some(path) => paths.push(PathBuf::from(path)),
                    None => {
                        complete = false;
                        break;
                    }
                }
            }
            if complete {
                return Ok(paths);
            }
            // The host forgot the transfers: what is in the folder is what was downloaded.
            Ok(dir.map(|dir| files_below(&dir)).unwrap_or_default())
        })
        .await??)
    }

    async fn verify(&mut self) -> Step<()> {
        let loaded = self.loaded().await?;
        let files = self.staged_files().await?;
        if files.is_empty() {
            return Err(Stop::Candidate("no downloaded files were found".to_owned()));
        }
        let core = self.core.clone();
        let verdict =
            blocking(move || verify::verify(&files, &loaded.expected, &core.settings)).await?;
        match verdict {
            Err(reason) => Err(Stop::Candidate(reason)),
            Ok(checked) if checked.is_empty() => {
                Err(Stop::Candidate("no downloaded files were found".to_owned()))
            }
            Ok(checked) => {
                if let Some(rank) = self.job.candidate {
                    self.mark(rank, CandidateState::Chosen, None).await?;
                }
                self.checked = checked;
                self.enter(JobStage::Tagging).await
            }
        }
    }

    /// Found importing after a restart: some files may already be in the library. The ones still
    /// in staging are tagged and imported again; with none left, everything was imported.
    async fn resume_import(&mut self) -> Step<()> {
        let staged = self.staged_files().await?;
        let remaining: Vec<PathBuf> = staged.into_iter().filter(|path| path.is_file()).collect();
        if remaining.is_empty() {
            let library = self.core.settings.library_dir(&self.core.download_dir);
            self.job.library_dir = Some(library);
            return self.enter(JobStage::Notifying).await;
        }
        match blocking(move || verify::load_in_order(&remaining)).await? {
            Ok(checked) => {
                self.checked = checked;
                self.enter(JobStage::Tagging).await
            }
            Err(error) => Err(Stop::Job(format!("the import cannot resume: {error}"))),
        }
    }

    async fn tag(&mut self) -> Step<()> {
        let mut loaded = self.loaded().await?;
        let checked = mem::take(&mut self.checked);
        let core = self.core.clone();
        let replaygain = self.core.settings.replaygain.then_some(ReplayGain {
            overwrite: self.core.settings.replaygain_overwrite,
        });
        let job = self.job.id;
        let (loaded, cover, tagged) = blocking(move || {
            let settings = &core.settings;
            // A query want has no release to tag from: find the one the files are.
            if loaded.release.is_none()
                && settings.identify_queries
                && let Some((release, expected, route)) = musicbrainz::identify(&checked, settings)
            {
                tracing::info!(job, mbid = %release.id.id, ?route, "folder identified as a MusicBrainz release");
                loaded = Loaded {
                    release: Some(Arc::new(release)),
                    expected: Arc::new(expected),
                };
            }
            let release = loaded.release.as_deref();
            let folder = checked.first().and_then(|file| file.path.parent());
            let cover = release
                .filter(|_| settings.cover_art)
                .and_then(|release| musicbrainz::cover(release, folder, settings));
            // The files get a copy no larger than `cover_max_px`; `cover.jpg` is full size.
            let embedded = cover
                .as_ref()
                .map(|cover| tagcore::coverart::shrink(cover, settings.cover_max_px));
            let tagged = tag::tag(&checked, release, embedded.as_ref(), replaygain);
            (loaded, cover, tagged)
        })
        .await?;
        match tagged {
            Ok(tagged) => {
                self.loaded = Some(loaded);
                self.tagged = tagged;
                self.cover = cover;
                self.enter(JobStage::Importing).await
            }
            Err(error) => Err(Stop::Candidate(format!("tagging failed: {error}"))),
        }
    }

    /// The first stage of a new job: staged files an earlier import failure left for the want
    /// are taken over and imported; otherwise the job searches.
    async fn begin(&mut self) -> Step<()> {
        let core = self.core.clone();
        let want_id = self.job.want_id;
        let own = self.job.id;
        let dir = self.job_dir();
        let adopted = blocking(move || -> StoreResult<Option<PathBuf>> {
            for mut earlier in core.store.jobs_of_want(want_id)? {
                let Some(from) = earlier.staging_dir.clone() else {
                    continue;
                };
                if earlier.id == own || earlier.stage != JobStage::Failed {
                    continue;
                }
                match take_over_staging(&from, &dir) {
                    Ok(taken) => {
                        earlier.staging_dir = None;
                        core.store.save_job(&earlier)?;
                        if taken {
                            return Ok(Some(dir));
                        }
                    }
                    Err(error) => {
                        tracing::warn!(job = earlier.id, %error, "cannot reuse the staged files");
                    }
                }
            }
            Ok(None)
        })
        .await??;
        match adopted {
            Some(dir) => {
                tracing::info!(job = self.job.id, "automation job resumes a failed import");
                self.job.staging_dir = Some(dir);
                self.enter(JobStage::Importing).await
            }
            None => self.enter(JobStage::Searching).await,
        }
    }

    /// Imports the tagged files. A failure to move them is tried again after each of
    /// [`IMPORT_BACKOFF`]; if it persists the job fails but the staged files stay, for the
    /// next job of the want to resume the import from.
    async fn import(&mut self) -> Step<()> {
        let files = Arc::new(mem::take(&mut self.tagged));
        let cover = Arc::new(self.cover.take().filter(|_| self.core.settings.cover_art));
        let script = match Script::parse(&self.core.settings.naming) {
            Ok(script) => Arc::new(script),
            Err(error) => return Err(Stop::Job(format!("the import failed: {error}"))),
        };
        // What the tries before did, so a file moved already is not looked for again.
        let placed = Arc::new(std::sync::Mutex::new(tagcore::place::Placed::default()));
        let mut attempt = 0;
        let error = loop {
            let core = self.core.clone();
            let (files, cover, script) = (files.clone(), cover.clone(), script.clone());
            let placed = placed.clone();
            let imported = blocking(move || {
                let library = core.settings.library_dir(&core.download_dir);
                let mut placed = placed
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                import::import_resuming(
                    &files,
                    &library,
                    &script,
                    core.settings.on_conflict,
                    cover.as_ref().as_ref(),
                    &mut placed,
                )
            })
            .await?;
            match imported {
                Ok(imported) => {
                    self.job.library_dir = Some(imported.dir);
                    return self.enter(JobStage::Notifying).await;
                }
                Err(error) => match IMPORT_BACKOFF.get(attempt) {
                    Some(wait) => {
                        tracing::warn!(job = self.job.id, %error, "automation import failed, trying again");
                        attempt += 1;
                        tokio::time::sleep(*wait).await;
                    }
                    None => break error,
                },
            }
        };
        tracing::info!(job = self.job.id, %error, "automation job failed");
        self.job.transfer_ids.clear();
        self.job.stage = JobStage::Failed;
        self.job.error = Some(format!("the import failed: {error}"));
        self.job.finished_at = Some(now());
        self.save().await
    }

    async fn notify(&mut self) -> Step<()> {
        let Some(dir) = self.job.library_dir.clone() else {
            return self.enter(JobStage::Verifying).await;
        };
        let library = self.core.settings.library_dir(&self.core.download_dir);
        let failures = library::notify(&self.core.settings, &library, &dir).await;
        for failure in &failures {
            tracing::warn!(job = self.job.id, %failure, "library server not told");
        }
        self.finish(failures).await
    }

    /// The release is in the library: the want is fulfilled and the staging folder goes.
    async fn finish(&mut self, failures: Vec<String>) -> Step<()> {
        self.remove_staging().await;
        let at = now();
        self.job.stage = JobStage::Done;
        self.job.finished_at = Some(at);
        self.job.updated_at = at;
        self.job.error = (!failures.is_empty()).then(|| failures.join("; "));
        let core = self.core.clone();
        let job = self.job.clone();
        let (saved, want, bytes, total) = blocking(move || -> StoreResult<_> {
            core.store.set_want_fulfilled(job.want_id, Some(at))?;
            let saved = core.store.save_job(&job)?;
            let (bytes, total) = convert::progress(&core.store, &job)?;
            Ok((saved, core.store.want(job.want_id)?, bytes, total))
        })
        .await??;
        if !saved {
            return Err(Stop::Gone);
        }
        tracing::info!(job = self.job.id, dir = ?self.job.library_dir, "automation job done");
        self.core.host.emit(Event::Job {
            job: self.job.clone(),
            bytes,
            total,
        });
        if let Some(want) = want {
            self.core.host.emit(Event::Want(want));
        }
        Ok(())
    }
}

/// Why no candidate is left to try.
fn exhausted(candidates: &[CandidateRecord], failed: usize) -> String {
    if failed == 0 {
        return "no usable folder was found".to_owned();
    }
    let last = candidates
        .iter()
        .rev()
        .find(|candidate| candidate.state == CandidateState::Failed)
        .and_then(|candidate| candidate.failure.as_deref())
        .unwrap_or("it failed");
    format!("no folder worked ({failed} tried); the last: {last}")
}

/// Deletes a folder with what is in it; one that is not there is fine.
/// Moves the staged files of a failed job from `from` to `to`; false when `from` holds none
/// (it is removed).
fn take_over_staging(from: &Path, to: &Path) -> io::Result<bool> {
    if files_below(from).is_empty() {
        remove_dir(from)?;
        return Ok(false);
    }
    remove_dir(to)?;
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::rename(from, to)?;
    Ok(true)
}

fn remove_dir(dir: &Path) -> io::Result<()> {
    match std::fs::remove_dir_all(dir) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// The files in `dir` and the folders below it, by path.
fn files_below(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(folder) = pending.pop() {
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => pending.push(entry.path()),
                Ok(kind) if kind.is_file() => files.push(entry.path()),
                _ => {}
            }
        }
    }
    files.sort();
    files
}

/// Some of a candidate's files and where they are downloaded.
struct Part {
    files: Vec<CandidateFile>,
    dir: PathBuf,
}

/// A candidate's files by remote folder, in the order they first appear. One folder goes
/// straight into `dir`; several each go into a subfolder of `dir` named like the remote
/// folder (`CD1`), or `folder N` when that name is not one plain folder name or repeats.
fn by_folder(files: &[CandidateFile], dir: &Path) -> Vec<Part> {
    let mut folders: Vec<(&str, Vec<CandidateFile>)> = Vec::new();
    for file in files {
        let folder = file.path.rsplit_once('\\').map_or("", |(folder, _)| folder);
        match folders.iter_mut().find(|(known, _)| *known == folder) {
            Some((_, group)) => group.push(file.clone()),
            None => folders.push((folder, vec![file.clone()])),
        }
    }
    if folders.len() <= 1 {
        return vec![Part {
            files: files.to_vec(),
            dir: dir.to_path_buf(),
        }];
    }
    let mut used: Vec<String> = Vec::new();
    folders
        .into_iter()
        .enumerate()
        .map(|(index, (folder, files))| {
            let name = folder.rsplit('\\').next().unwrap_or(folder);
            let plain = {
                let mut components = Path::new(name).components();
                matches!(
                    (components.next(), components.next()),
                    (Some(Component::Normal(_)), None)
                )
            };
            let name = if plain && !used.contains(&name.to_lowercase()) {
                name.to_owned()
            } else {
                let mut n = index + 1;
                while used.contains(&format!("folder {n}")) {
                    n += 1;
                }
                format!("folder {n}")
            };
            used.push(name.to_lowercase());
            Part {
                files,
                dir: dir.join(name),
            }
        })
        .collect()
}

/// The search texts of a job, in the order they are tried: a query want's own text, or each
/// template of the settings with the release's artist, title and year (`%year%`, empty when
/// the date is unknown), and the excluded phrases as `-word`.
pub(crate) fn queries(
    kind: WantKind,
    title: &str,
    artist: &str,
    date: &str,
    settings: &AutomationSettings,
) -> Vec<String> {
    let year = date
        .get(..4)
        .filter(|year| year.bytes().all(|byte| byte.is_ascii_digit()))
        .unwrap_or_default();
    let squeeze = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let texts: Vec<String> = match kind {
        WantKind::Query => vec![squeeze(title)],
        WantKind::Release => settings
            .queries
            .iter()
            .map(|template| {
                squeeze(
                    &template
                        .replace("%artist%", artist)
                        .replace("%album%", title)
                        .replace("%year%", year),
                )
            })
            .collect(),
        WantKind::Artist | WantKind::ListenBrainz | WantKind::LastFm => Vec::new(),
    };
    // A phrase of several words cannot be one exclusion; the ranking drops those folders.
    let exclusions: Vec<String> = settings
        .excluded_phrases
        .iter()
        .map(|phrase| phrase.trim())
        .filter(|phrase| !phrase.is_empty() && !phrase.contains(char::is_whitespace))
        .map(|phrase| format!("-{phrase}"))
        .collect();
    let mut queries: Vec<String> = Vec::new();
    for text in texts {
        if text.is_empty() {
            continue;
        }
        let query = std::iter::once(text)
            .chain(exclusions.iter().cloned())
            .collect::<Vec<_>>()
            .join(" ");
        if !queries.contains(&query) {
            queries.push(query);
        }
    }
    queries
}

/// What the transfers of a download say.
#[derive(Debug, PartialEq, Eq)]
enum Judgement {
    Succeeded,
    /// A file was refused or cancelled, or its transfer is gone (why).
    Failed(String),
    /// Files failed in a way that may pass: their positions among the rows, and why.
    Retry(Vec<(usize, String)>),
    Waiting {
        bytes: u64,
        total: u64,
        /// Changes whenever any transfer moves, to tell a stall from slow progress.
        signature: Vec<(u64, u32)>,
    },
}

fn judge(rows: &[Option<TransferRecord>]) -> Judgement {
    if rows.is_empty() {
        return Judgement::Failed("the host queued no files".to_owned());
    }
    let mut bytes = 0u64;
    let mut total = 0u64;
    let mut succeeded = 0usize;
    let mut signature = Vec::with_capacity(rows.len());
    let mut failures = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let Some(row) = row else {
            return Judgement::Failed("a transfer was removed before it finished".to_owned());
        };
        if row.state.is_failed() {
            if is_permanent(row) {
                return Judgement::Failed(describe_failure(row));
            }
            failures.push((index, describe_failure(row)));
        }
        if row.state.is_succeeded() {
            succeeded += 1;
        }
        bytes = bytes.saturating_add(row.bytes_transferred);
        total = total.saturating_add(row.size);
        signature.push((row.bytes_transferred, row.state.0));
    }
    if !failures.is_empty() {
        Judgement::Retry(failures)
    } else if succeeded == rows.len() {
        Judgement::Succeeded
    } else {
        Judgement::Waiting {
            bytes,
            total,
            signature,
        }
    }
}

/// What a peer says when it refuses a file for good; asking again gets the same answer.
const REFUSALS: [&str; 8] = [
    "not shared",
    "too many files",
    "too many megabytes",
    "banned",
    "rejected",
    "denied",
    "forbidden",
    "cancelled",
];

/// Whether the failed transfer `row` is over for good: the peer refused the file or we
/// cancelled it. Anything else (a dropped connection, a peer gone offline, a timeout) may pass.
fn is_permanent(row: &TransferRecord) -> bool {
    if row.state.contains(TransferStates::REJECTED) || row.state.contains(TransferStates::CANCELLED)
    {
        return true;
    }
    row.exception.as_deref().is_some_and(|reason| {
        let reason = reason.to_ascii_lowercase();
        REFUSALS.iter().any(|word| reason.contains(word))
    })
}

fn describe_failure(row: &TransferRecord) -> String {
    let name = row
        .remote_path
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(&row.remote_path);
    let reason = row
        .exception
        .clone()
        .filter(|reason| !reason.trim().is_empty())
        .unwrap_or_else(|| {
            let state = row.state;
            let text = if state.contains(TransferStates::CANCELLED) {
                "cancelled"
            } else if state.contains(TransferStates::TIMED_OUT) {
                "timed out"
            } else if state.contains(TransferStates::REJECTED) {
                "rejected by the peer"
            } else if state.contains(TransferStates::ABORTED) {
                "aborted"
            } else {
                "failed"
            };
            text.to_owned()
        });
    format!("{name}: {reason}")
}

#[cfg(test)]
mod tests {
    use orf_core::store::{Direction, NewTransfer};

    use super::*;

    fn settings() -> AutomationSettings {
        AutomationSettings::default()
    }

    fn row(state: TransferStates, bytes: u64, size: u64) -> Option<TransferRecord> {
        let store = orf_core::Store::open_in_memory().unwrap();
        let mut new = NewTransfer::new(
            Direction::Download,
            "alice",
            "@@a\\Album\\01 One.flac",
            size,
        );
        new.state = state;
        let id = store.insert_transfer(&new).unwrap();
        store.set_transfer_progress(id, bytes, 0, None).unwrap();
        store.transfer(id).unwrap()
    }

    #[test]
    fn release_queries_fill_the_templates_and_add_exclusions() {
        let mut settings = settings();
        settings.excluded_phrases = vec!["live".into(), "  ".into(), "best of".into()];
        assert_eq!(
            queries(
                WantKind::Release,
                "OK  Computer",
                "Radiohead",
                "1997-05-21",
                &settings
            ),
            ["Radiohead OK Computer -live", "OK Computer -live"]
        );
        settings.excluded_phrases.clear();
        settings.queries = vec!["%artist% %album% %year%".into()];
        assert_eq!(
            queries(
                WantKind::Release,
                "OK Computer",
                "Radiohead",
                "1997",
                &settings
            ),
            ["Radiohead OK Computer 1997"]
        );
        // No year to fill in leaves no stray gap.
        assert_eq!(
            queries(WantKind::Release, "OK Computer", "Radiohead", "", &settings),
            ["Radiohead OK Computer"]
        );
    }

    #[test]
    fn a_query_want_searches_its_own_text_once() {
        let mut settings = settings();
        settings.queries = vec!["%album%".into(), "%album%".into()];
        assert_eq!(
            queries(WantKind::Query, " some  text ", "", "", &settings),
            ["some text"]
        );
        // Templates that come out the same are one search.
        assert_eq!(
            queries(WantKind::Release, "Album", "", "", &settings),
            ["Album"]
        );
        for feed in [WantKind::Artist, WantKind::ListenBrainz, WantKind::LastFm] {
            assert!(queries(feed, "Someone", "", "", &settings).is_empty());
        }
    }

    #[test]
    fn transfers_are_judged_as_a_whole() {
        let done = TransferStates::COMPLETED | TransferStates::SUCCEEDED;
        assert_eq!(
            judge(&[row(done, 10, 10), row(done, 20, 20)]),
            Judgement::Succeeded
        );
        match judge(&[row(done, 10, 10), row(TransferStates::IN_PROGRESS, 5, 20)]) {
            Judgement::Waiting { bytes, total, .. } => assert_eq!((bytes, total), (15, 30)),
            other => panic!("{other:?}"),
        }
        let failed = TransferStates::COMPLETED | TransferStates::ERRORED;
        let mut broken = row(failed, 0, 10).unwrap();
        broken.exception = Some("connection reset".into());
        // A failure that may pass is retried, not final; the position says which file.
        assert_eq!(
            judge(&[row(TransferStates::QUEUED, 0, 10), Some(broken)]),
            Judgement::Retry(vec![(1, "01 One.flac: connection reset".into())])
        );
        assert!(matches!(
            judge(&[row(done, 1, 1), None]),
            Judgement::Failed(_)
        ));
        assert!(matches!(judge(&[]), Judgement::Failed(_)));
    }

    #[test]
    fn a_refusal_by_the_peer_or_by_us_is_final_even_beside_a_failure_that_may_pass() {
        let failed = TransferStates::COMPLETED | TransferStates::ERRORED;
        let with = |state, reason: Option<&str>| {
            let mut broken = row(state, 0, 10).unwrap();
            broken.exception = reason.map(str::to_owned);
            Some(broken)
        };
        let dropped = with(
            failed,
            Some("session lost: the connection to the server dropped"),
        );
        assert!(matches!(
            judge(std::slice::from_ref(&dropped)),
            Judgement::Retry(_)
        ));
        for reason in [
            "File not shared.",
            "Too many files",
            "Too many megabytes",
            "Banned",
            "transfer cancelled",
        ] {
            assert!(
                matches!(
                    judge(&[dropped.clone(), with(failed, Some(reason))]),
                    Judgement::Failed(_)
                ),
                "{reason}"
            );
        }
        for state in [TransferStates::REJECTED, TransferStates::CANCELLED] {
            assert!(
                matches!(
                    judge(&[with(TransferStates::COMPLETED | state, None)]),
                    Judgement::Failed(_)
                ),
                "{state:?}"
            );
        }
        assert!(matches!(
            judge(&[with(
                TransferStates::COMPLETED | TransferStates::TIMED_OUT,
                None
            )]),
            Judgement::Retry(_)
        ));
    }

    #[test]
    fn a_stalled_download_shows_the_same_signature() {
        let waiting = |bytes| match judge(&[row(TransferStates::IN_PROGRESS, bytes, 100)]) {
            Judgement::Waiting { signature, .. } => signature,
            other => panic!("{other:?}"),
        };
        assert_eq!(waiting(10), waiting(10));
        assert_ne!(waiting(10), waiting(11));
    }

    #[test]
    fn cancelled_transfers_say_so() {
        let mut cancelled =
            row(TransferStates::COMPLETED | TransferStates::CANCELLED, 0, 1).unwrap();
        cancelled.exception = None;
        assert_eq!(describe_failure(&cancelled), "01 One.flac: cancelled");
    }

    fn remote(path: &str) -> CandidateFile {
        CandidateFile {
            path: path.to_owned(),
            size: 1,
            bitrate: None,
            duration: None,
            sample_rate: None,
            bit_depth: None,
        }
    }

    fn parts(paths: &[&str]) -> Vec<(PathBuf, Vec<String>)> {
        let files: Vec<_> = paths.iter().map(|path| remote(path)).collect();
        by_folder(&files, Path::new("/stage/1"))
            .into_iter()
            .map(|part| {
                let names = part.files.into_iter().map(|file| file.path).collect();
                (part.dir, names)
            })
            .collect()
    }

    #[test]
    fn one_remote_folder_is_downloaded_flat() {
        let found = parts(&["@@u\\Album\\01.flac", "@@u\\Album\\02.flac"]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0, Path::new("/stage/1"));
        assert_eq!(found[0].1.len(), 2);
    }

    #[test]
    fn several_remote_folders_get_a_subfolder_each_in_file_order() {
        let found = parts(&[
            "@@u\\Album\\CD1\\01.flac",
            "@@u\\Album\\CD1\\02.flac",
            "@@u\\Album\\CD 2\\01.flac",
        ]);
        let dirs: Vec<_> = found.iter().map(|(dir, _)| dir.clone()).collect();
        assert_eq!(
            dirs,
            [Path::new("/stage/1/CD1"), Path::new("/stage/1/CD 2")]
        );
        assert_eq!(
            found[0].1,
            ["@@u\\Album\\CD1\\01.flac", "@@u\\Album\\CD1\\02.flac"]
        );
        assert_eq!(found[1].1, ["@@u\\Album\\CD 2\\01.flac"]);
    }

    #[test]
    fn subfolders_never_leave_the_candidate_folder_or_repeat() {
        let found = parts(&[
            "@@u\\a\\..\\01.flac",
            "@@u\\b\\CD1\\01.flac",
            "@@u\\c\\cd1\\01.flac",
            "@@u\\d\\x/y\\01.flac",
        ]);
        let dirs: Vec<_> = found.iter().map(|(dir, _)| dir.clone()).collect();
        assert_eq!(
            dirs,
            [
                Path::new("/stage/1/folder 1"),
                Path::new("/stage/1/CD1"),
                Path::new("/stage/1/folder 3"),
                Path::new("/stage/1/folder 4"),
            ]
        );
    }

    #[test]
    fn staged_files_of_a_failed_job_are_taken_over() {
        let root = tempfile::tempdir().unwrap();
        let from = root.path().join("staging/1");
        let to = root.path().join("staging/2");
        std::fs::create_dir_all(from.join("album")).unwrap();
        std::fs::write(from.join("album/a.flac"), "a").unwrap();
        assert!(take_over_staging(&from, &to).unwrap());
        assert!(!from.exists());
        assert!(to.join("album/a.flac").is_file());

        // A folder with nothing in it is not worth resuming from.
        let empty = root.path().join("staging/3");
        std::fs::create_dir_all(&empty).unwrap();
        assert!(!take_over_staging(&empty, &root.path().join("staging/4")).unwrap());
        assert!(!empty.exists());
    }

    #[test]
    fn staged_files_are_found_in_subfolders() {
        let dir = tempfile::tempdir().unwrap();
        for path in ["CD1/01.flac", "CD2/01.flac", "top.flac"] {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"x").unwrap();
        }
        let found: Vec<_> = files_below(dir.path())
            .iter()
            .map(|path| path.strip_prefix(dir.path()).unwrap().to_owned())
            .collect();
        assert_eq!(
            found,
            [
                Path::new("CD1/01.flac"),
                Path::new("CD2/01.flac"),
                Path::new("top.flac")
            ]
        );
    }

    #[test]
    fn running_out_of_candidates_says_why() {
        let candidate = |state, failure: Option<&str>| CandidateRecord {
            rank: 1,
            username: "alice".into(),
            directory: String::new(),
            files: Vec::new(),
            score: 0,
            reasons: Vec::new(),
            rejected: None,
            state,
            failure: failure.map(str::to_owned),
        };
        assert_eq!(exhausted(&[], 0), "no usable folder was found");
        let failed = [candidate(CandidateState::Failed, Some("is truncated"))];
        assert_eq!(
            exhausted(&failed, 1),
            "no folder worked (1 tried); the last: is truncated"
        );
    }
}
