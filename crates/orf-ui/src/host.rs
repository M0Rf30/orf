// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The window's place in the Linux desktop: the tray icon, hiding the window in it, and the
//! desktop notifications.
//!
//! gpui-ce can unmap a window (`Window::set_visible`), so the window, the app and the event loop
//! never go away: "hiding to the tray" only unmaps the window, and showing it maps it again.

use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui::AppContext as _;
use gpui::{Context, Window};

use crate::app::{OrfApp, Screen};
use crate::fmt;
use crate::model::{Command, Conn, Dir, Presence, Transfer, XferState};
use crate::notify::{self, Clicked, Kind, Note, Notifier, Target};
use crate::t;
use crate::tray::{self, Labels, TrayIcon, View};

/// The tray icon.
#[derive(Default)]
enum TrayState {
    /// The preferences do not want it.
    #[default]
    Off,
    /// Registering with the desktop.
    Starting,
    /// Registered. `online`: a tray host is displaying it.
    Active { icon: TrayIcon, online: bool },
    /// Registering failed: closing quits as usual until the option is switched off and on.
    Failed,
}

/// What a close request of the window turns into.
#[derive(Debug, PartialEq, Eq)]
pub enum CloseOutcome {
    /// The window closes, and with it the app.
    Close,
    /// The window is hidden in the tray and the app stays.
    HideToTray,
}

impl CloseOutcome {
    /// `close_to_tray`: the option. `tray_holds`: a tray icon is showing, so a hidden window
    /// cannot be lost.
    #[must_use]
    pub fn of(close_to_tray: bool, tray_holds: bool) -> Self {
        if close_to_tray && tray_holds {
            Self::HideToTray
        } else {
            Self::Close
        }
    }
}

/// Everything the desktop integration keeps on the app.
pub struct Host {
    tray: TrayState,
    /// Where the tray's events arrive; the sender goes to each icon that starts.
    tray_tx: mpsc::UnboundedSender<tray::Event>,
    /// The window is hidden in the tray.
    pub(crate) hidden: bool,
    /// The window starts hidden once, when the tray first shows.
    start_hidden: bool,
    /// What the tray shows now, so an unchanged view is not sent again.
    shown: Option<View>,
    notifier: Notifier,
}

impl Host {
    /// A host with no tray yet; the receivers are the tray's events and the notification clicks.
    pub fn new(
        executor: &gpui::BackgroundExecutor,
        start_hidden: bool,
    ) -> (
        Self,
        mpsc::UnboundedReceiver<tray::Event>,
        mpsc::UnboundedReceiver<Clicked>,
    ) {
        let (tray_tx, tray_rx) = mpsc::unbounded();
        let (notifier, clicks) = Notifier::start(executor);
        let host = Self {
            tray: TrayState::Off,
            tray_tx,
            hidden: false,
            start_hidden,
            shown: None,
            notifier,
        };
        (host, tray_rx, clicks)
    }

    fn tray_holds(&self) -> bool {
        matches!(self.tray, TrayState::Active { online: true, .. })
    }
}

