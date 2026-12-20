// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The backend that talks to an `orfd`: `/api/orf/v1` over HTTP and its WebSocket for what
//! happens. It runs the same on the desktop (reqwest, tokio) and in the browser (fetch,
//! `spawn_local`), which is why nothing in here names the engine.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::StreamExt as _;
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use futures::future::{AbortHandle, abortable};
use orf_api::TransferState;
use orf_api::client::{Auth, Client, Error as ApiError, ListKind};
use orf_api::v1::{
    self, AddListEntry, AutomationStatus, BuddyPatch, Direction, EnqueueFile, EnqueueRequest,
    JobInfo, ListEntryInfo, ScriptInfo, SearchRequest, ServerEvent, SessionInfo, StreamInfo,
    StreamRequest, StreamState, TransferAction, TransferBatch, TransferInfo, WantInfo, WantKind,
};
use serde_json::{Value, json};

use crate::backend::{Backend, Served};
use crate::log::{LogHub, now_ms};
use crate::model::Clear;
use crate::model::{
    Buddy, ChatTarget, Command, Conn, DaemonWeb, Dir, Event, Interests, ItemInsight, Level, Lists,
    LogLine, Notice, NoticeKind, Player, PortReport, Presence, PrivateMessage, Profile,
    Recommendations, RoomChange, RoomEntry, Scored, Settings, ShareRoot, Statistics, StreamRow,
    Transfer, Wish, XferState,
};

/// Where the work of a backend runs: the runtime of the desktop app, or the browser's event
/// loop.
#[derive(Clone)]
pub struct Rt {
    #[cfg(not(target_arch = "wasm32"))]
    handle: tokio::runtime::Handle,
}

/// What a future must be to run on [`Rt`]: sendable on the desktop, anything in the browser.
#[cfg(not(target_arch = "wasm32"))]
pub trait MaybeSend: Send {}
#[cfg(not(target_arch = "wasm32"))]
impl<T: Send> MaybeSend for T {}
/// What a future must be to run on [`Rt`]: sendable on the desktop, anything in the browser.
#[cfg(target_arch = "wasm32")]
pub trait MaybeSend {}
#[cfg(target_arch = "wasm32")]
impl<T> MaybeSend for T {}

impl Rt {
    #[cfg(not(target_arch = "wasm32"))]
    #[must_use]
    pub fn new(handle: tokio::runtime::Handle) -> Self {
        Self { handle }
    }

    #[cfg(target_arch = "wasm32")]
    #[must_use]
    pub fn new() -> Self {
        Self {}
    }

    pub fn spawn(&self, future: impl Future<Output = ()> + MaybeSend + 'static) {
        #[cfg(not(target_arch = "wasm32"))]
        drop(self.handle.spawn(future));
        #[cfg(target_arch = "wasm32")]
        wasm_bindgen_futures::spawn_local(future);
    }

    /// Like [`Rt::spawn`], for a task that must end with its owner: aborting the handle drops
    /// the future, and with it everything it holds.
    pub fn spawn_abortable(
        &self,
        future: impl Future<Output = ()> + MaybeSend + 'static,
    ) -> AbortHandle {
        let (future, handle) = abortable(future);
        self.spawn(async move {
            let _ = future.await;
        });
        handle
    }
}

#[cfg(target_arch = "wasm32")]
impl Default for Rt {
    fn default() -> Self {
        Self::new()
    }
}

async fn sleep(duration: Duration) {
    #[cfg(not(target_arch = "wasm32"))]
    tokio::time::sleep(duration).await;
    #[cfg(target_arch = "wasm32")]
    gloo_timers::future::sleep(duration).await;
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The longest wait between two tries to reach the daemon again.
const MAX_BACKOFF: u64 = 15;
/// How many private conversations are loaded at the start.
const CONVERSATIONS: usize = 50;
/// How many chat events are kept to hand a new subscriber.
const HISTORY: usize = 4000;
/// How many private message ids are remembered as passed on.
const DELIVERED: usize = 20_000;

/// The ids of the private messages that were passed on, oldest forgotten first: the same
/// message arrives again whenever the conversations are read again.
#[derive(Default)]
struct Delivered {
    seen: HashSet<i64>,
    order: VecDeque<i64>,
}

impl Delivered {
    /// Whether `id` is new; a message without an id is always new.
    fn first(&mut self, id: i64) -> bool {
        if id == 0 {
            return true;
        }
        if !self.seen.insert(id) {
            return false;
        }
        self.order.push_back(id);
        if self.order.len() > DELIVERED
            && let Some(old) = self.order.pop_front()
        {
            self.seen.remove(&old);
        }
        true
    }
}

/// How a daemon is reached.
#[derive(Clone, Debug)]
pub struct Endpoint {
    /// `http://host:port` or `https://host/base`, without a trailing slash.
    pub url: String,
    pub auth: Auth,
}

impl Endpoint {
    /// What to show for it: `host:port` and the base path.
    #[must_use]
    pub fn label(&self) -> String {
        label(&self.url)
    }
}

/// `host:port/base` of a URL.
#[must_use]
pub fn label(url: &str) -> String {
    url.split_once("://")
        .map_or(url, |(_, rest)| rest)
        .trim_end_matches('/')
        .to_owned()
}

#[derive(Default)]
struct Searches {
    next: u32,
    /// Daemon id to the UI's.
    ids: HashMap<String, u32>,
    /// Started here, not yet matched to a daemon id: (UI id, query).
    pending: Vec<(u32, String)>,
}

#[derive(Default)]
struct State {
    conn: Conn,
    settings: Option<Settings>,
    transfers: Vec<Transfer>,
    uploads_paused: bool,
    streams: Vec<StreamRow>,
    buddies: Option<Vec<Buddy>>,
    lists: Option<Lists>,
    wishlist: Option<Vec<Wish>>,
    wants: Option<Vec<WantInfo>>,
    /// Newest first.
    jobs: Option<Vec<JobInfo>>,
    automation: Option<AutomationStatus>,
    scripts: Option<Vec<ScriptInfo>>,
    interests: Option<Interests>,
    port: Option<PortReport>,
    rooms: Option<Vec<RoomEntry>>,
    /// Private messages and what was said in rooms, for whoever subscribes later.
    history: VecDeque<Event>,
    joined: HashSet<String>,
    /// The private messages that were passed on.
    delivered: Delivered,
    /// How many messages of each room were passed on.
    room_messages: HashMap<String, usize>,
    searches: Searches,
    counters: Statistics,
    shared: (u64, u64),
    started_at: i64,
    /// The daemon run (`started_at`) the settings were last saved to: they wait for a restart
    /// to take effect, so until the daemon restarts they stay in front of what it reports.
    settings_saved_run: Option<i64>,
    signed_out: bool,
}

struct Inner {
    rt: Rt,
    client: Client,
    endpoint: Endpoint,
    /// Set when the daemon is the server of this desktop.
    served: Option<Served>,
    log: LogHub,
    subscribers: Mutex<Vec<UnboundedSender<Event>>>,
    state: Mutex<State>,
}

/// The daemon behind a URL, as the [`Backend`] of the UI.
pub struct RemoteBackend {
    inner: Arc<Inner>,
    /// The tasks that follow the daemon: they end with the backend.
    tasks: Vec<AbortHandle>,
}

impl Drop for RemoteBackend {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

impl RemoteBackend {
    /// Starts following the daemon at `endpoint`: the events begin once the first connection
    /// is made, and are retried for as long as the backend lives. `served` says the daemon is
    /// the server of this desktop.
    #[must_use]
    pub fn start(endpoint: Endpoint, served: Option<Served>, rt: Rt, log: LogHub) -> Self {
        let inner = Arc::new(Inner {
            rt: rt.clone(),
            client: Client::new(&endpoint.url, endpoint.auth.clone()),
            endpoint,
            served,
            log: log.clone(),
            subscribers: Mutex::new(Vec::new()),
            state: Mutex::new(State::default()),
        });
        let driver = inner.clone();
        let poller = inner.clone();
        let (_, mut live) = log.subscribe();
        let pump = inner.clone();
        let tasks = vec![
            rt.spawn_abortable(async move { driver.drive().await }),
            rt.spawn_abortable(async move { poller.follow_streams().await }),
            rt.spawn_abortable(async move {
                while let Some(line) = live.next().await {
                    pump.send_all(&[Event::Log(line)]);
                }
            }),
        ];
        Self { inner, tasks }
    }

    /// Where this backend connects.
    #[must_use]
    pub fn endpoint(&self) -> &Endpoint {
        &self.inner.endpoint
    }
}

impl Backend for RemoteBackend {
    fn subscribe(&self) -> UnboundedReceiver<Event> {
        let (tx, rx) = unbounded();
        let state = lock(&self.inner.state);
        for event in snapshot(&state, &self.inner) {
            let _ = tx.unbounded_send(event);
        }
        lock(&self.inner.subscribers).push(tx);
        drop(state);
        rx
    }

    fn send(&self, command: Command) {
        let inner = self.inner.clone();
        self.inner.rt.spawn(async move { inner.run(command).await });
    }

    fn kind(&self) -> &'static str {
        "remote"
    }

    fn endpoint(&self) -> Option<String> {
        Some(self.inner.endpoint.label())
    }

    fn served(&self) -> Option<&Served> {
        self.inner.served.as_ref()
    }
}

/// The present state, as the events a new subscriber needs.
fn snapshot(state: &State, inner: &Inner) -> Vec<Event> {
    let mut events = vec![Event::Conn(state.conn.clone())];
    events.extend(state.settings.clone().map(|s| Event::Settings(Box::new(s))));
    events.push(Event::Transfers(state.transfers.clone()));
    events.push(Event::UploadsPaused(state.uploads_paused));
    events.push(speeds_event(&state.transfers));
    events.push(Event::Streams(state.streams.clone()));
    events.push(Event::Statistics(statistics(state)));
    events.extend(state.buddies.clone().map(Event::Buddies));
    events.extend(state.lists.clone().map(Event::Lists));
    events.extend(state.wishlist.clone().map(Event::Wishlist));
    events.extend(state.wants.clone().map(Event::Wants));
    events.extend(state.jobs.clone().map(Event::Jobs));
    events.extend(state.automation.clone().map(Event::AutomationStatus));
    events.extend(
        state
            .scripts
            .clone()
            .map(|scripts| Event::Scripts(Ok(scripts))),
    );
    events.extend(state.interests.clone().map(Event::Interests));
    events.extend(state.port.clone().map(Event::Port));
    events.extend(
        state
            .rooms
            .clone()
            .map(|rooms| Event::Room(RoomChange::List(rooms))),
    );
    events.extend(state.history.iter().cloned());
    let (kept, _) = inner.log.subscribe();
    events.extend(kept.into_iter().rev().take(2000).rev().map(Event::Log));
    events
}

fn statistics(state: &State) -> Statistics {
    let done = |dir| {
        state
            .transfers
            .iter()
            .filter(move |t| t.dir == dir && t.state == XferState::Done)
    };
    Statistics {
        downloaded_bytes: done(Dir::Down).map(|t| t.size).sum(),
        uploaded_bytes: done(Dir::Up).map(|t| t.size).sum(),
        files_downloaded: done(Dir::Down).count() as u64,
        files_uploaded: done(Dir::Up).count() as u64,
        shared_files: state.shared.0,
        shared_folders: state.shared.1,
        uptime_secs: u64::try_from((now_ms() / 1000 - state.started_at).max(0)).unwrap_or(0),
        ..state.counters.clone()
    }
}

fn speeds(transfers: &[Transfer]) -> (u64, u64) {
    transfers
        .iter()
        .filter(|t| t.state == XferState::Running)
        .fold((0, 0), |(down, up), t| match t.dir {
            Dir::Down => (down + t.speed, up),
            Dir::Up => (down, up + t.speed),
        })
}

fn speeds_event(transfers: &[Transfer]) -> Event {
    let (down, up) = speeds(transfers);
    Event::Speeds { down, up }
}

fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

// ---- Daemon types to the UI's ----

fn key_of(direction: Direction, id: i64) -> String {
    match direction {
        Direction::Download | Direction::Unknown => format!("d{id}"),
        Direction::Upload => format!("u{id}"),
    }
}

/// The daemon's id of a transfer key.
fn id_of(key: &str) -> Option<i64> {
    key.get(1..)?.parse().ok()
}

/// A transfer as the UI lists it.
#[must_use]
pub fn transfer_of(info: &TransferInfo) -> Transfer {
    let (state, bytes, size, speed, file) = match &info.state {
        TransferState::Queued | TransferState::Unknown => (
            XferState::Queued {
                place: info.queue_position,
            },
            info.bytes_transferred,
            info.size,
            0,
            None,
        ),
        TransferState::Running {
            bytes,
            total,
            speed,
        } => (XferState::Running, *bytes, *total, *speed, None),
        TransferState::Paused { bytes, total } => (XferState::Paused, *bytes, *total, 0, None),
        TransferState::Completed { file } => (
            XferState::Done,
            info.size,
            info.size,
            0,
            Some(info.local_path.clone().unwrap_or_else(|| file.clone())),
        ),
        TransferState::Failed { reason } => (
            XferState::Failed {
                reason: reason
                    .clone()
                    .unwrap_or_else(|| "the peer gave no reason".to_owned()),
            },
            info.bytes_transferred,
            info.size,
            0,
            None,
        ),
        TransferState::Cancelled => (
            XferState::Cancelled,
            info.bytes_transferred,
            info.size,
            0,
            None,
        ),
        TransferState::TimedOut => (
            XferState::TimedOut,
            info.bytes_transferred,
            info.size,
            0,
            None,
        ),
    };
    Transfer {
        key: key_of(info.direction, info.id),
        dir: match info.direction {
            Direction::Download | Direction::Unknown => Dir::Down,
            Direction::Upload => Dir::Up,
        },
        user: info.user.clone(),
        path: info.path.clone(),
        size,
        bytes,
        speed,
        state,
        file,
    }
}

fn presence_of(presence: v1::Presence) -> Presence {
    match presence {
        v1::Presence::Offline | v1::Presence::Unknown => Presence::Offline,
        v1::Presence::Away => Presence::Away,
        v1::Presence::Online => Presence::Online,
    }
}

fn buddy_of(entry: ListEntryInfo) -> Buddy {
    let details = entry.buddy.unwrap_or_default();
    Buddy {
        name: entry.value,
        note: entry.reason,
        trusted: details.trusted,
        notify: details.notify,
        prioritized: details.prioritized,
        country: details.country,
        last_seen: details.last_seen,
    }
}

fn private_of(message: &v1::PrivateMessage) -> PrivateMessage {
    PrivateMessage {
        user: message.user.clone(),
        text: message.text.clone(),
        at: message.at,
        mine: !message.incoming,
    }
}

fn room_message_event(message: v1::RoomMessage) -> Event {
    Event::Room(RoomChange::Message {
        room: message.room,
        user: message.user,
        text: message.text,
    })
}

fn scored(items: Vec<v1::ScoredItem>) -> Vec<Scored> {
    items
        .into_iter()
        .map(|i| Scored {
            item: i.item,
            score: i.score,
        })
        .collect()
}

// ---- Settings: the daemon's JSON and the form ----

fn at<'a>(value: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(value, |value, key| value.get(*key))
}

