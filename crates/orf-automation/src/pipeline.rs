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
//!   `<staging>/<job id>/<rank>` through [`Host::download`]; its transfer rows are polled
//!   until every file succeeded, one failed, or none moved for `stall_minutes`. A failed
//!   candidate is cancelled, its staged files deleted, marked `failed` with the reason, and
//!   the next is tried, up to `max_candidates` tries.
//! - `verifying`, `tagging`, `importing`, `notifying`: [`verify`](crate::verify::verify) (a
//!   failure fails the candidate and goes back to `downloading`), [`tag`](crate::tag::tag),
//!   [`import`](crate::import::import), [`library::notify`](crate::library::notify)
//!   (failures are logged on the job, not fatal); then `done`, the want fulfilled and the
//!   staging folder removed.
//!
//! Each stage change is saved and emitted before the stage runs.
//!
//! A job found in the store at any stage carries on from there: `downloading` with its
//! transfers keeps following them; `verifying`, `tagging` and `importing` start over from the
//! files in the staging folder (tagging and importing are safe to repeat); `notifying` goes
//! on from the imported folder. A cancel is honoured until the files start moving into the
//! library; from `importing` on the job runs to its end.
//!
//! [`Host::search`]: crate::Host::search
//! [`Host::download`]: crate::Host::download
//! [`Store::set_candidates`]: orf_core::Store::set_candidates

use std::io;
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use orf_api::SearchResponse;
use orf_api::v1::{CandidateState, JobStage, WantKind};
use orf_core::settings::AutomationSettings;
use orf_core::store::{
    CandidateRecord, JobRecord, StoreError, StoreResult, TransferRecord, TransferStates,
    WantRecord, now,
};
use tagcore::{CoverImage, Metadata, Release};
use tokio::sync::watch;
use tokio::time::Instant;

use crate::naming::Script;
use crate::runner::Core;
use crate::verify::Checked;
use crate::{
    Error, Event, Expected, Result, convert, import, library, musicbrainz, rank, tag, verify,
};

