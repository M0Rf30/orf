// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! From the protocol library's events to the engine's.
//!
//! One thread per session reads [`Client::subscribe`]'s channel, publishes what happens as
//! [`EngineEvent`]s, and hands it to whoever is waiting for it: a search stream, a download, a
//! browse. Nothing polls the library. The waiting callers register a *route* before they ask
//! the library for anything, so no answer can arrive before its route exists.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use orf_api::{
    SearchResponse, SharedFile, SharedListing, TransferState, TransferUpdate, UploadState,
    UploadUpdate,
};
use soulseek_rs::{
    Client, ClientEvent, DownloadStatus, SearchResult, SessionLoss, SharedDirectory, UploadInfo,
    UploadStatus,
};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::task::AbortHandle;

use crate::error::{Error, Result};
use crate::event::EngineEvent;
use crate::uploads::StandardUploadPolicy;

/// How often the thread looks up from the channel to see whether its client is gone, and how
/// often it reconciles the upload ledger when no upload event has.
const TICK: Duration = Duration::from_millis(500);
const LEDGER_SYNC: Duration = Duration::from_secs(5);

/// What the bridge threads and the engine's callers share.
pub(crate) struct Shared {
    pub events: broadcast::Sender<EngineEvent>,
    pub routes: Routes,
}

impl Shared {
    pub fn emit(&self, event: EngineEvent) {
        // No subscriber is not an error.
        let _ = self.events.send(event);
    }
}

pub(crate) struct SearchRoute {
    pub id: u32,
    pub query: String,
    pub tx: mpsc::UnboundedSender<Result<SearchResponse>>,
    pub cancel: Arc<AtomicBool>,
    /// Responses already handed on.
    delivered: usize,
}

impl SearchRoute {
    pub fn new(
        id: u32,
        query: String,
        tx: mpsc::UnboundedSender<Result<SearchResponse>>,
        cancel: Arc<AtomicBool>,
    ) -> Self {
        Self {
            id,
            query,
            tx,
            cancel,
            delivered: 0,
        }
    }
}

/// A little longer than the library's one-second read timeout, after which a transfer that was
/// removed has ended.
const PAUSE_SETTLE: Duration = Duration::from_millis(1200);

pub(crate) struct DownloadRoute {
    /// The engine's number for the download. The library's own changes when the peer starts the
    /// transfer, so it cannot name the download for its whole life.
    id: u32,
    destination: PathBuf,
    /// Where the library puts the file, when that is not `destination`: the incomplete
    /// directory. A finished download is moved from here to `destination`.
    staged: Option<PathBuf>,
    tx: mpsc::UnboundedSender<TransferUpdate>,
    timer: Option<AbortHandle>,
}

impl DownloadRoute {
    pub fn new(id: u32, destination: PathBuf, tx: mpsc::UnboundedSender<TransferUpdate>) -> Self {
        Self {
            id,
            destination,
            staged: None,
            tx,
            timer: None,
        }
    }

    /// The library delivers the file at `staged`; the route moves it to the destination once it
    /// is complete.
    pub fn staged_at(mut self, staged: PathBuf) -> Self {
        self.staged = Some(staged);
        self
    }
}

/// A download is told apart by the user and the peer-side path, the pair the library names it by.
pub(crate) type DownloadKey = (String, String);

