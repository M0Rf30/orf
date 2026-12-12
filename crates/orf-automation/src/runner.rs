// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The scheduler: which wants get a job and when, the global search limit, followed artists,
//! the wishlist rounds, and the handle the host's API calls go through.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use orf_api::SearchResponse;
use orf_api::v1::{AutomationStatus, CandidateFile, JobStage, MusicBrainzHit, WantKind};
use orf_core::Store;
use orf_core::settings::AutomationSettings;
use orf_core::store::{JobRecord, NewWant, StoreError, StoreResult, WantRecord, now};
use tokio::sync::{Notify, watch};
use tokio::time::Instant;

use crate::loved::{self, LovedTrack, Service};
use crate::pipeline::{self, JobControl, blocking};
use crate::{Error, Event, Host, Result, musicbrainz};

/// At most this many jobs run at once; the others wait, queued.
pub const MAX_RUNNING_JOBS: usize = 3;

/// The scheduler looks again at least this often.
const SCHEDULE_INTERVAL: Duration = Duration::from_secs(30);
/// While jobs wait for the engine to log in, the scheduler looks again this often.
const CONNECT_POLL: Duration = Duration::from_secs(1);
/// How often the wishlist task looks for a wish that is due.
const WISHLIST_POLL: Duration = Duration::from_secs(5);
/// The shortest pause between two wishlist passes, whatever the host says.
const WISHLIST_MIN_PAUSE: Duration = Duration::from_millis(50);
/// A followed artist or user that could not be asked about is tried again after this.
const FEED_RETRY: Duration = Duration::from_secs(10 * 60);

pub(crate) type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// [`Host`] without its `impl Future` returns, so the tasks do not depend on the host's type.
pub(crate) trait DynHost: Send + Sync + 'static {
    fn search<'a>(
        &'a self,
        query: &'a str,
        timeout: Duration,
    ) -> BoxFuture<'a, std::result::Result<Vec<SearchResponse>, String>>;
    fn download<'a>(
        &'a self,
        user: &'a str,
        files: &'a [CandidateFile],
        dir: &'a Path,
    ) -> BoxFuture<'a, std::result::Result<Vec<i64>, String>>;
    fn retry(&self, transfer_id: i64) -> BoxFuture<'_, std::result::Result<i64, String>>;
    fn cancel<'a>(&'a self, transfer_ids: &'a [i64]) -> BoxFuture<'a, ()>;
    fn wishlist_search<'a>(
        &'a self,
        query: &'a str,
    ) -> BoxFuture<'a, std::result::Result<(), String>>;
    fn wishlist_interval(&self) -> Duration;
    fn is_connected(&self) -> bool;
    fn emit(&self, event: Event);
}

impl<H: Host> DynHost for H {
    fn search<'a>(
        &'a self,
        query: &'a str,
        timeout: Duration,
    ) -> BoxFuture<'a, std::result::Result<Vec<SearchResponse>, String>> {
        Box::pin(Host::search(self, query, timeout))
    }

    fn download<'a>(
        &'a self,
        user: &'a str,
        files: &'a [CandidateFile],
        dir: &'a Path,
    ) -> BoxFuture<'a, std::result::Result<Vec<i64>, String>> {
        Box::pin(Host::download(self, user, files, dir))
    }

    fn retry(&self, transfer_id: i64) -> BoxFuture<'_, std::result::Result<i64, String>> {
        Box::pin(Host::retry(self, transfer_id))
    }

    fn cancel<'a>(&'a self, transfer_ids: &'a [i64]) -> BoxFuture<'a, ()> {
        Box::pin(Host::cancel(self, transfer_ids))
    }

    fn wishlist_search<'a>(
        &'a self,
        query: &'a str,
    ) -> BoxFuture<'a, std::result::Result<(), String>> {
        Box::pin(Host::wishlist_search(self, query))
    }

    fn wishlist_interval(&self) -> Duration {
        Host::wishlist_interval(self)
    }

    fn is_connected(&self) -> bool {
        Host::is_connected(self)
    }

    fn emit(&self, event: Event) {
        Host::emit(self, event);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The global limit on automation searches: every job takes a slot, one `interval` after the
/// one before, so the server never sees more than that.
#[derive(Default)]
pub(crate) struct SearchLimiter {
    /// When the next search may go out.
    next: Mutex<Option<Instant>>,
}

/// A search's place in line. Given back when dropped before its time came.
pub(crate) struct Slot<'a> {
    limiter: &'a SearchLimiter,
    at: Instant,
    interval: Duration,
    previous: Option<Instant>,
}

