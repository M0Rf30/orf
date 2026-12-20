// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The window: its state, the shell around the screens (title bar, rail, buddies, status bar),
//! the overlays and how backend events reach the screens.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use crate::theme::px;
use futures::StreamExt as _;
use gpui::prelude::*;
use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Pixels, Point, Render, SharedString, StatefulInteractiveElement, Styled, Window,
    actions, anchored, deferred, div, relative,
};

use crate::backend::Backend;
use crate::fmt;
use crate::model::{
    Buddy, Clear, Command, Conn, Dir, Event, Lists, Notice, NoticeKind, PortReport, Presence,
    Settings, Statistics, Transfer, Wish,
};
use crate::screens::{
    automation::AutomationScreen,
    browse::BrowseScreen,
    buddies::BuddyPane,
    chat::ChatScreen,
    connect::ConnectScreen,
    interests::InterestsScreen,
    logview::LogScreen,
    prefs::PrefsScreen,
    search::SearchScreen,
    transfers::{TransfersScreen, TxOp},
    user::UserScreen,
    wishlist::WishScreen,
};
use crate::t;
use crate::theme::{FONT_DISPLAY, Theme, ThemeExt, font_ui, metric, size};
use crate::uiprefs::UiPrefs;
use crate::widgets::{
    Avatar, Icon, IconButton, Menu, MenuItem, StringTone, TextExt, Toast, caps, dot, icon, string,
};

actions!(
    orf,
    [
        Quit,
        ToggleTheme,
        FocusSearch,
        CloseOverlay,
        OpenPreferences,
        NextTab,
        CloseTab,
        ZoomIn,
        ZoomOut,
        ZoomReset,
        ShowShortcuts
    ]
);

/// The daemon refused the credentials: whoever owns the window asks for them again.
pub struct SignedOut;

impl gpui::EventEmitter<SignedOut> for OrfApp {}

/// The width below which the window is a phone's: a bottom tab bar, a single column, cards in
/// place of tables (DESIGN.md, Responsive).
pub(crate) const PHONE_WIDTH: f32 = 760.0;

/// Whether `window` is narrow enough for the phone layout.
pub(crate) fn is_phone(window: &Window) -> bool {
    window.viewport_size().width < px(PHONE_WIDTH)
}

/// A place in the rail.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Screen {
    Search,
    Wishlist,
    Interests,
    Downloads,
    Uploads,
    Streams,
    Automation,
    Browse,
    User,
    Rooms,
    Private,
    Prefs,
    Log,
    Stats,
}

impl Screen {
    pub const ALL: [Screen; 14] = [
        Screen::Search,
        Screen::Wishlist,
        Screen::Interests,
        Screen::Downloads,
        Screen::Uploads,
        Screen::Streams,
        Screen::Automation,
        Screen::Browse,
        Screen::User,
        Screen::Rooms,
        Screen::Private,
        Screen::Prefs,
        Screen::Log,
        Screen::Stats,
    ];

    /// The name saved in `ui.json`.
    #[must_use]
    pub fn id(self) -> &'static str {
        match self {
            Self::Search => "search",
            Self::Wishlist => "wishlist",
            Self::Interests => "interests",
            Self::Downloads => "downloads",
            Self::Uploads => "uploads",
            Self::Streams => "streams",
            Self::Automation => "automation",
            Self::Browse => "browse",
            Self::User => "user",
            Self::Rooms => "rooms",
            Self::Private => "private",
            Self::Prefs => "prefs",
            Self::Log => "log",
            Self::Stats => "stats",
        }
    }

    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|screen| screen.id() == id)
    }

    #[must_use]
    pub fn icon(self) -> Icon {
        match self {
            Self::Search => Icon::Search,
            Self::Wishlist => Icon::Star,
            Self::Interests => Icon::Heart,
            Self::Downloads => Icon::Download,
            Self::Uploads => Icon::Upload,
            Self::Streams => Icon::Stream,
            Self::Automation => Icon::Auto,
            Self::Browse => Icon::Browse,
            Self::User => Icon::User,
            Self::Rooms => Icon::Hash,
            Self::Private => Icon::Chat,
            Self::Prefs => Icon::Gear,
            Self::Log => Icon::Log,
            Self::Stats => Icon::Stats,
        }
    }

    #[must_use]
    pub fn label(self) -> String {
        match self {
            Self::Search => t!("nav-search"),
            Self::Wishlist => t!("nav-wishlist"),
            Self::Interests => t!("nav-interests"),
            Self::Downloads => t!("nav-downloads"),
            Self::Uploads => t!("nav-uploads"),
            Self::Streams => t!("nav-streams"),
            Self::Automation => t!("nav-automation"),
            Self::Browse => t!("nav-browse"),
            Self::User => t!("nav-user"),
            Self::Rooms => t!("nav-rooms"),
            Self::Private => t!("nav-private"),
            Self::Prefs => t!("nav-prefs"),
            Self::Log => t!("nav-log"),
            Self::Stats => t!("nav-stats"),
        }
    }
}

/// Something a menu entry, a button in a menu or a keyboard shortcut does.
#[derive(Clone, Debug)]
pub enum Act {
    /// Downloads of (user, peer path, size).
    Download(Vec<(String, String, u64)>),
    Browse(String),
    UserInfo(String),
    Message(String),
    Copy(String),
    AddBuddy(String),
    Ban(String),
    Ignore(String),
    /// Does `op` to the transfers under the keys that it applies to, at once.
    Transfers(TxOp, Vec<String>),
    /// The same, after asking when it would stop transfers that are not over.
    AskTransfers(TxOp, Vec<String>),
    /// Takes the transfers of a direction that are over off the list.
    ClearList(Dir, Clear),
    /// Holds or releases the upload queue.
    PauseUploads(bool),
    RemoveWish(String),
    /// Hands a wish to automation as a want that searches its text.
    WantWish(String),
    /// Opens a file with the desktop's default application.
    OpenFile(String),
    /// Opens the folder that holds a file.
    OpenFolder(String),
    Go(Screen),
    /// Chooses the `n`-th entry of the dropdown that is open.
    Choose(u8, usize),
    /// Streams the files and plays the first.
    Play(Vec<(String, String, u64)>),
}

/// One entry of a menu, as data.
#[derive(Clone, Debug)]
pub struct MenuEntry {
    pub icon: Option<Icon>,
    pub label: String,
    pub kbd: Option<String>,
    pub danger: bool,
    pub separator: bool,
    pub act: Option<Act>,
}

impl MenuEntry {
    pub fn new(icon: Icon, label: impl Into<String>, act: Act) -> Self {
        Self {
            icon: Some(icon),
            label: label.into(),
            kbd: None,
            danger: false,
            separator: false,
            act: Some(act),
        }
    }

    pub fn plain(label: impl Into<String>, act: Act) -> Self {
        Self {
            icon: None,
            ..Self::new(Icon::Check, label, act)
        }
    }

    pub fn separator() -> Self {
        Self {
            icon: None,
            label: String::new(),
            kbd: None,
            danger: false,
            separator: true,
            act: None,
        }
    }

    pub fn danger(mut self) -> Self {
        self.danger = true;
        self
    }

    pub fn kbd(mut self, kbd: &str) -> Self {
        self.kbd = Some(kbd.to_owned());
        self
    }
}

