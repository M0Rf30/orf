// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Makes the files of relay agents servable.
//!
//! The protocol library opens a shared file from a path on this machine when an upload starts,
//! and nothing can make that wait for bytes that are still on their way. So a peer's request for
//! an agent's file is answered in two steps:
//!
//! 1. The request is accepted into a group of its own with no slot, which keeps it queued however
//!    many slots are free, and the file is copied from its agent into the spool.
//! 2. When the copy is complete the group gets the slots of the group the request would have
//!    been in, and the upload starts from the copy.
//!
//! The copy is removed when the last upload that wanted it ends. At most [`RelayGate::new`]'s
//! `window` copies are made or kept at a time, so a long queue does not fill the disk; requests
//! beyond that wait for a copy to be done with, in the order they came.

use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use soulseek_rs::{Client, UploadDecision, UploadGroup, UploadPolicy};

use super::{RemoteFile, RemoteSource};
use crate::shares::{HostUpdate, Shares};

/// The slots, speed and order the library should enforce for a group of the policy's, by name.
pub type GroupLookup = Arc<dyn Fn(&str) -> UploadGroup + Send + Sync>;

type OnChange = Arc<dyn Fn() + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// Not asked of its agent yet: the window is full.
    Waiting,
    /// Being copied.
    Running,
    /// In the spool, complete.
    Ready,
}

/// A file of an agent that peers are waiting for.
struct Entry {
    host: Arc<str>,
    virtual_path: String,
    spool: PathBuf,
    stage: Stage,
    /// The users that want it, with the group their request would have been in.
    users: HashMap<String, Option<String>>,
}

#[derive(Default)]
struct State {
    source: Option<Arc<dyn RemoteSource>>,
    client: Weak<Client>,
    lookup: Option<GroupLookup>,
    on_change: Option<OnChange>,
    /// By the lowercase virtual path, which is how peers' spellings of it are made one.
    files: HashMap<String, Entry>,
    waiting: VecDeque<String>,
}

impl State {
    fn occupied(&self) -> usize {
        self.files
            .values()
            .filter(|entry| entry.stage != Stage::Waiting)
            .count()
    }
}

/// The upload policy of a controller: the usual one, with the agents' files held back until their
/// copy is in. See the [module](self) docs.
pub struct RelayGate {
    inner: Arc<dyn UploadPolicy>,
    shares: Arc<Shares>,
    window: usize,
    this: Weak<Self>,
    state: Mutex<State>,
}

impl std::fmt::Debug for RelayGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayGate").finish_non_exhaustive()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn group_name(user: &str, key: &str) -> String {
    format!("relay\u{1f}{user}\u{1f}{key}")
}

fn partial(spool: &Path) -> PathBuf {
    let mut name: OsString = spool.as_os_str().to_owned();
    name.push(".part");
    PathBuf::from(name)
}

impl RelayGate {
    /// A gate over `inner`, the policy that decides who may have what. `window` is how many of
    /// the agents' files may be copied or kept at once.
    #[must_use]
    pub fn new(inner: Arc<dyn UploadPolicy>, shares: Arc<Shares>, window: usize) -> Arc<Self> {
        Arc::new_cyclic(|this| Self {
            inner,
            shares,
            window: window.max(1),
            this: this.clone(),
            state: Mutex::new(State::default()),
        })
    }

    /// Where the copies are made. What an earlier run left in it is removed.
    pub fn set_spool_dir(&self, dir: PathBuf) -> std::io::Result<()> {
        std::fs::create_dir_all(&dir)?;
        for entry in std::fs::read_dir(&dir)? {
            let _ = std::fs::remove_file(entry?.path());
        }
        self.shares.set_spool_dir(dir);
        Ok(())
    }

    /// Takes the files from `source` from now on; `None` for none.
    pub fn set_source(&self, source: Option<Arc<dyn RemoteSource>>) {
        lock(&self.state).source = source;
    }

