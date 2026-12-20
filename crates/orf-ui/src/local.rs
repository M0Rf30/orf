// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The backend that runs the engine inside the desktop process.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use orf_api::v1::{CandidateFile, JobDetail, JobStage, WantKind};
use orf_api::{SearchResponse, TransferState, TransferUpdate, UploadState, UploadUpdate};
use orf_automation::{Automation, convert};
use orf_core::settings::AutomationSettings;
use orf_core::store::{
    Direction, ListKind, MessageKind, MessageRecord, NewTransfer, PermissionLevel, TransferStates,
    UserEntry,
};
use orf_core::{
    Config, DownloadRequest, Engine, EngineEvent, Gateway, RoomEvent, Stream, StreamManager,
    StreamRequest, UserStatus, import, shares, store,
};
use orf_helpers::Helpers;
use orf_hooks::deliver::{self, Deliveries, HookHandle};
use orf_hooks::events::Bus;
use orf_hooks::integrations::{from_tree, into_hooks, to_tree, webhook};
use orf_hooks::{payload, time};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::runtime::Handle;
use tokio::sync::mpsc as tokio_mpsc;
use tokio::task::AbortHandle;

use crate::backend::Backend;
use crate::log::{LogHub, now_ms};
use crate::model::{
    AutomationPrefs, Buddy, ChatTarget, Clear, Command, Conn, DaemonWeb, Dir, Event, ImportSource,
    Interests, ItemInsight, Level, Lists, LogLine, Notice, NoticeKind, NowPlayingPrefs, Player,
    Presence, PrivateMessage, Profile, Recommendations, RoomChange, RoomEntry, Scored, Settings,
    ShareRoot, Statistics, StreamRow, Transfer, Wish, XferState,
};

const SEARCH_WINDOW: Duration = Duration::from_secs(25);
const BROWSE_TIMEOUT: Duration = Duration::from_secs(60);
const PROFILE_TIMEOUT: Duration = Duration::from_secs(15);
/// How many of the latest automation jobs the Automation screen lists.
const JOBS_SHOWN: u32 = 200;

/// The engine in this process, with the state the UI needs about it.
#[derive(Clone)]
pub struct LocalBackend {
    inner: Arc<Inner>,
}

/// How the task of a download is told to stop.
enum Stop {
    /// Stop, and delete the partial file.
    Cancel,
    /// Stop, and keep the partial file.
    Pause,
}

/// What the writer task puts in the store, in the order it was asked for.
enum Persist {
    Save(Transfer),
    Remove(Vec<i64>),
}

/// How often the progress of a running transfer reaches the store.
const PROGRESS_SAVE: Duration = Duration::from_secs(2);

struct Inner {
    handle: Handle,
    /// The transfers the store keeps, written one after the other.
    writer: tokio_mpsc::UnboundedSender<Persist>,
    config_path: Option<PathBuf>,
    log: LogHub,
    started: Instant,
    engine: Mutex<Arc<Engine>>,
    subscribers: Mutex<Vec<UnboundedSender<Event>>>,
    state: Mutex<State>,
    /// The running automation; replaced with the engine.
    automation: Mutex<Option<Automation>>,
    /// The user's scripts. They outlive the engine: each new one is pointed at.
    scripts: orf_script::Scripts,
    /// The events to record and hand to the hooks, in the order they happened.
    raised: tokio_mpsc::UnboundedSender<(&'static str, serde_json::Value)>,
    /// Records the events; made once the store is open, and kept when the engine is replaced
    /// (the store is the same file).
    bus: Mutex<Option<Arc<Bus>>>,
    /// The task that delivers the events to the webhooks and scripts of `[daemon.integration]`.
    hooks: Mutex<Option<HookHandle>>,
    /// The last delivery of each webhook.
    deliveries: Arc<Deliveries>,
    /// Which directories were reported complete.
    directories: payload::DirectoryTracker,
    /// Which wants and job stages automation events were raised for.
    announced: Mutex<Announced>,
    /// The built-in helpers running beside the engine; replaced with it.
    helpers: Mutex<Option<Helpers>>,
}

/// Which wants were announced and where each job stood, so a repeated report is not raised as
/// an event again.
#[derive(Default)]
struct Announced {
    wants: std::collections::HashSet<i64>,
    stages: HashMap<i64, JobStage>,
}

/// A want is announced as added when it is younger than this.
const FRESH_SECS: i64 = 60;

/// The streaming side of the engine, made when the first stream is asked for.
struct Streaming {
    /// Tells this streaming side from the one that replaced it.
    id: u64,
    manager: StreamManager,
    gateway: Gateway,
}

#[derive(Default)]
struct State {
    streaming: Option<Streaming>,
    streamings_made: u64,
    stream_rows: Vec<StreamRow>,
    config: Config,
    conn: Conn,
    /// The user asked to disconnect: the engine's own report of it is not news.
    closing: bool,
    transfers: Vec<Transfer>,
    /// The tasks of the downloads that are running, by transfer key.
    control: HashMap<String, tokio_mpsc::UnboundedSender<Stop>>,
    /// The key an upload of (user, path) is listed under while it is not over.
    upload_keys: HashMap<(String, String), String>,
    /// When the progress of each running transfer was last written.
    saved: HashMap<String, Instant>,
    /// Whether the upload queue is held; it outlives the engine.
    uploads_paused: bool,
    next_key: u64,
    searches: HashMap<u32, AbortHandle>,
    counters: Statistics,
    /// Where the downloads that name their own folder (automation's) land, by transfer key.
    dirs: HashMap<String, PathBuf>,
    /// Counts the automations started, so a start that was overtaken by a newer one stops.
    automation_runs: u64,
    /// Counts the helpers started, so a start that was overtaken by a newer one stops.
    helper_runs: u64,
    /// The rooms the engine is in.
    joined_rooms: Vec<String>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl LocalBackend {
    /// Starts the backend over `config` (read from `config_path`, where preferences are saved
    /// back). Must run on a thread that may enter the runtime `handle` belongs to.
    #[must_use]
    pub fn start(
        config: Config,
        config_path: Option<PathBuf>,
        log: LogHub,
        handle: Handle,
    ) -> Self {
        let engine = Arc::new(Engine::new(config.clone()));
        let (writer, writes) = tokio_mpsc::unbounded_channel();
        let scripts_dir = config.scripts.dir(
            config_path
                .as_deref()
                .and_then(Path::parent)
                .unwrap_or_else(|| Path::new(".")),
        );
        let scripts_settings = config.scripts.clone();
        let (raised, raises) = tokio_mpsc::unbounded_channel();
        let inner = Arc::new_cyclic(|this| Inner {
            handle: handle.clone(),
            writer,
            config_path,
            log,
            started: Instant::now(),
            engine: Mutex::new(engine.clone()),
            subscribers: Mutex::new(Vec::new()),
            state: Mutex::new(State {
                config,
                ..State::default()
            }),
            automation: Mutex::new(None),
            scripts: orf_script::Scripts::new(
                Arc::new(LocalScriptHost(this.clone())),
                &scripts_settings,
                scripts_dir,
            ),
            raised,
            bus: Mutex::new(None),
            hooks: Mutex::new(None),
            deliveries: Arc::new(Deliveries::new()),
            directories: payload::DirectoryTracker::default(),
            announced: Mutex::new(Announced::default()),
            helpers: Mutex::new(None),
        });
        inner.spawn_pump(engine.clone());
        {
            // Pointed at the engine now, so that a replacement right after cannot be overtaken
            // by the load of the scripts.
            let _runtime = handle.enter();
            inner.scripts.attach(engine.subscribe());
        }
        let task = inner.clone();
        inner.handle.spawn(async move {
            let scripts = task.scripts.reload().await;
            task.emit(Event::Scripts(Ok(scripts)));
        });
        // One pump for every subscriber: each line goes out once, however many windows listen.
        let (_, mut live) = inner.log.subscribe();
        let pump = inner.clone();
        inner.handle.spawn(async move {
            use futures::StreamExt as _;
            while let Some(line) = live.next().await {
                pump.emit(Event::Log(line));
            }
        });
        let task = inner.clone();
        inner
            .handle
            .spawn(async move { task.write_transfers(writes).await });
        // Events raised before the store is open wait for it.
        let task = inner.clone();
        inner
            .handle
            .spawn(async move { task.run_hooks(raises).await });
        // Automation follows the transfers of the store: it starts once they are listed, or its
        // first cancellations would find nothing to cancel.
        let task = inner.clone();
        inner.handle.spawn(async move {
            task.load_transfers().await;
            task.start_automation().await;
            task.start_helpers().await;
        });
        Self { inner }
    }
}

impl Backend for LocalBackend {
    fn subscribe(&self) -> UnboundedReceiver<Event> {
        let (tx, rx) = unbounded();
        self.inner.snapshot(&tx);
        let (kept, _) = self.inner.log.subscribe();
        for line in kept.into_iter().rev().take(2000).rev() {
            let _ = tx.unbounded_send(Event::Log(line));
        }
        lock(&self.inner.subscribers).push(tx);
        rx
    }

    fn send(&self, command: Command) {
        let inner = self.inner.clone();
        self.inner
            .handle
            .spawn(async move { inner.run(command).await });
    }

    fn kind(&self) -> &'static str {
        "local"
    }
}

/// The row of the store a transfer key names: `d` or `u` and the id. A transfer that could not
/// be stored has a key of another shape and lives only as long as the window.
fn row_id(key: &str) -> Option<i64> {
    key.strip_prefix(['d', 'u'])?.parse().ok()
}

/// The state of `transfer` as the engine and the store word it.
fn api_state(transfer: &Transfer) -> TransferState {
    match &transfer.state {
        XferState::Requested | XferState::Queued { .. } => TransferState::Queued,
        XferState::Running => TransferState::Running {
            bytes: transfer.bytes,
            total: transfer.size,
            speed: transfer.speed,
        },
        XferState::Paused => TransferState::Paused {
            bytes: transfer.bytes,
            total: transfer.size,
        },
        XferState::Done => TransferState::Completed {
            file: transfer.file.clone().unwrap_or_default(),
        },
        XferState::Failed { reason } => TransferState::Failed {
            reason: Some(reason.clone()),
        },
        XferState::Cancelled => TransferState::Cancelled,
        XferState::TimedOut => TransferState::TimedOut,
    }
}

/// The last folder of a peer-side path, made safe to create under the download directory.
fn album_dir(root: &Path, remote_path: &str) -> PathBuf {
    let mut parts: Vec<&str> = remote_path
        .split(['\\', '/'])
        .filter(|p| !p.is_empty())
        .collect();
    parts.pop();
    let folder: String = parts
        .last()
        .map(|part| {
            part.chars()
                .map(|c| {
                    if c.is_control() || matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                        '_'
                    } else {
                        c
                    }
                })
                .collect::<String>()
                .trim_matches(['.', ' '])
                .to_owned()
        })
        .unwrap_or_default();
    if folder.is_empty() {
        root.to_owned()
    } else {
        root.join(folder)
    }
}

fn presence(status: UserStatus) -> Presence {
    match status {
        UserStatus::Offline => Presence::Offline,
        UserStatus::Away => Presence::Away,
        UserStatus::Online => Presence::Online,
    }
}

fn scored(items: Vec<orf_core::Recommendation>) -> Vec<Scored> {
    items
        .into_iter()
        .map(|r| Scored {
            item: r.item,
            score: r.rating,
        })
        .collect()
}

fn xfer_state(state: &TransferState) -> (XferState, Option<(u64, u64, u64)>, Option<String>) {
    match state {
        TransferState::Queued | TransferState::Unknown => {
            (XferState::Queued { place: None }, None, None)
        }
        TransferState::Running {
            bytes,
            total,
            speed,
        } => (XferState::Running, Some((*bytes, *total, *speed)), None),
        TransferState::Paused { bytes, total } => {
            (XferState::Paused, Some((*bytes, *total, 0)), None)
        }
        TransferState::Completed { file } => (XferState::Done, None, Some(file.clone())),
        TransferState::Failed { reason } => (
            XferState::Failed {
                reason: reason
                    .clone()
                    .unwrap_or_else(|| "the peer gave no reason".to_owned()),
            },
            None,
            None,
        ),
        TransferState::Cancelled => (XferState::Cancelled, None, None),
        TransferState::TimedOut => (XferState::TimedOut, None, None),
    }
}

impl Inner {
    fn engine(&self) -> Arc<Engine> {
        lock(&self.engine).clone()
    }