impl SearchLimiter {
    /// Takes the next free slot.
    pub(crate) fn reserve(&self, interval: Duration) -> Slot<'_> {
        let now = Instant::now();
        let mut next = lock(&self.next);
        let previous = *next;
        let at = previous.map_or(now, |next| next.max(now));
        *next = Some(at + interval);
        Slot {
            limiter: self,
            at,
            interval,
            previous,
        }
    }

    /// How long until the next search may go out; `None` when it may now.
    pub(crate) fn wait(&self) -> Option<Duration> {
        lock(&self.next)
            .and_then(|next| next.checked_duration_since(Instant::now()))
            .filter(|wait| !wait.is_zero())
    }
}

impl Slot<'_> {
    /// When this search may go out.
    pub(crate) fn at(&self) -> Instant {
        self.at
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        if Instant::now() < self.at {
            let mut next = lock(&self.limiter.next);
            if *next == Some(self.at + self.interval) {
                *next = self.previous;
            }
        }
    }
}

/// What the scheduler, the job tasks and the API calls share.
pub(crate) struct Core {
    pub(crate) host: Arc<dyn DynHost>,
    pub(crate) store: Arc<Store>,
    pub(crate) settings: AutomationSettings,
    pub(crate) download_dir: PathBuf,
    pub(crate) limiter: SearchLimiter,
    /// The jobs that have a task, or an API call, working on them.
    running: Mutex<HashMap<i64, Arc<JobControl>>>,
    /// The followed artists and users being checked right now.
    checking: Mutex<HashSet<i64>>,
    /// When a followed artist or user whose check failed may be tried again.
    feed_retry: Mutex<HashMap<i64, Instant>>,
    wake: Notify,
    shutdown: watch::Sender<bool>,
}

/// The right to work on one job; gives it up when dropped.
pub(crate) struct Claim {
    core: Arc<Core>,
    id: i64,
    pub(crate) control: Arc<JobControl>,
}

impl Drop for Claim {
    fn drop(&mut self) {
        lock(&self.core.running).remove(&self.id);
        self.control.mark_finished();
        self.core.wake.notify_one();
    }
}

enum Claimed {
    Yes(Claim),
    /// Something works on the job already.
    Busy,
    /// [`MAX_RUNNING_JOBS`] are running.
    Full,
}

impl Core {
    fn stop(&self) {
        self.shutdown.send_replace(true);
    }

    /// Returns when the automation is shut down.
    async fn stopped(&self) {
        let mut shutdown = self.shutdown.subscribe();
        let _ = shutdown.wait_for(|stopped| *stopped).await;
    }

    pub(crate) fn wake(&self) {
        self.wake.notify_one();
    }

    fn claim(self: &Arc<Self>, id: i64, limit: Option<usize>) -> Claimed {
        let mut running = lock(&self.running);
        if running.contains_key(&id) {
            return Claimed::Busy;
        }
        if limit.is_some_and(|limit| running.len() >= limit) {
            return Claimed::Full;
        }
        let control = Arc::new(JobControl::new());
        running.insert(id, control.clone());
        Claimed::Yes(Claim {
            core: self.clone(),
            id,
            control,
        })
    }

    fn control_of(&self, id: i64) -> Option<Arc<JobControl>> {
        lock(&self.running).get(&id).cloned()
    }

    /// Cancels an active job: its task does it and is waited for, or, with no task, it is done
    /// here.
    async fn cancel_job(self: &Arc<Self>, id: i64) -> Result<()> {
        loop {
            if let Some(control) = self.control_of(id) {
                control.request_cancel();
                control.wait_finished().await;
                return Ok(());
            }
            if let Claimed::Yes(claim) = self.claim(id, None) {
                return pipeline::cancel(self.clone(), claim.control.clone(), id).await;
            }
        }
    }

    /// Cancels the active jobs of a want.
    async fn cancel_jobs_of(self: &Arc<Self>, want_id: i64) -> Result<()> {
        let store = self.store.clone();
        let jobs = blocking(move || store.jobs_of_want(want_id)).await??;
        for job in jobs.iter().filter(|job| !job.stage.is_final()) {
            self.cancel_job(job.id).await?;
        }
        Ok(())
    }