/// What floats above the screens.
pub enum Overlay {
    None,
    Menu {
        at: Point<Pixels>,
        entries: Vec<MenuEntry>,
    },
    /// The "add a wish" dialog.
    AddWish,
    /// A question before transfers are stopped.
    Confirm(crate::screens::transfers::Confirm),
    /// The list of keyboard shortcuts.
    Shortcuts,
}

struct ToastItem {
    id: u64,
    icon: Icon,
    text: String,
}

/// How long auto-browse waits after a user comes online: their shares need a moment to be ready,
/// and the server may send a wrong port at first (Nicotine+ waits the same).
const AUTO_BROWSE_DELAY: Duration = Duration::from_secs(30);

/// The one window of the app.
pub struct OrfApp {
    pub(crate) backend: Arc<dyn Backend>,
    pub(crate) prefs: UiPrefs,
    /// The scale the window is drawn at: a percent, or none to follow the system.
    pub(crate) scale: Option<u16>,
    /// The scale in use last frame; the lists measure their rows again when it changes.
    drawn_scale: f32,
    /// `ORF_UI_SCALE` fixes the scale for this run; the saved one does not replace it.
    scale_pinned: bool,
    /// Bumped by each scale change; a save waits until the user stops pressing.
    scale_saves: u64,
    pub(crate) screen: Screen,
    pub(crate) seed: crate::seed::Seed,
    pub(crate) focus: FocusHandle,

    pub(crate) conn: Conn,
    pub(crate) speeds: (u64, u64),
    pub(crate) settings: Settings,
    pub(crate) settings_loaded: bool,
    pub(crate) port: Option<PortReport>,
    pub(crate) transfers: Vec<Transfer>,
    /// Whether the upload queue is held.
    pub(crate) uploads_paused: bool,
    pub(crate) streams: Vec<crate::model::StreamRow>,
    /// The tray icon, the window hidden in it and the desktop notifications.
    #[cfg(target_os = "linux")]
    pub(crate) host: crate::host::Host,
    pub(crate) buddies: Vec<Buddy>,
    pub(crate) presence: HashMap<String, Presence>,
    /// The users auto-browse has seen come online this session, each with the number of the
    /// visit, so a timer of an earlier visit does nothing.
    auto_browse: HashMap<String, u64>,
    auto_browse_visits: u64,
    pub(crate) lists: Lists,
    pub(crate) wishes: Vec<Wish>,
    pub(crate) stats: Statistics,

    pub(crate) overlay: Overlay,
    toasts: Vec<ToastItem>,
    next_toast: u64,
    /// The toast that counts the downloads finished in a row, and how many it counts.
    finished_toast: Option<(u64, i64)>,
    /// The `slsk://` links that wait for the connection: browsing needs the session.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) waiting_links: Vec<crate::fmt::SlskLink>,
    /// Why this run does not serve the API and the web UI though the preferences ask for it
    /// (the port is in use, say).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) serve_error: Option<String>,

    pub(crate) connect: ConnectScreen,
    pub(crate) search: SearchScreen,
    pub(crate) transfers_view: TransfersScreen,
    pub(crate) browse: BrowseScreen,
    pub(crate) user: UserScreen,
    pub(crate) chat: ChatScreen,
    pub(crate) buddy_pane: BuddyPane,
    pub(crate) interests: InterestsScreen,
    pub(crate) wishlist: WishScreen,
    pub(crate) automation: AutomationScreen,
    pub(crate) prefs_view: PrefsScreen,
    pub(crate) log_view: LogScreen,
}

/// Registers the key bindings of the window.
pub fn bind_keys(cx: &mut App) {
    use gpui::KeyBinding;
    crate::widgets::input::bind_keys(cx);
    cx.bind_keys([
        KeyBinding::new("ctrl-q", Quit, Some("Orf")),
        KeyBinding::new("ctrl-,", OpenPreferences, Some("Orf")),
        KeyBinding::new("ctrl-f", FocusSearch, Some("Orf")),
        KeyBinding::new("ctrl-k", FocusSearch, Some("Orf")),
        KeyBinding::new("ctrl-t", ToggleTheme, Some("Orf")),
        KeyBinding::new("escape", CloseOverlay, Some("Orf")),
        KeyBinding::new("ctrl-w", CloseTab, Some("Orf")),
        KeyBinding::new("ctrl-tab", NextTab, Some("Orf")),
        KeyBinding::new("ctrl-=", ZoomIn, Some("Orf")),
        KeyBinding::new("ctrl-+", ZoomIn, Some("Orf")),
        KeyBinding::new("ctrl-shift-=", ZoomIn, Some("Orf")),
        KeyBinding::new("ctrl-shift-+", ZoomIn, Some("Orf")),
        KeyBinding::new("ctrl--", ZoomOut, Some("Orf")),
        KeyBinding::new("ctrl-_", ZoomOut, Some("Orf")),
        KeyBinding::new("ctrl-0", ZoomReset, Some("Orf")),
        KeyBinding::new("ctrl-/", ShowShortcuts, Some("Orf")),
    ]);
}