    fn emit(&self, event: Event) {
        lock(&self.subscribers).retain(|tx| tx.unbounded_send(event.clone()).is_ok());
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
        self.emit(Event::Notice(Notice {
            kind,
            title: title.into(),
            body: body.into(),
        }));
    }

    /// Records an event and hands it to the webhooks and scripts, in the order raised.
    fn raise(&self, kind: &'static str, fields: serde_json::Value) {
        // The task that records them lives as long as the backend.
        let _ = self.raised.send((kind, fields));
    }

    /// Our own user name, empty before one is configured.
    fn own_name(&self) -> String {
        lock(&self.state)
            .config
            .username
            .clone()
            .unwrap_or_default()
    }

    /// Raises the events a finished transfer is owed, from what the store holds of it.
    fn report_complete(&self, store: &store::Store, id: i64) {
        let Ok(Some(record)) = store.transfer(id) else {
            return;
        };
        if !record.state.is_succeeded() {
            return;
        }
        let (kind, fields) = payload::file_complete(&record);
        self.raise(kind, fields);
        if record.direction != Direction::Download {
            return;
        }
        let rows = store
            .transfers(Direction::Download, None)
            .unwrap_or_default();
        if let Some(remote) = self.directories.completed(&record, &rows) {
            let local = record
                .local_path
                .as_deref()
                .and_then(|file| Path::new(file).parent())
                .map(|dir| dir.to_string_lossy().into_owned())
                .unwrap_or_default();
            self.raise(
                "DownloadDirectoryComplete",
                payload::directory_complete(&local, &remote, &record.username),
            );
        }
    }

    /// Raises the events a change of automation is owed: a want that was just added, and a job
    /// that moved to another stage.
    fn raise_automation(&self, event: &orf_automation::Event) {
        use orf_automation::Event as Change;
        let mut announced = lock(&self.announced);
        match event {
            Change::Want(want) => {
                let fresh = time::now_secs() - want.added_at <= FRESH_SECS;
                if fresh && announced.wants.insert(want.id) {
                    self.raise("WantAdded", payload::want_fields(want));
                }
            }
            Change::WantRemoved(id) => {
                announced.wants.remove(id);
            }
            Change::JobRemoved(id) => {
                announced.stages.remove(id);
            }
            Change::Job { job, .. } => {
                if announced.stages.insert(job.id, job.stage) == Some(job.stage) {
                    return;
                }
                if job.stage.is_final() {
                    announced.stages.remove(&job.id);
                }
                drop(announced);
                let fields = payload::job_fields(job);
                self.raise("AutomationJobUpdated", fields.clone());
                let kind = match job.stage {
                    JobStage::Done => Some(("AutomationJobCompleted", true)),
                    JobStage::Failed => Some(("AutomationJobFailed", true)),
                    JobStage::Cancelled => Some(("AutomationJobCancelled", false)),
                    _ => None,
                };
                if let Some((name, to_scripts)) = kind {
                    if to_scripts {
                        let script_kind = if job.stage == JobStage::Done {
                            orf_script::EventKind::AutomationJobCompleted
                        } else {
                            orf_script::EventKind::AutomationJobFailed
                        };
                        self.scripts
                            .dispatch(orf_script::Event::new(script_kind, fields.clone()));
                    }
                    self.raise(name, fields);
                }
            }
            Change::Candidates { .. } => {}
        }
    }