    /// Called whenever the agents' files change, to tell the server how much we share.
    pub fn on_change(&self, callback: impl Fn() + Send + Sync + 'static) {
        lock(&self.state).on_change = Some(Arc::new(callback));
    }

    /// Makes `client` the session uploads are queued in. Requests of an earlier session are
    /// forgotten; `lookup` gives the groups of the policy as they stand.
    pub fn attach(&self, client: &Arc<Client>, lookup: GroupLookup) {
        let mut state = lock(&self.state);
        state.client = Arc::downgrade(client);
        state.lookup = Some(lookup);
        let stale: Vec<Entry> = state.files.drain().map(|(_, entry)| entry).collect();
        state.waiting.clear();
        drop(state);
        for entry in stale {
            if entry.stage == Stage::Ready {
                let _ = std::fs::remove_file(&entry.spool);
            }
        }
    }

    /// The agent `host` shares `files` now. Returns what was kept.
    pub fn replace_host(&self, host: &str, files: &[RemoteFile]) -> HostUpdate {
        let update = self.shares.replace_host(host, files);
        self.changed();
        update
    }

    /// The agent `host` is gone: its files are not shared any more, and what waited for a copy of
    /// one is cancelled. A copy under way ends with its agent's connection.
    pub fn remove_host(&self, host: &str) {
        self.shares.remove_host(host);
        let mut cancelled = Vec::new();
        let client;
        {
            let mut state = lock(&self.state);
            client = state.client.upgrade();
            let doomed: Vec<String> = state
                .files
                .iter()
                .filter(|(_, entry)| &*entry.host == host && entry.stage == Stage::Waiting)
                .map(|(key, _)| key.clone())
                .collect();
            for key in doomed {
                state.waiting.retain(|waiting| *waiting != key);
                if let Some(entry) = state.files.remove(&key) {
                    cancelled.push((key, entry));
                }
            }
        }
        if let Some(client) = client {
            for (key, entry) in cancelled {
                withdraw(&client, &key, &entry);
            }
        }
        self.changed();
    }

    fn changed(&self) {
        let callback = lock(&self.state).on_change.clone();
        if let Some(callback) = callback {
            callback();
        }
    }

    /// An upload of `path` to `user` ended, one way or another: its copy is no longer needed by
    /// it.
    pub fn finished(&self, user: &str, path: &str) {
        let key = path.to_lowercase();
        let client;
        let mut spool = None;
        {
            let mut state = lock(&self.state);
            client = state.client.upgrade();
            let Some(entry) = state.files.get_mut(&key) else {
                return;
            };
            if entry.users.remove(user).is_none() {
                return;
            }
            if entry.users.is_empty() && entry.stage != Stage::Running {
                if let Some(entry) = state.files.remove(&key)
                    && entry.stage == Stage::Ready
                {
                    spool = Some(entry.spool);
                }
                state.waiting.retain(|waiting| *waiting != key);
            }
        }
        if let Some(client) = client {
            client.remove_upload_group(&group_name(user, &key));
        }
        if let Some(spool) = spool {
            let _ = std::fs::remove_file(spool);
        }
        self.start_waiting();
    }

    /// Sets the groups of the requests again after the policy's own changed (the uploads were
    /// paused or resumed).
    pub fn refresh_groups(&self, client: &Client) {
        let state = lock(&self.state);
        if !std::ptr::eq(state.client.as_ptr(), client) {
            return; // the news of a session that is not the one the requests are in
        }
        for (key, entry) in &state.files {
            for (user, inner) in &entry.users {
                client.set_upload_group(
                    &group_name(user, key),
                    Self::group(&state, inner.as_deref(), entry.stage != Stage::Ready),
                );
            }
        }
    }

    fn group(state: &State, inner: Option<&str>, held: bool) -> UploadGroup {
        let mut group = inner
            .zip(state.lookup.as_ref())
            .map(|(name, lookup)| lookup(name))
            .unwrap_or_default();
        if held {
            group.slots = Some(0);
        }
        group
    }

