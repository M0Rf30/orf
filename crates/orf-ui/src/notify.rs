// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Desktop notifications (Linux): which events pop one, what they say, and the
//! `org.freedesktop.Notifications` client that shows them.
//!
//! Like Nicotine+, a notification only pops while the window is not in front: not focused, or
//! hidden in the tray. Clicking one (`ActionInvoked` `default`) brings the window forward and
//! opens the place the event is about. Successive notifications with the same key (messages of
//! one user, files finishing in a row) replace each other instead of piling up.

use std::collections::{HashMap, HashSet};

use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui::BackgroundExecutor;
use zbus::Variant;

use crate::app::Screen;
use crate::fmt;
use crate::model::{Transfer, XferState};
use crate::uiprefs::Notifications;

/// What a notification is about, which the preferences switch one by one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    DownloadFile,
    DownloadFolder,
    UploadFile,
    PrivateMessage,
    RoomMention,
    BuddyOnline,
    Automation,
    ShareScan,
}

/// Where a click on a notification takes the window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// The private chat with a user.
    Private(String),
    /// A joined room.
    Room(String),
    /// The profile of a user.
    User(String),
    /// A screen.
    Screen(Screen),
}

/// A notification to show.
#[derive(Clone, Debug)]
pub struct Note {
    pub summary: String,
    /// Plain text; markup characters are escaped when it is sent.
    pub body: String,
    /// Notifications with the same key replace the one shown before.
    pub replace: Option<String>,
    /// The notification spec's category (`im.received`, `transfer.complete`, …).
    pub category: &'static str,
    pub target: Target,
}

/// Whether `kind` is switched on, with the master switch.
#[must_use]
pub fn allows(prefs: &Notifications, kind: Kind) -> bool {
    prefs.enabled
        && match kind {
            Kind::DownloadFile => prefs.download_file,
            Kind::DownloadFolder => prefs.download_folder,
            Kind::UploadFile => prefs.upload_file,
            Kind::PrivateMessage => prefs.private_message,
            Kind::RoomMention => prefs.room_mention,
            Kind::BuddyOnline => prefs.buddy_online,
            Kind::Automation => prefs.automation,
            Kind::ShareScan => prefs.share_scan,
        }
}

/// Whether to pop a notification: the user wants this kind, and the window is not in front.
#[must_use]
pub fn should_pop(prefs: &Notifications, kind: Kind, window_in_front: bool) -> bool {
    !window_in_front && allows(prefs, kind)
}

/// Whether `text` names `me`, ignoring case (what the room view highlights).
#[must_use]
pub fn mentions(text: &str, me: &str) -> bool {
    !me.is_empty() && text.to_lowercase().contains(&me.to_lowercase())
}

/// The transfers of `changed` that are done now and were listed as not done in `before`. One
/// that was not listed yet is not counted: a snapshot of what finished long ago must not
/// notify.
#[must_use]
pub fn finished(before: &[Transfer], changed: &[Transfer]) -> Vec<Transfer> {
    let done: HashSet<&str> = changed
        .iter()
        .filter(|t| t.state == XferState::Done)
        .map(|t| t.key.as_str())
        .collect();
    if done.is_empty() {
        return Vec::new();
    }
    let was_open: HashSet<&str> = before
        .iter()
        .filter(|t| done.contains(t.key.as_str()) && t.state != XferState::Done)
        .map(|t| t.key.as_str())
        .collect();
    changed
        .iter()
        .filter(|t| t.state == XferState::Done && was_open.contains(t.key.as_str()))
        .cloned()
        .collect()
}

/// The name of the folder `done` belongs to when every transfer of that folder (same direction,
/// same user) is done and there is more than one: the folder finished with it.
#[must_use]
pub fn completed_folder(list: &[Transfer], done: &Transfer) -> Option<String> {
    let folder = fmt::folder(&done.path);
    let mut siblings = list
        .iter()
        .filter(|t| t.dir == done.dir && t.user == done.user && fmt::folder(&t.path) == folder);
    let mut count = 0;
    if !siblings.all(|t| {
        count += 1;
        t.state == XferState::Done
    }) {
        return None;
    }
    (count > 1).then(|| fmt::file_name(folder).to_owned())
}