    /// Opens the event bus on the store, starts delivering to the hooks, and records what is
    /// raised until the backend ends.
    async fn run_hooks(
        self: Arc<Self>,
        mut raises: tokio_mpsc::UnboundedReceiver<(&'static str, serde_json::Value)>,
    ) {
        let store = match self.engine().store().await {
            Ok(store) => store,
            Err(error) => {
                self.log(Level::Error, format!("events are not recorded: {error}"));
                return;
            }
        };
        let bus = Arc::new(Bus::new(store));
        *lock(&self.bus) = Some(bus.clone());
        self.restart_hooks();
        while let Some((kind, fields)) = raises.recv().await {
            bus.raise(kind, fields).await;
        }
    }

    /// Delivers the events to the webhooks and scripts the settings now hold, in place of the
    /// ones that were delivered to. Nothing happens before the bus is open: opening it starts
    /// them.
    fn restart_hooks(&self) {
        let mut hooks = lock(&self.hooks);
        if let Some(old) = hooks.take() {
            old.stop();
        }
        let Some(bus) = lock(&self.bus).clone() else {
            return;
        };
        let integrations = integrations_of(&lock(&self.state).config);
        let (webhooks, scripts) = match into_hooks(&integrations) {
            Ok(hooks) => hooks,
            Err(error) => {
                self.log(
                    Level::Error,
                    format!("the webhooks and scripts are not run: {error}"),
                );
                return;
            }
        };
        let _runtime = self.handle.enter();
        *hooks = Some(deliver::spawn(
            &bus,
            webhooks,
            scripts,
            self.deliveries.clone(),
        ));
    }

    /// Starts the helpers on the engine in place and the settings now in force.
    async fn start_helpers(self: &Arc<Self>) {
        let (run, helpers, now_playing, rooms) = {
            let mut state = lock(&self.state);
            state.helper_runs += 1;
            (
                state.helper_runs,
                state.config.helpers.clone(),
                state.config.now_playing.clone(),
                state.joined_rooms.clone(),
            )
        };
        let engine = self.engine();
        let store = match engine.store().await {
            Ok(store) => store,
            Err(error) => {
                self.log(
                    Level::Error,
                    format!("the helpers could not start: {error}"),
                );
                return;
            }
        };
        let started = Helpers::start(&engine, store, &helpers, &now_playing, &rooms);
        let mut running = lock(&self.helpers);
        if lock(&self.state).helper_runs != run {
            // A newer start took over while this one opened the store.
            return;
        }
        *running = Some(started);
    }

    /// Sends a private message; the window shows it as ours.
    fn send_private(&self, user: String, text: String) {
        match self.engine().send_private_message(&user, &text) {
            Ok(()) => self.emit(Event::PrivateMessage(PrivateMessage {
                user,
                text,
                at: now_ms() / 1000,
                mine: true,
            })),
            Err(error) => self.notice(NoticeKind::Error, "Message not sent", error.to_string()),
        }
    }

    /// Says the track playing now where `target` says, as typing it would.
    async fn say_now_playing(&self, target: ChatTarget) {
        let settings = lock(&self.state).config.now_playing.clone();
        match orf_helpers::now_playing::text(&settings).await {
            Ok(Some(text)) => match target {
                ChatTarget::Room(room) => self.report(self.engine().say_in_room(&room, &text)),
                ChatTarget::User(user) => self.send_private(user, text),
            },
            Ok(None) => self.notice(NoticeKind::Info, "Now playing", "Nothing is playing"),
            Err(error) => self.notice(NoticeKind::Error, "Now playing", error.to_string()),
        }
    }

    /// Reads the track playing now with `prefs`, which need not be saved.
    async fn preview_now_playing(&self, prefs: &NowPlayingPrefs) {
        let result = match convert(prefs) {
            Ok(settings) => orf_helpers::now_playing::text(&settings)
                .await
                .map_err(|error| error.to_string()),
            Err(error) => Err(error),
        };
        self.emit(Event::NowPlayingPreview(result));
    }

    /// Calls a webhook once with a test event.
    async fn test_webhook(&self, config: &orf_api::v1::WebhookConfig) {
        // As orfd does: the result is the webhook's last delivery only if it is one that runs.
        let runs = integrations_of(&lock(&self.state).config)
            .webhooks
            .iter()
            .any(|saved| saved.name == config.name);
        let result = match webhook(config) {
            Ok(hook) => Ok(deliver::test_webhook(&hook, runs.then_some(&*self.deliveries)).await),
            Err(error) => Err(error.to_string()),
        };
        self.emit(Event::WebhookTested(result));
        self.emit(Event::Deliveries(self.deliveries.all()));
    }

    fn set_conn(&self, conn: Conn) {
        lock(&self.state).conn = conn.clone();
        self.emit(Event::Conn(conn));
    }

    /// Sends the present state to a new subscriber.
    fn snapshot(&self, tx: &UnboundedSender<Event>) {
        let (conn, settings, transfers, stats, paused) = {
            let state = lock(&self.state);
            (
                state.conn.clone(),
                settings_of(&state.config),
                state.transfers.clone(),
                self.statistics(&state),
                state.uploads_paused,
            )
        };
        let _ = tx.unbounded_send(Event::Conn(conn));
        let _ = tx.unbounded_send(Event::Settings(Box::new(settings)));
        let _ = tx.unbounded_send(Event::Scripts(Ok(self.scripts.list())));
        let _ = tx.unbounded_send(Event::Transfers(transfers));
        let _ = tx.unbounded_send(Event::UploadsPaused(paused));
        let _ = tx.unbounded_send(Event::Streams(lock(&self.state).stream_rows.clone()));
        let _ = tx.unbounded_send(Event::Statistics(stats));
        let inner = self.engine();
        let sink = tx.clone();
        self.handle.spawn(async move {
            if let Ok(store) = inner.store().await {
                let _ = sink.unbounded_send(Event::Buddies(buddies(&store)));
                let _ = sink.unbounded_send(Event::Lists(lists(&store)));
                let _ = sink.unbounded_send(Event::Wishlist(wishlist(&store)));
                for event in automation_snapshot(&store) {
                    let _ = sink.unbounded_send(event);
                }
            }
        });
        if let Some(status) = self.automation().and_then(|a| a.status().ok()) {
            let _ = tx.unbounded_send(Event::AutomationStatus(status));
        }
    }

    fn statistics(&self, state: &State) -> Statistics {
        Statistics {
            uptime_secs: self.started.elapsed().as_secs(),
            ..state.counters.clone()
        }
    }

    fn spawn_pump(self: &Arc<Self>, engine: Arc<Engine>) {
        let inner = self.clone();
        let mut events = engine.subscribe();
        self.handle.spawn(async move {
            use tokio::sync::broadcast::error::RecvError;
            loop {
                match events.recv().await {
                    // In order, because a first sight of an upload waits for its row.
                    Ok(EngineEvent::Upload(update)) => inner.on_upload(&update).await,
                    Ok(event) => inner.on_engine_event(event),
                    Err(RecvError::Lagged(missed)) => {
                        inner.log(Level::Warn, format!("the interface missed {missed} events"));
                    }
                    Err(RecvError::Closed) => break,
                }
            }
        });
    }

    fn on_engine_event(self: &Arc<Self>, event: EngineEvent) {
        match event {
            EngineEvent::Connected { username } => {
                self.log(Level::Info, format!("logged in as {username}"));
                let server = lock(&self.state).config.server.clone();
                self.raise(
                    "SoulseekClientConnected",
                    payload::client_connected(&server, &username),
                );
                lock(&self.state).closing = false;
                self.set_conn(Conn::Online { user: username });
                let inner = self.clone();
                self.handle.spawn(async move { inner.after_login().await });
            }
            EngineEvent::Disconnected { reason } => {
                self.raise(
                    "SoulseekClientDisconnected",
                    payload::client_disconnected(&reason),
                );
                if lock(&self.state).closing {
                    return;
                }
                self.log(Level::Warn, format!("disconnected: {reason}"));
                self.set_conn(Conn::Failed { reason });
            }
            EngineEvent::Reconnecting { attempt, delay } => {
                self.set_conn(Conn::Reconnecting {
                    attempt,
                    secs: delay.as_secs(),
                });
            }
            // Searches and downloads started here are followed through their own streams.
            EngineEvent::SearchStarted { .. }
            | EngineEvent::SearchResponse { .. }
            | EngineEvent::SearchFinished { .. }
            | EngineEvent::Transfer(_) => {}
            // Followed by the pump, in order.
            EngineEvent::Upload(_) => {}
            EngineEvent::PrivateMessage {
                user,
                text,
                timestamp,
                new: _,
            } => {
                lock(&self.state).counters.messages_in += 1;
                let record = MessageRecord {
                    id: 0,
                    kind: MessageKind::Private,
                    peer: user.clone(),
                    room: None,
                    text: text.clone(),
                    incoming: true,
                    sent_at: i64::from(timestamp),
                    server_id: None,
                    read: false,
                };
                self.raise(
                    "PrivateMessageReceived",
                    payload::private_message_received(&record, &self.own_name()),
                );
                self.emit(Event::PrivateMessage(PrivateMessage {
                    user,
                    text,
                    at: i64::from(timestamp),
                    mine: false,
                }));
            }
            EngineEvent::Room(event) => self.on_room(event),
            EngineEvent::UserStatus {
                user,
                status,
                privileged,
            } => self.emit(Event::Presence {
                user,
                presence: presence(status),
                privileged,
            }),
            EngineEvent::UserStats {
                user,
                average_speed,
                files,
                folders,
            } => self.emit(Event::UserStats {
                user,
                speed: average_speed,
                files,
                folders,
            }),
        }
    }

    fn on_room(&self, event: RoomEvent) {
        let change = match event {
            RoomEvent::List(rooms) => RoomChange::List(
                rooms
                    .into_iter()
                    .map(|r| RoomEntry {
                        name: r.name,
                        users: r.user_count,
                    })
                    .collect(),
            ),
            RoomEvent::Joined { room, users } => {
                let mut state = lock(&self.state);
                if !state.joined_rooms.contains(&room) {
                    state.joined_rooms.push(room.clone());
                }
                drop(state);
                RoomChange::Joined { room, users }
            }
            RoomEvent::Left { room } => {
                lock(&self.state)
                    .joined_rooms
                    .retain(|joined| *joined != room);
                RoomChange::Left { room }
            }
            RoomEvent::Message {
                room,
                username,
                message,
            } => {
                let record = MessageRecord {
                    id: 0,
                    kind: MessageKind::Room,
                    peer: username.clone(),
                    room: Some(room.clone()),
                    text: message.clone(),
                    incoming: true,
                    sent_at: time::now_secs(),
                    server_id: None,
                    read: false,
                };
                self.raise(
                    "RoomMessageReceived",
                    payload::room_message_received(&record, &self.own_name()),
                );
                RoomChange::Message {
                    room,
                    user: username,
                    text: message,
                }
            }
            RoomEvent::UserJoined { room, username } => RoomChange::UserJoined {
                room,
                user: username,
            },
            RoomEvent::UserLeft { room, username } => RoomChange::UserLeft {
                room,
                user: username,
            },
            _ => return,
        };
        self.emit(Event::Room(change));
    }

    /// What follows a login: watch the buddies, ask for the rooms, join the usual ones.
    async fn after_login(self: &Arc<Self>) {
        let engine = self.engine();
        if let Ok(store) = engine.store().await {
            for buddy in buddies(&store) {
                let _ = engine.watch_user(&buddy.name);
            }
        }
        let _ = engine.request_room_list();
        for room in &engine.config().rooms.auto_join {
            let _ = engine.join_room(room);
        }
        if let Ok(own) = engine.own_interests() {
            self.emit(Event::Interests(Interests {
                likes: own.likes,
                dislikes: own.hates,
            }));
        }
        self.refresh_statistics().await;
        self.resume_queued();
    }

    /// Starts the downloads that were waiting or running when the window was closed, from the
    /// partial files they left. Paused ones stay paused.
    fn resume_queued(self: &Arc<Self>) {
        // Claimed in the same step they are chosen in, or the login and the store's answer,
        // which both come here, would each start the same download.
        let claimed: Vec<(Transfer, tokio_mpsc::UnboundedReceiver<Stop>)> = {
            let mut guard = lock(&self.state);
            let state = &mut *guard;
            if !state.conn.is_online() {
                return;
            }
            let mut claimed = Vec::new();
            for t in &state.transfers {
                if t.dir == Dir::Down
                    && matches!(t.state, XferState::Requested | XferState::Queued { .. })
                    && !state.control.contains_key(&t.key)
                {
                    let (stop_tx, stop_rx) = tokio_mpsc::unbounded_channel();
                    state.control.insert(t.key.clone(), stop_tx);
                    claimed.push((t.clone(), stop_rx));
                }
            }
            claimed
        };
        for (transfer, stop_rx) in claimed {
            self.run_download(transfer, stop_rx);
        }
    }

    /// Lists what the store kept of the last runs. The uploads that were waiting have no one
    /// waiting for them now.
    async fn load_transfers(self: &Arc<Self>) {
        let Ok(store) = self.engine().store().await else {
            return;
        };
        let at = now_ms() / 1000;
        let mut loaded = Vec::new();
        for direction in [Direction::Download, Direction::Upload] {
            let Ok(rows) = store.transfers(direction, None) else {
                continue;
            };
            for row in rows {
                let (mut state, progress, file) = xfer_state(&row.api_state());
                if !row.state.is_completed() && !row.state.is_paused() {
                    if direction == Direction::Upload {
                        let _ = store.set_transfer_state(
                            row.id,
                            TransferStates::COMPLETED | TransferStates::ERRORED,
                            Some("the app was closed"),
                            at,
                        );
                        state = XferState::Failed {
                            reason: "the app was closed".to_owned(),
                        };
                    } else {
                        state = XferState::Requested;
                    }
                }
                let done = state == XferState::Done;
                let (bytes, total, _) = progress.unwrap_or((0, row.size, 0));
                let key = format!(
                    "{}{}",
                    if direction == Direction::Download {
                        'd'
                    } else {
                        'u'
                    },
                    row.id
                );
                // A download that was given its folder (automation's) keeps it; the others get
                // their path only when they are over.
                if direction == Direction::Download
                    && !done
                    && let Some(dir) = row
                        .local_path
                        .as_deref()
                        .and_then(|p| Path::new(p).parent())
                {
                    lock(&self.state).dirs.insert(key.clone(), dir.to_owned());
                }
                loaded.push(Transfer {
                    key,
                    dir: if direction == Direction::Download {
                        Dir::Down
                    } else {
                        Dir::Up
                    },
                    user: row.username,
                    path: row.remote_path,
                    size: row.size.max(total),
                    bytes: if done {
                        row.size
                    } else {
                        bytes.max(row.bytes_transferred)
                    },
                    speed: 0,
                    state,
                    file: if done { file.or(row.local_path) } else { None },
                });
            }
        }
        if loaded.is_empty() {
            return;
        }
        let speeds = {
            let mut state = lock(&self.state);
            // What was listed before the store answered stays in front of the old rows.
            loaded.retain(|row| state.transfers.iter().all(|t| t.key != row.key));
            state.transfers.splice(0..0, loaded.clone());
            speeds(&state.transfers)
        };
        self.emit(Event::Transfers(loaded));
        self.emit(Event::Speeds {
            down: speeds.0,
            up: speeds.1,
        });
        self.resume_queued();
    }

    /// Puts what the transfers do into the store, in order.
    async fn write_transfers(self: &Arc<Self>, mut writes: tokio_mpsc::UnboundedReceiver<Persist>) {
        while let Some(write) = writes.recv().await {
            let Ok(store) = self.engine().store().await else {
                continue;
            };
            match write {
                Persist::Remove(ids) => {
                    for id in ids {
                        let _ = store.remove_transfer(id);
                    }
                }
                Persist::Save(transfer) => {
                    let Some(id) = row_id(&transfer.key) else {
                        continue;
                    };
                    let state = api_state(&transfer);
                    let reason = match &state {
                        TransferState::Failed { reason } => reason.clone(),
                        _ => None,
                    };
                    let place = match transfer.state {
                        XferState::Queued { place } => place,
                        _ => None,
                    };
                    let _ = store.set_transfer_state(
                        id,
                        TransferStates::from_api(&state),
                        reason.as_deref(),
                        now_ms() / 1000,
                    );
                    let _ = store.set_transfer_progress(id, transfer.bytes, transfer.speed, place);
                    if transfer.size > 0 {
                        let _ = store.set_transfer_size(id, transfer.size);
                    }
                    if let Some(file) = &transfer.file {
                        let _ = store.set_transfer_local_path(id, file);
                    }
                    if transfer.state == XferState::Done {
                        self.report_complete(&store, id);
                    }
                }
            }
        }
    }

    /// Asks the writer to store `transfer`; the progress of a running one only now and then.
    fn save(&self, transfer: &Transfer) {
        if row_id(&transfer.key).is_none() {
            return;
        }
        {
            let mut state = lock(&self.state);
            if transfer.state == XferState::Running {
                if state
                    .saved
                    .get(&transfer.key)
                    .is_some_and(|at| at.elapsed() < PROGRESS_SAVE)
                {
                    return;
                }
                state.saved.insert(transfer.key.clone(), Instant::now());
            } else {
                state.saved.remove(&transfer.key);
            }
        }
        let _ = self.writer.send(Persist::Save(transfer.clone()));
    }

    fn upsert(&self, transfer: Transfer) {
        let (speeds, changed) = {
            let mut state = lock(&self.state);
            match state.transfers.iter_mut().find(|t| t.key == transfer.key) {
                Some(slot) => *slot = transfer.clone(),
                None => state.transfers.push(transfer.clone()),
            }
            (speeds(&state.transfers), transfer)
        };
        self.save(&changed);
        self.emit(Event::Transfers(vec![changed]));
        self.emit(Event::Speeds {
            down: speeds.0,
            up: speeds.1,
        });
    }

    fn find(&self, key: &str) -> Option<Transfer> {
        lock(&self.state)
            .transfers
            .iter()
            .find(|t| t.key == key)
            .cloned()
    }

    /// The key an upload is listed under; a first sight makes its row in the store.
    async fn upload_key(&self, update: &UploadUpdate) -> String {
        let at = (update.user.clone(), update.path.clone());
        if let Some(key) = lock(&self.state).upload_keys.get(&at) {
            return key.clone();
        }
        let id = match self.engine().store().await {
            Ok(store) => {
                let mut new =
                    NewTransfer::new(Direction::Upload, &update.user, &update.path, update.size);
                new.state = TransferStates::QUEUED | TransferStates::LOCALLY;
                store.insert_transfer(&new).ok()
            }
            Err(_) => None,
        };
        let mut state = lock(&self.state);
        let key = match id {
            Some(id) => format!("u{id}"),
            None => {
                state.next_key += 1;
                format!("m{}", state.next_key)
            }
        };
        state.upload_keys.insert(at, key.clone());
        key
    }

    async fn on_upload(&self, update: &UploadUpdate) {
        let key = self.upload_key(update).await;
        let mut transfer = self.find(&key).unwrap_or(Transfer {
            key,
            dir: Dir::Up,
            user: update.user.clone(),
            path: update.path.clone(),
            size: update.size,
            bytes: 0,
            speed: 0,
            state: XferState::Requested,
            file: None,
        });
        transfer.size = update.size;
        transfer.speed = 0;
        match &update.state {
            UploadState::Queued { place } => {
                transfer.state = XferState::Queued {
                    place: Some(*place),
                }
            }
            UploadState::Running {
                bytes,
                total,
                speed,
            } => {
                transfer.state = XferState::Running;
                transfer.bytes = *bytes;
                transfer.size = *total;
                transfer.speed = *speed;
            }
            UploadState::Completed => {
                let mut state = lock(&self.state);
                state.counters.uploaded_bytes += update.size;
                state.counters.files_uploaded += 1;
                drop(state);
                transfer.state = XferState::Done;
                transfer.bytes = update.size;
            }
            UploadState::Cancelled => transfer.state = XferState::Cancelled,
            UploadState::Failed { reason } => {
                transfer.state = XferState::Failed {
                    reason: reason.clone(),
                };
            }
        }
        if transfer.state.is_over() {
            lock(&self.state)
                .upload_keys
                .remove(&(update.user.clone(), update.path.clone()));
        }
        self.upsert(transfer);
    }

    fn on_download_update(&self, key: &str, update: &TransferUpdate) {
        let Some(mut transfer) = self.find(key) else {
            return;
        };
        let (state, progress, file) = xfer_state(&update.state);
        transfer.speed = 0;
        if let Some((bytes, total, speed)) = progress {
            transfer.bytes = bytes;
            transfer.size = total;
            transfer.speed = speed;
        }
        if state == XferState::Done {
            transfer.bytes = transfer.size;
            transfer.file = file;
            let mut st = lock(&self.state);
            st.counters.downloaded_bytes += transfer.size;
            st.counters.files_downloaded += 1;
            drop(st);
            self.notice(
                NoticeKind::Download,
                "Download finished",
                file_name(&transfer.path).to_owned(),
            );
        }
        transfer.state = state;
        self.upsert(transfer);
    }

    fn fail(&self, key: &str, reason: String) {
        if let Some(mut transfer) = self.find(key) {
            transfer.state = XferState::Failed { reason };
            transfer.speed = 0;
            self.upsert(transfer);
        }
    }

    /// What the engine is asked for to download `transfer`.
    fn request_of(&self, transfer: &Transfer) -> DownloadRequest {
        let dir = {
            let state = lock(&self.state);
            state
                .dirs
                .get(&transfer.key)
                .cloned()
                .unwrap_or_else(|| album_dir(&state.config.download_dir, &transfer.path))
        };
        DownloadRequest {
            user: transfer.user.clone(),
            path: transfer.path.clone(),
            size: (transfer.size > 0).then_some(transfer.size),
            dir,
            timeout: None,
        }
    }

    /// Starts (or restarts) the download under `key`, which must be in the list. A partial
    /// file of the same download, left by a pause, a failure or the last run, is continued.
    fn start_download(self: &Arc<Self>, key: String) {
        let Some(transfer) = self.find(&key) else {
            return;
        };
        let (stop_tx, stop_rx) = tokio_mpsc::unbounded_channel();
        lock(&self.state).control.insert(key, stop_tx);
        self.run_download(transfer, stop_rx);
    }

    /// Runs the download of `transfer`, whose `control` entry is already in place.
    fn run_download(
        self: &Arc<Self>,
        transfer: Transfer,
        mut stop_rx: tokio_mpsc::UnboundedReceiver<Stop>,
    ) {
        let key = transfer.key.clone();
        let inner = self.clone();
        self.handle.spawn(async move {
            let request = inner.request_of(&transfer);
            let mut download = match inner.engine().download(request).await {
                Ok(download) => download,
                Err(error) => {
                    inner.fail(&key, error.to_string());
                    lock(&inner.state).control.remove(&key);
                    return;
                }
            };
            let mut stopped = false;
            loop {
                tokio::select! {
                    update = download.next_update() => {
                        let Some(update) = update else { break };
                        let last = update.state.is_terminal();
                        inner.on_download_update(&key, &update);
                        if last { break; }
                    }
                    stop = stop_rx.recv(), if !stopped => {
                        stopped = true;
                        match stop {
                            Some(Stop::Cancel) => { download.cancel(); }
                            Some(Stop::Pause) => { download.pause(); }
                            None => {}
                        }
                    }
                }
            }
            lock(&inner.state).control.remove(&key);
        });
    }

    /// Lists a new download in the folder the peer keeps it in.
    async fn new_download(self: &Arc<Self>, user: String, path: String, size: u64) {
        self.enqueue_download(user, path, size, None).await;
    }

    /// Lists a new download, which has a row in the store when there is one, and starts it. It
    /// lands in `dir`, or in the folder the peer keeps it in. Returns its key.
    async fn enqueue_download(
        self: &Arc<Self>,
        user: String,
        path: String,
        size: u64,
        dir: Option<PathBuf>,
    ) -> String {
        let mut new = NewTransfer::new(Direction::Download, &user, &path, size);
        new.state = TransferStates::QUEUED | TransferStates::LOCALLY;
        // Where it goes outlives the window: the row is how a later run finds the folder.
        new.local_path = dir
            .as_ref()
            .map(|dir| dir.join(file_name(&path)).to_string_lossy().into_owned());
        let id = match self.engine().store().await {
            Ok(store) => store.insert_transfer(&new).ok(),
            Err(_) => None,
        };
        let key = match id {
            Some(id) => format!("d{id}"),
            None => {
                let mut state = lock(&self.state);
                state.next_key += 1;
                format!("m{}", state.next_key)
            }
        };
        self.upsert(Transfer {
            key: key.clone(),
            dir: Dir::Down,
            user,
            path,
            size,
            bytes: 0,
            speed: 0,
            state: XferState::Requested,
            file: None,
        });
        if let Some(dir) = dir {
            lock(&self.state).dirs.insert(key.clone(), dir);
        }
        self.start_download(key.clone());
        key
    }

    /// Stops a transfer that is not over. A running download reports its own end; the others
    /// are ended here, and a download's partial file goes with it.
    fn cancel_transfer(self: &Arc<Self>, key: &str) {
        let Some(mut transfer) = self.find(key) else {
            return;
        };
        if transfer.state.is_over() {
            return;
        }
        if let Some(stop) = lock(&self.state).control.get(key) {
            let _ = stop.send(Stop::Cancel);
            return;
        }
        match transfer.dir {
            Dir::Down => self.engine().discard_partial(&self.request_of(&transfer)),
            Dir::Up => {
                // The engine reports the withdrawal, which ends the row.
                if self
                    .engine()
                    .cancel_upload(&transfer.user, &transfer.path)
                    .unwrap_or(false)
                {
                    return;
                }
                lock(&self.state)
                    .upload_keys
                    .remove(&(transfer.user.clone(), transfer.path.clone()));
            }
        }
        transfer.state = XferState::Cancelled;
        transfer.speed = 0;
        self.upsert(transfer);
    }

    /// Stops a download and keeps what arrived.
    fn pause_transfer(self: &Arc<Self>, key: &str) {
        let Some(mut transfer) = self.find(key) else {
            return;
        };
        if transfer.dir != Dir::Down || transfer.state.is_over() || transfer.state.is_paused() {
            return;
        }
        if let Some(stop) = lock(&self.state).control.get(key) {
            // The download reports the pause.
            let _ = stop.send(Stop::Pause);
            return;
        }
        transfer.state = XferState::Paused;
        transfer.speed = 0;
        self.upsert(transfer);
    }

    /// Starts a paused or failed download again, from what arrived.
    fn restart_transfer(self: &Arc<Self>, key: &str, was: impl Fn(&XferState) -> bool) {
        let Some(mut transfer) = self.find(key) else {
            return;
        };
        if transfer.dir != Dir::Down || !was(&transfer.state) {
            return;
        }
        transfer.state = XferState::Requested;
        transfer.speed = 0;
        self.upsert(transfer);
        // A folder that is downloaded again is news again when it completes.
        if let Some(id) = row_id(key) {
            let inner = self.clone();
            self.handle.spawn(async move {
                if let Ok(store) = inner.engine().store().await
                    && let Ok(Some(record)) = store.transfer(id)
                {
                    inner.directories.forget(&record);
                }
            });
        }
        self.start_download(key.to_owned());
    }

    async fn run(self: Arc<Self>, command: Command) {
        let engine = self.engine();
        match command {
            Command::Connect => self.connect().await,
            Command::Disconnect => self.disconnect().await,
            // The window runs the engine itself: there is no login to end.
            Command::SignOut => {}
            Command::Search { query } => self.search(query),
            Command::StopSearch { id } => {
                if let Some(task) = lock(&self.state).searches.remove(&id) {
                    task.abort();
                }
                self.emit(Event::SearchFinished { id, responses: 0 });
            }
            Command::Download { user, path, size } => self.new_download(user, path, size).await,
            Command::Play { files } => self.play(files).await,
            Command::StreamOpen { id, player } => {
                if let Ok((manager, _)) = self.streaming()
                    && let Some(stream) = manager.get(&id)
                {
                    self.hand_off(&stream, player).await;
                }
            }
            Command::StreamCancel { id } => {
                if let Ok((manager, _)) = self.streaming() {
                    manager.cancel(&id);
                }
                self.publish_streams(None);
            }
            Command::StreamKeep { id } => self.keep_stream(&id).await,
            Command::Retry { keys } => {
                for key in &keys {
                    self.restart_transfer(key, XferState::is_retryable);
                }
            }
            Command::Resume { keys } => {
                for key in &keys {
                    self.restart_transfer(key, XferState::is_paused);
                }
            }
            Command::Pause { keys } => {
                for key in &keys {
                    self.pause_transfer(key);
                }
            }
            Command::Cancel { keys } => {
                for key in &keys {
                    self.cancel_transfer(key);
                }
            }
            Command::Remove { keys } => {
                for key in &keys {
                    self.cancel_transfer(key);
                }
                self.remove_where(|t| keys.contains(&t.key));
            }
            Command::ClearFinished { dir, which } => self.remove_where(|t| {
                t.dir == dir
                    && match which {
                        Clear::Finished => t.state.is_finished(),
                        Clear::Failed => t.state.is_retryable(),
                    }
            }),
            Command::PauseUploads { paused } => {
                lock(&self.state).uploads_paused = paused;
                engine.set_uploads_paused(paused);
                self.emit(Event::UploadsPaused(paused));
            }
            Command::Browse { user } => {
                let result = engine
                    .browse(&user, BROWSE_TIMEOUT)
                    .await
                    .map_err(|e| e.to_string());
                self.emit(Event::Browse { user, result });
            }
            Command::UserProfile { user } => {
                let result = engine
                    .user_profile(&user, PROFILE_TIMEOUT)
                    .await
                    .map(|p| Profile {
                        user: p.username.clone(),
                        description: p.description.unwrap_or_default(),
                        picture: None,
                        uploads_total: p.total_uploads.unwrap_or(0),
                        queue_size: p.queue_size.unwrap_or(0),
                        free_slots: p.slots_free.unwrap_or(false),
                        upload_allowed: true,
                        average_speed: p.stats.map_or(0, |s| s.average_speed),
                        files: p.stats.map_or(0, |s| s.shared_files),
                        folders: p.stats.map_or(0, |s| s.shared_folders),
                        likes: p.likes,
                        dislikes: p.hates,
                        presence: p.presence.map_or(Presence::Offline, |p| presence(p.status)),
                        privileged: p.presence.is_some_and(|p| p.privileged),
                    })
                    .map_err(|e| e.to_string());
                self.emit(Event::Profile { user, result });
            }
            Command::SendPrivate { user, text } => self.send_private(user, text),
            Command::SayNowPlaying { target } => self.say_now_playing(target).await,
            Command::PreviewNowPlaying { settings } => self.preview_now_playing(&settings).await,
            Command::RefreshDeliveries => self.emit(Event::Deliveries(self.deliveries.all())),
            Command::TestWebhook { webhook } => self.test_webhook(&webhook).await,
            Command::JoinRoom { room } => self.report(engine.join_room(&room)),
            Command::LeaveRoom { room } => {
                self.report(engine.leave_room(&room));
                self.emit(Event::Room(RoomChange::Left { room }));
            }
            Command::Say { room, text } => self.report(engine.say_in_room(&room, &text)),
            Command::RefreshRooms => self.report(engine.request_room_list()),
            Command::AddBuddy { user } => {
                self.with_store(|store| store.save_user(&UserEntry::buddy(&user)))
                    .await;
                let _ = engine.watch_user(&user);
                self.lists_changed().await;
            }
            Command::RemoveBuddy { user } => {
                self.with_store(|store| store.delete_user(&user).map(|_| ()))
                    .await;
                self.lists_changed().await;
            }
            Command::SetBuddyFlags {
                user,
                trusted,
                notify,
                prioritized,
            } => {
                self.with_store(|store| {
                    let mut entry = store
                        .user(&user)?
                        .unwrap_or_else(|| UserEntry::buddy(&user));
                    entry.trusted = trusted;
                    entry.notify = notify;
                    entry.prioritized = prioritized;
                    store.save_user(&entry)
                })
                .await;
                self.lists_changed().await;
            }
            Command::Ban { user } => self.list_edit(ListKind::BannedUsers, user, true).await,
            Command::Unban { user } => self.list_edit(ListKind::BannedUsers, user, false).await,
            Command::Ignore { user } => self.list_edit(ListKind::IgnoredUsers, user, true).await,
            Command::Unignore { user } => self.list_edit(ListKind::IgnoredUsers, user, false).await,
            Command::WatchUser { user } => self.report(engine.watch_user(&user)),
            Command::AddInterest { item, like } => {
                self.report(if like {
                    engine.add_interest(&item)
                } else {
                    engine.add_dislike(&item)
                });
                self.send_interests();
            }
            Command::RemoveInterest { item, like } => {
                self.report(if like {
                    engine.remove_interest(&item)
                } else {
                    engine.remove_dislike(&item)
                });
                self.send_interests();
            }
            Command::RefreshRecommendations => {
                let result = engine
                    .recommendations(PROFILE_TIMEOUT)
                    .await
                    .map(|r| Recommendations {
                        recommended: scored(r.recommended),
                        unrecommended: scored(r.unrecommended),
                        global: scored(r.global),
                        similar_users: r
                            .similar_users
                            .into_iter()
                            .map(|u| (u.username, u.weight))
                            .collect(),
                    })
                    .map_err(|e| e.to_string());
                self.emit(Event::Recommendations(result));
            }
            Command::ItemInsight { item } => {
                let result = engine
                    .item_insight(&item, PROFILE_TIMEOUT)
                    .await
                    .map(|r| ItemInsight {
                        recommendations: scored(r.recommendations),
                        users: r.users,
                    })
                    .map_err(|e| e.to_string());
                self.emit(Event::ItemInsight { item, result });
            }
            Command::AddWish { query } => {
                self.with_store(|store| store.add_wish(&query).map(|_| ()))
                    .await;
                self.wishlist_changed().await;
            }
            Command::RemoveWish { query } => {
                self.with_store(|store| store.remove_wish(&query).map(|_| ()))
                    .await;
                self.wishlist_changed().await;
            }
            Command::SetWishEnabled { query, enabled } => {
                self.with_store(|store| store.set_wish_enabled(&query, enabled).map(|_| ()))
                    .await;
                self.wishlist_changed().await;
            }
            Command::SaveSettings { settings, connect } => {
                self.save_settings(*settings, connect).await
            }
            Command::SetScale { percent } => self.set_scale(percent),
            Command::Import(source) => self.import(source).await,
            Command::CheckPort => {
                let engine = self.engine();
                let probe = tokio::task::spawn_blocking(move || engine.probe_port_mapping()).await;
                if let Ok(probe) = probe {
                    self.emit(Event::Port(crate::model::PortReport {
                        ok: probe.ok,
                        via: probe.backend.to_owned(),
                        external: probe.external,
                        advice: probe.advice,
                    }));
                }
            }
            Command::Rescan => match engine.rescan_shares().await {
                Ok(report) => {
                    self.notice(
                        NoticeKind::Scan,
                        "Shares scanned",
                        format!("{} added, {} removed", report.added, report.removed),
                    );
                    self.refresh_statistics().await;
                }
                Err(error) => self.notice(NoticeKind::Error, "Scan failed", error.to_string()),
            },
            Command::RefreshStatistics => self.refresh_statistics().await,
            command @ (Command::AddWant { .. }
            | Command::SetWantEnabled { .. }
            | Command::RemoveWant { .. }
            | Command::RetryJob { .. }
            | Command::CancelJob { .. }
            | Command::RemoveJob { .. }
            | Command::SkipCandidate { .. }
            | Command::LoadJob { .. }
            | Command::SearchMusicBrainz { .. }) => self.automation_command(command).await,
            Command::SetScriptEnabled { name, enabled } => {
                match self.scripts.set_enabled(&name, enabled).await {
                    Ok(_) => self.keep_scripts(),
                    Err(error) => {
                        self.notice(NoticeKind::Error, "Script not changed", error.to_string())
                    }
                }
                self.emit(Event::Scripts(Ok(self.scripts.list())));
            }
            Command::ReloadScripts => {
                let scripts = self.scripts.reload().await;
                self.emit(Event::Scripts(Ok(scripts)));
            }
            Command::RefreshScripts => self.emit(Event::Scripts(Ok(self.scripts.list()))),
            Command::Resync => {
                let (tx, mut rx) = unbounded();
                self.snapshot(&tx);
                while let Ok(event) = rx.try_recv() {
                    self.emit(event);
                }
                // The store events come asynchronously; wait for them too.
                self.lists_changed().await;
                self.wishlist_changed().await;
                self.automation_changed().await;
                self.send_interests();
            }
        }
    }

    fn automation(&self) -> Option<Automation> {
        lock(&self.automation).clone()
    }

    /// Writes which scripts are on to `orf.toml`, so the next start runs the same ones.
    fn keep_scripts(&self) {
        let mut config = lock(&self.state).config.clone();
        config.scripts.enabled = self.scripts.enabled();
        let saved = match &self.config_path {
            Some(path) => import::write_config(path, &config).map_err(|e| e.to_string()),
            None => Err("there is no place to save the settings".to_owned()),
        };
        match saved {
            Ok(()) => lock(&self.state).config.scripts.enabled = config.scripts.enabled,
            Err(error) => self.notice(NoticeKind::Error, "Scripts not saved", error),
        }
    }

    /// Starts automation on the engine in place and the settings now in force: the wishlist
    /// rounds always, the pipeline when `[automation] enabled`.
    async fn start_automation(self: &Arc<Self>) {
        let (run, settings, download_dir) = {
            let mut state = lock(&self.state);
            state.automation_runs += 1;
            (
                state.automation_runs,
                state.config.automation.clone(),
                state.config.download_dir.clone(),
            )
        };
        let store = match self.engine().store().await {
            Ok(store) => store,
            Err(error) => {
                self.log(Level::Error, format!("automation could not start: {error}"));
                return;
            }
        };
        let automation = Automation::start(
            Arc::new(LocalHost(self.clone())),
            store,
            settings,
            download_dir,
        );
        if lock(&self.state).automation_runs != run {
            // A newer start took over while this one opened the store.
            automation.shutdown();
            return;
        }
        let status = automation.status().ok();
        *lock(&self.automation) = Some(automation);
        if let Some(status) = status {
            self.emit(Event::AutomationStatus(status));
        }
        self.automation_changed().await;
    }

    /// Sends the wants and the jobs again.
    async fn automation_changed(&self) {
        if let Ok(store) = self.engine().store().await {
            for event in automation_snapshot(&store) {
                self.emit(event);
            }
        }
    }

    /// One job with its candidates.
    async fn job_detail(&self, id: i64) -> Result<JobDetail, String> {
        let store = self.engine().store().await.map_err(|e| e.to_string())?;
        let job = store
            .job(id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("there is no job {id}"))?;
        let (bytes, total) = convert::progress(&store, &job).unwrap_or((0, 0));
        let candidates = store.candidates(id).map_err(|e| e.to_string())?;
        Ok(JobDetail {
            job: convert::job_info(&job, bytes, total),
            candidates: candidates.iter().map(convert::candidate_info).collect(),
        })
    }

    /// Does what the Automation screen asks; the changes reach it as events.
    async fn automation_command(self: &Arc<Self>, command: Command) {
        if let Command::LoadJob { id } = command {
            let result = self.job_detail(id).await;
            self.emit(Event::JobDetail(result));
            return;
        }
        let Some(automation) = self.automation() else {
            self.notice(
                NoticeKind::Error,
                "Automation is not running",
                "it is starting; try again in a moment",
            );
            return;
        };
        let failed = |what: &str, error: orf_automation::Error| {
            self.log(Level::Warn, format!("{what}: {error}"));
            self.notice(NoticeKind::Error, what.to_owned(), error.to_string());
        };
        match command {
            Command::AddWant { kind, target } => match automation.add_want(kind, &target).await {
                Ok(want) => {
                    self.notice(NoticeKind::Success, "Wanted", want.title.clone());
                    self.emit(Event::Want(convert::want_info(&want)));
                }
                Err(error) => failed("Could not add the want", error),
            },
            Command::SetWantEnabled { id, enabled } => {
                match automation.set_want_enabled(id, enabled).await {
                    Ok(want) => self.emit(Event::Want(convert::want_info(&want))),
                    Err(error) => failed("Could not change the want", error),
                }
            }
            Command::RemoveWant { id } => match automation.remove_want(id).await {
                Ok(()) => self.emit(Event::WantRemoved(id)),
                Err(error) => failed("Could not remove the want", error),
            },
            Command::RetryJob { id } => match automation.retry_job(id).await {
                Ok(job) => self.emit(Event::Job(convert::job_info(&job, 0, 0))),
                Err(error) => failed("Could not retry the job", error),
            },
            Command::RemoveJob { id } => match automation.remove_job(id).await {
                // The host announces the removal.
                Ok(()) => {}
                Err(error) => failed("Could not remove the job", error),
            },
            Command::CancelJob { id } => match automation.cancel_job(id).await {
                Ok(job) => self.emit(Event::Job(convert::job_info(&job, 0, 0))),
                Err(error) => failed("Could not cancel the job", error),
            },
            Command::SkipCandidate { id } => match automation.skip_candidate(id).await {
                Ok(job) => self.emit(Event::Job(convert::job_info(&job, 0, 0))),
                Err(error) => failed("Could not skip the candidate", error),
            },
            Command::SearchMusicBrainz { kind, query } => {
                let hits = match kind {
                    WantKind::Artist => automation.search_artists(&query).await,
                    _ => automation.search_releases(&query).await,
                };
                self.emit(Event::MusicBrainzHits {
                    kind,
                    query,
                    result: hits.map_err(|error| error.to_string()),
                });
            }
            _ => {}
        }
        if let Ok(status) = automation.status() {
            self.emit(Event::AutomationStatus(status));
        }
    }

    fn report<T>(&self, result: orf_core::Result<T>) {
        if let Err(error) = result {
            self.log(Level::Warn, error.to_string());
            self.notice(NoticeKind::Error, "Not done", error.to_string());
        }
    }

    fn send_interests(&self) {
        if let Ok(own) = self.engine().own_interests() {
            self.emit(Event::Interests(Interests {
                likes: own.likes,
                dislikes: own.hates,
            }));
        }
    }

    fn remove_where(&self, matches: impl Fn(&Transfer) -> bool) {
        let (removed, speeds) = {
            let mut state = lock(&self.state);
            let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut state.transfers)
                .into_iter()
                .partition(|t| matches(t));
            state.transfers = kept;
            (gone, speeds(&state.transfers))
        };
        if !removed.is_empty() {
            {
                let mut state = lock(&self.state);
                for transfer in &removed {
                    state.dirs.remove(&transfer.key);
                }
            }
            let ids: Vec<i64> = removed.iter().filter_map(|t| row_id(&t.key)).collect();
            if !ids.is_empty() {
                let _ = self.writer.send(Persist::Remove(ids));
            }
            self.emit(Event::TransfersRemoved(
                removed.into_iter().map(|t| t.key).collect(),
            ));
            self.emit(Event::Speeds {
                down: speeds.0,
                up: speeds.1,
            });
        }
    }