    /// Asks the agents for as many of the waiting files as the window has room for.
    fn start_waiting(&self) {
        let Some(this) = self.this.upgrade() else {
            return;
        };
        let mut started = Vec::new();
        let source;
        {
            let mut state = lock(&self.state);
            source = state.source.clone();
            while state.occupied() < self.window {
                let Some(key) = state.waiting.pop_front() else {
                    break;
                };
                if let Some(entry) = state.files.get_mut(&key) {
                    entry.stage = Stage::Running;
                    started.push((
                        key,
                        entry.host.clone(),
                        entry.virtual_path.clone(),
                        entry.spool.clone(),
                    ));
                }
            }
        }
        for (key, host, virtual_path, spool) in started {
            let part = partial(&spool);
            if let Some(parent) = part.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let gate = this.clone();
            let done = {
                let spool = spool.clone();
                Box::new(move |result: Result<(), String>| gate.complete(&key, &spool, result))
            };
            match &source {
                Some(source) => source.fetch(&host, &virtual_path, &part, done),
                None => done(Err("the relay is not running".to_owned())),
            }
        }
    }

    /// A copy ended.
    fn complete(&self, key: &str, spool: &Path, result: Result<(), String>) {
        let part = partial(spool);
        let result = result.and_then(|()| {
            std::fs::rename(&part, spool).map_err(|error| format!("cannot keep the copy: {error}"))
        });
        let mut cancelled = None;
        let client;
        {
            let mut state = lock(&self.state);
            client = state.client.upgrade();
            let wanted = state
                .files
                .get(key)
                .is_some_and(|entry| !entry.users.is_empty() && entry.spool == spool);
            if !wanted {
                // Nobody waits for it any more, or the session it was for is gone.
                if state
                    .files
                    .get(key)
                    .is_some_and(|entry| entry.spool == spool)
                {
                    state.files.remove(key);
                }
                drop(state);
                let _ = std::fs::remove_file(&part);
                let _ = std::fs::remove_file(spool);
                self.start_waiting();
                return;
            }
            match &result {
                Ok(()) => {
                    if let Some(entry) = state.files.get_mut(key) {
                        entry.stage = Stage::Ready;
                    }
                    if let (Some(client), Some(entry)) = (&client, state.files.get(key)) {
                        for (user, inner) in &entry.users {
                            client.set_upload_group(
                                &group_name(user, key),
                                Self::group(&state, inner.as_deref(), false),
                            );
                        }
                    }
                }
                Err(_) => cancelled = state.files.remove(key),
            }
        }
        if let Err(error) = &result {
            tracing::warn!(file = key, %error, "cannot copy a file of a relay agent");
            let _ = std::fs::remove_file(&part);
            let _ = std::fs::remove_file(spool);
            if let (Some(client), Some(entry)) = (&client, cancelled) {
                withdraw(client, key, &entry);
            }
        }
        self.start_waiting();
    }
}

/// Takes the requests that waited for a file that cannot come out of the queue.
fn withdraw(client: &Client, key: &str, entry: &Entry) {
    for user in entry.users.keys() {
        let _ = client.cancel_upload(user, &entry.virtual_path);
        client.remove_upload_group(&group_name(user, key));
    }
}

