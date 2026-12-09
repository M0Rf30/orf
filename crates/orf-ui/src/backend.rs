// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The seam between the UI and the engine.
//!
//! The UI never touches the engine: it sends [`Command`]s and reads [`Event`]s. A
//! `LocalBackend` runs the engine in this process; a remote backend talks to a daemon.

use futures::channel::mpsc::UnboundedReceiver;

use crate::model::{Command, Event};

pub trait Backend: Send + Sync + 'static {
    /// A new stream of events. The first ones describe the present state (connection,
    /// settings, buddies, lists, wishlist, interests, transfers), then changes follow.
    fn subscribe(&self) -> UnboundedReceiver<Event>;

    /// Asks the backend to do something; the outcome arrives as events.
    fn send(&self, command: Command);

    /// `"local"` when the engine is in this process, `"remote"` when a daemon runs it.
    fn kind(&self) -> &'static str;

    /// Where the daemon is (`host:port`), for a remote backend.
    fn endpoint(&self) -> Option<String> {
        None
    }
}