    /// Starts a job for the want unless it is fulfilled or has one going. Blocking.
    fn queue_job(&self, want: &WantRecord) -> StoreResult<Option<JobRecord>> {
        if want.kind.is_feed() || want.fulfilled_at.is_some() {
            return Ok(None);
        }
        let jobs = self.store.jobs_of_want(want.id)?;
        if jobs.iter().any(|job| !job.stage.is_final()) {
            return Ok(None);
        }
        let id = self.store.insert_job(want.id, now())?;
        self.store.job(id)
    }

    /// Starts jobs for the wants that need one. Blocking.
    fn queue_wants(&self) -> StoreResult<Vec<JobRecord>> {
        let at = now();
        let mut created = Vec::new();
        for want in self.store.wants()? {
            if !want.enabled || want.fulfilled_at.is_some() || want.kind.is_feed() {
                continue;
            }
            let jobs = self.store.jobs_of_want(want.id)?;
            let due = match jobs.first() {
                None => true,
                Some(latest) if !latest.stage.is_final() => false,
                Some(latest) if latest.stage == JobStage::Done => false,
                Some(latest) => retry_due(latest, self.settings.retry_hours, at),
            };
            if due {
                let id = self.store.insert_job(want.id, at)?;
                created.extend(self.store.job(id)?);
            }
        }
        Ok(created)
    }

    /// One look at what there is to do: new jobs, jobs to run, artists to check. Returns
    /// whether jobs are waiting for the engine to log in.
    async fn tick(self: &Arc<Self>) -> Result<bool> {
        if !self.settings.enabled {
            return Ok(false);
        }
        let core = self.clone();
        let created = blocking(move || core.queue_wants()).await??;
        for job in created {
            self.host.emit(Event::Job {
                job,
                bytes: 0,
                total: 0,
            });
        }
        // Nothing starts while the engine is logged out; running jobs wait for it themselves.
        let waiting = if self.host.is_connected() {
            self.start_jobs().await?;
            false
        } else {
            let store = self.store.clone();
            !blocking(move || store.active_jobs()).await??.is_empty()
        };
        self.check_feeds().await?;
        Ok(waiting)
    }

    /// Gives a task to the oldest active jobs that have none, up to [`MAX_RUNNING_JOBS`].
    async fn start_jobs(self: &Arc<Self>) -> Result<()> {
        let store = self.store.clone();
        let active = blocking(move || store.active_jobs()).await??;
        for job in active {
            match self.claim(job.id, Some(MAX_RUNNING_JOBS)) {
                Claimed::Yes(claim) => {
                    tokio::spawn(self.clone().run_job(claim));
                }
                Claimed::Busy => {}
                Claimed::Full => break,
            }
        }
        Ok(())
    }

    async fn run_job(self: Arc<Self>, claim: Claim) {
        let id = claim.id;
        let control = claim.control.clone();
        tokio::select! {
            biased;
            () = self.stopped() => {}
            result = pipeline::drive(self.clone(), control, id) => {
                if let Err(error) = result {
                    tracing::warn!(job = id, %error, "automation job stopped");
                }
            }
        }
        drop(claim);
    }

    /// Starts the check of every followed artist and user that is due.
    async fn check_feeds(self: &Arc<Self>) -> Result<()> {
        let core = self.clone();
        let due = blocking(move || -> StoreResult<Vec<WantRecord>> {
            let at = now();
            let hours_of = |hours: u64| i64::try_from(hours).unwrap_or(i64::MAX);
            Ok(core
                .store
                .wants()?
                .into_iter()
                .filter(|want| want.kind.is_feed() && want.enabled)
                .filter(|want| {
                    let hours = hours_of(if want.kind == WantKind::Artist {
                        core.settings.artist_check_hours
                    } else {
                        core.settings.loved_check_hours
                    });
                    match want.checked_at {
                        None => true,
                        Some(checked) => {
                            hours > 0 && at.saturating_sub(checked) >= hours.saturating_mul(3600)
                        }
                    }
                })
                .collect())
        })
        .await??;
        for want in due {
            if lock(&self.feed_retry)
                .get(&want.id)
                .is_some_and(|retry| *retry > Instant::now())
            {
                continue;
            }
            if !lock(&self.checking).insert(want.id) {
                continue;
            }
            let core = self.clone();
            tokio::spawn(async move {
                let id = want.id;
                tokio::select! {
                    biased;
                    () = core.stopped() => {}
                    () = core.check_feed(want) => {}
                }
                lock(&core.checking).remove(&id);
            });
        }
        Ok(())
    }

