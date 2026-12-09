// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

use std::time::Duration;

use orf_api::{SearchResponse, TransferUpdate, UploadUpdate};
use soulseek_rs::{RoomEvent, UserStatus};

/// Something that happened in the engine, as published on [`Engine::subscribe`].
///
/// The channel drops the oldest events for a receiver that falls behind. Use a
/// [`SearchStream`](crate::SearchStream) or a [`Download`](crate::Download) when every item
/// matters.
///
/// [`Engine::subscribe`]: crate::Engine::subscribe
#[derive(Debug, Clone)]
pub enum EngineEvent {
    /// Logged in to the server.
    Connected {
        username: String,
    },
    /// The session ended. The engine reconnects unless the reason says otherwise.
    Disconnected {
        reason: String,
    },
    /// Waiting `delay` before reconnect attempt number `attempt`.
    Reconnecting {
        attempt: u32,
        delay: Duration,
    },
    SearchStarted {
        id: u32,
        query: String,
    },
    SearchResponse {
        id: u32,
        response: SearchResponse,
    },
    /// The search window closed; `responses` peers answered.
    SearchFinished {
        id: u32,
        responses: usize,
    },
    /// One of our downloads changed state.
    Transfer(TransferUpdate),
    /// One of our uploads changed state.
    Upload(UploadUpdate),
    /// A user sent us a private message.
    PrivateMessage {
        user: String,
        text: String,
        /// Unix time the server recorded.
        timestamp: u32,
        /// False for a message replayed from the time we were offline.
        new: bool,
    },
    /// Something happened in the chat rooms we are in.
    Room(RoomEvent),
    /// The server reported a watched user's presence (see [`Engine::watch_user`]).
    ///
    /// [`Engine::watch_user`]: crate::Engine::watch_user
    UserStatus {
        user: String,
        status: UserStatus,
        privileged: bool,
    },
    /// The server reported a user's share statistics.
    UserStats {
        user: String,
        /// Bytes per second, as the server records it.
        average_speed: u32,
        files: u32,
        folders: u32,
    },
}