impl OrfApp {
    pub fn new(
        backend: Arc<dyn Backend>,
        prefs: UiPrefs,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let screen = Screen::from_id(&prefs.screen).unwrap_or(Screen::Search);
        let mut rx = backend.subscribe();
        cx.spawn_in(window, async move |this, cx| {
            while let Some(first) = rx.next().await {
                let mut batch = vec![first];
                while let Ok(event) = rx.try_recv() {
                    batch.push(event);
                }
                if this
                    .update_in(cx, |app, window, cx| {
                        for event in batch {
                            app.apply(event, window, cx);
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        // Results and speeds arrive faster than anyone reads them: redraw a few times a second.
        cx.spawn(async move |this, cx| {
            let mut tick = 0u32;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                tick = tick.wrapping_add(1);
                let alive = this
                    .update(cx, |app, cx| {
                        // The counters and the uptime move on their own: while the page is
                        // open, read them again every second.
                        if app.screen == Screen::Stats && tick.is_multiple_of(4) {
                            app.send(Command::RefreshStatistics);
                        }
                        #[cfg(target_os = "linux")]
                        if tick.is_multiple_of(4) {
                            app.sync_tray(cx);
                        }
                        if app.search.busy()
                            || app
                                .transfers
                                .iter()
                                .any(|x| x.state == crate::model::XferState::Running)
                        {
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        })
        .detach();
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let scale = prefs.scale;
        crate::theme::set_scale(scale.unwrap_or(100));
        #[cfg(target_os = "linux")]
        let (host, tray_events, clicks) =
            crate::host::Host::new(cx.background_executor(), prefs.start_in_tray);
        #[allow(unused_mut)] // only the Linux desktop attaches to the window
        let mut app = Self {
            backend,
            scale,
            drawn_scale: crate::theme::scale(),
            scale_pinned: crate::uiprefs::scale_pinned(),
            scale_saves: 0,
            screen,
            focus,
            conn: Conn::Offline,
            seed: crate::seed::Seed::from_env(),
            speeds: (0, 0),
            settings: Settings::default(),
            settings_loaded: false,
            port: None,
            transfers: Vec::new(),
            uploads_paused: false,
            streams: Vec::new(),
            #[cfg(target_os = "linux")]
            host,
            buddies: Vec::new(),
            presence: HashMap::new(),
            auto_browse: HashMap::new(),
            auto_browse_visits: 0,
            lists: Lists::default(),
            wishes: Vec::new(),
            stats: Statistics::default(),
            overlay: Overlay::None,
            toasts: Vec::new(),
            next_toast: 0,
            finished_toast: None,
            #[cfg(not(target_arch = "wasm32"))]
            waiting_links: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            serve_error: None,
            connect: ConnectScreen::new(cx),
            search: SearchScreen::new(cx),
            transfers_view: TransfersScreen::new(cx),
            browse: BrowseScreen::new(cx),
            user: UserScreen::new(cx),
            chat: ChatScreen::new(cx),
            buddy_pane: BuddyPane::new(cx),
            interests: InterestsScreen::new(cx),
            wishlist: WishScreen::new(cx),
            automation: AutomationScreen::new(cx),
            prefs_view: {
                let mut view = PrefsScreen::new(cx);
                view.load_remote(&prefs.remote, cx);
                view
            },
            log_view: {
                let mut view = LogScreen::new();
                view.set_debug(prefs.log_level == "debug");
                view
            },
            prefs,
        };
        #[cfg(target_os = "linux")]
        app.attach_desktop(window, tray_events, clicks, cx);
        app
    }

    pub(crate) fn send(&self, command: Command) {
        self.backend.send(command);
    }

    // ── navigation ────────────────────────────────────────────────────────────────────────

    pub(crate) fn go(&mut self, screen: Screen, cx: &mut Context<Self>) {
        if self.screen != screen {
            self.screen = screen;
            self.prefs.screen = screen.id().to_owned();
            self.prefs.save();
        }
        self.overlay = Overlay::None;
        cx.notify();
    }

    /// Draws the whole window at `scale` (a percent; none follows the system) from the next
    /// frame, remembers it and, a moment after the last change, saves it with the settings.
    pub(crate) fn set_scale(&mut self, scale: Option<u16>, cx: &mut Context<Self>) {
        if self.scale == scale {
            return;
        }
        self.scale = scale;
        self.settings.ui_scale = scale;
        self.prefs_view.draft.ui_scale = scale;
        self.prefs.scale = scale;
        self.prefs.save();
        crate::theme::set_scale(scale.unwrap_or(100));
        self.scale_saves += 1;
        let saves = self.scale_saves;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(700))
                .await;
            this.update(cx, |app, _| {
                if app.scale_saves == saves {
                    app.send(Command::SetScale { percent: app.scale });
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Ctrl+= and Ctrl+-: the next step of the scale up or down.
    fn zoom(&mut self, up: bool, cx: &mut Context<Self>) {
        match crate::theme::step_scale(self.scale, up) {
            Some(next) => {
                self.set_scale(Some(next), cx);
                self.toast(
                    Icon::Search,
                    t!("toast-scale", percent = i64::from(next)),
                    cx,
                );
            }
            None => {
                let edge = i64::from(if up { 200 } else { 75 });
                self.toast(Icon::Info, t!("toast-scale-limit", percent = edge), cx);
            }
        }
    }

    pub(crate) fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        crate::system_look::toggle_theme(&mut self.prefs, cx);
    }

    // ── events ────────────────────────────────────────────────────────────────────────────

    fn apply(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            Event::Conn(conn) => {
                let was_online = self.conn.is_online();
                self.connect.on_conn(&conn, was_online);
                if !conn.is_online() && was_online {
                    self.search.on_offline();
                    self.auto_browse.clear();
                }
                if conn.is_online() && !was_online {
                    self.send(Command::CheckPort);
                    self.send(Command::RefreshRooms);
                    for command in self.seed.on_online() {
                        self.send(command);
                    }
                    if let Some(query) = self.seed.first_query() {
                        let back = self.screen;
                        self.search.query.set_text(&query, cx);
                        self.start_search(&query, false, window, cx);
                        self.go(back, cx);
                    }
                }
                let came_online = conn.is_online() && !was_online;
                self.conn = conn;
                if came_online {
                    self.watch_auto_browse();
                    #[cfg(not(target_arch = "wasm32"))]
                    self.open_waiting_links(cx);
                }
            }
            Event::SearchStarted { id, query } => self.search.on_started(id, &query, cx),
            Event::SearchResponse { id, response } => {
                let (downloads, first) = self.seed.on_response(&response);
                for command in downloads {
                    self.send(command);
                }
                if first {
                    self.browse.open(&response.user, &self.backend, cx);
                    self.user.open(&response.user, &self.backend);
                }
                self.search.on_response(id, response);
            }
            Event::SearchFinished { id, responses } => self.search.on_finished(id, responses),
            Event::Transfers(changed) => {
                #[cfg(target_os = "linux")]
                let done = crate::notify::finished(&self.transfers, &changed);
                merge_transfers(&mut self.transfers, changed);
                #[cfg(target_os = "linux")]
                if !done.is_empty() {
                    self.notify_finished(&done, &self.transfers, window);
                }
                self.transfers_view.dirty = true;
            }
            Event::UploadsPaused(paused) => self.uploads_paused = paused,
            Event::Streams(rows) => self.streams = rows,
            Event::TransfersRemoved(keys) => {
                let gone: HashSet<&str> = keys.iter().map(String::as_str).collect();
                self.transfers.retain(|t| !gone.contains(t.key.as_str()));
                self.transfers_view.dirty = true;
            }
            Event::Speeds { down, up } => self.speeds = (down, up),
            Event::Browse { user, result } => {
                if self.browse.on_result(&user, result) {
                    self.toast(Icon::Info, t!("toast-link-missing", user = user), cx);
                }
            }
            Event::Profile { user, result } => self.user.on_profile(&user, result),
            Event::PrivateMessage(message) => {
                let from = message.user.clone();
                let mine = message.mine;
                let text = message.text.clone();
                let showing = self.screen == Screen::Private;
                self.chat.on_private(message, showing);
                #[cfg(target_os = "linux")]
                if !mine {
                    self.notify_private(&from, &text, window);
                }
                if !mine && !showing {
                    self.notify(
                        Notice {
                            kind: NoticeKind::Message,
                            title: from,
                            body: text,
                        },
                        cx,
                    );
                }
            }
            Event::Room(change) => {
                #[cfg(target_os = "linux")]
                if let crate::model::RoomChange::Message { room, user, text } = &change {
                    self.notify_room(room, user, text, window);
                }
                self.chat.on_room(change);
            }
            Event::Presence {
                user,
                presence,
                privileged: _,
            } => {
                #[cfg(target_os = "linux")]
                self.notify_presence(&user, self.presence.get(&user).copied(), presence, window);
                self.auto_browse_presence(&user, presence, cx);
                self.presence.insert(user, presence);
            }
            Event::UserStats {
                user,
                speed,
                files,
                folders,
            } => {
                self.user.on_stats(&user, speed, files, folders);
            }
            Event::Buddies(buddies) => self.buddies = buddies,
            Event::Lists(lists) => self.lists = lists,
            Event::Wishlist(wishes) => self.wishes = wishes,
            Event::Wants(wants) => self.automation.set_wants(wants),
            Event::Want(want) => self.automation.set_want(want),
            Event::WantRemoved(id) => self.automation.remove_want(id),
            Event::Jobs(jobs) => self.automation.set_jobs(jobs),
            Event::Job(job) => {
                if let Some(notice) = self.automation.set_job(job) {
                    #[cfg(target_os = "linux")]
                    self.notify_notice(
                        crate::notify::Kind::Automation,
                        &notice.title,
                        &notice.body,
                        window,
                    );
                    self.notify(notice, cx);
                }
            }
            Event::JobRemoved(id) => self.automation.remove_job(id),
            Event::JobDetail(detail) => self.automation.set_detail(detail),
            Event::Candidates { job_id, candidates } => {
                self.automation.set_candidates(job_id, candidates);
            }
            Event::MusicBrainzHits {
                kind,
                query,
                result,
            } => self.automation.set_hits(kind, &query, result),
            Event::AutomationStatus(status) => self.automation.status = Some(status),
            Event::AutomationError(error) => self.automation.set_error(error),
            Event::Scripts(result) => self.prefs_view.scripts.set(result),
            Event::NowPlayingPreview(result) => self.prefs_view.now_playing.on_preview(result),
            Event::Deliveries(deliveries) => self.prefs_view.integrations.on_deliveries(deliveries),
            Event::WebhookTested(result) => {
                match &result {
                    Ok(d) if d.ok => self.toast(
                        Icon::Check,
                        t!("toast-webhook-ok", name = d.name.clone()),
                        cx,
                    ),
                    Ok(d) => self.toast(
                        Icon::Alert,
                        t!("toast-webhook-failed", name = d.name.clone()),
                        cx,
                    ),
                    Err(error) => self.toast(Icon::Alert, error.clone(), cx),
                }
                self.prefs_view.integrations.on_tested(result);
            }
            Event::Interests(interests) => self.interests.on_interests(interests),
            Event::Recommendations(result) => self.interests.on_recommendations(result),
            Event::ItemInsight { item, result } => self.interests.on_item_insight(item, result),
            Event::Settings(settings) => {
                if !self.scale_pinned && settings.ui_scale != self.scale {
                    self.scale = settings.ui_scale;
                    self.prefs.scale = settings.ui_scale;
                    self.prefs.save();
                    crate::theme::set_scale(self.scale.unwrap_or(100));
                }
                self.settings = *settings;
                self.settings_loaded = true;
                if self.settings.helpers.auto_browse.enabled {
                    self.watch_auto_browse();
                } else {
                    self.auto_browse.clear();
                }
                self.prefs_view.load(&self.settings, cx);
                self.connect.load(&self.settings, cx);
                self.auto_connect();
            }
            Event::SettingsSaved(result) => {
                self.prefs_view.on_saved(&result);
                match result {
                    Ok(()) => self.toast(Icon::Check, t!("toast-settings-saved"), cx),
                    Err(error) => self.toast(Icon::Alert, error, cx),
                }
            }
            Event::Port(report) => self.port = Some(report),
            Event::Log(line) => self.log_view.push(line),
            Event::Statistics(stats) => self.stats = stats,
            Event::Notice(notice) => {
                #[cfg(target_os = "linux")]
                if notice.kind == NoticeKind::Scan {
                    self.notify_notice(
                        crate::notify::Kind::ShareScan,
                        &notice.title,
                        &notice.body,
                        window,
                    );
                }
                self.notify(notice, cx);
            }
            Event::SignedOut => cx.emit(SignedOut),
        }
        let _ = window;
        cx.notify();
    }

    /// Auto-browse: asks to be told when the users of its list come online, if it is on and
    /// the connection is up.
    fn watch_auto_browse(&self) {
        let auto = &self.settings.helpers.auto_browse;
        if !auto.enabled || !self.conn.is_online() {
            return;
        }
        for user in &auto.users {
            self.send(Command::WatchUser { user: user.clone() });
        }
    }

    /// Auto-browse: a user of its list that comes online is browsed after a pause, once per
    /// session; one that goes offline is forgotten.
    fn auto_browse_presence(&mut self, user: &str, presence: Presence, cx: &mut Context<Self>) {
        if presence == Presence::Offline {
            self.auto_browse.remove(user);
            return;
        }
        if !self.auto_browse_listed(user) || self.auto_browse.contains_key(user) {
            return;
        }
        self.auto_browse_visits += 1;
        let visit = self.auto_browse_visits;
        self.auto_browse.insert(user.to_owned(), visit);
        let user = user.to_owned();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(AUTO_BROWSE_DELAY).await;
            this.update(cx, |app, cx| {
                if app.auto_browse.get(&user) == Some(&visit) && app.auto_browse_listed(&user) {
                    app.browse.open_in_background(&user, &app.backend, cx);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Whether auto-browse is on, in the saved settings, and `user` is in its list.
    fn auto_browse_listed(&self, user: &str) -> bool {
        let auto = &self.settings.helpers.auto_browse;
        auto.enabled && auto.users.iter().any(|listed| listed == user)
    }

    fn auto_connect(&mut self) {
        if self.settings.has_account() && !self.connect.started {
            self.connect.started = true;
            self.send(Command::Connect);
        }
    }

    fn notify(&mut self, notice: Notice, cx: &mut Context<Self>) {
        let icon = match notice.kind {
            NoticeKind::Error => Icon::Alert,
            NoticeKind::Success | NoticeKind::Download | NoticeKind::Scan => Icon::Check,
            NoticeKind::Message => Icon::Chat,
            NoticeKind::Info => Icon::Info,
        };
        let text = if notice.body.is_empty() {
            notice.title.clone()
        } else {
            format!("{}: {}", notice.title, notice.body)
        };
        // A folder that finishes file by file would fill the corner: one toast counts them.
        if notice.kind == NoticeKind::Download {
            if let Some((id, n)) = self.finished_toast
                && let Some(toast) = self.toasts.iter_mut().find(|toast| toast.id == id)
            {
                let n = n + 1;
                toast.text = t!("toast-downloads-finished", n = n);
                self.finished_toast = Some((id, n));
                cx.notify();
                return;
            }
            self.toast(icon, text, cx);
            self.finished_toast = Some((self.next_toast, 1));
            return;
        }
        self.toast(icon, text, cx);
    }

    /// Says why the desktop does not serve this run, once, and keeps it for the Daemon page.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn say_serve_failed(&mut self, error: Option<String>, cx: &mut Context<Self>) {
        let Some(error) = error else { return };
        self.toast(Icon::Alert, t!("serve-failed", error = error.clone()), cx);
        self.serve_error = Some(error);
    }

    pub(crate) fn toast(&mut self, icon: Icon, text: impl Into<String>, cx: &mut Context<Self>) {
        self.next_toast += 1;
        let id = self.next_toast;
        self.toasts.push(ToastItem {
            id,
            icon,
            text: text.into(),
        });
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(5)).await;
            this.update(cx, |app, cx| {
                app.toasts.retain(|toast| toast.id != id);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    // ── actions ───────────────────────────────────────────────────────────────────────────

    pub(crate) fn act(&mut self, act: Act, window: &mut Window, cx: &mut Context<Self>) {
        self.overlay = Overlay::None;
        match act {
            Act::Download(files) => {
                let n = files.len();
                for (user, path, size) in files {
                    self.send(Command::Download { user, path, size });
                }
                self.toast(Icon::Download, t!("toast-queued", n = n as i64), cx);
            }
            Act::Browse(user) => self.open_browse(&user, window, cx),
            Act::UserInfo(user) => self.open_user(&user, cx),
            Act::Message(user) => {
                self.chat.open_private(&user);
                self.go(Screen::Private, cx);
            }
            Act::Copy(text) => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                self.toast(Icon::Copy, t!("toast-copied"), cx);
            }
            Act::AddBuddy(user) => {
                self.toast(Icon::Star, t!("toast-buddy-added", user = user.clone()), cx);
                self.send(Command::AddBuddy { user });
            }
            Act::Ban(user) => {
                self.toast(Icon::Ban, t!("toast-banned", user = user.clone()), cx);
                self.send(Command::Ban { user });
            }
            Act::Ignore(user) => {
                self.toast(Icon::EyeOff, t!("toast-ignored", user = user.clone()), cx);
                self.send(Command::Ignore { user });
            }
            Act::Transfers(op, keys) => self.run_transfers(op, &keys, cx),
            Act::AskTransfers(op, keys) => self.ask_transfers(op, keys, false, cx),
            Act::ClearList(dir, which) => self.clear_list(dir, which, cx),
            Act::PauseUploads(paused) => {
                self.send(Command::PauseUploads { paused });
                self.toast(
                    if paused { Icon::Pause } else { Icon::Play },
                    if paused {
                        t!("toast-uploads-held")
                    } else {
                        t!("toast-uploads-released")
                    },
                    cx,
                );
            }
            Act::RemoveWish(query) => {
                self.toast(Icon::Trash, t!("toast-wishes-removed", n = 1), cx);
                self.send(Command::RemoveWish { query });
            }
            Act::WantWish(query) => {
                self.send(Command::AddWant {
                    kind: orf_api::v1::WantKind::Query,
                    target: query,
                });
                self.automation.pane_wants();
                self.go(Screen::Automation, cx);
            }
            Act::OpenFile(path) => crate::desktop::open_path(&path),
            Act::OpenFolder(path) => {
                let folder = std::path::Path::new(&path)
                    .parent()
                    .map_or(path.clone(), |p| p.to_string_lossy().into_owned());
                crate::desktop::open_path(&folder);
            }
            Act::Go(screen) => self.go(screen, cx),
            Act::Choose(which, index) => self.choose(which, index, cx),
            Act::Play(files) => {
                self.send(Command::Play { files });
                self.go(Screen::Streams, cx);
            }
        }
        cx.notify();
    }

    pub(crate) fn open_browse(&mut self, user: &str, window: &mut Window, cx: &mut Context<Self>) {
        let _ = window;
        self.browse.open(user, &self.backend, cx);
        self.go(Screen::Browse, cx);
    }

    pub(crate) fn open_user(&mut self, user: &str, cx: &mut Context<Self>) {
        self.user.open(user, &self.backend);
        self.go(Screen::User, cx);
    }

    pub(crate) fn open_menu(
        &mut self,
        at: Point<Pixels>,
        entries: Vec<MenuEntry>,
        cx: &mut Context<Self>,
    ) {
        self.overlay = Overlay::Menu { at, entries };
        cx.notify();
    }

    /// Esc: closes what floats; with nothing open, empties the selection of a list.
    fn escape(&mut self, cx: &mut Context<Self>) {
        if matches!(self.overlay, Overlay::None) {
            if matches!(self.screen, Screen::Downloads | Screen::Uploads)
                && !self.transfers_view.sel.is_empty()
            {
                self.transfers_view.sel.clear();
                cx.notify();
            } else if self.screen == Screen::Wishlist && !self.wishlist.sel_is_empty() {
                self.wishlist.sel_clear();
                cx.notify();
            }
        } else {
            self.close_overlay(cx);
        }
    }

    fn toggle_shortcuts(&mut self, cx: &mut Context<Self>) {
        self.overlay = if matches!(self.overlay, Overlay::Shortcuts) {
            Overlay::None
        } else {
            Overlay::Shortcuts
        };
        cx.notify();
    }

    /// The keys no action and no text field took: the lists and the questions.
    fn key_down(&mut self, ev: &gpui::KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match &self.overlay {
            Overlay::Confirm(_) => {
                if ev.keystroke.key == "enter" {
                    if let Overlay::Confirm(confirm) =
                        std::mem::replace(&mut self.overlay, Overlay::None)
                    {
                        self.run_transfers(confirm.op, &confirm.keys, cx);
                    }
                    cx.notify();
                }
            }
            Overlay::None => match self.screen {
                Screen::Downloads | Screen::Uploads => self.transfers_key(ev, window, cx),
                Screen::Wishlist => self.wishlist_key(ev, window, cx),
                _ => {}
            },
            _ => {}
        }
    }

    pub(crate) fn close_overlay(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.overlay, Overlay::None) {
            self.overlay = Overlay::None;
            cx.notify();
        }
    }

    /// The user menu used wherever a name is shown.
    pub(crate) fn user_menu(&self, user: &str) -> Vec<MenuEntry> {
        let is_buddy = self.buddies.iter().any(|b| b.name == user);
        let mut entries = vec![
            MenuEntry::new(
                Icon::Browse,
                t!("menu-browse"),
                Act::Browse(user.to_owned()),
            ),
            MenuEntry::new(
                Icon::User,
                t!("menu-user-info"),
                Act::UserInfo(user.to_owned()),
            ),
            MenuEntry::new(
                Icon::Chat,
                t!("menu-message"),
                Act::Message(user.to_owned()),
            ),
        ];
        if !is_buddy {
            entries.push(MenuEntry::new(
                Icon::UserPlus,
                t!("menu-add-buddy"),
                Act::AddBuddy(user.to_owned()),
            ));
        }
        entries.push(MenuEntry::separator());
        entries.push(MenuEntry::new(
            Icon::EyeOff,
            t!("menu-ignore"),
            Act::Ignore(user.to_owned()),
        ));
        entries.push(MenuEntry::new(Icon::Ban, t!("menu-ban"), Act::Ban(user.to_owned())).danger());
        entries
    }

    // ── render ────────────────────────────────────────────────────────────────────────────

    fn render_titlebar(&self, cx: &mut Context<Self>, bare: bool, phone: bool) -> impl IntoElement {
        let t = cx.theme().clone();
        let me_name = self
            .conn
            .user()
            .map_or_else(|| self.settings.username.clone(), str::to_owned);
        let engine_name = match (self.backend.served(), self.backend.endpoint()) {
            (Some(_), Some(host)) => crate::t!("engine-served", host = host),
            (_, Some(host)) => crate::t!("engine-remote", host = host),
            (_, None) => t!("engine-local"),
        };
        let (dot_color, engine_text) = match &self.conn {
            Conn::Online { .. } => (t.success, engine_name),
            Conn::Connecting | Conn::Reconnecting { .. } => (t.warn, engine_name),
            _ => (t.danger, engine_name),
        };
        let theme_icon = if t.dark { Icon::Sun } else { Icon::Moon };
        let mut bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(12.0))
            .h(px(if phone {
                metric::TITLEBAR_PHONE
            } else {
                metric::TITLEBAR
            }))
            .pl(px(16.0))
            .pr(px(12.0))
            .bg(t.titlebar)
            .border_b_1()
            .border_color(t.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(9.0))
                    .when(!phone, |el| el.w(px(metric::RAIL - 16.0 - 12.0)))
                    .child(crate::widgets::mark(26.0, t.fg, t.accent))
                    .child(
                        div()
                            .font_family(FONT_DISPLAY)
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_size(px(22.0))
                            .line_height(relative(1.0))
                            .text_color(t.fg)
                            .child("orf"),
                    ),
            );
        if phone && !bare {
            // The engine's pill shrinks to its dot; the status bar is gone with the rest.
            bar = bar.child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(32.0))
                    .border_1()
                    .border_color(t.border)
                    .rounded_full()
                    .bg(t.panel)
                    .child(dot(dot_color, 8.0)),
            );
        } else if !bare {
            bar = bar.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .h(px(28.0))
                    .px(px(10.0))
                    .border_1()
                    .border_color(t.border)
                    .rounded_full()
                    .bg(t.panel)
                    .text_size(px(size::XS))
                    .text_color(t.fg_2)
                    .child(dot(dot_color, 8.0))
                    .child(engine_text),
            );
        }
        bar = bar.child(div().flex_1());
        if !bare && !phone {
            let (down, up) = if self.conn.is_online() {
                self.speeds
            } else {
                (0, 0)
            };
            let speed = |arrow: &'static str, value: u64, t: &Theme| {
                div().flex().gap(px(4.0)).child(arrow).child(
                    div().medium().num().text_color(t.fg).child(if value == 0 {
                        "0".to_owned()
                    } else {
                        fmt::speed(value)
                    }),
                )
            };
            bar = bar.child(
                div()
                    .flex()
                    .gap(px(14.0))
                    .text_size(px(size::XS))
                    .text_color(t.muted)
                    .child(speed("↓", down, &t))
                    .child(speed("↑", up, &t)),
            );
        }
        bar = bar.child(
            IconButton::new("theme", theme_icon)
                .tooltip(t!("tip-theme"))
                .on_click(cx.listener(|app, _, _, cx| app.toggle_theme(cx))),
        );
        if !bare && !phone {
            bar = bar
                .child(
                    IconButton::new("gear", Icon::Gear)
                        .tooltip(t!("nav-prefs"))
                        .on(self.screen == Screen::Prefs)
                        .on_click(cx.listener(|app, _, _, cx| app.go(Screen::Prefs, cx))),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .text_size(px(size::XS))
                        .text_color(t.fg)
                        .when(!me_name.is_empty(), |el| {
                            el.child(Avatar::new(me_name.clone()).size(24.0))
                                .child(me_name.clone())
                        }),
                );
        }
        // A window attached to an orfd signed in to it; the server of this desktop asks for none.
        // Kept on the gate cards too: signing out is a way out of "disconnected".
        if self.backend.served().is_none() && self.backend.endpoint().is_some() {
            bar = bar.child(
                IconButton::new("sign-out", Icon::SignOut)
                    .tooltip(t!("pref-sign-out"))
                    .on_click(cx.listener(|app, _, _, _| app.send(Command::SignOut))),
            );
        }
        bar
    }

    fn nav_count(&self, screen: Screen) -> Option<(String, bool)> {
        let active = |dir: Dir| {
            self.transfers
                .iter()
                .filter(|x| x.dir == dir && x.state.is_active())
                .count()
        };
        let (n, live) = match screen {
            Screen::Search => (self.search.tab_count(), false),
            Screen::Wishlist => (self.wishes.len(), false),
            Screen::Downloads => (active(Dir::Down), true),
            Screen::Uploads => (active(Dir::Up), true),
            Screen::Rooms => (self.chat.joined_count(), false),
            Screen::Private => (self.chat.unread() as usize, true),
            _ => return None,
        };
        (n > 0).then(|| (n.to_string(), live))
    }

    fn nav_item(&self, screen: Screen, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let on = self.screen == screen;
        let count = self.nav_count(screen);
        div()
            .id(SharedString::from(format!("nav-{}", screen.id())))
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.0))
            .h(px(32.0))
            .pl(px(12.0))
            .pr(px(10.0))
            .rounded(px(metric::RADIUS_SM))
            .cursor_pointer()
            .text_size(px(size::SM))
            .medium()
            .text_color(if on { t.fg } else { t.muted })
            .when(on, |el| {
                el.bg(t.surface_3).child(
                    div()
                        .absolute()
                        .left_0()
                        .top(px(6.0))
                        .bottom(px(6.0))
                        .w(px(2.0))
                        .rounded(px(1.0))
                        .bg(t.accent),
                )
            })
            .when(!on, |el| el.hover(|s| s.bg(t.surface_2).text_color(t.fg)))
            .child(icon(screen.icon(), 18.0, if on { t.fg } else { t.muted }))
            .child(screen.label())
            .when_some(count, |el, (n, live)| {
                el.child(div().flex_1()).child(
                    div()
                        .text_size(px(size::XS))
                        .font_weight(if live {
                            gpui::FontWeight::MEDIUM
                        } else {
                            gpui::FontWeight::NORMAL
                        })
                        .text_color(if live { t.accent_fg } else { t.meta })
                        .child(n),
                )
            })
            .on_click(cx.listener(move |app, _, _, cx| app.go(screen, cx)))
    }

    fn render_rail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let group = |label: String, first: bool| {
            div()
                .flex_none()
                .px(px(10.0))
                .pt(px(if first { 0.0 } else { 12.0 }))
                .pb(px(4.0))
                .child(caps(label, &t))
        };
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(metric::RAIL))
            .h_full()
            .bg(t.surface)
            .pt(px(12.0))
            .px(px(8.0))
            .pb(px(8.0))
            .gap(px(2.0))
            .overflow_hidden()
            .child(group(t!("nav-find"), true))
            .child(self.nav_item(Screen::Search, cx))
            .child(self.nav_item(Screen::Wishlist, cx))
            .child(self.nav_item(Screen::Interests, cx))
            .child(group(t!("nav-transfers"), false))
            .child(self.nav_item(Screen::Downloads, cx))
            .child(self.nav_item(Screen::Uploads, cx))
            .child(self.nav_item(Screen::Streams, cx))
            .child(self.nav_item(Screen::Automation, cx))
            .child(group(t!("nav-people"), false))
            .child(self.nav_item(Screen::Browse, cx))
            .child(self.nav_item(Screen::User, cx))
            .child(self.nav_item(Screen::Rooms, cx))
            .child(self.nav_item(Screen::Private, cx))
            .child(div().flex_1())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .border_t_1()
                    .border_color(t.border)
                    .pt(px(8.0))
                    .child(self.nav_item(Screen::Prefs, cx))
                    .child(self.nav_item(Screen::Log, cx))
                    .child(self.nav_item(Screen::Stats, cx)),
            )
    }

    /// The phone's navigation: five places along the bottom, the rest under "More".
    fn render_tabbar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let main = [
            Screen::Search,
            Screen::Downloads,
            Screen::Streams,
            Screen::Rooms,
        ];
        let on_chat = matches!(self.screen, Screen::Rooms | Screen::Private);
        let on_main = main.contains(&self.screen) || on_chat;
        let tab =
            |id: &'static str, icon_kind: Icon, label: String, on: bool, badge: Option<String>| {
                div()
                    .id(id)
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap(px(2.0))
                    .h_full()
                    .cursor_pointer()
                    .text_size(px(size::MICRO))
                    .medium()
                    .text_color(if on { t.fg } else { t.muted })
                    .when(on, |el| {
                        el.child(
                            div()
                                .absolute()
                                .top_0()
                                .w(px(28.0))
                                .h(px(2.0))
                                .rounded(px(1.0))
                                .bg(t.accent),
                        )
                    })
                    .child(
                        div()
                            .relative()
                            .child(icon(icon_kind, 22.0, if on { t.fg } else { t.muted }))
                            .when_some(badge, |el, text| {
                                el.child(
                                    div()
                                        .absolute()
                                        .top(px(-4.0))
                                        .left(px(14.0))
                                        .px(px(4.0))
                                        .rounded_full()
                                        .bg(t.accent)
                                        .text_size(px(9.0))
                                        .text_color(t.accent_fg)
                                        .child(text),
                                )
                            }),
                    )
                    .child(label)
            };
        let width = window.viewport_size().width;
        let height = window.viewport_size().height;
        let mut bar = div()
            .flex()
            .flex_none()
            .h(px(metric::TABBAR_PHONE))
            .bg(t.surface)
            .border_t_1()
            .border_color(t.border);
        for screen in main {
            let on = if screen == Screen::Rooms {
                on_chat
            } else {
                self.screen == screen
            };
            let badge = match screen {
                Screen::Downloads => self.nav_count(Screen::Downloads).map(|(n, _)| n),
                Screen::Rooms => self.nav_count(Screen::Private).map(|(n, _)| n),
                _ => None,
            };
            let label = if screen == Screen::Rooms {
                t!("nav-chat")
            } else {
                screen.label()
            };
            bar = bar.child(
                tab(screen.id(), screen.icon(), label, on, badge)
                    .on_click(cx.listener(move |app, _, _, cx| app.go(screen, cx))),
            );
        }
        bar.child(
            tab("more", Icon::Menu, t!("nav-more"), !on_main, None).on_click(cx.listener(
                move |app, _, _, cx| {
                    let entries = [
                        Screen::Wishlist,
                        Screen::Interests,
                        Screen::Uploads,
                        Screen::Automation,
                        Screen::Browse,
                        Screen::User,
                        Screen::Private,
                        Screen::Prefs,
                        Screen::Log,
                        Screen::Stats,
                    ]
                    .into_iter()
                    .map(|screen| MenuEntry::new(screen.icon(), screen.label(), Act::Go(screen)))
                    .collect();
                    let at = Point {
                        x: width,
                        y: height - px(metric::TABBAR_PHONE),
                    };
                    app.open_menu(at, entries, cx);
                },
            )),
        )
    }