    /// The wants a followed artist or user brings that are not wants yet: the artist's
    /// releases, or a query want for each loved track.
    async fn feed_wants(
        self: &Arc<Self>,
        want: &WantRecord,
    ) -> std::result::Result<Vec<NewWant>, String> {
        let at = now();
        let child = |kind, target: String, title: String, artist: String, date: String| NewWant {
            kind,
            target,
            title,
            artist,
            date,
            parent_id: Some(want.id),
            added_at: at,
        };
        let tracks: Vec<LovedTrack> = match want.kind {
            WantKind::Artist => {
                let mbid = want.target.clone();
                let types = self.settings.artist_release_types.clone();
                let releases = blocking(move || musicbrainz::artist_releases(&mbid, &types))
                    .await
                    .map_err(|error| error.to_string())??;
                return Ok(releases
                    .into_iter()
                    .map(|release| {
                        child(
                            WantKind::Release,
                            release.mbid,
                            release.title,
                            release.artist,
                            release.date,
                        )
                    })
                    .collect());
            }
            WantKind::ListenBrainz => {
                let service = Service::ListenBrainz(&self.settings.listenbrainz_url);
                loved::fetch(service, &want.target, self.settings.loved_limit).await?
            }
            WantKind::LastFm => {
                let service = Service::LastFm {
                    url: &self.settings.lastfm_url,
                    key: &self.settings.lastfm_api_key,
                };
                loved::fetch(service, &want.target, self.settings.loved_limit).await?
            }
            WantKind::Release | WantKind::Query => return Ok(Vec::new()),
        };
        Ok(tracks
            .into_iter()
            .map(|track| {
                let text = track.text();
                child(
                    WantKind::Query,
                    text.clone(),
                    text,
                    track.artist,
                    String::new(),
                )
            })
            .collect())
    }

    /// Adds the wants a followed artist or user brings and notes the check.
    async fn check_feed(self: &Arc<Self>, want: WantRecord) {
        let id = want.id;
        let found = match self.feed_wants(&want).await {
            Ok(found) => found,
            Err(error) => return self.feed_failed(id, &error),
        };
        let core = self.clone();
        let stored = blocking(move || -> std::result::Result<Vec<WantRecord>, String> {
            let mut added = Vec::new();
            for new in found {
                let stored = core
                    .store
                    .add_want(&new)
                    .map_err(|error| error.to_string())?;
                if let Some(new_id) = stored {
                    added.extend(core.store.want(new_id).map_err(|error| error.to_string())?);
                }
            }
            core.store
                .set_want_checked(id, now())
                .map_err(|error| error.to_string())?;
            Ok(added)
        })
        .await;
        match stored {
            Ok(Ok(added)) => {
                lock(&self.feed_retry).remove(&id);
                for new in added {
                    self.host.emit(Event::Want(new));
                }
                let store = self.store.clone();
                if let Ok(Ok(Some(feed))) = blocking(move || store.want(id)).await {
                    self.host.emit(Event::Want(feed));
                }
                self.wake();
            }
            Ok(Err(error)) => self.feed_failed(id, &error),
            Err(error) => self.feed_failed(id, &error.to_string()),
        }
    }

    fn feed_failed(&self, id: i64, error: &str) {
        tracing::warn!(want = id, %error, "cannot check a followed artist or user for new wants");
        lock(&self.feed_retry).insert(id, Instant::now() + FEED_RETRY);
    }