fn text(value: &Value, path: &[&str]) -> String {
    at(value, path)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn number(value: &Value, path: &[&str]) -> u64 {
    at(value, path).and_then(Value::as_u64).unwrap_or(0)
}

fn flag(value: &Value, path: &[&str]) -> bool {
    at(value, path).and_then(Value::as_bool).unwrap_or(false)
}

fn texts(value: &Value, path: &[&str]) -> Vec<String> {
    at(value, path)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// The preferences form from the daemon's settings (`GET /settings`).
#[must_use]
pub fn settings_from_json(value: &Value) -> Settings {
    Settings {
        server: text(value, &["server"]),
        username: text(value, &["username"]),
        // The daemon never sends the password; an empty field keeps the saved one.
        password: String::new(),
        listen_port: u16::try_from(number(value, &["listen_port"])).unwrap_or(0),
        upnp: flag(value, &["network", "upnp"]),
        nat_pmp: flag(value, &["network", "nat_pmp"]),
        download_dir: text(value, &["download_dir"]),
        incomplete_dir: text(value, &["downloads", "incomplete_dir"]),
        download_limit: number(value, &["downloads", "speed_limit"]),
        download_limit_alt: number(value, &["downloads", "speed_limit_alt"]),
        download_filters: texts(value, &["downloads", "filters"]),
        upload_slots: u32::try_from(number(value, &["uploads", "slots"])).unwrap_or(0),
        upload_limit: number(value, &["uploads", "speed_limit"]),
        upload_limit_alt: number(value, &["uploads", "speed_limit_alt"]),
        buddies_no_limits: flag(value, &["uploads", "buddies_no_limits"]),
        prioritize_buddies: flag(value, &["uploads", "prioritize_buddies"]),
        shares: at(value, &["shares", "roots"])
            .and_then(Value::as_array)
            .map(|roots| {
                roots
                    .iter()
                    .map(|root| ShareRoot {
                        path: text(root, &["path"]),
                        name: text(root, &["name"]),
                        level: match text(root, &["level"]).as_str() {
                            "buddy" => "buddy",
                            "trusted" => "trusted",
                            _ => "public",
                        }
                        .to_owned(),
                    })
                    .collect()
            })
            .unwrap_or_default(),
        response_limit: u32::try_from(number(value, &["search", "response_limit"])).unwrap_or(0),
        file_limit: u32::try_from(number(value, &["search", "file_limit"])).unwrap_or(0),
        description: text(value, &["profile", "description"]),
        auto_join: texts(value, &["rooms", "auto_join"]),
        ui_scale: at(value, &["ui", "scale"])
            .and_then(Value::as_u64)
            .and_then(|percent| u16::try_from(percent).ok()),
        automation: section(value, "automation"),
        helpers: section(value, "helpers"),
        now_playing: section(value, "now_playing"),
        // `GET /integrations` has them; they are put in when the settings are loaded.
        integrations: v1::Integrations::default(),
        // A daemon's own address and account are set where it runs.
        web: DaemonWeb::default(),
    }
}

/// One section of the daemon's settings as its form; the defaults when it is absent.
fn section<T: serde::de::DeserializeOwned + Default>(value: &Value, key: &str) -> T {
    value
        .get(key)
        .and_then(|section| serde_json::from_value(section.clone()).ok())
        .unwrap_or_default()
}

/// The merge patch (`PATCH /settings`) that sets the form's values.
#[must_use]
pub fn settings_patch(settings: &Settings) -> Value {
    let some = |s: &str| {
        let s = s.trim();
        if s.is_empty() { Value::Null } else { json!(s) }
    };
    let mut patch = json!({
        "server": settings.server.trim(),
        "username": some(&settings.username),
        "listen_port": settings.listen_port,
        "download_dir": settings.download_dir.trim(),
        "network": {"upnp": settings.upnp, "nat_pmp": settings.nat_pmp},
        "downloads": {
            "incomplete_dir": some(&settings.incomplete_dir),
            "speed_limit": settings.download_limit,
            "speed_limit_alt": settings.download_limit_alt,
            "filters": settings.download_filters,
        },
        "uploads": {
            "slots": settings.upload_slots,
            "speed_limit": settings.upload_limit,
            "speed_limit_alt": settings.upload_limit_alt,
            "buddies_no_limits": settings.buddies_no_limits,
            "prioritize_buddies": settings.prioritize_buddies,
        },
        "shares": {"roots": settings.shares.iter().map(|root| {
            let mut value = json!({"path": root.path, "level": root.level});
            if !root.name.trim().is_empty() {
                value["name"] = json!(root.name.trim());
            }
            value
        }).collect::<Vec<_>>()},
        "search": {
            "response_limit": settings.response_limit,
            "file_limit": settings.file_limit,
        },
        "profile": {"description": settings.description},
        "rooms": {"auto_join": settings.auto_join},
        "ui": {"scale": settings.ui_scale},
        // Unset folders are `null`, which removes the key from the file.
        "automation": serde_json::to_value(&settings.automation).unwrap_or_else(|_| json!({})),
        "helpers": serde_json::to_value(&settings.helpers).unwrap_or_else(|_| json!({})),
        // The Last.fm key comes back as the daemon's placeholder when it was not edited, and
        // the daemon keeps the saved one for it.
        "now_playing": serde_json::to_value(&settings.now_playing).unwrap_or_else(|_| json!({})),
    });
    if !settings.password.is_empty() {
        patch["password"] = json!(settings.password);
        patch["password_file"] = Value::Null;
    }
    patch
}

// ---- The work ----

impl Inner {
    /// Sends events to every subscriber.
    fn send_all(&self, events: &[Event]) {
        lock(&self.subscribers).retain(|tx| {
            events
                .iter()
                .all(|event| tx.unbounded_send(event.clone()).is_ok())
        });
    }

    /// Changes the state and tells the subscribers what changed, in one step: nobody who
    /// subscribes meanwhile misses it or sees it twice.
    fn apply(&self, change: impl FnOnce(&mut State) -> Vec<Event>) {
        let mut state = lock(&self.state);
        let events = change(&mut state);
        self.send_all(&events);
    }

    fn log(&self, level: Level, message: impl Into<String>) {
        self.log.push(LogLine {
            at: now_ms(),
            level,
            target: "orf".to_owned(),
            message: message.into(),
        });
    }

    fn notice(&self, kind: NoticeKind, title: impl Into<String>, body: impl Into<String>) {
        self.send_all(&[Event::Notice(Notice {
            kind,
            title: title.into(),
            body: body.into(),
        })]);
    }

    /// Reports a failed call; a refused login ends the session.
    fn failed(&self, what: &str, error: &ApiError) {
        if matches!(error, ApiError::Status { status: 401, .. }) {
            self.sign_out();
            return;
        }
        let message = match error {
            ApiError::Status { message, .. } => message.clone(),
            other => other.to_string(),
        };
        self.log(Level::Warn, format!("{what}: {message}"));
        self.notice(NoticeKind::Error, what, message);
    }

    fn sign_out(&self) {
        self.apply(|state| {
            state.signed_out = true;
            vec![Event::SignedOut]
        });
    }

    fn set_conn(&self, conn: Conn) {
        self.apply(|state| {
            state.conn = conn.clone();
            vec![Event::Conn(conn)]
        });
    }

    fn session(&self, session: &SessionInfo) {
        self.apply(|state| {
            state.started_at = session.started_at;
            state.shared = (
                u64::from(session.shared_files),
                u64::from(session.shared_directories),
            );
            let conn = match (&session.username, session.connected) {
                (Some(user), true) => Conn::Online { user: user.clone() },
                _ if state.conn == Conn::Connecting => Conn::Connecting,
                _ => Conn::Offline,
            };
            state.conn = conn.clone();
            vec![Event::Conn(conn), Event::Statistics(statistics(state))]
        });
    }

    /// Follows the daemon's events; when the line breaks, tries again with growing pauses.
    async fn drive(self: Arc<Self>) {
        let mut attempt = 0u32;
        loop {
            if self.is_signed_out() {
                return;
            }
            // The socket does not say why it was refused, a plain request does.
            match self.client.session().await {
                Ok(_) => {}
                Err(ApiError::Status {
                    status: 401 | 403, ..
                }) => {
                    self.sign_out();
                    return;
                }
                Err(error) => {
                    attempt += 1;
                    let secs = (1u64 << attempt.min(4)).min(MAX_BACKOFF);
                    self.log(Level::Warn, format!("orfd is not reachable: {error}"));
                    self.set_conn(Conn::Reconnecting { attempt, secs });
                    sleep(Duration::from_secs(secs)).await;
                    continue;
                }
            }
            match self.client.subscribe().await {
                Ok(mut stream) => {
                    while let Some(item) = stream.next().await {
                        if self.is_signed_out() {
                            return;
                        }
                        match item {
                            Ok(event) => {
                                // The daemon is there again: the next drop starts from the
                                // shortest wait.
                                if matches!(event, ServerEvent::Hello { .. }) {
                                    attempt = 0;
                                }
                                self.on_event(event);
                            }
                            Err(ApiError::Decode(error)) => {
                                self.log(Level::Debug, format!("an event was skipped: {error}"));
                            }
                            Err(_) => break,
                        }
                    }
                }
                Err(error) => self.log(Level::Warn, format!("the event stream: {error}")),
            }
            attempt += 1;
            let secs = (1u64 << attempt.min(4)).min(MAX_BACKOFF);
            self.set_conn(Conn::Reconnecting { attempt, secs });
            sleep(Duration::from_secs(secs)).await;
        }
    }

    fn is_signed_out(&self) -> bool {
        lock(&self.state).signed_out
    }

    fn on_event(self: &Arc<Self>, event: ServerEvent) {
        match event {
            ServerEvent::Hello { session } => {
                self.log(Level::Info, format!("attached to orfd {}", session.version));
                self.session(&session);
                let inner = self.clone();
                self.rt.spawn(async move { inner.refresh_all().await });
            }
            ServerEvent::Connected { username } => {
                self.log(Level::Info, format!("orfd logged in as {username}"));
                self.set_conn(Conn::Online { user: username });
                let inner = self.clone();
                self.rt.spawn(async move { inner.after_login().await });
            }
            ServerEvent::Disconnected { reason } => {
                self.log(Level::Warn, format!("orfd disconnected: {reason}"));
                self.set_conn(Conn::Failed { reason });
            }
            ServerEvent::SearchStarted { search } => self.apply(|state| {
                let searches = &mut state.searches;
                if searches.ids.contains_key(&search.id) {
                    return Vec::new();
                }
                if let Some(at) = searches
                    .pending
                    .iter()
                    .position(|(_, q)| *q == search.query)
                {
                    let (id, _) = searches.pending.remove(at);
                    searches.ids.insert(search.id, id);
                }
                Vec::new()
            }),
            ServerEvent::SearchResponse { id, response } => self.apply(|state| {
                let Some(&ui) = state.searches.ids.get(&id) else {
                    return Vec::new();
                };
                state.counters.responses += 1;
                vec![Event::SearchResponse { id: ui, response }]
            }),
            ServerEvent::SearchFinished { search } => self.apply(|state| {
                let Some(&ui) = state.searches.ids.get(&search.id) else {
                    return Vec::new();
                };
                vec![Event::SearchFinished {
                    id: ui,
                    responses: search.response_count as usize,
                }]
            }),
            ServerEvent::Transfer { transfer } => self.upsert(&[transfer]),
            ServerEvent::UploadsPaused { paused } => self.apply(|state| {
                state.uploads_paused = paused;
                vec![Event::UploadsPaused(paused)]
            }),
            ServerEvent::TransferRemoved { id } => self.apply(|state| {
                let wanted = id.to_string();
                let gone: Vec<String> = state
                    .transfers
                    .iter()
                    .filter(|t| t.key.get(1..) == Some(wanted.as_str()))
                    .map(|t| t.key.clone())
                    .collect();
                state.transfers.retain(|t| !gone.contains(&t.key));
                vec![
                    Event::TransfersRemoved(gone),
                    speeds_event(&state.transfers),
                    Event::Statistics(statistics(state)),
                ]
            }),
            ServerEvent::PrivateMessage { message } => {
                self.private(&message);
            }
            ServerEvent::RoomMessage { message } => self.apply(|state| {
                *state.room_messages.entry(message.room.clone()).or_default() += 1;
                let event = room_message_event(message);
                remember(state, event.clone());
                vec![event]
            }),
            ServerEvent::RoomJoined { room } => self.joined(room),
            ServerEvent::RoomLeft { name } => self.left(&name),
            ServerEvent::SharesScanned { directories, files } => self.apply(|state| {
                state.shared = (u64::from(files), u64::from(directories));
                vec![Event::Statistics(statistics(state))]
            }),
            ServerEvent::Presence {
                user,
                presence,
                privileged,
            } => self.send_all(&[Event::Presence {
                user,
                presence: presence_of(presence),
                privileged,
            }]),
            ServerEvent::UserStats {
                user,
                average_speed,
                files,
                directories,
            } => self.send_all(&[Event::UserStats {
                user,
                speed: average_speed,
                files,
                folders: directories,
            }]),
            ServerEvent::RoomUserJoined { room, user } => {
                self.send_all(&[Event::Room(RoomChange::UserJoined { room, user })]);
            }
            ServerEvent::RoomUserLeft { room, user } => {
                self.send_all(&[Event::Room(RoomChange::UserLeft { room, user })]);
            }
            ServerEvent::Want { want } => self.set_want(want),
            ServerEvent::WantRemoved { id } => self.apply(|state| {
                if let Some(wants) = state.wants.as_mut() {
                    wants.retain(|want| want.id != id);
                }
                vec![Event::WantRemoved(id)]
            }),
            ServerEvent::AutomationJob { job } => self.set_job(job),
            ServerEvent::AutomationJobRemoved { id } => self.job_removed(id),
            ServerEvent::AutomationCandidates { job_id, candidates } => {
                self.send_all(&[Event::Candidates { job_id, candidates }]);
            }
            // An event a newer daemon added.
            ServerEvent::Unknown => {}
        }
    }

    fn set_want(&self, want: WantInfo) {
        self.apply(|state| {
            let wants = state.wants.get_or_insert_with(Vec::new);
            match wants.iter_mut().find(|known| known.id == want.id) {
                Some(slot) => *slot = want.clone(),
                None => wants.insert(0, want.clone()),
            }
            vec![Event::Want(want)]
        });
    }

    fn set_job(&self, job: JobInfo) {
        self.apply(|state| {
            let jobs = state.jobs.get_or_insert_with(Vec::new);
            match jobs.iter_mut().find(|known| known.id == job.id) {
                Some(slot) => *slot = job.clone(),
                None => jobs.insert(0, job.clone()),
            }
            vec![Event::Job(job)]
        });
    }

    fn job_removed(&self, id: i64) {
        self.apply(|state| {
            if let Some(jobs) = state.jobs.as_mut() {
                jobs.retain(|job| job.id != id);
            }
            vec![Event::JobRemoved(id)]
        });
    }

    /// Reads the wants, the jobs and the status of automation again.
    async fn refresh_automation(&self) {
        let (status, wants, jobs) = futures::join!(
            self.client.automation_status(),
            self.client.wants(),
            self.client.jobs()
        );
        match (status, wants, jobs) {
            (Ok(status), Ok(wants), Ok(jobs)) => self.apply(|state| {
                state.automation = Some(status.clone());
                state.wants = Some(wants.clone());
                state.jobs = Some(jobs.clone());
                vec![
                    Event::AutomationStatus(status),
                    Event::Wants(wants),
                    Event::Jobs(jobs),
                ]
            }),
            (Err(error), _, _) | (_, Err(error), _) | (_, _, Err(error)) => {
                if matches!(error, ApiError::Status { status: 401, .. }) {
                    self.sign_out();
                    return;
                }
                let message = message_of(&error);
                self.log(
                    Level::Warn,
                    format!("Could not read the automation: {message}"),
                );
                self.send_all(&[Event::AutomationError(message)]);
            }
        }
    }

    /// Reads the scripts and how each stands again.
    async fn refresh_scripts(&self) {
        match self.client.scripts().await {
            Ok(scripts) => self.set_scripts(scripts),
            Err(error) => {
                if matches!(error, ApiError::Status { status: 401, .. }) {
                    self.sign_out();
                    return;
                }
                self.send_all(&[Event::Scripts(Err(message_of(&error)))]);
            }
        }
    }

    fn set_scripts(&self, scripts: Vec<ScriptInfo>) {
        self.apply(|state| {
            state.scripts = Some(scripts.clone());
            vec![Event::Scripts(Ok(scripts))]
        });
    }

    /// Searches MusicBrainz for what to want.
    async fn musicbrainz(&self, kind: WantKind, query: String) {
        let hits = match kind {
            WantKind::Artist => self.client.musicbrainz_artists(&query).await,
            _ => self.client.musicbrainz_releases(&query).await,
        };
        let result = match hits {
            Ok(hits) => Ok(hits),
            Err(ApiError::Status { status: 401, .. }) => {
                self.sign_out();
                return;
            }
            Err(error) => Err(message_of(&error)),
        };
        self.send_all(&[Event::MusicBrainzHits {
            kind,
            query,
            result,
        }]);
    }

    fn private(&self, message: &v1::PrivateMessage) {
        self.apply(|state| {
            if !state.delivered.first(message.id) {
                return Vec::new();
            }
            if message.incoming {
                state.counters.messages_in += 1;
            }
            let event = Event::PrivateMessage(private_of(message));
            remember(state, event.clone());
            vec![event]
        });
    }

    fn joined(&self, room: v1::JoinedRoom) {
        self.apply(|state| {
            if !state.joined.insert(room.name.clone()) {
                return Vec::new();
            }
            let event = Event::Room(RoomChange::Joined {
                room: room.name,
                users: room.users,
            });
            remember(state, event.clone());
            vec![event]
        });
    }

    fn left(&self, name: &str) {
        self.apply(|state| {
            if !state.joined.remove(name) {
                return Vec::new();
            }
            let event = Event::Room(RoomChange::Left {
                room: name.to_owned(),
            });
            remember(state, event.clone());
            vec![event]
        });
    }

    /// Takes new or changed transfers into the list.
    fn upsert(&self, infos: &[TransferInfo]) {
        self.apply(|state| {
            let mut changed = Vec::new();
            let mut notices = Vec::new();
            for info in infos {
                let transfer = transfer_of(info);
                match state.transfers.iter_mut().find(|t| t.key == transfer.key) {
                    Some(slot) => {
                        if transfer.dir == Dir::Down
                            && transfer.state == XferState::Done
                            && slot.state != XferState::Done
                        {
                            notices.push(finished(&transfer));
                        }
                        *slot = transfer.clone();
                    }
                    None => state.transfers.push(transfer.clone()),
                }
                changed.push(transfer);
            }
            let mut events = vec![
                Event::Transfers(changed),
                speeds_event(&state.transfers),
                Event::Statistics(statistics(state)),
            ];
            events.extend(notices);
            events
        });
    }

    /// Reads the streams of the daemon and tells the UI when they changed.
    async fn refresh_streams(self: &Arc<Self>) {
        // A daemon without streams answers an empty list; one that is down is `drive`'s to report.
        if let Ok(infos) = self.client.streams().await {
            self.set_streams(&infos);
        }
    }

    fn set_streams(&self, infos: &[StreamInfo]) {
        let rows: Vec<StreamRow> = infos
            .iter()
            .map(|info| StreamRow {
                info: info.clone(),
                url: self.client.stream_url(info),
            })
            .collect();
        self.apply(|state| {
            if state.streams == rows {
                return Vec::new();
            }
            state.streams.clone_from(&rows);
            vec![Event::Streams(rows)]
        });
    }

    /// Keeps the list of streams current: quickly while one is filling, slowly otherwise.
    async fn follow_streams(self: Arc<Self>) {
        loop {
            let (signed_out, busy) = {
                let state = lock(&self.state);
                (
                    state.signed_out,
                    state.streams.iter().any(|row| {
                        matches!(row.info.state, StreamState::Queued | StreamState::Running)
                    }),
                )
            };
            if signed_out {
                return;
            }
            sleep(Duration::from_millis(if busy { 500 } else { 3000 })).await;
            if matches!(self.state_conn(), Conn::Online { .. }) {
                self.refresh_streams().await;
            }
        }
    }

    /// Streams the first file of a folder, with the one after it fetched ahead, and opens the
    /// first in the default player.
    async fn play(self: &Arc<Self>, files: Vec<(String, String, u64)>) {
        let mut files = files.into_iter();
        let Some((user, path, size)) = files.next() else {
            return;
        };
        let known = |size: u64| (size > 0).then_some(size);
        let request = StreamRequest {
            user,
            path,
            size: known(size),
            free_slot: false,
            next: files
                .take(1)
                .map(|(_, path, size)| EnqueueFile {
                    path,
                    size: known(size),
                })
                .collect(),
        };
        match self.client.start_stream(&request).await {
            Ok(info) => {
                self.refresh_streams().await;
                let row = StreamRow {
                    url: self.client.stream_url(&info),
                    info,
                };
                self.hand_off(&row, Player::Default).await;
            }
            Err(error) => self.failed("Streaming failed", &error),
        }
    }

    /// Opens the stream's address in a player of this machine.
    #[cfg(not(target_arch = "wasm32"))]
    async fn hand_off(self: &Arc<Self>, row: &StreamRow, player: Player) {
        let url = row.url.clone();
        let (name, result) = match player {
            Player::Default => {
                crate::desktop::open_path(&url);
                return;
            }
            Player::Aulos => (
                "aulos",
                tokio::task::spawn_blocking(move || crate::desktop::play_in_aulos(&url)).await,
            ),
            Player::Rmpd => (
                "rmpd",
                tokio::task::spawn_blocking(move || crate::desktop::add_to_rmpd(&url)).await,
            ),
        };
        match result {
            Ok(Ok(())) => self.notice(
                NoticeKind::Success,
                format!("Sent to {name}"),
                file_name(&row.info.path).to_owned(),
            ),
            Ok(Err(error)) => {
                self.notice(NoticeKind::Error, format!("Could not reach {name}"), error);
            }
            Err(_) => {}
        }
    }

    /// The page plays the stream in a tab of its own; aulos and rmpd are not reachable from it.
    #[cfg(target_arch = "wasm32")]
    async fn hand_off(self: &Arc<Self>, row: &StreamRow, player: Player) {
        if player != Player::Default {
            return self.notice(
                NoticeKind::Info,
                "Not available in the browser",
                "Open the stream address in a player instead.",
            );
        }
        let opened = web_sys::window()
            .and_then(|window| window.open_with_url_and_target(&row.url, "_blank").ok())
            .flatten();
        if opened.is_none() {
            self.notice(
                NoticeKind::Info,
                "The browser blocked the player",
                row.url.clone(),
            );
        }
    }

    /// Does `action` to the transfers under `keys`, then reads the list again: what the daemon
    /// reports of each arrives on its own, but a batch of removals should settle at once.
    async fn act_on(self: &Arc<Self>, action: TransferAction, keys: &[String]) {
        let ids: Vec<i64> = keys.iter().filter_map(|key| id_of(key)).collect();
        if ids.is_empty() {
            return;
        }
        match self
            .client
            .transfer_batch(&TransferBatch { action, ids })
            .await
        {
            Ok(result) => {
                for failure in result.failed {
                    self.notice(
                        NoticeKind::Error,
                        "A transfer could not be changed",
                        failure.message,
                    );
                }
            }
            Err(error) => self.failed("Could not change the transfers", &error),
        }
        self.refresh_transfers().await;
    }

    async fn refresh_transfers(&self) {
        if let (Ok(mut all), Ok(up)) =
            futures::join!(self.client.downloads(), self.client.uploads())
        {
            all.extend(up);
            self.replace_transfers(&all);
        }
    }

    /// Everything the screens show, read again.
    async fn refresh_all(self: &Arc<Self>) {
        let client = &self.client;
        self.refresh_streams().await;
        if let Ok(queue) = client.upload_queue().await {
            self.apply(|state| {
                state.uploads_paused = queue.paused;
                vec![Event::UploadsPaused(queue.paused)]
            });
        }
        let (
            settings,
            integrations,
            downloads,
            uploads,
            buddies,
            lists,
            wishes,
            interests,
            joined,
            convos,
        ) = futures::join!(
            client.settings(),
            client.integrations(),
            client.downloads(),
            client.uploads(),
            client.list(ListKind::Buddies),
            self.lists(),
            client.wishlist(),
            client.interests(),
            client.joined_rooms(),
            client.conversations(),
        );
        match settings {
            Ok(json) => {
                let mut settings = settings_from_json(&json);
                match integrations {
                    Ok(integrations) => settings.integrations = integrations,
                    Err(error) => self.failed("Could not read the integrations", &error),
                }
                self.apply(|state| {
                    // Saved changes that wait for a restart stay in front of what runs.
                    let pending = state.settings_saved_run == Some(state.started_at);
                    let settings = match state.settings.clone() {
                        Some(saved) if pending => saved,
                        _ => settings,
                    };
                    if !pending {
                        state.settings_saved_run = None;
                    }
                    state.settings = Some(settings.clone());
                    vec![Event::Settings(Box::new(settings))]
                });
            }
            Err(error) => self.failed("Could not read the settings", &error),
        }
        match (downloads, uploads) {
            (Ok(mut all), Ok(up)) => {
                all.extend(up);
                self.replace_transfers(&all);
            }
            (Err(error), _) | (_, Err(error)) => {
                self.failed("Could not read the transfers", &error)
            }
        }
        match buddies {
            Ok(entries) => self.set_buddies(entries),
            Err(error) => self.failed("Could not read the buddies", &error),
        }
        if let Some(lists) = lists {
            self.apply(|state| {
                state.lists = Some(lists.clone());
                vec![Event::Lists(lists)]
            });
        }
        match wishes {
            Ok(wishes) => self.set_wishes(wishes),
            Err(error) => self.failed("Could not read the wishlist", &error),
        }
        if let Ok(own) = interests {
            self.set_interests(own);
        }
        if let Ok(rooms) = joined {
            // Rooms left while this client was away (or by an orfd that restarted).
            let kept: HashSet<&str> = rooms.iter().map(|room| room.name.as_str()).collect();
            let gone: Vec<String> = lock(&self.state)
                .joined
                .iter()
                .filter(|name| !kept.contains(name.as_str()))
                .cloned()
                .collect();
            for name in gone {
                self.left(&name);
            }
            for room in rooms {
                let name = room.name.clone();
                self.joined(room);
                self.load_room(&name).await;
            }
        }
        if let Ok(convos) = convos {
            for convo in convos.into_iter().take(CONVERSATIONS) {
                if let Ok(messages) = client.messages(&convo.user).await {
                    for message in &messages {
                        self.private(message);
                    }
                }
            }
        }
        self.refresh_automation().await;
        self.refresh_scripts().await;
        self.refresh_statistics().await;
        if self.is_online() {
            self.after_login().await;
        }
    }

    fn is_online(&self) -> bool {
        lock(&self.state).conn.is_online()
    }

    async fn lists(&self) -> Option<Lists> {
        let (banned, ignored) = futures::join!(
            self.client.list(ListKind::Bans),
            self.client.list(ListKind::Ignores)
        );
        Some(Lists {
            banned: banned.ok()?.into_iter().map(|e| e.value).collect(),
            ignored: ignored.ok()?.into_iter().map(|e| e.value).collect(),
        })
    }

    /// What is kept in front of the daemon's own room history, for a room that was joined.
    async fn load_room(&self, room: &str) {
        let Ok(messages) = self.client.room_messages(room).await else {
            return;
        };
        self.apply(|state| {
            let seen = state.room_messages.get(room).copied().unwrap_or(0);
            let fresh = if messages.len() >= seen {
                &messages[seen..]
            } else {
                &messages[..]
            };
            state.room_messages.insert(room.to_owned(), messages.len());
            let events: Vec<Event> = fresh.iter().cloned().map(room_message_event).collect();
            for event in &events {
                remember(state, event.clone());
            }
            events
        });
    }

    /// What to ask for once the daemon is on the network.
    async fn after_login(&self) {
        let names: Vec<String> = lock(&self.state)
            .buddies
            .iter()
            .flatten()
            .map(|b| b.name.clone())
            .collect();
        futures::future::join_all(names.iter().map(|name| self.watch(name))).await;
        if let Ok(rooms) = self.client.available_rooms().await {
            self.set_rooms(rooms);
        }
    }

    fn set_rooms(&self, rooms: Vec<v1::RoomSummary>) {
        let rooms: Vec<RoomEntry> = rooms
            .into_iter()
            .map(|room| RoomEntry {
                name: room.name,
                users: room.users,
            })
            .collect();
        self.apply(|state| {
            state.rooms = Some(rooms.clone());
            vec![Event::Room(RoomChange::List(rooms))]
        });
    }

    fn replace_transfers(&self, infos: &[TransferInfo]) {
        let all: Vec<Transfer> = infos.iter().map(transfer_of).collect();
        self.apply(|state| {
            let kept: HashSet<&str> = all.iter().map(|t| t.key.as_str()).collect();
            let gone: Vec<String> = state
                .transfers
                .iter()
                .filter(|old| !kept.contains(old.key.as_str()))
                .map(|t| t.key.clone())
                .collect();
            state.transfers.clone_from(&all);
            let mut events = Vec::new();
            if !gone.is_empty() {
                events.push(Event::TransfersRemoved(gone));
            }
            events.push(Event::Transfers(all.clone()));
            events.push(speeds_event(&state.transfers));
            events.push(Event::Statistics(statistics(state)));
            events
        });
    }

    fn set_buddies(&self, entries: Vec<ListEntryInfo>) {
        let buddies: Vec<Buddy> = entries.into_iter().map(buddy_of).collect();
        self.apply(|state| {
            state.buddies = Some(buddies.clone());
            vec![Event::Buddies(buddies)]
        });
    }

    fn set_wishes(&self, wishes: Vec<v1::WishInfo>) {
        let wishes: Vec<Wish> = wishes
            .into_iter()
            .map(|w| Wish {
                query: w.query,
                enabled: w.enabled,
                added_at: w.added_at,
                last_searched: w.last_searched,
            })
            .collect();
        self.apply(|state| {
            state.wishlist = Some(wishes.clone());
            vec![Event::Wishlist(wishes)]
        });
    }

    fn set_interests(&self, own: v1::InterestsInfo) {
        let interests = Interests {
            likes: own.likes,
            dislikes: own.dislikes,
        };
        self.apply(|state| {
            state.interests = Some(interests.clone());
            vec![Event::Interests(interests)]
        });
    }

    async fn refresh_statistics(&self) {
        if let Ok(shares) = self.client.shares().await {
            self.apply(|state| {
                state.shared = (u64::from(shares.files), u64::from(shares.directories));
                vec![Event::Statistics(statistics(state))]
            });
        }
    }

    async fn refresh_lists(&self) {
        if let Some(lists) = self.lists().await {
            self.apply(|state| {
                state.lists = Some(lists.clone());
                vec![Event::Lists(lists)]
            });
        }
    }

    async fn refresh_buddies(&self) {
        match self.client.list(ListKind::Buddies).await {
            Ok(entries) => self.set_buddies(entries),
            Err(error) => self.failed("Could not read the buddies", &error),
        }
    }

    async fn refresh_wishes(&self) {
        match self.client.wishlist().await {
            Ok(wishes) => self.set_wishes(wishes),
            Err(error) => self.failed("Could not read the wishlist", &error),
        }
    }

    /// Asks where a user stands and passes it on.
    async fn watch(&self, user: &str) {
        if let Ok(status) = self.client.user_status(user).await {
            self.send_all(&[
                Event::Presence {
                    user: user.to_owned(),
                    presence: presence_of(status.presence),
                    privileged: status.privileged,
                },
                Event::UserStats {
                    user: user.to_owned(),
                    speed: status.average_speed.unwrap_or(0),
                    files: status.files.unwrap_or(0),
                    folders: status.directories.unwrap_or(0),
                },
            ]);
        }
    }

    async fn list_change(&self, kind: ListKind, user: String, add: bool) {
        let result = if add {
            self.client
                .add_to_list(
                    kind,
                    &AddListEntry {
                        value: user.clone(),
                        reason: None,
                    },
                )
                .await
                .map(drop)
        } else {
            self.client.remove_from_list(kind, &user).await
        };
        if let Err(error) = result {
            self.failed("The list was not changed", &error);
        }
        match kind {
            ListKind::Buddies => {
                self.refresh_buddies().await;
                if add {
                    self.watch(&user).await;
                }
            }
            ListKind::Bans | ListKind::Ignores => self.refresh_lists().await,
        }
    }

    async fn run(self: &Arc<Self>, command: Command) {
        match command {
            Command::Connect => {
                if matches!(self.state_conn(), Conn::Connecting | Conn::Online { .. }) {
                    return;
                }
                self.set_conn(Conn::Connecting);
                match self.client.connect().await {
                    Ok(session) => self.session(&session),
                    Err(error) => {
                        let reason = match &error {
                            ApiError::Status { message, .. } => message.clone(),
                            other => other.to_string(),
                        };
                        self.log(Level::Error, format!("connect failed: {reason}"));
                        self.set_conn(Conn::Failed { reason });
                    }
                }
            }
            Command::Disconnect => match self.client.disconnect().await {
                Ok(()) => self.set_conn(Conn::Offline),
                Err(error) => self.failed("Could not disconnect", &error),
            },
            Command::SignOut => {
                // Signed out either way: the window forgets the token even when orfd is gone.
                if let Err(error) = self.client.logout().await {
                    self.log(Level::Warn, format!("orfd did not end the login: {error}"));
                }
                self.sign_out();
            }
            Command::Search { query } => self.search(query).await,
            Command::StopSearch { id } => {
                let daemon_id = lock(&self.state)
                    .searches
                    .ids
                    .iter()
                    .find_map(|(daemon, ui)| (*ui == id).then(|| daemon.clone()));
                if let Some(daemon_id) = daemon_id
                    && let Err(error) = self.client.cancel_search(&daemon_id).await
                {
                    self.failed("Could not stop the search", &error);
                }
            }
            Command::Download { user, path, size } => {
                let request = EnqueueRequest {
                    user,
                    files: vec![EnqueueFile {
                        path,
                        size: (size > 0).then_some(size),
                    }],
                };
                match self.client.enqueue(&request).await {
                    Ok(result) => {
                        self.upsert(&result.enqueued);
                        for failure in result.failed {
                            self.notice(
                                NoticeKind::Error,
                                "Could not queue a download",
                                format!("{}: {}", file_name(&failure.path), failure.message),
                            );
                        }
                    }
                    Err(error) => self.failed("Could not queue a download", &error),
                }
            }
            Command::Play { files } => self.play(files).await,
            Command::StreamOpen { id, player } => {
                let row = lock(&self.state)
                    .streams
                    .iter()
                    .find(|row| row.info.id == id)
                    .cloned();
                if let Some(row) = row {
                    self.hand_off(&row, player).await;
                }
            }
            Command::StreamCancel { id } => {
                match self.client.cancel_stream(&id).await {
                    Ok(()) => {}
                    Err(error) => self.failed("Could not discard the stream", &error),
                }
                self.refresh_streams().await;
            }
            Command::StreamKeep { id } => {
                match self.client.keep_stream(&id).await {
                    Ok(info) => self.upsert(&[info]),
                    Err(error) => self.failed("Could not keep the stream", &error),
                }
                self.refresh_streams().await;
            }
            Command::Retry { keys } => self.act_on(TransferAction::Retry, &keys).await,
            Command::Pause { keys } => self.act_on(TransferAction::Pause, &keys).await,
            Command::Resume { keys } => self.act_on(TransferAction::Resume, &keys).await,
            Command::Cancel { keys } => self.act_on(TransferAction::Cancel, &keys).await,
            Command::Remove { keys } => self.act_on(TransferAction::Remove, &keys).await,
            Command::ClearFinished { dir, which } => {
                let direction = match dir {
                    Dir::Down => Direction::Download,
                    Dir::Up => Direction::Upload,
                };
                let which = match which {
                    Clear::Finished => v1::Cleared::Succeeded,
                    Clear::Failed => v1::Cleared::Failed,
                };
                if let Err(error) = self.client.clear_transfers(direction, which).await {
                    self.failed("Could not clear the list", &error);
                }
                self.refresh_transfers().await;
            }
            Command::PauseUploads { paused } => {
                match self.client.set_uploads_paused(paused).await {
                    Ok(queue) => self.apply(|state| {
                        state.uploads_paused = queue.paused;
                        vec![Event::UploadsPaused(queue.paused)]
                    }),
                    Err(error) => self.failed("Could not change the upload queue", &error),
                }
            }
            Command::Browse { user } => {
                let result = self.client.browse(&user).await.map_err(|e| message_of(&e));
                self.send_all(&[Event::Browse { user, result }]);
            }
            Command::UserProfile { user } => {
                let (info, status) = futures::join!(
                    self.client.user_profile(&user),
                    self.client.user_status(&user)
                );
                let result = info.map_err(|e| message_of(&e)).map(|info| {
                    let status = status.ok();
                    Profile {
                        user: user.clone(),
                        description: info.description,
                        picture: None,
                        uploads_total: status
                            .as_ref()
                            .and_then(|s| s.uploads)
                            .map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX)),
                        queue_size: info.queue_length,
                        free_slots: info.free_slot,
                        upload_allowed: true,
                        average_speed: status.as_ref().and_then(|s| s.average_speed).unwrap_or(0),
                        files: status.as_ref().and_then(|s| s.files).unwrap_or(0),
                        folders: status.as_ref().and_then(|s| s.directories).unwrap_or(0),
                        likes: Vec::new(),
                        dislikes: Vec::new(),
                        presence: status
                            .as_ref()
                            .map_or(Presence::Offline, |s| presence_of(s.presence)),
                        privileged: status.as_ref().is_some_and(|s| s.privileged),
                    }
                });
                self.send_all(&[Event::Profile { user, result }]);
            }
            Command::SendPrivate { user, text } => {
                match self.client.send_message(&user, &text).await {
                    Ok(message) => self.private(&message),
                    Err(error) => self.failed("Message not sent", &error),
                }
            }
            Command::JoinRoom { room } => match self.client.join_room(&room).await {
                Ok(joined) => {
                    let name = joined.name.clone();
                    self.joined(joined);
                    self.load_room(&name).await;
                }
                Err(error) => self.failed("Could not join the room", &error),
            },
            Command::LeaveRoom { room } => match self.client.leave_room(&room).await {
                Ok(()) => self.left(&room),
                Err(error) => self.failed("Could not leave the room", &error),
            },
            Command::Say { room, text } => {
                if let Err(error) = self.client.say_in_room(&room, &text).await {
                    self.failed("Message not sent", &error);
                }
            }
            Command::SayNowPlaying { target } => self.say_now_playing(target).await,
            Command::PreviewNowPlaying { settings } => {
                let tree = serde_json::to_value(&settings).unwrap_or(Value::Null);
                match self.client.preview_now_playing(Some(&tree)).await {
                    Ok(playing) => self.send_all(&[Event::NowPlayingPreview(Ok(playing.text))]),
                    Err(error) => self.answer_failed(&error, Event::NowPlayingPreview),
                }
            }
            Command::RefreshDeliveries => self.refresh_deliveries().await,
            Command::TestWebhook { webhook } => {
                match self.client.test_webhook(&webhook).await {
                    Ok(delivery) => self.send_all(&[Event::WebhookTested(Ok(delivery))]),
                    Err(error) => self.answer_failed(&error, Event::WebhookTested),
                }
                self.refresh_deliveries().await;
            }
            Command::RefreshRooms => match self.client.available_rooms().await {
                Ok(rooms) => self.set_rooms(rooms),
                Err(error) => self.failed("Could not read the room list", &error),
            },
            Command::AddBuddy { user } => self.list_change(ListKind::Buddies, user, true).await,
            Command::RemoveBuddy { user } => {
                self.list_change(ListKind::Buddies, user, false).await;
            }
            Command::SetBuddyFlags {
                user,
                trusted,
                notify,
                prioritized,
            } => {
                let patch = BuddyPatch {
                    note: None,
                    trusted: Some(trusted),
                    notify: Some(notify),
                    prioritized: Some(prioritized),
                };
                if let Err(error) = self.client.patch_buddy(&user, &patch).await {
                    self.failed("Could not change the buddy", &error);
                }
                self.refresh_buddies().await;
            }
            Command::Ban { user } => self.list_change(ListKind::Bans, user, true).await,
            Command::Unban { user } => self.list_change(ListKind::Bans, user, false).await,
            Command::Ignore { user } => self.list_change(ListKind::Ignores, user, true).await,
            Command::Unignore { user } => self.list_change(ListKind::Ignores, user, false).await,
            Command::WatchUser { user } => self.watch(&user).await,
            Command::AddInterest { item, like } => {
                match self.client.add_interest(&item, like).await {
                    Ok(own) => self.set_interests(own),
                    Err(error) => self.failed("Could not add the interest", &error),
                }
            }
            Command::RemoveInterest { item, like } => {
                match self.client.remove_interest(&item, like).await {
                    Ok(own) => self.set_interests(own),
                    Err(error) => self.failed("Could not remove the interest", &error),
                }
            }
            Command::RefreshRecommendations => {
                let result = self
                    .client
                    .recommendations()
                    .await
                    .map(|r| Recommendations {
                        recommended: scored(r.recommended),
                        unrecommended: scored(r.unrecommended),
                        global: scored(r.global),
                        similar_users: r
                            .similar_users
                            .into_iter()
                            .map(|u| (u.user, u.weight))
                            .collect(),
                    })
                    .map_err(|e| message_of(&e));
                self.send_all(&[Event::Recommendations(result)]);
            }
            Command::ItemInsight { item } => {
                let result = self
                    .client
                    .item_related(&item)
                    .await
                    .map(|r| ItemInsight {
                        recommendations: scored(r.recommendations),
                        users: r.users,
                    })
                    .map_err(|e| message_of(&e));
                self.send_all(&[Event::ItemInsight { item, result }]);
            }
            Command::AddWish { query } => {
                if let Err(error) = self.client.add_wish(&query).await {
                    self.failed("Could not add the wish", &error);
                }
                self.refresh_wishes().await;
            }
            Command::RemoveWish { query } => {
                if let Err(error) = self.client.remove_wish(&query).await {
                    self.failed("Could not remove the wish", &error);
                }
                self.refresh_wishes().await;
            }
            Command::SetWishEnabled { query, enabled } => {
                if let Err(error) = self.client.set_wish_enabled(&query, enabled).await {
                    self.failed("Could not change the wish", &error);
                }
                self.refresh_wishes().await;
            }
            Command::SetScale { percent } => self.set_scale(percent).await,
            Command::SaveSettings { settings, connect } => {
                if self.save(*settings).await && connect {
                    Box::pin(self.run(Command::Connect)).await;
                }
            }
            Command::CheckPort => match self.client.check_port().await {
                Ok(check) => {
                    let report = PortReport {
                        ok: check.ok,
                        via: check.via,
                        external: check.external,
                        advice: check.advice,
                    };
                    self.apply(|state| {
                        state.port = Some(report.clone());
                        vec![Event::Port(report)]
                    });
                }
                Err(error) => self.failed("Could not check the port", &error),
            },
            Command::Import(_) => self.notice(
                NoticeKind::Info,
                "Import runs where orfd runs",
                "Bring the settings of another client in with `orf import` on that machine.",
            ),
            Command::Rescan => match self.client.rescan_shares().await {
                Ok(()) => {
                    self.notice(NoticeKind::Scan, "Shares scanned", "");
                    self.refresh_statistics().await;
                }
                Err(error) => self.failed("Scan failed", &error),
            },
            Command::RefreshStatistics => self.refresh_statistics().await,
            Command::Resync => self.refresh_all().await,
            Command::RefreshScripts => self.refresh_scripts().await,
            Command::ReloadScripts => match self.client.reload_scripts().await {
                Ok(scripts) => self.set_scripts(scripts),
                Err(error) => self.failed("Could not reload the scripts", &error),
            },
            Command::SetScriptEnabled { name, enabled } => {
                match self.client.set_script_enabled(&name, enabled).await {
                    Ok(_) => self.refresh_scripts().await,
                    Err(error) => self.failed("Could not change the script", &error),
                }
            }
            Command::AddWant { kind, target } => match self.client.add_want(kind, &target).await {
                Ok(want) => {
                    self.notice(NoticeKind::Success, "Wanted", want.title.clone());
                    self.set_want(want);
                }
                Err(error) => self.failed("Could not add the want", &error),
            },
            Command::SetWantEnabled { id, enabled } => {
                match self.client.set_want_enabled(id, enabled).await {
                    Ok(want) => self.set_want(want),
                    Err(error) => self.failed("Could not change the want", &error),
                }
            }
            Command::RemoveWant { id } => match self.client.remove_want(id).await {
                Ok(()) => self.apply(|state| {
                    if let Some(wants) = state.wants.as_mut() {
                        wants.retain(|want| want.id != id);
                    }
                    vec![Event::WantRemoved(id)]
                }),
                Err(error) => self.failed("Could not remove the want", &error),
            },
            Command::RetryJob { id } => match self.client.retry_job(id).await {
                Ok(job) => self.set_job(job),
                Err(error) => self.failed("Could not retry the job", &error),
            },
            Command::RemoveJob { id } => match self.client.remove_job(id).await {
                Ok(()) => self.job_removed(id),
                Err(error) => self.failed("Could not remove the job", &error),
            },
            Command::CancelJob { id } => match self.client.cancel_job(id).await {
                Ok(job) => self.set_job(job),
                Err(error) => self.failed("Could not cancel the job", &error),
            },
            Command::SkipCandidate { id } => match self.client.skip_candidate(id).await {
                Ok(job) => self.set_job(job),
                Err(error) => self.failed("Could not skip the candidate", &error),
            },
            Command::LoadJob { id } => {
                let result = match self.client.job(id).await {
                    Ok(detail) => Ok(detail),
                    Err(ApiError::Status { status: 401, .. }) => {
                        self.sign_out();
                        return;
                    }
                    Err(error) => Err(message_of(&error)),
                };
                self.send_all(&[Event::JobDetail(result)]);
            }
            Command::SearchMusicBrainz { kind, query } => self.musicbrainz(kind, query).await,
        }
    }

    fn state_conn(&self) -> Conn {
        lock(&self.state).conn.clone()
    }

    async fn search(&self, query: String) {
        let id = {
            let mut state = lock(&self.state);
            let id = state.searches.next;
            state.searches.next += 1;
            state.searches.pending.push((id, query.clone()));
            state.counters.searches += 1;
            id
        };
        self.send_all(&[Event::SearchStarted {
            id,
            query: query.clone(),
        }]);
        let request = SearchRequest {
            query,
            timeout_secs: None,
            response_limit: None,
            file_limit: None,
            min_upload_speed: None,
            max_queue_length: None,
            min_file_count: None,
        };
        match self.client.start_search(&request).await {
            Ok(info) => self.apply(|state| {
                state.searches.pending.retain(|(pending, _)| *pending != id);
                state.searches.ids.entry(info.id).or_insert(id);
                Vec::new()
            }),
            Err(error) => {
                self.apply(|state| {
                    state.searches.pending.retain(|(pending, _)| *pending != id);
                    vec![Event::SearchFinished { id, responses: 0 }]
                });
                self.failed("The search did not start", &error);
            }
        }
    }

    /// Keeps the interface scale on the daemon (`[ui] scale`), which restarts nothing.
    async fn set_scale(&self, percent: Option<u16>) {
        let patch = json!({"ui": {"scale": percent}});
        match self.client.patch_settings(&patch).await {
            Ok(_) => self.apply(|state| {
                if let Some(settings) = state.settings.as_mut() {
                    settings.ui_scale = percent;
                }
                Vec::new()
            }),
            Err(error) => self.failed("Could not save the scale", &error),
        }
    }

    /// Says the track playing now where `target` says; the daemon reads it on its own host.
    async fn say_now_playing(&self, target: ChatTarget) {
        let wire = match &target {
            ChatTarget::Room(room) => v1::NowPlayingTarget::Room(room.clone()),
            ChatTarget::User(user) => v1::NowPlayingTarget::User(user.clone()),
        };
        match self.client.say_now_playing(&wire).await {
            Ok(v1::NowPlayingText { text: Some(_) }) => {
                // A room line comes back with the room's own messages; a private one is read
                // from the conversation.
                if let ChatTarget::User(user) = &target
                    && let Ok(messages) = self.client.messages(user).await
                {
                    for message in &messages {
                        self.private(message);
                    }
                }
            }
            Ok(v1::NowPlayingText { text: None }) => {
                self.notice(NoticeKind::Info, "Now playing", "Nothing is playing");
            }
            Err(error) => self.failed("Now playing", &error),
        }
    }

    /// Reports a failed call whose answer an event carries: a refused login ends the session,
    /// anything else is the answer's error.
    fn answer_failed<T>(&self, error: &ApiError, event: fn(Result<T, String>) -> Event) {
        if matches!(error, ApiError::Status { status: 401, .. }) {
            self.sign_out();
        } else {
            self.send_all(&[event(Err(message_of(error)))]);
        }
    }

    async fn refresh_deliveries(&self) {
        match self.client.webhook_deliveries().await {
            Ok(deliveries) => self.send_all(&[Event::Deliveries(deliveries)]),
            Err(error) => self.failed("Could not read the deliveries", &error),
        }
    }

    /// Writes the settings to the daemon; whether it took them.
    async fn save(&self, settings: Settings) -> bool {
        // The webhooks and scripts have their own call, and it checks them more strictly: first.
        let integrations_changed = lock(&self.state)
            .settings
            .as_ref()
            .is_some_and(|loaded| loaded.integrations != settings.integrations);
        if integrations_changed
            && let Err(error) = self.client.set_integrations(&settings.integrations).await
        {
            let message = message_of(&error);
            self.send_all(&[Event::SettingsSaved(Err(message))]);
            self.failed("Could not save the settings", &error);
            return false;
        }
        let patch = settings_patch(&settings);
        match self.client.patch_settings(&patch).await {
            Ok(_) => {
                let shown = Settings {
                    password: String::new(),
                    ..settings
                };
                self.apply(|state| {
                    state.settings = Some(shown.clone());
                    state.settings_saved_run = Some(state.started_at);
                    vec![
                        Event::Settings(Box::new(shown.clone())),
                        Event::SettingsSaved(Ok(())),
                    ]
                });
                if self.served.is_some() {
                    self.notice(
                        NoticeKind::Info,
                        "Saved",
                        "Restart orf to apply the changes.",
                    );
                } else {
                    self.notice(
                        NoticeKind::Info,
                        "Saved on orfd",
                        "Restart orfd to apply the changes.",
                    );
                }
                true
            }
            Err(error) => {
                let message = message_of(&error);
                self.send_all(&[Event::SettingsSaved(Err(message))]);
                self.failed("Could not save the settings", &error);
                false
            }
        }
    }
}