    fn render_status(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        let item =
            |children: Vec<AnyElement>| div().flex().items_center().gap(px(6.0)).children(children);
        let (dot_color, text, rest) = match &self.conn {
            Conn::Online { .. } => (t.success, t!("status-connected"), String::new()),
            Conn::Connecting => (t.warn, t!("status-connecting"), String::new()),
            Conn::Reconnecting { attempt, secs } => (
                t.warn,
                t!("status-reconnecting"),
                t!(
                    "status-attempt",
                    attempt = i64::from(*attempt),
                    secs = *secs as i64
                ),
            ),
            Conn::Failed { reason } => (t.danger, t!("status-offline"), reason.clone()),
            Conn::Offline => (t.danger, t!("status-offline"), String::new()),
        };
        let port = match (&self.port, self.conn.is_online()) {
            (Some(report), true) if report.ok => item(vec![
                icon(Icon::Check, 14.0, t.success).into_any_element(),
                div()
                    .text_color(t.muted)
                    .child(t!(
                        "status-port-open",
                        port = i64::from(self.settings.listen_port)
                    ))
                    .into_any_element(),
            ]),
            (Some(_), true) => item(vec![
                icon(Icon::Alert, 14.0, t.warn).into_any_element(),
                div()
                    .child(t!(
                        "status-port-closed",
                        port = i64::from(self.settings.listen_port)
                    ))
                    .into_any_element(),
            ]),
            _ => item(vec![
                icon(Icon::Alert, 14.0, t.meta).into_any_element(),
                div().child(t!("status-port-unknown")).into_any_element(),
            ]),
        };
        let mini = self
            .transfers
            .iter()
            .find(|x| x.dir == Dir::Down && x.state == crate::model::XferState::Running);
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(16.0))
            .h(px(metric::STATUS))
            .px(px(12.0))
            .bg(t.surface)
            .border_t_1()
            .border_color(t.border)
            .text_size(px(size::XS))
            .text_color(t.muted)
            .overflow_hidden()
            .child(item(vec![
                dot(dot_color, 8.0).into_any_element(),
                div()
                    .medium()
                    .text_color(t.fg_2)
                    .child(text)
                    .into_any_element(),
                div().child(rest).into_any_element(),
            ]))
            .child(port)
            .when_some(mini, |el, x| {
                el.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(icon(Icon::Stream, 14.0, t.accent))
                        .child(
                            div()
                                .text_color(t.fg)
                                .max_w(px(260.0))
                                .truncate()
                                .child(fmt::file_name(&x.path).to_owned()),
                        )
                        .child(div().w(px(80.0)).child(string(
                            x.fraction(),
                            StringTone::Active,
                            false,
                            &t,
                        )))
                        .child(div().num().child(format!("{:.0}%", x.fraction() * 100.0))),
                )
            })
            .child(div().flex_1())
            .child(
                div()
                    .id("status-shortcuts")
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .cursor_pointer()
                    .hover(|s| s.text_color(t.fg))
                    .tooltip(crate::widgets::tip(t!("shortcuts-title")))
                    .child(crate::widgets::kbd("Ctrl+/", &t))
                    .child(t!("status-shortcuts"))
                    .on_click(cx.listener(|app, _, _, cx| app.toggle_shortcuts(cx))),
            )
            .child(item(vec![
                div()
                    .child(if cfg!(target_arch = "wasm32") {
                        t!("status-browser")
                    } else {
                        t!("status-desktop")
                    })
                    .into_any_element(),
            ]))
            .child(item(vec![
                div()
                    .child(format!("orf {}", env!("CARGO_PKG_VERSION")))
                    .into_any_element(),
            ]))
    }

    fn render_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        match &self.overlay {
            Overlay::None => None,
            Overlay::Menu { at, entries } => {
                let mut menu = Menu::new("menu");
                for entry in entries {
                    if entry.separator {
                        menu = menu.item(MenuItem::separator());
                        continue;
                    }
                    let mut item = MenuItem::new(entry.label.clone());
                    if let Some(i) = entry.icon {
                        item = item.icon(i);
                    }
                    if let Some(k) = &entry.kbd {
                        item = item.kbd(k.clone());
                    }
                    if entry.danger {
                        item = item.danger();
                    }
                    if let Some(act) = entry.act.clone() {
                        let me = cx.entity();
                        item = item.on_select(move |window, cx| {
                            me.update(cx, |app, cx| app.act(act.clone(), window, cx));
                        });
                    }
                    menu = menu.item(item);
                }
                Some(
                    self.scrim_with(
                        deferred(
                            anchored()
                                .position(*at)
                                .snap_to_window_with_margin(px(8.0))
                                .child(menu),
                        )
                        .into_any_element(),
                        false,
                        cx,
                    ),
                )
            }
            Overlay::AddWish => Some(self.scrim_with(self.render_add_wish(cx), true, cx)),
            Overlay::Confirm(confirm) => {
                Some(self.scrim_with(self.render_confirm(confirm, cx), true, cx))
            }
            Overlay::Shortcuts => Some(self.scrim_with(self.render_shortcuts(cx), true, cx)),
        }
    }

    /// A full-window layer that closes the overlay when clicked outside `child`.
    fn scrim_with(&self, child: AnyElement, dim: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.theme().clone();
        deferred(
            div()
                .id("scrim")
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .when(dim, |el| el.bg(t.overlay))
                .occlude()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|app, _, _, cx| app.close_overlay(cx)),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|app, _, _, cx| app.close_overlay(cx)),
                )
                .child(child),
        )
        .into_any_element()
    }

    fn render_toasts(&self, cx: &mut Context<Self>, phone: bool) -> impl IntoElement {
        div()
            .absolute()
            .right(px(16.0))
            .bottom(px(if phone {
                metric::TABBAR_PHONE
            } else {
                metric::STATUS
            } + if self.screen == Screen::Prefs {
                // The page's own footer holds the Apply buttons: the toasts stay above it.
                64.0
            } else {
                12.0
            }))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .children(
                self.toasts
                    .iter()
                    .map(|toast| Toast::new(toast.icon, toast.text.clone())),
            )
            .when(self.toasts.is_empty(), |el| el.hidden())
            .text_color(cx.theme().fg)
    }

    fn render_screen(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        match self.screen {
            Screen::Search => self.render_search(window, cx),
            Screen::Wishlist => self.render_wishlist(window, cx),
            Screen::Interests => self.render_interests(window, cx),
            Screen::Downloads => self.render_transfers(Dir::Down, window, cx),
            Screen::Uploads => self.render_transfers(Dir::Up, window, cx),
            Screen::Streams => self.render_streams(cx),
            Screen::Automation => self.render_automation(window, cx),
            Screen::Browse => self.render_browse(window, cx),
            Screen::User => self.render_user(window, cx),
            Screen::Rooms => self.render_rooms(window, cx),
            Screen::Private => self.render_private(window, cx),
            Screen::Prefs => self.render_prefs(window, cx),
            Screen::Log => self.render_log(window, cx),
            Screen::Stats => self.render_stats(cx),
        }
    }
}