    /// The wishlist rounds: every `wishlist_interval`, each enabled wish goes out as a wishlist
    /// search while the engine is logged in.
    async fn wishlist_rounds(self: Arc<Self>) {
        // When each wish last went out, to the precision the interval needs.
        let mut sent: HashMap<String, Instant> = HashMap::new();
        loop {
            let mut pause = WISHLIST_POLL;
            if self.host.is_connected() {
                let interval = self.host.wishlist_interval().max(WISHLIST_MIN_PAUSE);
                let store = self.store.clone();
                match blocking(move || store.wishlist()).await {
                    Ok(Ok(wishes)) => {
                        sent.retain(|query, _| wishes.iter().any(|wish| &wish.query == query));
                        for wish in wishes.iter().filter(|wish| wish.enabled) {
                            let last = sent.get(&wish.query).copied().or_else(|| {
                                let ago = now().saturating_sub(wish.last_searched?);
                                Instant::now()
                                    .checked_sub(Duration::from_secs(u64::try_from(ago).ok()?))
                            });
                            let due_in = last.map_or(Duration::ZERO, |last| {
                                interval.saturating_sub(last.elapsed())
                            });
                            if !due_in.is_zero() {
                                pause = pause.min(due_in);
                                continue;
                            }
                            sent.insert(wish.query.clone(), Instant::now());
                            pause = pause.min(interval);
                            match self.host.wishlist_search(&wish.query).await {
                                Ok(()) => {
                                    let store = self.store.clone();
                                    let query = wish.query.clone();
                                    match blocking(move || store.set_wish_searched(&query, now()))
                                        .await
                                    {
                                        Ok(Ok(_)) => {}
                                        Ok(Err(error)) => {
                                            tracing::warn!(%error, "cannot record a wishlist search");
                                        }
                                        Err(error) => {
                                            tracing::warn!(%error, "cannot record a wishlist search");
                                        }
                                    }
                                }
                                Err(error) => {
                                    tracing::debug!(query = %wish.query, %error, "wishlist search not sent");
                                }
                            }
                        }
                    }
                    Ok(Err(error)) => tracing::warn!(%error, "cannot read the wishlist"),
                    Err(error) => tracing::warn!(%error, "cannot read the wishlist"),
                }
            }
            tokio::select! {
                biased;
                () = self.stopped() => return,
                () = tokio::time::sleep(pause.max(WISHLIST_MIN_PAUSE)) => {}
            }
        }
    }

    async fn scheduler(self: Arc<Self>) {
        loop {
            let pause = match self.tick().await {
                Ok(true) => CONNECT_POLL,
                Ok(false) => SCHEDULE_INTERVAL,
                Err(error) => {
                    tracing::warn!(%error, "automation scheduler");
                    SCHEDULE_INTERVAL
                }
            };
            tokio::select! {
                biased;
                () = self.stopped() => return,
                () = self.wake.notified() => {}
                () = tokio::time::sleep(pause) => {}
            }
        }
    }
}

/// Whether a failed or cancelled job's want is due another try.
fn retry_due(latest: &JobRecord, retry_hours: u64, at: i64) -> bool {
    let hours = i64::try_from(retry_hours).unwrap_or(i64::MAX);
    if hours == 0 {
        return false;
    }
    let ended = latest.finished_at.unwrap_or(latest.updated_at);
    at.saturating_sub(ended) >= hours.saturating_mul(3600)
}

/// What the handles share; stops the tasks when the last handle goes.
struct Handle {
    core: Arc<Core>,
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.core.stop();
    }
}

/// The running automation. Cheap to clone; dropping every clone (or [`Automation::shutdown`])
/// stops its tasks. Jobs in flight stay in the store and resume on the next start.
#[derive(Clone)]
pub struct Automation {
    handle: Arc<Handle>,
}

/// Deletes a finished job from the history (`Error::NotFound` for an unknown id,
/// `Error::Invalid` while the job is active, or when it is the latest job of a want that would
/// start again at once because of it: a failed or cancelled one of an enabled want that is not
/// in the library).
pub fn delete_job(store: &Store, id: i64) -> Result<()> {
    let job = store
        .job(id)?
        .ok_or_else(|| Error::NotFound(format!("no job {id}")))?;
    if !job.stage.is_final() {
        return Err(Error::Invalid(format!(
            "job {id} is not over ({}); cancel it first",
            job.stage.as_str()
        )));
    }
    let latest = store
        .jobs_of_want(job.want_id)?
        .first()
        .map(|latest| latest.id);
    let wanted_still = store
        .want(job.want_id)?
        .is_some_and(|want| want.enabled && want.fulfilled_at.is_none());
    if job.stage != JobStage::Done && latest == Some(id) && wanted_still {
        return Err(Error::Invalid(format!(
            "job {id} is the last try of a want that is not in the library; turn the want off or remove it instead"
        )));
    }
    store.remove_job(id)?;
    Ok(())
}