/// Who is waiting for what.
#[derive(Default)]
pub(crate) struct Routes {
    searches: Mutex<Vec<SearchRoute>>,
    downloads: Mutex<HashMap<DownloadKey, DownloadRoute>>,
    /// When each download was paused lately: its transfer thread may still write once more.
    paused: Mutex<HashMap<DownloadKey, Instant>>,
    browses: Mutex<Vec<(String, oneshot::Sender<Result<SharedListing>>)>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Routes {
    pub fn add_search(&self, route: SearchRoute) {
        lock(&self.searches).push(route);
    }

    /// Hands a response to the searches for `query`.
    fn search_response(
        &self,
        events: &broadcast::Sender<EngineEvent>,
        query: &str,
        result: &SearchResult,
    ) {
        let mut searches = lock(&self.searches);
        let mut response = None;
        for route in searches.iter_mut().filter(|route| route.query == query) {
            let response = response.get_or_insert_with(|| to_response(result));
            route.delivered += 1;
            let _ = events.send(EngineEvent::SearchResponse {
                id: route.id,
                response: response.clone(),
            });
            let _ = route.tx.send(Ok(response.clone()));
        }
    }

    /// Ends a search: hands on the responses the events have not delivered yet, out of the
    /// `results` the library holds for it, and forgets the route. Returns how many responses the
    /// search had.
    pub fn finish_search(
        &self,
        events: &broadcast::Sender<EngineEvent>,
        id: u32,
        results: &[SearchResult],
    ) -> usize {
        let mut searches = lock(&self.searches);
        let Some(position) = searches.iter().position(|route| route.id == id) else {
            return 0;
        };
        let route = searches.swap_remove(position);
        for result in results.iter().skip(route.delivered) {
            let response = to_response(result);
            let _ = events.send(EngineEvent::SearchResponse {
                id,
                response: response.clone(),
            });
            let _ = route.tx.send(Ok(response));
        }
        results.len().max(route.delivered)
    }

    /// Registers a download; false when one for the same file is already running.
    pub fn add_download(&self, key: DownloadKey, route: DownloadRoute) -> bool {
        let mut downloads = lock(&self.downloads);
        if downloads.contains_key(&key) {
            return false;
        }
        downloads.insert(key, route);
        true
    }

    pub fn forget_download(&self, key: &DownloadKey) {
        if let Some(route) = lock(&self.downloads).remove(key)
            && let Some(timer) = route.timer
        {
            timer.abort();
        }
    }

    /// Ends a download as [`TransferState::Paused`] unless it has ended already: the route is
    /// dropped after the update, so a new transfer of the file can be registered. Returns
    /// whether it was running.
    pub fn pause_download(
        &self,
        events: &broadcast::Sender<EngineEvent>,
        key: &DownloadKey,
        bytes: u64,
        total: u64,
    ) -> bool {
        let Some(route) = lock(&self.downloads).remove(key) else {
            return false;
        };
        if let Some(timer) = &route.timer {
            timer.abort();
        }
        lock(&self.paused).insert(key.clone(), Instant::now());
        let update = TransferUpdate {
            id: route.id,
            user: key.0.clone(),
            path: key.1.clone(),
            state: TransferState::Paused { bytes, total },
        };
        let _ = events.send(EngineEvent::Transfer(update.clone()));
        let _ = route.tx.send(update);
        true
    }

    /// How long a download that was paused lately has to wait before it can start again, so the
    /// old transfer thread, which ends within one read timeout of the library, cannot write
    /// beside the new one.
    pub fn settle_delay(&self, key: &DownloadKey) -> Option<Duration> {
        let mut paused = lock(&self.paused);
        paused.retain(|_, at| at.elapsed() < PAUSE_SETTLE);
        paused
            .remove(key)
            .map(|at| PAUSE_SETTLE.saturating_sub(at.elapsed()))
    }

    pub fn set_download_timer(&self, key: &DownloadKey, timer: AbortHandle) {
        match lock(&self.downloads).get_mut(key) {
            Some(route) => route.timer = Some(timer),
            None => timer.abort(),
        }
    }

    /// The deadline of a download passed: ends it as [`TransferState::TimedOut`] unless it has
    /// ended already. Returns whether it did.
    pub fn expire_download(
        &self,
        events: &broadcast::Sender<EngineEvent>,
        key: &DownloadKey,
    ) -> bool {
        let Some(route) = lock(&self.downloads).remove(key) else {
            return false;
        };
        let update = TransferUpdate {
            id: route.id,
            user: key.0.clone(),
            path: key.1.clone(),
            state: TransferState::TimedOut,
        };
        let _ = events.send(EngineEvent::Transfer(update.clone()));
        let _ = route.tx.send(update);
        true
    }

    fn download_event(
        &self,
        events: &broadcast::Sender<EngineEvent>,
        username: String,
        filename: String,
        status: DownloadStatus,
    ) {
        let key = (username, filename);
        let mut downloads = lock(&self.downloads);
        let Some(route) = downloads.get_mut(&key) else {
            return;
        };
        let mut state = crate::download::state_of(status, &route.destination);
        if let (Some(staged), TransferState::Completed { .. }) = (&route.staged, &state)
            && let Err(error) = crate::download::move_into_place(staged, &route.destination)
        {
            state = TransferState::Failed {
                reason: Some(format!(
                    "cannot move the finished file to {}: {error}",
                    route.destination.display()
                )),
            };
        }
        let done = state.is_terminal();
        let update = TransferUpdate {
            id: route.id,
            user: key.0.clone(),
            path: key.1.clone(),
            state,
        };
        let _ = events.send(EngineEvent::Transfer(update.clone()));
        let _ = route.tx.send(update);
        if done
            && let Some(route) = downloads.remove(&key)
            && let Some(timer) = route.timer
        {
            timer.abort();
        }
    }

    pub fn add_browse(&self, user: &str, tx: oneshot::Sender<Result<SharedListing>>) {
        lock(&self.browses).push((user.to_owned(), tx));
    }

    fn browse_arrived(&self, user: &str, listing: &SharedListing) {
        let mut browses = lock(&self.browses);
        let mut index = 0;
        while let Some((waiting, _)) = browses.get(index) {
            if waiting == user {
                let (_, tx) = browses.swap_remove(index);
                let _ = tx.send(Ok(listing.clone()));
            } else {
                index += 1;
            }
        }
    }

    /// The session ended: nothing more will come for anyone waiting.
    fn session_lost(&self, events: &broadcast::Sender<EngineEvent>, loss: SessionLoss) {
        let reason = format!("session lost: {loss}");
        for route in lock(&self.searches).iter() {
            route.cancel.store(true, Ordering::Relaxed);
        }
        let downloads = std::mem::take(&mut *lock(&self.downloads));
        for ((user, path), route) in downloads {
            if let Some(timer) = route.timer {
                timer.abort();
            }
            let update = TransferUpdate {
                id: route.id,
                user,
                path,
                state: TransferState::Failed {
                    reason: Some(reason.clone()),
                },
            };
            let _ = events.send(EngineEvent::Transfer(update.clone()));
            let _ = route.tx.send(update);
        }
        for (_, tx) in std::mem::take(&mut *lock(&self.browses)) {
            let _ = tx.send(Err(Error::SessionLost(loss.to_string())));
        }
    }
}

/// Reads one session's events. See the [module](self) docs.
pub(crate) struct Bridge {
    pub shared: Arc<Shared>,
    pub client: Weak<Client>,
    /// The upload policy: fed users' statistics, and its ledger kept in step with the queue.
    /// None for a session that serves no uploads.
    pub policy: Option<Arc<StandardUploadPolicy>>,
    pub generation: u64,
    pub lost: mpsc::UnboundedSender<(u64, SessionLoss)>,
}

impl Bridge {
    pub fn spawn(self, events: Receiver<ClientEvent>) -> std::io::Result<()> {
        std::thread::Builder::new()
            .name("orf-events".to_owned())
            .spawn(move || self.run(&events))
            .map(drop)
    }