impl OrfApp {
    /// Makes the drawing code, the rem size and the lists agree with the scale in use.
    fn apply_scale(&mut self, window: &mut Window) {
        let scale = crate::theme::scale();
        window.set_rem_size(gpui::px(16.0 * scale));
        if (scale - self.drawn_scale).abs() > f32::EPSILON {
            self.drawn_scale = scale;
            // Rows were measured at the old scale.
            self.search.remeasure();
            self.transfers_view.remeasure();
            self.chat.remeasure();
            self.log_view.remeasure();
        }
    }
}

impl Render for OrfApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme().clone();
        self.apply_scale(window);
        let gate = self.render_gate(window, cx);
        let phone = is_phone(window);
        let root = div()
            .id("orf")
            .key_context("Orf")
            .track_focus(&self.focus)
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .overflow_hidden()
            .bg(t.bg)
            .text_color(t.fg_2)
            .font_family(font_ui())
            .text_size(px(size::SM))
            .line_height(relative(1.45))
            .on_action(cx.listener(|_, _: &Quit, _, cx| cx.quit()))
            .on_action(cx.listener(|app, _: &ToggleTheme, _, cx| app.toggle_theme(cx)))
            .on_action(cx.listener(|app, _: &OpenPreferences, _, cx| app.go(Screen::Prefs, cx)))
            .on_action(cx.listener(|app, _: &CloseOverlay, _, cx| app.escape(cx)))
            .on_action(cx.listener(|app, _: &ShowShortcuts, _, cx| app.toggle_shortcuts(cx)))
            .on_key_down(cx.listener(|app, ev: &gpui::KeyDownEvent, window, cx| {
                app.key_down(ev, window, cx);
            }))
            .on_action(cx.listener(|app, _: &ZoomIn, _, cx| app.zoom(true, cx)))
            .on_action(cx.listener(|app, _: &ZoomOut, _, cx| app.zoom(false, cx)))
            .on_action(cx.listener(|app, _: &ZoomReset, _, cx| {
                app.set_scale(None, cx);
                app.toast(Icon::Search, t!("toast-scale-system"), cx);
            }))
            .on_action(cx.listener(|app, _: &FocusSearch, window, cx| {
                app.go(Screen::Search, cx);
                app.search.focus_query(window, cx);
            }))
            .on_action(cx.listener(|app, _: &CloseTab, _, cx| {
                if app.screen == Screen::Search {
                    app.search.close_tab(app.search.active, &app.backend, cx);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|app, _: &NextTab, _, cx| {
                if app.screen == Screen::Search {
                    app.search.next_tab(cx);
                    cx.notify();
                }
            }))
            .child(self.render_titlebar(cx, gate.is_some(), phone));
        let root = match gate {
            Some(card) => root.child(card),
            None => {
                let content = self.render_screen(window, cx);
                let buddies = matches!(self.screen, Screen::Interests | Screen::Private)
                    .then(|| self.render_buddy_pane(window, cx));
                if phone {
                    let tabbar = self.render_tabbar(window, cx);
                    return root
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .min_h_0()
                                .relative()
                                .overflow_hidden()
                                .bg(t.panel)
                                .child(content),
                        )
                        .child(tabbar)
                        .children(self.render_overlay(cx))
                        .child(self.render_toasts(cx, true));
                }
                root.child(
                    div()
                        .flex()
                        .flex_1()
                        .min_h_0()
                        .gap(px(1.0))
                        .bg(t.bg)
                        .child(self.render_rail(cx))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .min_h_0()
                                .relative()
                                .overflow_hidden()
                                .bg(t.panel)
                                .child(content),
                        )
                        .children(buddies),
                )
                .child(self.render_status(cx))
            }
        };
        root.children(self.render_overlay(cx))
            .child(self.render_toasts(cx, false))
    }
}