    async fn with_store(&self, f: impl FnOnce(&store::Store) -> store::StoreResult<()>) {
        match self.engine().store().await {
            Ok(store) => {
                if let Err(error) = f(&store) {
                    self.log(Level::Error, error.to_string());
                    self.notice(NoticeKind::Error, "Not saved", error.to_string());
                }
            }
            Err(error) => self.notice(NoticeKind::Error, "Not saved", error.to_string()),
        }
    }

    async fn lists_changed(&self) {
        let engine = self.engine();
        let _ = engine.refresh_lists().await;
        if let Ok(store) = engine.store().await {
            self.emit(Event::Buddies(buddies(&store)));
            self.emit(Event::Lists(lists(&store)));
        }
    }

    async fn wishlist_changed(&self) {
        if let Ok(store) = self.engine().store().await {
            self.emit(Event::Wishlist(wishlist(&store)));
        }
    }

    async fn list_edit(&self, kind: ListKind, user: String, add: bool) {
        self.with_store(|store| {
            if add {
                store.add_list_entry(kind, &user, "", store::now())
            } else {
                store.remove_list_entry(kind, &user).map(|_| ())
            }
        })
        .await;
        self.lists_changed().await;
    }

    async fn refresh_statistics(&self) {
        let engine = self.engine();
        // Shares that are unavailable for a moment (a rescan) keep the counts shown.
        let counts = engine
            .shares()
            .await
            .ok()
            .map(|shares| (shares.file_count() as u64, shares.folder_count() as u64));
        let stats = {
            let mut state = lock(&self.state);
            if let Some((files, folders)) = counts {
                state.counters.shared_files = files;
                state.counters.shared_folders = folders;
            }
            self.statistics(&state)
        };
        self.emit(Event::Statistics(stats));
    }

