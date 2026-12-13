// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The seam between the UI and the engine.
//!
//! The UI never touches the engine: it sends [`Command`]s and reads [`Event`]s. A
//! `LocalBackend` runs the engine in this process; a remote backend talks to a daemon.

use futures::channel::mpsc::UnboundedReceiver;

use crate::model::{Command, Event};

/// The server a desktop runs from its own engine (`orfd` inside the process), which its window
/// attaches to over loopback.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Served {
    /// Where the window reaches it, `http://127.0.0.1:port/base`.
    pub url: String,
    /// The key the window signs in with: every right, this computer only, made up for this run.
    pub api_key: String,
    pub port: u16,
    /// `/base` the web UI is served under; empty for the root.
    pub url_base: String,
    /// Whether other computers can reach it, not only this one.
    pub open_to_network: bool,
    /// The user name of the web UI.
    pub username: String,
    /// The password of the web UI when none is configured, made up for this run.
    pub generated_password: Option<String>,
}

pub trait Backend: Send + Sync + 'static {
    /// A new stream of events. The first ones describe the present state (connection,
    /// settings, buddies, lists, wishlist, interests, transfers), then changes follow.
    fn subscribe(&self) -> UnboundedReceiver<Event>;

    /// Asks the backend to do something; the outcome arrives as events.
    fn send(&self, command: Command);

    /// `"local"` when the window runs the engine, `"remote"` when a daemon runs it (the one of
    /// this process included, see [`Backend::served`]).
    fn kind(&self) -> &'static str;

    /// Where the daemon is (`host:port`), for a remote backend.
    fn endpoint(&self) -> Option<String> {
        None
    }

    /// The server of this desktop, when the window is attached to it: the engine then lives
    /// there, not in the window.
    fn served(&self) -> Option<&Served> {
        None
    }
}