impl Automation {
    /// Starts automation on the current tokio runtime: resumes the store's active jobs, then
    /// keeps scheduling.
    ///
    /// - The wishlist rounds always run: every [`Host::wishlist_interval`], each enabled wish
    ///   goes out through [`Host::wishlist_search`] (while connected), and its `last_searched`
    ///   is recorded.
    /// - The rest runs only with `settings.enabled`: enabled, unfulfilled release and query
    ///   wants with no active job, and none that failed within `settings.retry_hours`, get a
    ///   job, up to [`MAX_RUNNING_JOBS`] at once; followed artists are checked every
    ///   `settings.artist_check_hours` and their new releases added as release wants (with
    ///   `parent_id`).
    ///
    /// A job the user cancelled counts as a failed one for the retry. `download_dir` is the
    /// engine's, for the default library and staging folders.
    pub fn start<H: Host>(
        host: Arc<H>,
        store: Arc<Store>,
        settings: AutomationSettings,
        download_dir: PathBuf,
    ) -> Self {
        musicbrainz::configure(&settings);
        let core = Arc::new(Core {
            host,
            store,
            settings,
            download_dir,
            limiter: SearchLimiter::default(),
            running: Mutex::new(HashMap::new()),
            checking: Mutex::new(HashSet::new()),
            feed_retry: Mutex::new(HashMap::new()),
            wake: Notify::new(),
            shutdown: watch::channel(false).0,
        });
        tokio::spawn(core.clone().wishlist_rounds());
        tokio::spawn(core.clone().scheduler());
        Self {
            handle: Arc::new(Handle { core }),
        }
    }

    fn core(&self) -> &Arc<Core> {
        &self.handle.core
    }

    /// Whether the pipeline runs (`[automation] enabled`).
    #[must_use]
    pub fn enabled(&self) -> bool {
        self.core().settings.enabled
    }

    pub fn status(&self) -> Result<AutomationStatus> {
        let core = self.core();
        let active = core.store.active_jobs()?.len();
        let next_search_at = core.limiter.wait().map(|wait| {
            let secs = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
            now().saturating_add(i64::try_from(secs).unwrap_or(i64::MAX))
        });
        Ok(AutomationStatus {
            enabled: core.settings.enabled,
            next_search_at,
            active_jobs: u32::try_from(active).unwrap_or(u32::MAX),
        })
    }

    /// Adds a want. Release and artist targets are MBIDs or musicbrainz.org URLs, looked up on
    /// MusicBrainz for their title, artist and date (`Error::MusicBrainz` when that fails,
    /// `Error::Invalid` for a target that is not an MBID or an empty query). A ListenBrainz or
    /// Last.fm target is a user name, which the service is asked about (`Error::Service` when
    /// it does not know the user, or Last.fm's key is missing or refused). Adding one that
    /// exists returns it unchanged. Emits [`Event::Want`] and wakes the
    /// scheduler.
    pub async fn add_want(&self, kind: WantKind, target: &str) -> Result<WantRecord> {
        let core = self.core();
        let target = match kind {
            WantKind::Query => {
                let text = target.split_whitespace().collect::<Vec<_>>().join(" ");
                if text.is_empty() {
                    return Err(Error::Invalid("a query want needs some text".to_owned()));
                }
                text
            }
            WantKind::ListenBrainz | WantKind::LastFm => {
                let user = target.trim();
                if user.is_empty() {
                    return Err(Error::Invalid("a feed needs a user name".to_owned()));
                }
                user.to_owned()
            }
            WantKind::Release | WantKind::Artist => {
                musicbrainz::parse_mbid(target).ok_or_else(|| {
                    Error::Invalid(format!(
                        "'{}' is not a MusicBrainz {} id or URL",
                        target.trim(),
                        if kind == WantKind::Release {
                            "release"
                        } else {
                            "artist"
                        }
                    ))
                })?
            }
        };
        let store = core.store.clone();
        let existing = {
            let target = target.clone();
            blocking(move || store.want_by_target(kind, &target)).await??
        };
        if let Some(existing) = existing {
            return Ok(existing);
        }
        let (title, artist, date) = match kind {
            WantKind::Query => (target.clone(), String::new(), String::new()),
            WantKind::Release => {
                let mbid = target.clone();
                let (_, expected) = blocking(move || musicbrainz::release(&mbid))
                    .await?
                    .map_err(Error::MusicBrainz)?;
                (expected.album, expected.artist, expected.date)
            }
            WantKind::Artist => {
                let mbid = target.clone();
                let name = blocking(move || musicbrainz::artist_name(&mbid))
                    .await?
                    .map_err(Error::MusicBrainz)?;
                (name.clone(), name, String::new())
            }
            WantKind::ListenBrainz | WantKind::LastFm => {
                // One track is enough to know that the user exists and the key works.
                let (service, label) = if kind == WantKind::ListenBrainz {
                    (
                        Service::ListenBrainz(&core.settings.listenbrainz_url),
                        "ListenBrainz",
                    )
                } else {
                    (
                        Service::LastFm {
                            url: &core.settings.lastfm_url,
                            key: &core.settings.lastfm_api_key,
                        },
                        "Last.fm",
                    )
                };
                loved::fetch(service, &target, 1)
                    .await
                    .map_err(Error::Service)?;
                (target.clone(), label.to_owned(), String::new())
            }
        };
        let new = NewWant {
            kind,
            target,
            title,
            artist,
            date,
            parent_id: None,
            added_at: now(),
        };
        let store = core.store.clone();
        let (want, added) = blocking(move || -> StoreResult<_> {
            let id = store.add_want(&new)?;
            let want = match id {
                Some(id) => store.want(id)?,
                None => store.want_by_target(new.kind, &new.target)?,
            };
            let want =
                want.ok_or_else(|| StoreError::Invalid("the new want is gone".to_owned()))?;
            Ok((want, id.is_some()))
        })
        .await??;
        if added {
            core.host.emit(Event::Want(want.clone()));
            core.wake();
        }
        Ok(want)
    }