/// How often a downloading job reads its transfers.
const POLL_INTERVAL: Duration = Duration::from_secs(2);
/// How often a job that needs the server checks whether it is logged in again.
const CONNECT_POLL: Duration = Duration::from_secs(1);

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
            JobStage::Queued => self.enter(JobStage::Searching).await,
            JobStage::Searching => self.search().await,
            JobStage::Ranking => self.store_ranking().await,
            JobStage::Downloading => self.download().await,
            JobStage::Verifying => self.verify().await,
            // Found in these stages after a restart, the tags and files are not in memory.
            JobStage::Tagging if self.checked.is_empty() => self.enter(JobStage::Verifying).await,
            JobStage::Tagging => self.tag().await,
            JobStage::Importing if self.tagged.is_empty() => self.enter(JobStage::Verifying).await,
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
            match blocking(move || musicbrainz::release(&mbid)).await? {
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

    /// Queues the candidate's files with the host, into a clean folder of its own.
    async fn start_download(&mut self, candidate: &CandidateRecord) -> Step<()> {
        let dir = self.job_dir().join(candidate.rank.to_string());
        let prepared = {
            let dir = dir.clone();
            blocking(move || -> io::Result<()> {
                remove_dir(&dir)?;
                std::fs::create_dir_all(&dir)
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
        self.mark(candidate.rank, CandidateState::Downloading, None)
            .await?;
        self.save().await?;
        self.connected().await?;
        // Not cancellable: the host has queued the transfers by the time it answers, and
        // their ids are the only way to cancel them.
        let queued = self
            .core
            .host
            .download(&candidate.username, &candidate.files, &dir)
            .await;
        match queued {
            Ok(ids) if !ids.is_empty() => {
                self.job.transfer_ids = ids;
                self.save().await
            }
            Ok(_) => Err(Stop::Candidate("the host queued no files".to_owned())),
            Err(error) => Err(Stop::Candidate(format!(
                "the download could not start: {error}"
            ))),
        }
    }

    /// Follows the candidate's transfers until they all succeed (`Ok(Ok)`), one fails or they
    /// stall (`Ok(Err(reason))`).
    async fn follow(&mut self) -> Step<std::result::Result<(), String>> {
        let stall = match self.core.settings.stall_minutes {
            0 => None,
            minutes => Some(Duration::from_secs(minutes.saturating_mul(60))),
        };
        let mut skips = self.control.skip_requests();
        let mut last_move = Instant::now();
        let mut seen: Option<Vec<(u64, u32)>> = None;
        loop {
            let rows = self.transfers().await?;
            match judge(&rows) {
                Judgement::Succeeded => return Ok(Ok(())),
                Judgement::Failed(reason) => return Ok(Err(reason)),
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

    /// The files the candidate's transfers left in the staging folder, in file order.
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
            Ok(dir.map(|dir| files_in(&dir)).unwrap_or_default())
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

    async fn tag(&mut self) -> Step<()> {
        let loaded = self.loaded().await?;
        let checked = mem::take(&mut self.checked);
        let with_cover = self.core.settings.cover_art;
        let (cover, tagged) = blocking(move || {
            let release = loaded.release.as_deref();
            let cover = release
                .filter(|_| with_cover)
                .and_then(musicbrainz::front_cover);
            let tagged = tag::tag(&checked, release, cover.as_ref());
            (cover, tagged)
        })
        .await?;
        match tagged {
            Ok(tagged) => {
                self.tagged = tagged;
                self.cover = cover;
                self.enter(JobStage::Importing).await
            }
            Err(error) => Err(Stop::Candidate(format!("tagging failed: {error}"))),
        }
    }

    async fn import(&mut self) -> Step<()> {
        let files = mem::take(&mut self.tagged);
        let cover = self.cover.take().filter(|_| self.core.settings.cover_art);
        let core = self.core.clone();
        let imported = blocking(move || -> std::result::Result<_, String> {
            let script = Script::parse(&core.settings.naming).map_err(|error| error.to_string())?;
            let library = core.settings.library_dir(&core.download_dir);
            import::import(
                &files,
                &library,
                &script,
                core.settings.on_conflict,
                cover.as_ref(),
            )
        })
        .await?;
        match imported {
            Ok(imported) => {
                self.job.library_dir = Some(imported.dir);
                self.enter(JobStage::Notifying).await
            }
            Err(error) => Err(Stop::Job(format!("the import failed: {error}"))),
        }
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
fn remove_dir(dir: &Path) -> io::Result<()> {
    match std::fs::remove_dir_all(dir) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// The files directly in `dir`, by path.
fn files_in(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .map(|entry| entry.path())
        .collect();
    files.sort();
    files
}

/// The search texts of a job, in the order they are tried: a query want's own text, or each
/// template of the settings with the release's artist and title, and the excluded phrases as
/// `-word`.
pub(crate) fn queries(
    kind: WantKind,
    title: &str,
    artist: &str,
    settings: &AutomationSettings,
) -> Vec<String> {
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
                        .replace("%album%", title),
                )
            })
            .collect(),
        WantKind::Artist => Vec::new(),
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
    /// A file failed, or its transfer is gone (why).
    Failed(String),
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
    for row in rows {
        let Some(row) = row else {
            return Judgement::Failed("a transfer was removed before it finished".to_owned());
        };
        if row.state.is_failed() {
            return Judgement::Failed(describe_failure(row));
        }
        if row.state.is_succeeded() {
            succeeded += 1;
        }
        bytes = bytes.saturating_add(row.bytes_transferred);
        total = total.saturating_add(row.size);
        signature.push((row.bytes_transferred, row.state.0));
    }
    if succeeded == rows.len() {
        Judgement::Succeeded
    } else {
        Judgement::Waiting {
            bytes,
            total,
            signature,
        }
    }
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
            queries(WantKind::Release, "OK  Computer", "Radiohead", &settings),
            ["Radiohead OK Computer -live", "OK Computer -live"]
        );
    }

    #[test]
    fn a_query_want_searches_its_own_text_once() {
        let mut settings = settings();
        settings.queries = vec!["%album%".into(), "%album%".into()];
        assert_eq!(
            queries(WantKind::Query, " some  text ", "", &settings),
            ["some text"]
        );
        // Templates that come out the same are one search.
        assert_eq!(
            queries(WantKind::Release, "Album", "", &settings),
            ["Album"]
        );
        assert!(queries(WantKind::Artist, "Someone", "", &settings).is_empty());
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
        assert_eq!(
            judge(&[row(TransferStates::QUEUED, 0, 10), Some(broken)]),
            Judgement::Failed("01 One.flac: connection reset".into())
        );
        assert!(matches!(
            judge(&[row(done, 1, 1), None]),
            Judgement::Failed(_)
        ));
        assert!(matches!(judge(&[]), Judgement::Failed(_)));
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