/// Escapes the characters the notification spec's body markup (and the tray tooltip's) treats
/// specially.
#[must_use]
pub fn escape_markup(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[zbus::proxy(
    interface = "org.freedesktop.Notifications",
    default_service = "org.freedesktop.Notifications",
    default_path = "/org/freedesktop/Notifications"
)]
trait NotificationServer {
    #[allow(clippy::too_many_arguments)]
    fn notify(
        &self,
        app_name: &str,
        replaces_id: u32,
        app_icon: &str,
        summary: &str,
        body: &str,
        actions: &[&str],
        hints: HashMap<&str, Variant<'_>>,
        expire_timeout: i32,
    ) -> zbus::Result<u32>;

    #[zbus(signal)]
    fn action_invoked(&self, id: u32, action_key: String) -> zbus::Result<()>;

    #[zbus(signal)]
    fn notification_closed(&self, id: u32, reason: u32) -> zbus::Result<()>;

    #[zbus(signal)]
    fn activation_token(&self, id: u32, activation_token: String) -> zbus::Result<()>;
}

/// What the user did to a notification that asks the window to act.
#[derive(Debug)]
pub struct Clicked {
    pub target: Target,
    /// The token the notification server gave, for the compositor to allow the window forward.
    pub token: Option<String>,
}

/// Sends notifications to the session's notification server.
pub struct Notifier {
    tx: mpsc::UnboundedSender<Note>,
}

impl Notifier {
    /// Connects to the session bus in the background. The clicks come back on the receiver. With
    /// no bus or no server nothing is shown, and the reason is logged once.
    pub fn start(executor: &BackgroundExecutor) -> (Self, mpsc::UnboundedReceiver<Clicked>) {
        let (tx, requests) = mpsc::unbounded();
        let (clicks_tx, clicks) = mpsc::unbounded();
        executor
            .spawn(async move {
                if let Err(error) = serve(requests, clicks_tx).await {
                    tracing::warn!(%error, "desktop notifications are unavailable");
                }
            })
            .detach();
        (Self { tx }, clicks)
    }

    /// Shows `note`, or replaces the one with its key.
    pub fn send(&self, note: Note) {
        // The service ends when the bus is unreachable; then there is nobody to show it to.
        let _ = self.tx.unbounded_send(note);
    }
}

/// The notifications shown and not closed yet are remembered up to this many.
const REMEMBERED: usize = 128;

struct Shown {
    target: Target,
    key: Option<String>,
    token: Option<String>,
}

async fn serve(
    requests: mpsc::UnboundedReceiver<Note>,
    clicks: mpsc::UnboundedSender<Clicked>,
) -> zbus::Result<()> {
    let connection = zbus::Connection::session().await?;
    let proxy = NotificationServerProxy::new(&connection).await?;
    let mut invoked = proxy.receive_action_invoked().await?.fuse();
    let mut closed = proxy.receive_notification_closed().await?.fuse();
    let mut tokens = proxy.receive_activation_token().await?.fuse();
    let mut requests = requests.fuse();
    let open_label = crate::t!("notify-open");
    let mut shown: HashMap<u32, Shown> = HashMap::new();
    let mut by_key: HashMap<String, u32> = HashMap::new();
    loop {
        futures::select! {
            note = requests.next() => {
                let Some(note) = note else { return Ok(()) };
                let replaces = note
                    .replace
                    .as_ref()
                    .and_then(|key| by_key.get(key))
                    .copied()
                    .unwrap_or(0);
                let mut hints: HashMap<&str, Variant<'_>> = HashMap::new();
                hints.insert("desktop-entry", Variant::from(crate::APP_ID));
                hints.insert("category", Variant::from(note.category));
                let sent = proxy
                    .notify(
                        "orf",
                        replaces,
                        crate::APP_ID,
                        &note.summary,
                        &escape_markup(&note.body),
                        &["default", open_label.as_str()],
                        hints,
                        -1,
                    )
                    .await;
                match sent {
                    Ok(id) => {
                        if shown.len() >= REMEMBERED {
                            shown.clear();
                            by_key.clear();
                        }
                        if let Some(key) = &note.replace {
                            by_key.insert(key.clone(), id);
                        }
                        shown.insert(id, Shown { target: note.target, key: note.replace, token: None });
                    }
                    Err(error) => tracing::warn!(%error, "could not show a notification"),
                }
            }
            signal = tokens.next() => {
                if let Some(args) = signal.as_ref().and_then(|s| s.args().ok())
                    && let Some(one) = shown.get_mut(&args.id)
                {
                    one.token = Some(args.activation_token.to_owned());
                }
            }
            signal = invoked.next() => {
                if let Some(args) = signal.as_ref().and_then(|s| s.args().ok())
                    && args.action_key == "default"
                    && let Some(one) = shown.remove(&args.id)
                {
                    if let Some(key) = &one.key {
                        by_key.remove(key);
                    }
                    let _ = clicks.unbounded_send(Clicked { target: one.target, token: one.token });
                }
            }
            signal = closed.next() => {
                if let Some(args) = signal.as_ref().and_then(|s| s.args().ok())
                    && let Some(one) = shown.remove(&args.id)
                    && let Some(key) = one.key
                {
                    by_key.remove(&key);
                }
            }
            complete => return Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Dir;

    fn transfer(key: &str, dir: Dir, user: &str, path: &str, state: XferState) -> Transfer {
        Transfer {
            key: key.into(),
            dir,
            user: user.into(),
            path: path.into(),
            size: 10,
            bytes: 0,
            speed: 0,
            state,
            file: None,
        }
    }

    #[test]
    fn pops_only_when_wanted_and_the_window_is_not_in_front() {
        let prefs = Notifications::default();
        assert!(should_pop(&prefs, Kind::PrivateMessage, false));
        assert!(!should_pop(&prefs, Kind::PrivateMessage, true), "in front");
        assert!(
            !should_pop(&prefs, Kind::UploadFile, false),
            "off by default"
        );
        let silent = Notifications {
            enabled: false,
            ..Notifications::default()
        };
        assert!(
            !should_pop(&silent, Kind::PrivateMessage, false),
            "master switch"
        );
    }

    #[test]
    fn a_mention_ignores_case_and_needs_a_name() {
        assert!(mentions("hello M0RF30!", "m0rf30"));
        assert!(!mentions("hello", "m0rf30"));
        assert!(!mentions("hello", ""));
    }

    #[test]
    fn only_a_transfer_that_was_open_counts_as_finished() {
        let before = vec![
            transfer("a", Dir::Down, "u", "x\\a.flac", XferState::Running),
            transfer("b", Dir::Down, "u", "x\\b.flac", XferState::Done),
        ];
        let changed = vec![
            transfer("a", Dir::Down, "u", "x\\a.flac", XferState::Done),
            transfer("b", Dir::Down, "u", "x\\b.flac", XferState::Done),
            transfer("c", Dir::Down, "u", "x\\c.flac", XferState::Done),
        ];
        let keys: Vec<_> = finished(&before, &changed)
            .into_iter()
            .map(|t| t.key)
            .collect();
        assert_eq!(keys, ["a"], "b was done already and c was never listed");
    }

    #[test]
    fn a_folder_finishes_with_its_last_file() {
        let list = vec![
            transfer("a", Dir::Down, "u", "m\\album\\a.flac", XferState::Done),
            transfer("b", Dir::Down, "u", "m\\album\\b.flac", XferState::Running),
            transfer("c", Dir::Down, "u", "m\\other\\c.flac", XferState::Done),
        ];
        assert_eq!(
            completed_folder(&list, &list[0]),
            None,
            "b is still running"
        );
        assert_eq!(
            completed_folder(&list, &list[2]),
            None,
            "one file is no folder"
        );
        let mut list = list;
        list[1].state = XferState::Done;
        assert_eq!(completed_folder(&list, &list[0]).as_deref(), Some("album"));
    }

    #[test]
    fn markup_is_escaped() {
        assert_eq!(escape_markup("a <b> & c"), "a &lt;b&gt; &amp; c");
    }
}