/// Takes the changed transfers into the list: the known ones are replaced where they are, the
/// new ones appended. A whole list arrives after a batch action or a resync, so the lookup is
/// one map, not a scan per transfer.
fn merge_transfers(list: &mut Vec<Transfer>, changed: Vec<Transfer>) {
    // One progress update: a scan beats building a map.
    if let [_] = changed.as_slice() {
        for transfer in changed {
            match list.iter_mut().find(|t| t.key == transfer.key) {
                Some(existing) => *existing = transfer,
                None => list.push(transfer),
            }
        }
        return;
    }
    let mut at: HashMap<String, usize> = list
        .iter()
        .enumerate()
        .map(|(index, t)| (t.key.clone(), index))
        .collect();
    for transfer in changed {
        match at.get(&transfer.key) {
            Some(&index) => list[index] = transfer,
            None => {
                at.insert(transfer.key.clone(), list.len());
                list.push(transfer);
            }
        }
    }
}

/// The font and colour a screen starts from: its own `div` per screen fills the content area.
pub(crate) fn screen_root() -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .size_full()
}

/// Builds the handler for something a widget callback does to the app.
pub(crate) fn act_on<F>(cx: &Context<OrfApp>, f: F) -> impl Fn(&mut Window, &mut App) + 'static
where
    F: Fn(&mut OrfApp, &mut Window, &mut Context<OrfApp>) + 'static,
{
    let me: Entity<OrfApp> = cx.entity();
    move |window, cx| {
        me.update(cx, |app, cx| f(app, window, cx));
    }
}

/// Like [`act_on`], for a widget that reports an index.
pub(crate) fn act_on_index<F>(
    cx: &Context<OrfApp>,
    f: F,
) -> impl Fn(usize, &mut Window, &mut App) + 'static
where
    F: Fn(&mut OrfApp, usize, &mut Window, &mut Context<OrfApp>) + 'static,
{
    let me: Entity<OrfApp> = cx.entity();
    move |index, window, cx| {
        me.update(cx, |app, cx| f(app, index, window, cx));
    }
}

/// Like [`act_on`], for a range slider that reports its two ends.
pub(crate) fn act_on_range<F>(
    cx: &Context<OrfApp>,
    f: F,
) -> impl Fn(f32, f32, &mut Window, &mut App) + 'static
where
    F: Fn(&mut OrfApp, f32, f32, &mut Window, &mut Context<OrfApp>) + 'static,
{
    let me: Entity<OrfApp> = cx.entity();
    move |lo, hi, window, cx| {
        me.update(cx, |app, cx| f(app, lo, hi, window, cx));
    }
}