    /// Turns a want on or off; off cancels its active job. `Error::NotFound` when it is gone.
    pub async fn set_want_enabled(&self, id: i64, enabled: bool) -> Result<WantRecord> {
        let core = self.core();
        let store = core.store.clone();
        let changed = blocking(move || -> StoreResult<_> {
            let changed = store.set_want_enabled(id, enabled)?;
            Ok(if changed { store.want(id)? } else { None })
        })
        .await??;
        let want = changed.ok_or_else(|| Error::NotFound(format!("no want {id}")))?;
        if enabled {
            // Turned back on, it gets its job at once instead of at the next look.
            if core.settings.enabled {
                let queue = core.clone();
                let queued = {
                    let want = want.clone();
                    blocking(move || queue.queue_job(&want)).await??
                };
                if let Some(job) = queued {
                    core.host.emit(Event::Job {
                        job,
                        bytes: 0,
                        total: 0,
                    });
                    core.wake();
                }
            }
        } else {
            core.cancel_jobs_of(id).await?;
        }
        core.host.emit(Event::Want(want.clone()));
        Ok(want)
    }

    /// Removes a want with its jobs, cancelling the active one and its downloads (staged files
    /// are deleted). `Error::NotFound` when it is gone.
    pub async fn remove_want(&self, id: i64) -> Result<()> {
        let core = self.core();
        let store = core.store.clone();
        if blocking(move || store.want(id)).await??.is_none() {
            return Err(Error::NotFound(format!("no want {id}")));
        }
        core.cancel_jobs_of(id).await?;
        let store = core.store.clone();
        blocking(move || store.remove_want(id)).await??;
        core.host.emit(Event::WantRemoved(id));
        Ok(())
    }

    /// Starts a new job for the want of a finished job (`Error::Invalid` while it is active).
    pub async fn retry_job(&self, id: i64) -> Result<JobRecord> {
        let core = self.core();
        let store = core.store.clone();
        let job = blocking(move || store.job(id))
            .await??
            .ok_or_else(|| Error::NotFound(format!("no job {id}")))?;
        let store = core.store.clone();
        let (fresh, want) = blocking(move || -> StoreResult<_> {
            let jobs = store.jobs_of_want(job.want_id)?;
            if jobs.iter().any(|other| !other.stage.is_final()) {
                return Ok(None);
            }
            let new_id = store.insert_job(job.want_id, now())?;
            // A release brought in again is not in the library until this job says so.
            store.set_want_fulfilled(job.want_id, None)?;
            Ok(store
                .job(new_id)?
                .map(|fresh| (fresh, store.want(job.want_id).ok().flatten())))
        })
        .await??
        .ok_or_else(|| Error::Invalid("the want has a job running already".to_owned()))?;
        core.host.emit(Event::Job {
            job: fresh.clone(),
            bytes: 0,
            total: 0,
        });
        if let Some(want) = want {
            core.host.emit(Event::Want(want));
        }
        core.wake();
        Ok(fresh)
    }

    /// Deletes a finished job from the history, as [`delete_job`] does, and announces it.
    pub async fn remove_job(&self, id: i64) -> Result<()> {
        let core = self.core();
        let store = core.store.clone();
        blocking(move || delete_job(&store, id)).await??;
        core.host.emit(Event::JobRemoved(id));
        Ok(())
    }