    async fn connect(self: &Arc<Self>) {
        {
            let mut state = lock(&self.state);
            if matches!(state.conn, Conn::Connecting | Conn::Online { .. }) {
                return;
            }
            state.closing = false;
        }
        self.set_conn(Conn::Connecting);
        self.log(Level::Info, "connecting");
        if let Err(error) = self.engine().connect().await {
            self.log(Level::Error, format!("connect failed: {error}"));
            self.set_conn(Conn::Failed {
                reason: error.to_string(),
            });
        }
    }

    /// Leaves the server; the engine is replaced by a fresh one, ready to connect again.
    async fn disconnect(self: &Arc<Self>) {
        lock(&self.state).closing = true;
        self.engine().shutdown().await;
        self.replace_engine();
        self.set_conn(Conn::Offline);
        self.log(Level::Info, "disconnected");
    }

    fn replace_engine(self: &Arc<Self>) {
        let config = lock(&self.state).config.clone();
        let engine = Arc::new(Engine::new(config));
        engine.set_uploads_paused(lock(&self.state).uploads_paused);
        *lock(&self.engine) = engine.clone();
        {
            let mut state = lock(&self.state);
            state.streaming = None;
            state.stream_rows.clear();
        }
        self.emit(Event::Streams(Vec::new()));
        {
            let _runtime = self.handle.enter();
            self.scripts.attach(engine.subscribe());
        }
        self.spawn_pump(engine);
        // Automation works through the engine and its store: the new one gets its own.
        if let Some(old) = lock(&self.automation).take() {
            old.shutdown();
        }
        // The helpers belong to the engine too, and so do its rooms.
        drop(lock(&self.helpers).take());
        lock(&self.state).joined_rooms.clear();
        let inner = self.clone();
        self.handle.spawn(async move {
            inner.start_automation().await;
            inner.start_helpers().await;
        });
    }