impl OrfApp {
    /// Binds the host logic to the window: the close request, the tray and the clicks on
    /// notifications. Runs once, when the window opens.
    pub(crate) fn attach_desktop(
        &mut self,
        window: &mut Window,
        tray_events: mpsc::UnboundedReceiver<tray::Event>,
        clicks: mpsc::UnboundedReceiver<Clicked>,
        cx: &mut Context<Self>,
    ) {
        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            weak.update(cx, |app, cx| app.close_requested(window, cx))
                .unwrap_or(true)
        });
        cx.spawn_in(window, async move |this, cx| {
            let mut events = tray_events;
            while let Some(event) = events.next().await {
                if this
                    .update_in(cx, |app, window, cx| app.tray_event(event, window, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        cx.spawn_in(window, async move |this, cx| {
            let mut clicks = clicks;
            while let Some(click) = clicks.next().await {
                if this
                    .update_in(cx, |app, window, cx| {
                        app.notification_clicked(click, window, cx)
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        if self.prefs.tray {
            self.start_tray(window, cx);
        }
    }

    // -- the tray ------------------------------------------------------------------------------

    fn start_tray(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.host.tray = TrayState::Starting;
        let view = self.tray_view();
        let tx = self.host.tray_tx.clone();
        cx.spawn_in(window, async move |this, cx| {
            let started = TrayIcon::start(tx, view).await;
            let _ = this.update_in(cx, |app, window, cx| app.tray_started(started, window, cx));
        })
        .detach();
    }

    fn tray_started(
        &mut self,
        started: Result<TrayIcon, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match started {
            Ok(icon) => {
                if !self.prefs.tray {
                    // Switched off while it registered.
                    self.host.tray = TrayState::Off;
                    return;
                }
                self.host.tray = TrayState::Active { icon, online: true };
                self.host.shown = None;
                if std::mem::take(&mut self.host.start_hidden) {
                    self.hide_window(window, cx);
                }
                self.sync_tray(cx);
            }
            Err(error) => {
                tracing::warn!("the tray icon is unavailable, closing quits as usual: {error}");
                self.host.tray = TrayState::Failed;
            }
        }
    }

    /// The tray options changed in the preferences: start or remove the icon. Removing it while
    /// the window is hidden shows the window.
    pub(crate) fn tray_pref_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match (&self.host.tray, self.prefs.tray) {
            (TrayState::Off | TrayState::Failed, true) => self.start_tray(window, cx),
            (TrayState::Active { .. } | TrayState::Starting | TrayState::Failed, false) => {
                self.host.tray = TrayState::Off;
                if self.host.hidden {
                    self.show_window(None, window, cx);
                }
            }
            _ => {}
        }
        cx.notify();
    }

    fn tray_event(&mut self, event: tray::Event, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            tray::Event::Command { command, token } => {
                self.tray_command(command, token, window, cx);
            }
            tray::Event::Offline => {
                tracing::warn!("the tray host went away; showing the window");
                if let TrayState::Active { online, .. } = &mut self.host.tray {
                    *online = false;
                }
                self.show_window(None, window, cx);
            }
            tray::Event::Online => {
                if let TrayState::Active { online, .. } = &mut self.host.tray {
                    *online = true;
                }
            }
        }
    }

    fn tray_command(
        &mut self,
        command: tray::Command,
        token: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let token = token.as_deref();
        match command {
            tray::Command::Toggle => {
                if self.host.hidden || !window.is_window_active() {
                    self.show_window(token, window, cx);
                } else {
                    self.hide_window(window, cx);
                }
            }
            tray::Command::Connection => {
                let up = !matches!(self.conn, Conn::Offline | Conn::Failed { .. });
                self.send(if up {
                    Command::Disconnect
                } else {
                    Command::Connect
                });
            }
            tray::Command::PauseUploads => {
                self.send(Command::PauseUploads {
                    paused: !self.uploads_paused,
                });
            }
            tray::Command::Downloads => self.show_screen(Screen::Downloads, token, window, cx),
            tray::Command::Private => self.show_screen(Screen::Private, token, window, cx),
            tray::Command::Preferences => self.show_screen(Screen::Prefs, token, window, cx),
            tray::Command::Quit => cx.quit(),
        }
    }

    fn show_screen(
        &mut self,
        screen: Screen,
        token: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_window(token, window, cx);
        self.go(screen, cx);
    }

    /// What the tray says now: the connection, the transfers and the unread messages.
    fn tray_view(&self) -> View {
        let count = |dir: Dir, wanted: fn(&XferState) -> bool| {
            self.transfers
                .iter()
                .filter(|x| x.dir == dir && wanted(&x.state))
                .count() as i64
        };
        let mut lines = vec![match &self.conn {
            Conn::Online { user } => t!("tray-online", user = notify::escape_markup(user)),
            Conn::Connecting | Conn::Reconnecting { .. } => t!("tray-connecting"),
            Conn::Offline | Conn::Failed { .. } => t!("tray-offline"),
        }];
        let (down, up) = (
            count(Dir::Down, |s| matches!(s, XferState::Running)),
            count(Dir::Up, |s| matches!(s, XferState::Running)),
        );
        let queued = count(Dir::Down, |s| {
            matches!(s, XferState::Requested | XferState::Queued { .. })
        });
        if down + up + queued > 0 {
            lines.push(t!("tray-transfers", down = down, up = up, queued = queued));
        }
        let unread = self.chat.unread();
        if unread > 0 {
            lines.push(t!("tray-unread", n = i64::from(unread)));
        }
        View {
            window_visible: !self.host.hidden,
            connected: !matches!(self.conn, Conn::Offline | Conn::Failed { .. }),
            uploads_held: self.uploads_paused,
            attention: unread > 0,
            tooltip: lines.join("\n"),
            labels: Labels {
                show: t!("tray-show"),
                hide: t!("tray-hide"),
                connect: t!("tray-connect"),
                disconnect: t!("tray-disconnect"),
                hold_uploads: t!("tray-hold-uploads"),
                downloads: t!("tray-downloads"),
                private: t!("tray-private"),
                preferences: t!("tray-preferences"),
                quit: t!("tray-quit"),
            },
        }
    }

    /// Sends the tray what it shows when that changed.
    pub(crate) fn sync_tray(&mut self, cx: &mut Context<Self>) {
        let TrayState::Active { icon, .. } = &self.host.tray else {
            return;
        };
        let view = self.tray_view();
        if self.host.shown.as_ref() == Some(&view) {
            return;
        }
        let updater = icon.updater();
        self.host.shown = Some(view.clone());
        cx.background_spawn(updater.show(view)).detach();
    }

    // -- the window ----------------------------------------------------------------------------

    /// The window's close button: hides the app in the tray when the option says so and a tray
    /// icon is showing; otherwise the window closes and the app quits with it. Returns whether
    /// the window may close.
    fn close_requested(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match CloseOutcome::of(self.prefs.close_to_tray, self.host.tray_holds()) {
            CloseOutcome::HideToTray => {
                self.hide_window(window, cx);
                false
            }
            CloseOutcome::Close => true,
        }
    }

    /// Hides the app in the tray: the window is unmapped while the engine and the tray icon keep
    /// running.
    fn hide_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.host.hidden = true;
        window.set_visible(false);
        self.sync_tray(cx);
    }

    /// Shows the window if it was hidden in the tray and brings it forward, with the activation
    /// token of whatever asked when there is one.
    pub(crate) fn show_window(
        &mut self,
        token: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if std::mem::take(&mut self.host.hidden) {
            window.set_visible(true);
            self.sync_tray(cx);
        }
        crate::instance::raise(window, token);
        cx.notify();
    }

    // -- notifications -------------------------------------------------------------------------

    /// Whether the user is looking at the window: shown and in front.
    fn window_in_front(&self, window: &Window) -> bool {
        !self.host.hidden && window.is_window_active()
    }

    fn pop(&self, kind: Kind, note: Note, window: &Window) {
        if notify::should_pop(
            &self.prefs.notifications,
            kind,
            self.window_in_front(window),
        ) {
            self.host.notifier.send(note);
        }
    }

    /// A private message from `user` arrived.
    pub(crate) fn notify_private(&self, user: &str, text: &str, window: &Window) {
        self.pop(
            Kind::PrivateMessage,
            Note {
                summary: t!("notify-private", user = user),
                body: text.to_owned(),
                replace: Some(format!("private:{user}")),
                category: "im.received",
                target: Target::Private(user.to_owned()),
            },
            window,
        );
    }

    /// A message in `room` by `user` arrived; it notifies when it names us.
    pub(crate) fn notify_room(&self, room: &str, user: &str, text: &str, window: &Window) {
        let me = self
            .conn
            .user()
            .map_or(self.settings.username.as_str(), |user| user);
        if user == me || !notify::mentions(text, me) {
            return;
        }
        self.pop(
            Kind::RoomMention,
            Note {
                summary: t!("notify-room-mention", user = user, room = room),
                body: text.to_owned(),
                replace: Some(format!("room:{room}")),
                category: "im.received",
                target: Target::Room(room.to_owned()),
            },
            window,
        );
    }

    /// `user` changed from `before` to `now`; a buddy that asked for it coming online notifies. The
    /// first sighting is the answer to watching the user, not news.
    pub(crate) fn notify_presence(
        &self,
        user: &str,
        before: Option<Presence>,
        now: Presence,
        window: &Window,
    ) {
        if before != Some(Presence::Offline) || now == Presence::Offline {
            return;
        }
        if !self.buddies.iter().any(|b| b.name == user && b.notify) {
            return;
        }
        self.pop(
            Kind::BuddyOnline,
            Note {
                summary: t!("notify-buddy-online", user = user),
                body: String::new(),
                replace: Some(format!("buddy:{user}")),
                category: "presence.online",
                target: Target::User(user.to_owned()),
            },
            window,
        );
    }

    /// `done` just finished, and `list` is every transfer after it.
    pub(crate) fn notify_finished(&self, done: &[Transfer], list: &[Transfer], window: &Window) {
        let mut folders: Vec<(Dir, &str, &str)> = Vec::new();
        for transfer in done {
            let name = fmt::file_name(&transfer.path);
            let (kind, summary, body, screen) = match transfer.dir {
                Dir::Down => (
                    Kind::DownloadFile,
                    t!("notify-download-finished"),
                    name.to_owned(),
                    Screen::Downloads,
                ),
                Dir::Up => (
                    Kind::UploadFile,
                    t!("notify-upload-finished"),
                    t!(
                        "notify-upload-body",
                        file = name,
                        user = transfer.user.as_str()
                    ),
                    Screen::Uploads,
                ),
            };
            self.pop(
                kind,
                Note {
                    summary,
                    body,
                    replace: Some(format!("transfer:{:?}", transfer.dir)),
                    category: "transfer.complete",
                    target: Target::Screen(screen),
                },
                window,
            );
            let folder = (
                transfer.dir,
                transfer.user.as_str(),
                fmt::folder(&transfer.path),
            );
            if transfer.dir == Dir::Down && !folders.contains(&folder) {
                folders.push(folder);
                if let Some(name) = notify::completed_folder(list, transfer) {
                    self.pop(
                        Kind::DownloadFolder,
                        Note {
                            summary: t!("notify-download-folder"),
                            body: name,
                            replace: None,
                            category: "transfer.complete",
                            target: Target::Screen(Screen::Downloads),
                        },
                        window,
                    );
                }
            }
        }
    }

    /// An automation job ended, or the scan of the shares did; the notice says how.
    pub(crate) fn notify_notice(&self, kind: Kind, title: &str, body: &str, window: &Window) {
        let (summary, screen) = match kind {
            Kind::ShareScan => (t!("notify-scan-finished"), Screen::Stats),
            _ => (title.to_owned(), Screen::Automation),
        };
        self.pop(
            kind,
            Note {
                summary,
                body: body.to_owned(),
                replace: None,
                category: "transfer.complete",
                target: Target::Screen(screen),
            },
            window,
        );
    }

    /// A click on a notification: shows the window and opens what it was about.
    fn notification_clicked(
        &mut self,
        click: Clicked,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_window(click.token.as_deref(), window, cx);
        match click.target {
            Target::Private(user) => {
                self.chat.open_private(&user);
                self.go(Screen::Private, cx);
            }
            Target::Room(room) => {
                self.chat.open_room(&room);
                self.go(Screen::Rooms, cx);
            }
            Target::User(user) => self.open_user(&user, cx),
            Target::Screen(screen) => self.go(screen, cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_hides_only_when_asked_and_the_tray_shows() {
        assert_eq!(CloseOutcome::of(true, true), CloseOutcome::HideToTray);
        assert_eq!(
            CloseOutcome::of(false, true),
            CloseOutcome::Close,
            "option off"
        );
        assert_eq!(
            CloseOutcome::of(true, false),
            CloseOutcome::Close,
            "no tray to find it"
        );
    }
}