    /// Cancels an active job and its downloads (`Error::Invalid` when it is over).
    pub async fn cancel_job(&self, id: i64) -> Result<JobRecord> {
        let core = self.core();
        let store = core.store.clone();
        let job = blocking(move || store.job(id))
            .await??
            .ok_or_else(|| Error::NotFound(format!("no job {id}")))?;
        if job.stage.is_final() {
            return Err(Error::Invalid(format!(
                "job {id} is over already ({})",
                job.stage.as_str()
            )));
        }
        core.cancel_job(id).await?;
        let store = core.store.clone();
        blocking(move || store.job(id))
            .await??
            .ok_or_else(|| Error::NotFound(format!("no job {id}")))
    }

    /// Fails the candidate a downloading job is on and goes on with the next one
    /// (`Error::Invalid` when the job is not downloading).
    pub async fn skip_candidate(&self, id: i64) -> Result<JobRecord> {
        let core = self.core();
        let store = core.store.clone();
        let job = blocking(move || store.job(id))
            .await??
            .ok_or_else(|| Error::NotFound(format!("no job {id}")))?;
        if job.stage != JobStage::Downloading {
            return Err(Error::Invalid(format!(
                "job {id} is not downloading ({})",
                job.stage.as_str()
            )));
        }
        match core.control_of(id) {
            Some(control) => {
                control.request_skip().await;
            }
            None => {
                return Err(Error::Invalid(format!(
                    "job {id} is not running; turn automation on to go on with it"
                )));
            }
        }
        let store = core.store.clone();
        blocking(move || store.job(id))
            .await??
            .ok_or_else(|| Error::NotFound(format!("no job {id}")))
    }

    /// Searches MusicBrainz for releases to want.
    pub async fn search_releases(&self, query: &str) -> Result<Vec<MusicBrainzHit>> {
        let query = non_empty(query)?;
        blocking(move || musicbrainz::search_releases(&query))
            .await?
            .map_err(Error::MusicBrainz)
    }

    /// Searches MusicBrainz for artists to follow.
    pub async fn search_artists(&self, query: &str) -> Result<Vec<MusicBrainzHit>> {
        let query = non_empty(query)?;
        blocking(move || musicbrainz::search_artists(&query))
            .await?
            .map_err(Error::MusicBrainz)
    }

    /// Stops the scheduler and every job task; their state stays in the store.
    pub fn shutdown(&self) {
        self.core().stop();
    }
}

fn non_empty(query: &str) -> Result<String> {
    let query = query.trim();
    if query.is_empty() {
        return Err(Error::Invalid("the search text is empty".to_owned()));
    }
    Ok(query.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(stage: JobStage, finished_at: Option<i64>) -> JobRecord {
        JobRecord {
            id: 1,
            want_id: 1,
            kind: WantKind::Release,
            title: String::new(),
            artist: String::new(),
            date: String::new(),
            stage,
            candidate: None,
            transfer_ids: Vec::new(),
            staging_dir: None,
            library_dir: None,
            error: None,
            created_at: 0,
            updated_at: 100,
            finished_at,
        }
    }

    #[test]
    fn a_failed_want_waits_its_retry_hours() {
        let failed = job(JobStage::Failed, Some(1_000));
        assert!(!retry_due(&failed, 1, 1_000 + 3_599));
        assert!(retry_due(&failed, 1, 1_000 + 3_600));
        // Zero never retries on its own.
        assert!(!retry_due(&failed, 0, 1_000_000_000));
        // Without an end time, the last update counts.
        assert!(retry_due(&job(JobStage::Cancelled, None), 1, 100 + 3_600));
    }

    #[test]
    fn searches_are_spaced_by_the_interval() {
        let limiter = SearchLimiter::default();
        let interval = Duration::from_secs(60);
        assert_eq!(limiter.wait(), None);
        let first = limiter.reserve(interval);
        let second = limiter.reserve(interval);
        assert!(second.at() >= first.at() + interval);
        let wait = limiter.wait().unwrap();
        assert!(wait > interval && wait <= interval * 2);
    }

    #[test]
    fn a_slot_given_up_early_is_free_again() {
        let limiter = SearchLimiter::default();
        let interval = Duration::from_secs(60);
        let first = limiter.reserve(interval);
        let second = limiter.reserve(interval);
        drop(second);
        let wait = limiter.wait().unwrap();
        assert!(wait <= interval, "{wait:?}");
        // Dropping in the other order cannot give back a slot someone else holds.
        let third = limiter.reserve(interval);
        drop(first);
        assert!(limiter.wait().unwrap() > interval);
        assert!(third.at() >= Instant::now());
    }
}