    /// The streams of the engine and the gateway they are served on, made on first use.
    fn streaming(self: &Arc<Self>) -> Result<(StreamManager, Gateway), String> {
        let mut state = lock(&self.state);
        if let Some(streaming) = &state.streaming {
            return Ok((streaming.manager.clone(), streaming.gateway));
        }
        let _entered = self.handle.enter();
        let manager = StreamManager::new(Engine::clone(&self.engine()));
        let gateway = Gateway::start(manager.clone(), self.handle.clone())
            .map_err(|e| format!("could not open the stream gateway: {e}"))?;
        state.streamings_made += 1;
        let id = state.streamings_made;
        state.streaming = Some(Streaming {
            id,
            manager: manager.clone(),
            gateway,
        });
        drop(state);
        let inner = self.clone();
        self.handle.spawn(async move {
            // Until the engine is replaced, which drops the manager the rows come from.
            while inner.publish_streams(Some(id)) {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        });
        Ok((manager, gateway))
    }

    /// Tells the UI of streams that changed; `false` once there is no streaming side any more,
    /// or, when `only` names one, once it was replaced (by another one, if a stream was asked
    /// for since).
    fn publish_streams(&self, only: Option<u64>) -> bool {
        let (id, rows) = {
            let state = lock(&self.state);
            let Some(streaming) = state
                .streaming
                .as_ref()
                .filter(|s| only.is_none_or(|id| s.id == id))
            else {
                return false;
            };
            let rows: Vec<StreamRow> = streaming
                .manager
                .list()
                .iter()
                .map(|stream| StreamRow {
                    info: stream.info(),
                    url: streaming.gateway.url(stream),
                })
                .collect();
            if rows == state.stream_rows {
                return true;
            }
            (streaming.id, rows)
        };
        {
            let mut state = lock(&self.state);
            if state.streaming.as_ref().is_none_or(|s| s.id != id) {
                return false;
            }
            state.stream_rows.clone_from(&rows);
        }
        self.emit(Event::Streams(rows));
        true
    }

    async fn play(self: &Arc<Self>, files: Vec<(String, String, u64)>) {
        let (manager, _) = match self.streaming() {
            Ok(streaming) => streaming,
            Err(error) => return self.notice(NoticeKind::Error, "Streaming failed", error),
        };
        let mut first = None;
        for (n, (user, path, size)) in files.into_iter().take(2).enumerate() {
            let request = StreamRequest {
                user,
                path,
                size: Some(size),
                free_slot: false,
            };
            let result = if n == 0 {
                manager.open(request).await
            } else {
                manager.prefetch(request).await
            };
            match result {
                Ok(stream) if n == 0 => first = Some(stream),
                Ok(_) => {}
                Err(error) => {
                    self.notice(NoticeKind::Error, "Streaming failed", error.to_string());
                    if n == 0 {
                        return;
                    }
                }
            }
        }
        self.publish_streams(None);
        if let Some(stream) = first {
            self.hand_off(&stream, Player::Default).await;
        }
    }

    async fn hand_off(self: &Arc<Self>, stream: &Arc<Stream>, player: Player) {
        let Ok((_, gateway)) = self.streaming() else {
            return;
        };
        let url = gateway.url(stream);
        let (name, result) = match player {
            Player::Default => {
                crate::desktop::open_path(&url);
                return;
            }
            Player::Aulos => ("aulos", {
                let url = url.clone();
                tokio::task::spawn_blocking(move || crate::desktop::play_in_aulos(&url)).await
            }),
            Player::Rmpd => (
                "rmpd",
                tokio::task::spawn_blocking(move || crate::desktop::add_to_rmpd(&url)).await,
            ),
        };
        match result {
            Ok(Ok(())) => self.notice(
                NoticeKind::Success,
                format!("Sent to {name}"),
                stream.file_name().to_owned(),
            ),
            Ok(Err(error)) => {
                self.notice(NoticeKind::Error, format!("Could not reach {name}"), error);
            }
            Err(_) => {}
        }
    }

    /// Copies a finished stream into the downloads, where an imported download would be.
    async fn keep_stream(self: &Arc<Self>, id: &str) {
        let Ok((manager, _)) = self.streaming() else {
            return;
        };
        let Some(stream) = manager.get(id) else {
            return;
        };
        let Some(source) = stream.complete_path().map(Path::to_owned) else {
            return self.notice(
                NoticeKind::Info,
                "Not finished yet",
                "A stream can be kept when the whole file has arrived.",
            );
        };
        let dir = album_dir(&lock(&self.state).config.download_dir, stream.path());
        let target = dir.join(stream.file_name());
        let copy = {
            let target = target.clone();
            tokio::task::spawn_blocking(move || {
                std::fs::create_dir_all(&dir)?;
                std::fs::copy(source, target).map(|_| ())
            })
            .await
        };
        match copy {
            Ok(Ok(())) => {
                stream.set_kept(target.clone());
                let key = {
                    let mut state = lock(&self.state);
                    state.next_key += 1;
                    format!("k{}", state.next_key)
                };
                self.upsert(Transfer {
                    key,
                    dir: Dir::Down,
                    user: stream.user().to_owned(),
                    path: stream.path().to_owned(),
                    size: stream.size(),
                    bytes: stream.size(),
                    speed: 0,
                    state: XferState::Done,
                    file: Some(target.to_string_lossy().into_owned()),
                });
                self.publish_streams(None);
            }
            Ok(Err(error)) => self.notice(NoticeKind::Error, "Could not keep", error.to_string()),
            Err(_) => {}
        }
    }

    fn search(self: &Arc<Self>, query: String) {
        let engine = self.engine();
        match engine.search(&query, SEARCH_WINDOW) {
            Err(error) => {
                self.notice(NoticeKind::Error, "Search failed", error.to_string());
                self.emit(Event::SearchFinished {
                    id: 0,
                    responses: 0,
                });
            }
            Ok(stream) => self.follow_search(stream, query),
        }
    }

    /// Shows the responses of a search as they come, until its window closes.
    fn follow_search(self: &Arc<Self>, mut stream: orf_core::SearchStream, query: String) {
        let id = stream.id();
        lock(&self.state).counters.searches += 1;
        self.emit(Event::SearchStarted { id, query });
        let inner = self.clone();
        let task = self.handle.spawn(async move {
            let mut count = 0;
            while let Some(item) = stream.next().await {
                if let Ok(response) = item {
                    count += 1;
                    lock(&inner.state).counters.responses += 1;
                    inner.emit(Event::SearchResponse { id, response });
                }
            }
            lock(&inner.state).searches.remove(&id);
            inner.emit(Event::SearchFinished {
                id,
                responses: count,
            });
        });
        lock(&self.state).searches.insert(id, task.abort_handle());
    }

    async fn save_settings(self: &Arc<Self>, settings: Settings, connect: bool) {
        let was = lock(&self.state).conn.clone();
        let mut config = lock(&self.state).config.clone();
        apply_settings(&mut config, &settings);
        let result = into_hooks(&settings.integrations)
            .map(drop)
            .map_err(|e| e.to_string())
            .and_then(|()| config.validate().map_err(|e| e.to_string()))
            .and_then(|()| match &self.config_path {
                Some(path) => import::write_config(path, &config).map_err(|e| e.to_string()),
                None => Err("there is no place to save the settings".to_owned()),
            });
        if let Err(error) = result {
            self.emit(Event::SettingsSaved(Err(error)));
            return;
        }
        self.install_config(config, was, connect).await;
        self.emit(Event::SettingsSaved(Ok(())));
        self.log(Level::Info, "settings saved");
    }

    /// Keeps the interface scale in `orf.toml`; the engine runs on undisturbed.
    fn set_scale(&self, percent: Option<u16>) {
        let mut config = lock(&self.state).config.clone();
        config.ui.scale = percent;
        let saved =
            config
                .validate()
                .map_err(|e| e.to_string())
                .and_then(|()| match &self.config_path {
                    Some(path) => import::write_config(path, &config).map_err(|e| e.to_string()),
                    None => Err("there is no place to save the settings".to_owned()),
                });
        match saved {
            Ok(()) => lock(&self.state).config.ui.scale = percent,
            Err(error) => self.notice(NoticeKind::Error, "Scale not saved", error),
        }
    }

    /// Runs the engine on `config`; reconnects when the session was up (`was`) or `connect`.
    async fn install_config(self: &Arc<Self>, config: Config, was: Conn, connect: bool) {
        let hooks_changed = {
            let mut state = lock(&self.state);
            let changed = integrations_of(&state.config) != integrations_of(&config);
            state.config = config.clone();
            state.closing = true;
            changed
        };
        self.engine().shutdown().await;
        self.replace_engine();
        if hooks_changed {
            self.restart_hooks();
        }
        self.emit(Event::Settings(Box::new(settings_of(&config))));
        if connect
            || matches!(
                was,
                Conn::Online { .. } | Conn::Connecting | Conn::Reconnecting { .. }
            )
        {
            self.set_conn(Conn::Offline);
            self.connect().await;
        } else {
            self.set_conn(was);
        }
    }

    async fn import(self: &Arc<Self>, source: ImportSource) {
        let Some(path) = self.config_path.clone() else {
            self.notice(
                NoticeKind::Error,
                "Import failed",
                "there is no place to save the settings".to_owned(),
            );
            return;
        };
        let at = store::now();
        let loaded = tokio::task::spawn_blocking(move || -> Result<import::Imported, String> {
            let base = import::load_base(&path).map_err(|e| e.to_string())?;
            match source {
                ImportSource::Nicotine => {
                    let config = import::nicotine::default_config_path()
                        .ok_or("no Nicotine+ settings folder")?;
                    let data =
                        import::nicotine::default_data_dir().ok_or("no Nicotine+ data folder")?;
                    import::nicotine::import_files(&config, &data, base, at)
                        .map_err(|e| e.to_string())
                }
                ImportSource::Slskd => {
                    let env = |name: &str| std::env::var(name).ok();
                    let file = std::env::var_os("SLSKD_CONFIG")
                        .map(PathBuf::from)
                        .or_else(|| dirs::config_dir().map(|d| d.join("slskd").join("slskd.yml")))
                        .filter(|p| p.exists());
                    let mut imported = import::slskd::import_files(file.as_deref(), &env, base)
                        .map_err(|e| e.to_string())?;
                    if let Some(db) =
                        import::slskd::default_database_path(&env).filter(|p| p.exists())
                    {
                        imported
                            .transfers
                            .extend(import::slskd::read_transfers(&db).map_err(|e| e.to_string())?);
                    }
                    Ok(imported)
                }
            }
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r);
        let imported = match loaded {
            Ok(imported) => imported,
            Err(error) => {
                self.notice(NoticeKind::Error, "Import failed", error);
                return;
            }
        };
        let applied = match self.engine().store().await {
            Ok(store) => imported.apply(&store, at).map_err(|e| e.to_string()),
            Err(error) => Err(error.to_string()),
        };
        let counts = match applied {
            Ok(counts) => counts,
            Err(error) => {
                self.notice(NoticeKind::Error, "Import failed", error);
                return;
            }
        };
        let Some(path) = self.config_path.clone() else {
            return;
        };
        if let Err(error) = import::write_config(&path, &imported.config) {
            self.notice(NoticeKind::Error, "Import failed", error.to_string());
            return;
        }
        let was = lock(&self.state).conn.clone();
        self.install_config(imported.config.clone(), was, false)
            .await;
        self.lists_changed().await;
        self.wishlist_changed().await;
        for note in &imported.notes {
            self.log(Level::Info, format!("import: {note}"));
        }
        self.notice(
            NoticeKind::Success,
            "Imported",
            format!(
                "{} buddies, {} list entries, {} wishes, {} transfers",
                counts.users, counts.list_entries, counts.wishlist, counts.transfers
            ),
        );
    }
}

/// The wants and the latest jobs of the store, as the Automation screen lists them.
fn automation_snapshot(store: &store::Store) -> Vec<Event> {
    let wants = store
        .wants()
        .unwrap_or_default()
        .iter()
        .map(convert::want_info)
        .collect();
    let jobs = store
        .jobs(JOBS_SHOWN)
        .unwrap_or_default()
        .iter()
        .map(|job| {
            let (bytes, total) = convert::progress(store, job).unwrap_or((0, 0));
            convert::job_info(job, bytes, total)
        })
        .collect();
    vec![Event::Wants(wants), Event::Jobs(jobs)]
}

/// This process's backend as the [`Host`](orf_script::Host) of the scripts: what they ask for
/// is done as if the user had asked in the interface.
struct LocalScriptHost(Weak<Inner>);

impl LocalScriptHost {
    /// The backend, when it is up and the session is.
    fn online(&self) -> Result<Arc<Inner>, String> {
        let inner = self.0.upgrade().ok_or("the application is closing")?;
        if lock(&inner.state).conn.is_online() {
            Ok(inner)
        } else {
            Err("not connected to Soulseek".to_owned())
        }
    }

    fn run(inner: Arc<Inner>, command: Command) {
        let handle = inner.handle.clone();
        handle.spawn(async move { inner.run(command).await });
    }
}

impl orf_script::Host for LocalScriptHost {
    fn username(&self) -> Option<String> {
        let inner = self.0.upgrade()?;
        lock(&inner.state).config.username.clone()
    }

    fn send_private_message(&self, user: &str, text: &str) -> Result<(), String> {
        let inner = self.online()?;
        if text.trim().is_empty() {
            return Err("the message must not be blank".to_owned());
        }
        let command = Command::SendPrivate {
            user: user.to_owned(),
            text: text.to_owned(),
        };
        Self::run(inner, command);
        Ok(())
    }

    fn say_in_room(&self, room: &str, text: &str) -> Result<(), String> {
        let inner = self.online()?;
        inner
            .engine()
            .say_in_room(room, text)
            .map_err(|error| error.to_string())
    }

    fn search(&self, query: &str) -> Result<(), String> {
        let inner = self.online()?;
        if query.trim().is_empty() {
            return Err("the search text must not be blank".to_owned());
        }
        Self::run(
            inner,
            Command::Search {
                query: query.to_owned(),
            },
        );
        Ok(())
    }

    fn download(&self, user: &str, path: &str, size: u64) -> Result<(), String> {
        let inner = self.online()?;
        if path.trim().is_empty() {
            return Err("the file name must not be blank".to_owned());
        }
        let command = Command::Download {
            user: user.to_owned(),
            path: path.to_owned(),
            size,
        };
        Self::run(inner, command);
        Ok(())
    }
}

/// This process's engine, as automation sees it: its searches and its transfer list.
struct LocalHost(Arc<Inner>);

impl orf_automation::Host for LocalHost {
    async fn search(&self, query: &str, timeout: Duration) -> Result<Vec<SearchResponse>, String> {
        let mut stream = self
            .0
            .engine()
            .search(query, timeout)
            .map_err(|e| e.to_string())?;
        let mut responses = Vec::new();
        while let Some(item) = stream.next().await {
            responses.push(item.map_err(|e| e.to_string())?);
        }
        Ok(responses)
    }

    async fn download(
        &self,
        user: &str,
        files: &[CandidateFile],
        dir: &Path,
    ) -> Result<Vec<i64>, String> {
        let mut ids = Vec::with_capacity(files.len());
        for file in files {
            let key = self
                .0
                .enqueue_download(
                    user.to_owned(),
                    file.path.clone(),
                    file.size,
                    Some(dir.to_owned()),
                )
                .await;
            match row_id(&key) {
                Some(id) => ids.push(id),
                None => {
                    // Without a row automation could not follow it: undo the whole folder.
                    self.cancel(&ids).await;
                    self.0.cancel_transfer(&key);
                    self.0.remove_where(|t| t.key == key);
                    return Err("the download could not be stored".to_owned());
                }
            }
        }
        Ok(ids)
    }

    async fn retry(&self, transfer_id: i64) -> Result<i64, String> {
        let key = format!("d{transfer_id}");
        let Some(transfer) = self.0.find(&key) else {
            return Err("the transfer is gone".to_owned());
        };
        if !transfer.state.is_retryable() {
            return Err("the transfer is not over".to_owned());
        }
        // The download that just ended drops its control entry a moment after its last
        // update; a restart before that would lose its own.
        for _ in 0..100 {
            if !lock(&self.0.state).control.contains_key(&key) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // The row is started over in place, from its partial file and into its folder.
        self.0.restart_transfer(&key, XferState::is_retryable);
        Ok(transfer_id)
    }

    async fn cancel(&self, transfer_ids: &[i64]) {
        let keys: Vec<String> = transfer_ids.iter().map(|id| format!("d{id}")).collect();
        for key in &keys {
            self.0.cancel_transfer(key);
        }
        self.0.remove_where(|t| keys.contains(&t.key));
    }

    async fn wishlist_search(&self, query: &str) -> Result<(), String> {
        let stream = self
            .0
            .engine()
            .wishlist_search(query, SEARCH_WINDOW)
            .map_err(|e| e.to_string())?;
        self.0.follow_search(stream, query.to_owned());
        Ok(())
    }

    fn wishlist_interval(&self) -> Duration {
        self.0.engine().wishlist_interval()
    }

    fn is_connected(&self) -> bool {
        lock(&self.0.state).conn.is_online()
    }

    fn emit(&self, event: orf_automation::Event) {
        use orf_automation::Event as Change;
        self.0.raise_automation(&event);
        let event = match event {
            Change::Want(want) => Event::Want(convert::want_info(&want)),
            Change::WantRemoved(id) => Event::WantRemoved(id),
            Change::JobRemoved(id) => Event::JobRemoved(id),
            Change::Job { job, bytes, total } => {
                let stage = job.stage;
                let info = convert::job_info(&job, bytes, total);
                self.0.emit(Event::Job(info));
                // The count of running jobs and the next search time move with the stage, not
                // with the download's progress.
                if stage != JobStage::Downloading {
                    let inner = self.0.clone();
                    self.0.handle.spawn(async move {
                        if let Some(status) = inner.automation().and_then(|a| a.status().ok()) {
                            inner.emit(Event::AutomationStatus(status));
                        }
                    });
                }
                return;
            }
            Change::Candidates { job_id, candidates } => Event::Candidates {
                job_id,
                candidates: candidates.iter().map(convert::candidate_info).collect(),
            },
        };
        self.0.emit(event);
    }
}

/// The automation settings of the config, as the preferences form edits them. Both sides name
/// the same keys, so the one turns into the other through their serde form.
fn automation_prefs(settings: &AutomationSettings) -> AutomationPrefs {
    convert(settings).unwrap_or_default()
}

/// One settings type as its twin: the preferences form and the engine's settings name the same
/// keys, so the one turns into the other through their serde form.
fn convert<A: Serialize, B: DeserializeOwned>(from: &A) -> Result<B, String> {
    serde_json::to_value(from)
        .and_then(serde_json::from_value)
        .map_err(|error| error.to_string())
}

/// The webhooks and scripts `[daemon.integration]` holds; none when it is absent or unreadable.
fn integrations_of(config: &Config) -> orf_api::v1::Integrations {
    config
        .daemon
        .as_ref()
        .and_then(|daemon| daemon.get("integration"))
        .and_then(|node| serde_json::to_value(node).ok())
        .and_then(|node| from_tree(&node).ok())
        .unwrap_or_default()
}

/// Makes `integrations` the `[daemon.integration]` of the config when they differ from what it
/// holds, leaving the rest of `[daemon]` as it is: an empty set removes the key, and the table
/// when nothing else is in it.
fn set_integrations(config: &mut Config, integrations: &orf_api::v1::Integrations) {
    if *integrations == integrations_of(config) {
        return;
    }
    if integrations.webhooks.is_empty() && integrations.scripts.is_empty() {
        if let Some(daemon) = config.daemon.as_mut() {
            daemon.remove("integration");
            if daemon.is_empty() {
                config.daemon = None;
            }
        }
        return;
    }
    if let Ok(node) = serde_json::from_value(to_tree(integrations)) {
        config
            .daemon
            .get_or_insert_with(Default::default)
            .insert("integration".to_owned(), node);
    }
}

/// The port and the account `[daemon.web]` holds; the password only as whether there is one.
fn web_of(config: &Config) -> DaemonWeb {
    let web = config
        .daemon
        .as_ref()
        .and_then(|daemon| daemon.get("web"))
        .and_then(toml::Value::as_table);
    let account = web
        .and_then(|web| web.get("authentication"))
        .and_then(toml::Value::as_table);
    DaemonWeb {
        port: web
            .and_then(|web| web.get("port"))
            .and_then(toml::Value::as_integer)
            .and_then(|port| u16::try_from(port).ok()),
        username: account
            .and_then(|account| account.get("username"))
            .and_then(toml::Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        password: String::new(),
        has_password: account.is_some_and(|account| account.contains_key("password")),
    }
}

/// Lets `edit` change the table `key` of `table`, which is made when it is missing (a value
/// that is no table is replaced) and removed when nothing is left in it.
fn edit_table(table: &mut toml::Table, key: &str, edit: impl FnOnce(&mut toml::Table)) {
    let mut inner = match table.remove(key) {
        Some(toml::Value::Table(inner)) => inner,
        _ => toml::Table::new(),
    };
    edit(&mut inner);
    if !inner.is_empty() {
        table.insert(key.to_owned(), toml::Value::Table(inner));
    }
}

/// Makes `web` the port and account of `[daemon.web]` when they differ from what it holds,
/// leaving the rest of `[daemon]` as it is. An empty field removes its key, and the tables with
/// nothing left in them go; an empty password keeps the saved one.
fn set_web(config: &mut Config, web: &DaemonWeb) {
    let current = web_of(config);
    if web.port == current.port && web.username == current.username && web.password.is_empty() {
        return;
    }
    let mut daemon = config.daemon.take().unwrap_or_default();
    edit_table(&mut daemon, "web", |site| {
        match web.port {
            Some(port) => {
                site.insert("port".to_owned(), toml::Value::Integer(port.into()));
            }
            None => {
                site.remove("port");
            }
        }
        edit_table(site, "authentication", |account| {
            let name = web.username.trim();
            if name.is_empty() {
                account.remove("username");
            } else {
                account.insert("username".to_owned(), toml::Value::String(name.to_owned()));
            }
            if !web.password.is_empty() {
                account.insert(
                    "password".to_owned(),
                    toml::Value::String(web.password.clone()),
                );
            }
        });
    });
    config.daemon = (!daemon.is_empty()).then_some(daemon);
}

fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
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

fn buddies(store: &store::Store) -> Vec<Buddy> {
    store
        .users(true)
        .unwrap_or_default()
        .into_iter()
        .map(|u| Buddy {
            name: u.username,
            note: u.note,
            trusted: u.trusted,
            notify: u.notify,
            prioritized: u.prioritized,
            country: u.country,
            last_seen: u.last_seen,
        })
        .collect()
}

fn lists(store: &store::Store) -> Lists {
    let values = |kind| {
        store
            .list_entries(kind)
            .unwrap_or_default()
            .into_iter()
            .map(|e| e.value)
            .collect()
    };
    Lists {
        banned: values(ListKind::BannedUsers),
        ignored: values(ListKind::IgnoredUsers),
    }
}

fn wishlist(store: &store::Store) -> Vec<Wish> {
    store
        .wishlist()
        .unwrap_or_default()
        .into_iter()
        .map(|w| Wish {
            query: w.query,
            enabled: w.enabled,
            added_at: w.added_at,
            last_searched: w.last_searched,
        })
        .collect()
}

fn level_name(level: PermissionLevel) -> &'static str {
    match level {
        PermissionLevel::Public => "public",
        PermissionLevel::Buddy => "buddy",
        PermissionLevel::Trusted => "trusted",
    }
}

fn level_of(name: &str) -> PermissionLevel {
    match name {
        "buddy" => PermissionLevel::Buddy,
        "trusted" => PermissionLevel::Trusted,
        _ => PermissionLevel::Public,
    }
}

/// The preferences the desktop shows, from the engine's settings.
#[must_use]
pub fn settings_of(config: &Config) -> Settings {
    Settings {
        server: config.server.clone(),
        username: config.username.clone().unwrap_or_default(),
        // The password is never sent back to the UI; an empty field keeps the saved one.
        password: String::new(),
        listen_port: config.listen_port,
        upnp: config.network.upnp,
        nat_pmp: config.network.nat_pmp,
        download_dir: config.download_dir.display().to_string(),
        incomplete_dir: config
            .downloads
            .incomplete_dir
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default(),
        download_limit: config.downloads.speed_limit,
        download_limit_alt: config.downloads.speed_limit_alt,
        download_filters: config.downloads.filters.clone(),
        upload_slots: config.uploads.slots,
        upload_limit: config.uploads.speed_limit,
        upload_limit_alt: config.uploads.speed_limit_alt,
        buddies_no_limits: config.uploads.buddies_no_limits,
        prioritize_buddies: config.uploads.prioritize_buddies,
        shares: config
            .shares
            .roots
            .iter()
            .map(|r| ShareRoot {
                path: r.path.display().to_string(),
                name: r.name.clone().unwrap_or_default(),
                level: level_name(r.level).to_owned(),
            })
            .collect(),
        response_limit: config.search.response_limit,
        file_limit: config.search.file_limit,
        description: config.profile.description.clone(),
        auto_join: config.rooms.auto_join.clone(),
        ui_scale: config.ui.scale,
        automation: automation_prefs(&config.automation),
        helpers: convert(&config.helpers).unwrap_or_default(),
        now_playing: convert(&config.now_playing).unwrap_or_default(),
        integrations: integrations_of(config),
        web: web_of(config),
    }
}

/// Puts the edited preferences into the engine's settings, leaving everything else as it was.
pub fn apply_settings(config: &mut Config, settings: &Settings) {
    let some = |s: &str| (!s.trim().is_empty()).then(|| s.trim().to_owned());
    config.server = settings.server.trim().to_owned();
    config.username = some(&settings.username);
    if !settings.password.is_empty() {
        config.password = Some(settings.password.clone());
        config.password_file = None;
    }
    config.listen_port = settings.listen_port;
    config.network.upnp = settings.upnp;
    config.network.nat_pmp = settings.nat_pmp;
    config.download_dir = PathBuf::from(settings.download_dir.trim());
    config.downloads.incomplete_dir = some(&settings.incomplete_dir).map(PathBuf::from);
    config.downloads.speed_limit = settings.download_limit;
    config.downloads.speed_limit_alt = settings.download_limit_alt;
    config.downloads.filters = settings.download_filters.clone();
    config.uploads.slots = settings.upload_slots;
    config.uploads.speed_limit = settings.upload_limit;
    config.uploads.speed_limit_alt = settings.upload_limit_alt;
    config.uploads.buddies_no_limits = settings.buddies_no_limits;
    config.uploads.prioritize_buddies = settings.prioritize_buddies;
    config.shares.roots = settings
        .shares
        .iter()
        .map(|r| shares::ShareRootConfig {
            path: PathBuf::from(&r.path),
            name: some(&r.name),
            level: level_of(&r.level),
        })
        .collect();
    config.search.response_limit = settings.response_limit;
    config.search.file_limit = settings.file_limit;
    config.profile.description = settings.description.clone();
    config.rooms.auto_join = settings.auto_join.clone();
    config.ui.scale = settings.ui_scale;
    if let Ok(automation) = convert(&settings.automation) {
        config.automation = automation;
    }
    if let Ok(helpers) = convert(&settings.helpers) {
        config.helpers = helpers;
    }
    if let Ok(now_playing) = convert(&settings.now_playing) {
        config.now_playing = now_playing;
    }
    set_integrations(config, &settings.integrations);
    set_web(config, &settings.web);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_settings_round_trip_leaves_the_engine_config_unchanged() {
        let mut config = Config {
            username: Some("alice".into()),
            password: Some("secret".into()),
            ..Config::default()
        };
        config.shares.roots.push(shares::ShareRootConfig {
            path: "/music".into(),
            name: Some("Music".into()),
            level: PermissionLevel::Buddy,
        });
        config.uploads.slots = 5;
        config.ui.scale = Some(150);
        config.helpers.anti_shout.enabled = true;
        config.helpers.spam_filter.phrases.push("buy now".into());
        config
            .helpers
            .now_playing_sender
            .rooms
            .push("lounge".into());
        config.now_playing.source = orf_core::settings::NowPlayingSource::Lastfm;
        config.now_playing.lastfm_api_key = Some("key".into());
        config.now_playing.format = "$a - $t".into();
        config.daemon = Some(
            "[web]\nport = 5031\n\n[integration.webhooks.notify]\non = [\"Any\"]\n\n[integration.webhooks.notify.call]\nurl = \"http://127.0.0.1:9/hook\"\n"
                .parse()
                .unwrap(),
        );
        let before = config.clone();
        apply_settings(&mut config, &settings_of(&before));
        assert_eq!(config, before);
    }

    #[test]
    fn the_helper_and_now_playing_forms_carry_the_config_and_back() {
        use crate::model::NowPlayingSource;
        // The form's defaults are the engine's: a key one side lacks would be dropped on a save.
        let defaults = settings_of(&Config::default());
        assert_eq!(defaults.helpers, crate::model::HelperPrefs::default());
        assert_eq!(defaults.now_playing, NowPlayingPrefs::default());
        let mut config = Config::default();
        config.helpers.leech_detector.enabled = true;
        config.helpers.leech_detector.min_files = 7;
        config.helpers.auto_browse.users.push("bob".into());
        config.now_playing.source = orf_core::settings::NowPlayingSource::Command;
        config.now_playing.command = "echo hi".into();
        let form = settings_of(&config);
        assert!(form.helpers.leech_detector.enabled);
        assert_eq!(form.helpers.leech_detector.min_files, 7);
        assert_eq!(form.helpers.auto_browse.users, ["bob"]);
        assert_eq!(form.now_playing.source, NowPlayingSource::Command);
        let mut saved = Config::default();
        apply_settings(&mut saved, &form);
        assert_eq!(saved.helpers, config.helpers);
        assert_eq!(saved.now_playing, config.now_playing);
    }

    #[test]
    fn integrations_are_kept_in_the_daemon_table_beside_its_other_keys() {
        let mut config = Config {
            daemon: Some("[web]\nport = 5031\n".parse().unwrap()),
            ..Config::default()
        };
        let mut form = settings_of(&config);
        assert_eq!(form.integrations, orf_api::v1::Integrations::default());
        // Nothing edited leaves the table as it is, with no `integration` key made.
        let before = config.clone();
        apply_settings(&mut config, &form);
        assert_eq!(config, before);

        form.integrations.webhooks.push(orf_api::v1::WebhookConfig {
            name: "notify".into(),
            on: vec!["DownloadFileComplete".into()],
            url: "https://example.org/hook".into(),
            headers: vec![orf_api::v1::HeaderPair {
                name: "Authorization".into(),
                value: "token".into(),
            }],
            ignore_certificate_errors: false,
            timeout_ms: 2000,
            attempts: 3,
        });
        form.integrations.scripts.push(orf_api::v1::HookScript {
            name: "shell".into(),
            on: vec!["Any".into()],
            run: orf_api::v1::HookRun::Executable {
                executable: "/bin/true".into(),
                args: vec!["a b".into()],
            },
        });
        apply_settings(&mut config, &form);
        let daemon = config.daemon.as_ref().unwrap();
        assert_eq!(daemon["web"]["port"].as_integer(), Some(5031));
        assert_eq!(
            daemon["integration"]["webhooks"]["notify"]["call"]["url"].as_str(),
            Some("https://example.org/hook")
        );
        // What was written reads back as what was edited, and a drop-out of the last hooks
        // removes the key but keeps the rest of the table.
        assert_eq!(settings_of(&config).integrations, form.integrations);
        form.integrations = orf_api::v1::Integrations::default();
        apply_settings(&mut config, &form);
        assert_eq!(config, before);

        // With no other key, the table goes with the hooks.
        let mut bare = Config::default();
        form.web = DaemonWeb::default();
        form.integrations.webhooks = settings_of(&config).integrations.webhooks;
        form.integrations.scripts.push(orf_api::v1::HookScript {
            name: "s".into(),
            on: vec!["Any".into()],
            run: orf_api::v1::HookRun::Command {
                command: "true".into(),
            },
        });
        apply_settings(&mut bare, &form);
        assert!(bare.daemon.is_some());
        form.integrations = orf_api::v1::Integrations::default();
        apply_settings(&mut bare, &form);
        assert_eq!(bare.daemon, None);
    }

    #[test]
    fn the_web_account_is_kept_in_the_daemon_table_beside_its_other_keys() {
        let mut config = Config {
            daemon: Some("[web]\nurl_base = \"/orf\"\n".parse().unwrap()),
            ..Config::default()
        };
        let mut form = settings_of(&config);
        assert_eq!(form.web, DaemonWeb::default());
        let before = config.clone();
        apply_settings(&mut config, &form);
        assert_eq!(config, before);

        form.web.port = Some(5040);
        form.web.username = " me ".into();
        form.web.password = "secret".into();
        apply_settings(&mut config, &form);
        let web = &config.daemon.as_ref().unwrap()["web"];
        assert_eq!(web["url_base"].as_str(), Some("/orf"));
        assert_eq!(web["port"].as_integer(), Some(5040));
        assert_eq!(web["authentication"]["username"].as_str(), Some("me"));
        assert_eq!(web["authentication"]["password"].as_str(), Some("secret"));

        // The form never gets the password back; saving it empty keeps the saved one.
        let mut form = settings_of(&config);
        assert!(form.web.has_password);
        assert_eq!(form.web.password, "");
        form.web.port = None;
        apply_settings(&mut config, &form);
        let web = &config.daemon.as_ref().unwrap()["web"];
        assert!(web.get("port").is_none());
        assert_eq!(web["authentication"]["password"].as_str(), Some("secret"));

        // Nothing but the account was in the table: it goes when the account does.
        let mut bare = Config::default();
        let mut form = settings_of(&bare);
        form.web.username = "me".into();
        apply_settings(&mut bare, &form);
        assert!(bare.daemon.is_some());
        form.web.username.clear();
        apply_settings(&mut bare, &form);
        assert_eq!(bare.daemon, None);
    }

    #[test]
    fn the_automation_form_and_the_config_name_the_same_settings() {
        // Their serde forms must stay in step: a key one side lacks would be dropped on a save.
        assert_eq!(
            automation_prefs(&AutomationSettings::default()),
            AutomationPrefs::default()
        );
        let mut config = Config::default();
        config.automation.enabled = true;
        config.automation.library_dir = Some("/music".into());
        config.automation.on_conflict = orf_core::settings::Conflict::Skip;
        config.automation.mpd.push(orf_core::settings::MpdTarget {
            address: "nas:6600".into(),
            password: Some("pw".into()),
            music_dir: Some("/srv/music".into()),
        });
        config
            .automation
            .opensubsonic
            .push(orf_core::settings::SubsonicTarget {
                url: "https://navidrome.lan".into(),
                username: "me".into(),
                password: "pw".into(),
            });
        let form = settings_of(&config);
        assert_eq!(form.automation.on_conflict, crate::model::OnConflict::Skip);
        assert_eq!(
            form.automation.mpd[0].music_dir.as_deref(),
            Some("/srv/music")
        );
        let mut saved = Config::default();
        apply_settings(&mut saved, &form);
        assert_eq!(saved.automation, config.automation);
    }

    #[test]
    fn downloads_land_in_the_folder_the_peer_keeps_them_in() {
        let root = Path::new("/dl");
        assert_eq!(
            album_dir(root, "@@x\\Music\\Artist - Album (1999)\\01 a.flac"),
            Path::new("/dl/Artist - Album (1999)")
        );
        assert_eq!(album_dir(root, "loose.mp3"), root);
        assert_eq!(album_dir(root, "a\\..\\b.mp3"), root);
    }
}