    fn run(self, events: &Receiver<ClientEvent>) {
        let mut last_sync = Instant::now();
        loop {
            match events.recv_timeout(TICK) {
                Ok(event) => {
                    if self.handle(event) {
                        return;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    if self.client.strong_count() == 0 {
                        return;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return,
            }
            if last_sync.elapsed() >= LEDGER_SYNC {
                self.sync_ledger();
                last_sync = Instant::now();
            }
            self.watch_unknown_peers();
        }
    }

    /// Returns whether the session is over.
    fn handle(&self, event: ClientEvent) -> bool {
        let shared = &self.shared;
        match event {
            ClientEvent::PrivateMessage(message) => shared.emit(EngineEvent::PrivateMessage {
                user: message.username().to_owned(),
                text: message.message().to_owned(),
                timestamp: message.timestamp(),
                new: message.is_new(),
            }),
            ClientEvent::Room(event) => shared.emit(EngineEvent::Room(event)),
            ClientEvent::SearchResponse { query, result } => {
                shared
                    .routes
                    .search_response(&shared.events, &query, &result);
            }
            ClientEvent::Download {
                username,
                filename,
                status,
                ..
            } => shared
                .routes
                .download_event(&shared.events, username, filename, status),
            ClientEvent::Upload(info) => {
                self.sync_ledger();
                shared.emit(EngineEvent::Upload(upload_update(info)));
            }
            ClientEvent::UserStats { username, stats } => {
                if let Some(policy) = &self.policy {
                    policy.set_peer_shares(&username, stats.shared_files, stats.shared_folders);
                }
                shared.emit(EngineEvent::UserStats {
                    user: username,
                    average_speed: stats.average_speed,
                    files: stats.shared_files,
                    folders: stats.shared_folders,
                });
            }
            ClientEvent::UserStatus { username, presence } => {
                shared.emit(EngineEvent::UserStatus {
                    user: username,
                    status: presence.status,
                    privileged: presence.privileged,
                });
            }
            ClientEvent::Browse {
                username,
                directories,
                locked_directories,
            } => {
                let listing = shared_listing(&directories, &locked_directories);
                // The library keeps the listing until somebody takes it.
                if let Some(client) = self.client.upgrade() {
                    let _ = client.take_browse_listing(&username);
                }
                shared.routes.browse_arrived(&username, &listing);
            }
            ClientEvent::SessionLost(loss) => {
                shared.routes.session_lost(&shared.events, loss);
                let _ = self.lost.send((self.generation, loss));
                return true;
            }
            _ => {}
        }
        false
    }

    /// Drops from the ledger the files the library no longer has waiting.
    fn sync_ledger(&self) {
        let Some(policy) = &self.policy else { return };
        let ledger = policy.ledger();
        if ledger.is_empty() {
            return;
        }
        let Some(client) = self.client.upgrade() else {
            return;
        };
        let uploads = client.uploads();
        ledger.reconcile(
            uploads
                .iter()
                .filter(|upload| matches!(upload.status, UploadStatus::Queued(_)))
                .map(|upload| (upload.username.as_str(), upload.filename.as_str())),
        );
    }

    /// Asks the server how much the users the leecher rules know nothing about share; the answer
    /// comes back as a [`ClientEvent::UserStats`].
    fn watch_unknown_peers(&self) {
        let Some(policy) = &self.policy else { return };
        let users = policy.take_unknown_peers();
        if users.is_empty() {
            return;
        }
        let Some(client) = self.client.upgrade() else {
            return;
        };
        for user in users {
            if let Err(error) = client.watch_user(&user) {
                tracing::debug!(%user, %error, "cannot ask the server about a user");
            }
        }
    }
}

fn upload_update(info: UploadInfo) -> UploadUpdate {
    let state = match info.status {
        UploadStatus::Queued(place) => UploadState::Queued { place },
        UploadStatus::InProgress => UploadState::Running {
            bytes: info.bytes_sent,
            total: info.size,
            // A negative or NaN speed saturates to zero.
            speed: info.speed_bytes_per_sec as u64,
        },
        UploadStatus::Completed => UploadState::Completed,
        UploadStatus::Cancelled => UploadState::Cancelled,
        UploadStatus::Failed(reason) => UploadState::Failed { reason },
    };
    UploadUpdate {
        user: info.username,
        path: info.filename,
        size: info.size,
        state,
    }
}

pub(crate) fn to_response(result: &SearchResult) -> SearchResponse {
    let files = |files: &[soulseek_rs::File]| -> Vec<SharedFile> {
        files
            .iter()
            .map(|file| SharedFile {
                path: file.name.clone(),
                size: file.size,
                bitrate: file.attribs.get(&0).copied(),
                duration: file.attribs.get(&1).copied(),
                sample_rate: file.attribs.get(&4).copied(),
                bit_depth: file.attribs.get(&5).copied(),
            })
            .collect()
    };
    SearchResponse {
        user: result.username.clone(),
        free_slot: result.slots > 0,
        upload_speed: result.speed,
        files: files(&result.files),
        locked_files: files(&result.locked_files),
    }
}

fn shared_listing(open: &[SharedDirectory], locked: &[SharedDirectory]) -> SharedListing {
    let files = |directories: &[SharedDirectory]| -> Vec<SharedFile> {
        directories
            .iter()
            .flat_map(|directory| {
                directory.files.iter().map(|file| SharedFile {
                    path: full_path(&directory.name, &file.name),
                    size: file.size,
                    bitrate: file.attribute(0),
                    duration: file.attribute(1),
                    sample_rate: file.attribute(4),
                    bit_depth: file.attribute(5),
                })
            })
            .collect()
    };
    SharedListing {
        files: files(open),
        locked_files: files(locked),
    }
}

/// A peer lists files as a directory and a base name; the path they are asked for by is both,
/// joined with a backslash.
fn full_path(directory: &str, name: &str) -> String {
    let directory = directory.trim_end_matches('\\');
    if directory.is_empty() {
        name.to_owned()
    } else {
        format!("{directory}\\{name}")
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use soulseek_rs::File;

    use super::*;

    fn result(user: &str, name: &str) -> SearchResult {
        SearchResult {
            token: 1,
            slots: 1,
            speed: 4096,
            username: user.into(),
            files: vec![File {
                username: user.into(),
                name: name.into(),
                size: 99,
                attribs: HashMap::from([(1, 200), (4, 44100), (5, 16)]),
            }],
            locked_files: vec![File {
                username: user.into(),
                name: "private\\x.flac".into(),
                size: 5,
                attribs: HashMap::new(),
            }],
        }
    }

    #[test]
    fn a_library_result_becomes_a_response_with_its_audio_attributes_and_locked_files() {
        let response = to_response(&result("bob", "a\\b.flac"));
        assert!(response.free_slot);
        assert_eq!(response.upload_speed, 4096);
        let file = &response.files[0];
        assert_eq!(file.path, "a\\b.flac");
        assert_eq!((file.bitrate, file.duration), (None, Some(200)));
        assert_eq!((file.sample_rate, file.bit_depth), (Some(44100), Some(16)));
        assert_eq!(response.locked_files[0].path, "private\\x.flac");
    }

    #[test]
    fn a_listing_path_joins_directory_and_name_with_one_backslash() {
        assert_eq!(full_path("@@abc\\Music", "a.mp3"), "@@abc\\Music\\a.mp3");
        assert_eq!(full_path("@@abc\\Music\\", "a.mp3"), "@@abc\\Music\\a.mp3");
        assert_eq!(full_path("", "a.mp3"), "a.mp3");
    }

    #[test]
    fn finishing_a_search_delivers_what_the_events_did_not_and_nothing_twice() {
        let routes = Routes::default();
        let (events, _) = broadcast::channel(16);
        let (tx, mut rx) = mpsc::unbounded_channel();
        routes.add_search(SearchRoute::new(7, "q".into(), tx, Arc::default()));
        let first = result("a", "x\\1.mp3");
        let second = result("b", "x\\2.mp3");
        routes.search_response(&events, "q", &first);
        routes.search_response(&events, "other", &second);
        assert_eq!(routes.finish_search(&events, 7, &[first, second]), 2);
        let users: Vec<String> = std::iter::from_fn(|| rx.try_recv().ok())
            .map(|response| response.unwrap().user)
            .collect();
        assert_eq!(users, ["a", "b"]);
        // The route is gone: a late event goes nowhere.
        routes.search_response(&events, "q", &result("c", "x\\3.mp3"));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn a_lost_session_fails_downloads_and_browses_and_cancels_searches() {
        let routes = Routes::default();
        let (events, _) = broadcast::channel(16);
        let (tx, mut updates) = mpsc::unbounded_channel();
        assert!(routes.add_download(
            ("bob".into(), "a\\b.mp3".into()),
            DownloadRoute::new(4, "/tmp/b.mp3".into(), tx)
        ));
        let (browse_tx, mut browse_rx) = oneshot::channel();
        routes.add_browse("bob", browse_tx);
        let cancel = Arc::new(AtomicBool::new(false));
        let (search_tx, _search_rx) = mpsc::unbounded_channel();
        routes.add_search(SearchRoute::new(1, "q".into(), search_tx, cancel.clone()));

        routes.session_lost(&events, SessionLoss::Disconnected);

        let update = updates.try_recv().unwrap();
        assert!(matches!(update.state, TransferState::Failed { .. }));
        assert!(matches!(
            browse_rx.try_recv(),
            Ok(Err(Error::SessionLost(_)))
        ));
        assert!(cancel.load(Ordering::Relaxed));
        assert!(routes.add_download(
            ("bob".into(), "a\\b.mp3".into()),
            DownloadRoute::new(5, "/tmp/b.mp3".into(), mpsc::unbounded_channel().0)
        ));
    }

    #[test]
    fn a_staged_download_is_moved_into_place_before_it_is_reported_complete() {
        let dir = tempfile::tempdir().unwrap();
        let staged = dir.path().join("incomplete").join("b.mp3");
        std::fs::create_dir_all(staged.parent().unwrap()).unwrap();
        std::fs::write(&staged, b"data").unwrap();
        let destination = dir.path().join("b.mp3");

        let routes = Routes::default();
        let (events, _) = broadcast::channel(16);
        let (tx, mut updates) = mpsc::unbounded_channel();
        routes.add_download(
            ("bob".into(), "a\\b.mp3".into()),
            DownloadRoute::new(1, destination.clone(), tx).staged_at(staged.clone()),
        );
        routes.download_event(
            &events,
            "bob".into(),
            "a\\b.mp3".into(),
            DownloadStatus::Completed,
        );

        assert_eq!(
            updates.try_recv().unwrap().state,
            TransferState::Completed {
                file: destination.to_string_lossy().into_owned()
            }
        );
        assert_eq!(std::fs::read(&destination).unwrap(), b"data");
        assert!(!staged.exists());
    }

    #[test]
    fn a_download_that_cannot_be_moved_into_place_fails_instead_of_completing() {
        let dir = tempfile::tempdir().unwrap();
        let routes = Routes::default();
        let (events, _) = broadcast::channel(16);
        let (tx, mut updates) = mpsc::unbounded_channel();
        routes.add_download(
            ("bob".into(), "a\\b.mp3".into()),
            DownloadRoute::new(1, dir.path().join("b.mp3"), tx)
                .staged_at(dir.path().join("missing").join("b.mp3")),
        );
        routes.download_event(
            &events,
            "bob".into(),
            "a\\b.mp3".into(),
            DownloadStatus::Completed,
        );
        assert!(matches!(
            updates.try_recv().unwrap().state,
            TransferState::Failed { reason: Some(_) }
        ));
    }

    #[test]
    fn a_paused_download_reports_the_pause_once_and_may_start_again_after_a_settling_wait() {
        let routes = Routes::default();
        let (events, mut seen) = broadcast::channel(8);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let key: DownloadKey = ("bob".into(), "a\\b.mp3".into());
        routes.add_download(
            key.clone(),
            DownloadRoute::new(3, "/music/b.mp3".into(), tx),
        );

        assert!(routes.pause_download(&events, &key, 40, 100));
        assert!(
            !routes.pause_download(&events, &key, 40, 100),
            "already paused"
        );
        let update = rx.try_recv().unwrap();
        assert_eq!(
            update.state,
            TransferState::Paused {
                bytes: 40,
                total: 100
            }
        );
        assert!(rx.try_recv().is_err());
        assert!(matches!(seen.try_recv(), Ok(EngineEvent::Transfer(_))));
        // What the library says about the file after that goes nowhere.
        routes.download_event(
            &events,
            "bob".into(),
            "a\\b.mp3".into(),
            DownloadStatus::Queued,
        );
        assert!(seen.try_recv().is_err());

        let wait = routes.settle_delay(&key).expect("a settling wait");
        assert!(wait > Duration::from_millis(500) && wait <= PAUSE_SETTLE);
        assert!(
            routes.settle_delay(&key).is_none(),
            "the wait is asked for once"
        );
        assert!(routes.add_download(
            key,
            DownloadRoute::new(4, "/music/b.mp3".into(), mpsc::unbounded_channel().0)
        ));
    }

    #[test]
    fn a_download_event_reaches_its_route_and_ends_it_on_a_terminal_state() {
        let routes = Routes::default();
        let (events, mut broadcast_rx) = broadcast::channel(16);
        let (tx, mut updates) = mpsc::unbounded_channel();
        let key = ("bob".to_owned(), "a\\b.mp3".to_owned());
        routes.add_download(
            key.clone(),
            DownloadRoute::new(9, "/music/b.mp3".into(), tx),
        );
        let send = |status| routes.download_event(&events, "bob".into(), "a\\b.mp3".into(), status);
        send(DownloadStatus::Queued);
        send(DownloadStatus::Completed);
        send(DownloadStatus::Cancelled);

        assert_eq!(updates.try_recv().unwrap().state, TransferState::Queued);
        let done = updates.try_recv().unwrap();
        assert_eq!(done.id, 9);
        assert_eq!(
            done.state,
            TransferState::Completed {
                file: "/music/b.mp3".into()
            }
        );
        assert!(
            updates.try_recv().is_err(),
            "the route ended with the download"
        );
        assert!(matches!(
            broadcast_rx.try_recv(),
            Ok(EngineEvent::Transfer(_))
        ));
        assert!(!routes.expire_download(&events, &key));
    }
}