fn message_of(error: &ApiError) -> String {
    match error {
        ApiError::Status { message, .. } => message.clone(),
        other => other.to_string(),
    }
}

fn finished(transfer: &Transfer) -> Event {
    Event::Notice(Notice {
        kind: NoticeKind::Download,
        title: "Download finished".to_owned(),
        body: file_name(&transfer.path).to_owned(),
    })
}

/// Keeps a chat event for a subscriber that comes later.
fn remember(state: &mut State, event: Event) {
    if state.history.len() >= HISTORY {
        state.history.pop_front();
    }
    state.history.push_back(event);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(state: TransferState, queue: Option<u32>) -> TransferInfo {
        TransferInfo {
            id: 7,
            direction: Direction::Download,
            user: "bob".to_owned(),
            path: "@@x\\Album\\01 Song.flac".to_owned(),
            size: 1000,
            state,
            bytes_transferred: 250,
            average_speed: 0,
            queue_position: queue,
            local_path: None,
            requested_at: 0,
            started_at: None,
            ended_at: None,
        }
    }

    #[test]
    fn a_queued_download_knows_its_place_and_a_running_one_its_speed() {
        let queued = transfer_of(&info(TransferState::Queued, Some(3)));
        assert_eq!(queued.key, "d7");
        assert_eq!(queued.state, XferState::Queued { place: Some(3) });
        let running = transfer_of(&info(
            TransferState::Running {
                bytes: 400,
                total: 1000,
                speed: 90,
            },
            None,
        ));
        assert_eq!((running.bytes, running.speed), (400, 90));
        assert!(running.state.is_active());
        assert_eq!(id_of(&running.key), Some(7));
    }

    #[test]
    fn a_finished_download_is_whole_and_points_at_its_file() {
        let done = transfer_of(&info(
            TransferState::Completed {
                file: "/music/a.flac".to_owned(),
            },
            None,
        ));
        assert_eq!(done.state, XferState::Done);
        assert_eq!(done.bytes, done.size);
        assert_eq!(done.file.as_deref(), Some("/music/a.flac"));
    }

    #[test]
    fn an_upload_and_a_download_with_one_id_have_two_keys() {
        assert_ne!(key_of(Direction::Upload, 5), key_of(Direction::Download, 5));
    }

    #[test]
    fn the_form_round_trips_through_the_daemons_json() {
        let daemon = json!({
            "server": "server.slsknet.org:2242",
            "username": "me",
            "listen_port": 2234,
            "download_dir": "/music",
            "network": {"upnp": true, "nat_pmp": false},
            "downloads": {"speed_limit": 100, "filters": ["*.exe"]},
            "uploads": {"slots": 4, "buddies_no_limits": true},
            "shares": {"roots": [{"path": "/share", "name": "Mine", "level": "buddy"}]},
            "search": {"response_limit": 50, "file_limit": 500},
            "profile": {"description": "hi"},
            "rooms": {"auto_join": ["lounge"]}
        });
        let settings = settings_from_json(&daemon);
        assert_eq!(settings.username, "me");
        assert_eq!(settings.listen_port, 2234);
        assert!(settings.upnp && !settings.nat_pmp);
        assert_eq!(settings.shares[0].level, "buddy");
        assert_eq!(settings.auto_join, ["lounge"]);

        let patch = settings_patch(&settings);
        assert_eq!(patch["username"], "me");
        assert_eq!(patch["downloads"]["incomplete_dir"], Value::Null);
        assert_eq!(patch["shares"]["roots"][0]["name"], "Mine");
        assert!(patch.get("password").is_none());
        assert_eq!(
            settings.automation,
            crate::model::AutomationPrefs::default()
        );
        let mut with_password = settings;
        with_password.password = "secret".to_owned();
        assert_eq!(settings_patch(&with_password)["password"], "secret");
    }

    #[test]
    fn the_automation_section_round_trips_and_unset_folders_are_removed() {
        let daemon = json!({"automation": {
            "enabled": true,
            "library_dir": "/music",
            "on_conflict": "overwrite",
            "formats": ["flac"],
            "mpd": [{"address": "nas:6600", "music_dir": "/srv/music"}],
            "opensubsonic": [{"url": "https://nd.lan", "username": "me", "password": "pw"}]
        }});
        let settings = settings_from_json(&daemon);
        let automation = &settings.automation;
        assert!(automation.enabled);
        assert_eq!(automation.on_conflict, crate::model::OnConflict::Overwrite);
        assert_eq!(automation.mpd[0].password, None);
        assert_eq!(automation.opensubsonic[0].username, "me");
        // What the section lacks keeps its default.
        assert_eq!(
            automation.min_bitrate,
            crate::model::AutomationPrefs::default().min_bitrate
        );

        let patch = settings_patch(&settings);
        assert_eq!(patch["automation"]["library_dir"], "/music");
        assert_eq!(patch["automation"]["staging_dir"], Value::Null);
        assert_eq!(patch["automation"]["on_conflict"], "overwrite");
        // A target without a password sends none, rather than a `null` inside the array.
        assert!(patch["automation"]["mpd"][0].get("password").is_none());
    }

    #[test]
    fn helpers_and_now_playing_round_trip_and_keep_the_hidden_lastfm_key() {
        let daemon = json!({
            "helpers": {
                "anti_shout": {"enabled": true, "max_caps_percent": 40},
                "spam_filter": {"phrases": ["buy now"]},
                "leech_detector": {"enabled": true, "min_files": 5},
                "auto_browse": {"enabled": true, "users": ["bob"]},
                "now_playing_sender": {"enabled": true, "rooms": ["lounge"]}
            },
            "now_playing": {
                "source": "lastfm",
                "username": "me",
                "lastfm_api_key": "*****",
                "format": "$a - $t"
            }
        });
        let settings = settings_from_json(&daemon);
        assert!(settings.helpers.anti_shout.enabled);
        assert_eq!(settings.helpers.anti_shout.max_caps_percent, 40);
        // What the section lacks keeps its default.
        assert_eq!(
            settings.helpers.anti_shout.min_length,
            crate::model::AntiShoutPrefs::default().min_length
        );
        assert_eq!(settings.helpers.spam_filter.phrases, ["buy now"]);
        assert_eq!(settings.helpers.leech_detector.min_files, 5);
        assert_eq!(settings.helpers.auto_browse.users, ["bob"]);
        assert_eq!(settings.helpers.now_playing_sender.rooms, ["lounge"]);
        assert_eq!(
            settings.now_playing.source,
            crate::model::NowPlayingSource::Lastfm
        );
        assert_eq!(
            settings.now_playing.lastfm_api_key.as_deref(),
            Some("*****")
        );

        // The patch names the keys of orf.toml, and sends the placeholder back for the daemon
        // to replace with the key it keeps.
        let patch = settings_patch(&settings);
        assert_eq!(patch["helpers"]["leech_detector"]["min_files"], 5);
        assert_eq!(
            patch["helpers"]["now_playing_sender"]["rooms"],
            json!(["lounge"])
        );
        assert_eq!(patch["now_playing"]["source"], "lastfm");
        assert_eq!(patch["now_playing"]["lastfm_api_key"], "*****");
        assert_eq!(patch["now_playing"]["format"], "$a - $t");

        // A daemon without the sections gives the defaults.
        let bare = settings_from_json(&json!({}));
        assert_eq!(bare.helpers, crate::model::HelperPrefs::default());
        assert_eq!(bare.now_playing, crate::model::NowPlayingPrefs::default());
    }

    #[test]
    fn a_private_message_is_passed_on_once_whatever_its_conversation() {
        let mut delivered = Delivered::default();
        // Conversation A holds ids 10 and 12, B holds 11: reading A first loses nothing of B.
        assert!(delivered.first(10));
        assert!(delivered.first(12));
        assert!(delivered.first(11));
        // The same messages again, as after a reconnect.
        assert!(!delivered.first(10));
        assert!(!delivered.first(11));
        // One without an id cannot be told apart.
        assert!(delivered.first(0));
        assert!(delivered.first(0));
    }

    #[test]
    fn a_label_drops_the_scheme() {
        assert_eq!(label("http://127.0.0.1:5030/"), "127.0.0.1:5030");
        assert_eq!(label("https://nas.lan/orf"), "nas.lan/orf");
    }
}