impl UploadPolicy for RelayGate {
    fn decide(
        &self,
        user: &str,
        ip: Option<IpAddr>,
        virtual_path: &str,
        size: u64,
    ) -> UploadDecision {
        let decision = self.inner.decide(user, ip, virtual_path, size);
        let UploadDecision::Accept {
            priority,
            group: inner,
        } = decision
        else {
            return decision;
        };
        let Some(location) = self.shares.remote_location(virtual_path) else {
            return UploadDecision::Accept {
                priority,
                group: inner,
            };
        };
        let key = location.virtual_path.to_lowercase();
        let name = group_name(user, &key);
        {
            let mut state = lock(&self.state);
            let Some(client) = state.client.upgrade() else {
                return UploadDecision::Refuse(soulseek_rs::RefuseReason::Other(
                    "Remote file unavailable".to_owned(),
                ));
            };
            let known = state.files.contains_key(&key);
            let entry = state.files.entry(key.clone()).or_insert_with(|| Entry {
                host: location.host.clone(),
                virtual_path: location.virtual_path.clone(),
                spool: location.spool_path.clone(),
                stage: Stage::Waiting,
                users: HashMap::new(),
            });
            entry.users.insert(user.to_owned(), inner.clone());
            let held = entry.stage != Stage::Ready;
            if !known {
                state.waiting.push_back(key);
            }
            // Under the lock, so that a copy that completes now sets the group after this does.
            client.set_upload_group(&name, Self::group(&state, inner.as_deref(), held));
        }
        self.start_waiting();
        UploadDecision::Accept {
            priority,
            group: Some(name),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use soulseek_rs::{ClientSettings, PeerAddress};

    use super::*;
    use crate::shares::{BuddyAccess, ShareSettings, TagcoreProbe};
    use crate::store::{FileAttributes, Store};

    struct Allow;

    impl UploadPolicy for Allow {
        fn decide(&self, _: &str, _: Option<IpAddr>, _: &str, _: u64) -> UploadDecision {
            UploadDecision::Accept {
                priority: 0,
                group: None,
            }
        }
    }

    /// Takes the requests and lets the test say when and how each one ends.
    #[derive(Default)]
    struct Pending {
        asked: Mutex<Vec<(String, PathBuf, FetchDoneSlot)>>,
        count: AtomicUsize,
    }

    type FetchDoneSlot = Option<super::super::FetchDone>;

    impl RemoteSource for Pending {
        fn fetch(&self, host: &str, _: &str, destination: &Path, done: super::super::FetchDone) {
            self.count.fetch_add(1, Ordering::SeqCst);
            lock(&self.asked).push((host.to_owned(), destination.to_path_buf(), Some(done)));
        }
    }

    impl Pending {
        fn finish(&self, index: usize, body: Result<&[u8], &str>) {
            let (destination, done) = {
                let mut asked = lock(&self.asked);
                let (_, destination, done) = asked.get_mut(index).unwrap();
                (destination.clone(), done.take().unwrap())
            };
            match body {
                Ok(bytes) => {
                    std::fs::write(destination, bytes).unwrap();
                    done(Ok(()));
                }
                Err(message) => done(Err(message.to_owned())),
            }
        }
    }

    struct Fixture {
        gate: Arc<RelayGate>,
        shares: Arc<Shares>,
        source: Arc<Pending>,
        spool: tempfile::TempDir,
        _client: Arc<Client>,
    }

    fn file(path: &str) -> RemoteFile {
        RemoteFile {
            virtual_path: path.to_owned(),
            size: 3,
            attributes: FileAttributes::default(),
        }
    }

    fn fixture(window: usize) -> Fixture {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let shares = Arc::new(
            Shares::new(
                store,
                Arc::new(BuddyAccess::new(Some("me"))),
                Arc::new(TagcoreProbe),
                &ShareSettings::default(),
            )
            .unwrap(),
        );
        let gate = RelayGate::new(Arc::new(Allow), shares.clone(), window);
        let spool = tempfile::tempdir().unwrap();
        gate.set_spool_dir(spool.path().to_path_buf()).unwrap();
        let source = Arc::new(Pending::default());
        gate.set_source(Some(source.clone()));
        let client = Arc::new(Client::with_settings(ClientSettings {
            username: "me".to_owned(),
            password: String::new(),
            server_address: PeerAddress::new("127.0.0.1".to_owned(), 1),
            enable_listen: false,
            listen_port: 0,
            shared_directories: Vec::new(),
            accept_children: false,
            version: crate::CLIENT_VERSION,
            search_limits: Default::default(),
            own_profile: Default::default(),
        }));
        gate.attach(&client, Arc::new(|_| UploadGroup::default()));
        Fixture {
            gate,
            shares,
            source,
            spool,
            _client: client,
        }
    }

    fn accepted_group(decision: &UploadDecision) -> &str {
        match decision {
            UploadDecision::Accept {
                group: Some(group), ..
            } => group,
            other => panic!("expected a group, got {other:?}"),
        }
    }

    #[test]
    fn a_peer_waits_for_the_copy_and_the_copy_goes_when_the_upload_ends() {
        let f = fixture(4);
        f.gate.replace_host("pi", &[file("Music\\a.mp3")]);
        let location = f.shares.remote_location("music\\A.MP3").unwrap();
        assert_eq!(&*location.host, "pi");

        let decision = f.gate.decide("alice", None, "music\\A.MP3", 3);
        assert!(accepted_group(&decision).starts_with("relay"));
        assert_eq!(f.source.count.load(Ordering::SeqCst), 1);
        // The agent is asked once, however many peers want the file.
        f.gate.decide("bob", None, "Music\\a.mp3", 3);
        assert_eq!(f.source.count.load(Ordering::SeqCst), 1);

        f.source.finish(0, Ok(b"abc"));
        assert_eq!(std::fs::read(&location.spool_path).unwrap(), b"abc");
        assert!(!partial(&location.spool_path).exists());

        f.gate.finished("alice", "music\\A.MP3");
        assert!(location.spool_path.exists(), "bob still wants it");
        f.gate.finished("bob", "Music\\a.mp3");
        assert!(!location.spool_path.exists());
    }

    #[test]
    fn a_failed_copy_leaves_nothing_behind_and_the_next_request_asks_again() {
        let f = fixture(4);
        f.gate.replace_host("pi", &[file("Music\\a.mp3")]);
        let location = f.shares.remote_location("Music\\a.mp3").unwrap();
        f.gate.decide("alice", None, "Music\\a.mp3", 3);
        std::fs::write(partial(&location.spool_path), b"ab").unwrap();
        f.source.finish(0, Err("the agent went away"));
        assert!(!partial(&location.spool_path).exists());
        assert!(!location.spool_path.exists());

        f.gate.decide("alice", None, "Music\\a.mp3", 3);
        assert_eq!(f.source.count.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn only_the_window_is_copied_at_once_and_the_rest_follow_in_order() {
        let f = fixture(1);
        f.gate.replace_host(
            "pi",
            &[file("M\\1.mp3"), file("M\\2.mp3"), file("M\\3.mp3")],
        );
        for name in ["1", "2", "3"] {
            f.gate.decide("alice", None, &format!("M\\{name}.mp3"), 3);
        }
        assert_eq!(f.source.count.load(Ordering::SeqCst), 1);
        f.source.finish(0, Ok(b"one"));
        // Still wanted, so its copy holds the window.
        assert_eq!(f.source.count.load(Ordering::SeqCst), 1);
        f.gate.finished("alice", "M\\1.mp3");
        assert_eq!(f.source.count.load(Ordering::SeqCst), 2);
        let destination = lock(&f.source.asked).get(1).unwrap().1.clone();
        assert_eq!(
            destination,
            partial(&f.shares.remote_location("M\\2.mp3").unwrap().spool_path)
        );
    }

    #[test]
    fn local_files_are_left_to_the_policy_and_an_unreachable_agent_cancels_the_wait() {
        let f = fixture(4);
        f.gate.replace_host("pi", &[file("Music\\a.mp3")]);
        assert_eq!(
            f.gate.decide("alice", None, "Elsewhere\\x.mp3", 3),
            UploadDecision::Accept {
                priority: 0,
                group: None
            }
        );
        f.gate.remove_host("pi");
        assert!(f.shares.remote_location("Music\\a.mp3").is_none());
        assert!(f.spool.path().read_dir().unwrap().next().is_none());
    }
}
