// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

use orf_api::{TransferState, UploadState};
use orf_core::{EngineEvent, RoomEvent, UserStatus};
use serde_json::{Value, json};

/// The events a script can subscribe to with `on(name, handler)`, named after the
/// Nicotine+ plugin notifications they correspond to. Every payload is a JSON object with
/// camelCase keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    /// Logged in. `{username}`; Nicotine+'s `server_connect_notification`.
    Connected,
    /// The session ended. `{reason}`; `server_disconnect_notification`.
    Disconnected,
    /// `{user, text, timestamp, new}`; `new` is false for a message replayed from the time we
    /// were offline. `incoming_private_chat_event`.
    PrivateMessage,
    /// `{room, user, text}`; `incoming_public_chat_event`. Our own messages come back too.
    RoomMessage,
    /// We joined a room. `{room, users}`; `join_chatroom_notification`.
    JoinedRoom,
    /// We left a room. `{room}`; `leave_chatroom_notification`.
    LeftRoom,
    /// `{room, user}`; `user_join_chatroom_notification`.
    UserJoinedRoom,
    /// `{room, user}`; `user_leave_chatroom_notification`.
    UserLeftRoom,
    /// `{user, status, privileged}`, `status` being `online`, `away` or `offline`;
    /// `user_status_notification`.
    UserStatus,
    /// `{user, averageSpeed, files, folders}`; `user_stats_notification`.
    UserStats,
    /// `{id, query}`.
    SearchStarted,
    /// One peer answered a search. `{id, user, freeSlot, uploadSpeed, files}`, each file
    /// `{path, size, bitrate, duration, sampleRate, bitDepth}`.
    SearchResponse,
    /// `{id, responses}`.
    SearchFinished,
    /// `{id, user, path, file}`; `file` is where it was saved.
    /// `download_finished_notification`.
    DownloadFinished,
    /// `{id, user, path, reason}`.
    DownloadFailed,
    /// `{user, path, size}`; `upload_finished_notification`.
    UploadFinished,
    /// `{user, path, size, reason}`.
    UploadFailed,
    /// An automation job imported its release. `{jobId, wantId, kind, title, artist, date,
    /// stage, candidate, error, libraryDir}`.
    AutomationJobCompleted,
    /// An automation job gave up. The keys of [`Self::AutomationJobCompleted`]; `error` says why.
    AutomationJobFailed,
}

impl EventKind {
    /// Every event, in the order scripts are told about them.
    pub const ALL: [Self; 19] = [
        Self::Connected,
        Self::Disconnected,
        Self::PrivateMessage,
        Self::RoomMessage,
        Self::JoinedRoom,
        Self::LeftRoom,
        Self::UserJoinedRoom,
        Self::UserLeftRoom,
        Self::UserStatus,
        Self::UserStats,
        Self::SearchStarted,
        Self::SearchResponse,
        Self::SearchFinished,
        Self::DownloadFinished,
        Self::DownloadFailed,
        Self::UploadFinished,
        Self::UploadFailed,
        Self::AutomationJobCompleted,
        Self::AutomationJobFailed,
    ];

    /// The name a script uses.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Connected => "connected",
            Self::Disconnected => "disconnected",
            Self::PrivateMessage => "private_message",
            Self::RoomMessage => "room_message",
            Self::JoinedRoom => "joined_room",
            Self::LeftRoom => "left_room",
            Self::UserJoinedRoom => "user_joined_room",
            Self::UserLeftRoom => "user_left_room",
            Self::UserStatus => "user_status",
            Self::UserStats => "user_stats",
            Self::SearchStarted => "search_started",
            Self::SearchResponse => "search_response",
            Self::SearchFinished => "search_finished",
            Self::DownloadFinished => "download_finished",
            Self::DownloadFailed => "download_failed",
            Self::UploadFinished => "upload_finished",
            Self::UploadFailed => "upload_failed",
            Self::AutomationJobCompleted => "automation_job_completed",
            Self::AutomationJobFailed => "automation_job_failed",
        }
    }

    /// The event called `name`.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }

    /// This event's bit in a subscription mask.
    pub(crate) const fn bit(self) -> u32 {
        1 << self as u32
    }
}

/// Something that happened, as scripts hear of it.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub kind: EventKind,
    /// A JSON object; the keys are listed at [`EventKind`]'s variants.
    pub payload: Value,
}

impl Event {
    #[must_use]
    pub const fn new(kind: EventKind, payload: Value) -> Self {
        Self { kind, payload }
    }

    /// The script event the engine's event stands for, if there is one.
    #[must_use]
    pub fn from_engine(event: &EngineEvent) -> Option<Self> {
        Some(match event {
            EngineEvent::Connected { username } => {
                Self::new(EventKind::Connected, json!({ "username": username }))
            }
            EngineEvent::Disconnected { reason } => {
                Self::new(EventKind::Disconnected, json!({ "reason": reason }))
            }
            EngineEvent::SearchStarted { id, query } => Self::new(
                EventKind::SearchStarted,
                json!({ "id": id, "query": query }),
            ),
            EngineEvent::SearchResponse { id, response } => Self::new(
                EventKind::SearchResponse,
                json!({
                    "id": id,
                    "user": response.user,
                    "freeSlot": response.free_slot,
                    "uploadSpeed": response.upload_speed,
                    "files": response.files.iter().map(|file| json!({
                        "path": file.path,
                        "size": file.size,
                        "bitrate": file.bitrate,
                        "duration": file.duration,
                        "sampleRate": file.sample_rate,
                        "bitDepth": file.bit_depth,
                    })).collect::<Vec<_>>(),
                }),
            ),
            EngineEvent::SearchFinished { id, responses } => Self::new(
                EventKind::SearchFinished,
                json!({ "id": id, "responses": responses }),
            ),
            EngineEvent::Transfer(update) => match &update.state {
                TransferState::Completed { file } => Self::new(
                    EventKind::DownloadFinished,
                    json!({ "id": update.id, "user": update.user, "path": update.path, "file": file }),
                ),
                TransferState::Failed { reason } => Self::new(
                    EventKind::DownloadFailed,
                    json!({ "id": update.id, "user": update.user, "path": update.path, "reason": reason }),
                ),
                TransferState::TimedOut => Self::new(
                    EventKind::DownloadFailed,
                    json!({ "id": update.id, "user": update.user, "path": update.path, "reason": "timed out" }),
                ),
                _ => return None,
            },
            EngineEvent::Upload(update) => match &update.state {
                UploadState::Completed => Self::new(
                    EventKind::UploadFinished,
                    json!({ "user": update.user, "path": update.path, "size": update.size }),
                ),
                UploadState::Failed { reason } => Self::new(
                    EventKind::UploadFailed,
                    json!({ "user": update.user, "path": update.path, "size": update.size, "reason": reason }),
                ),
                _ => return None,
            },
            EngineEvent::PrivateMessage {
                user,
                text,
                timestamp,
                new,
            } => Self::new(
                EventKind::PrivateMessage,
                json!({ "user": user, "text": text, "timestamp": timestamp, "new": new }),
            ),
            EngineEvent::Room(room) => match room {
                RoomEvent::Message {
                    room,
                    username,
                    message,
                } => Self::new(
                    EventKind::RoomMessage,
                    json!({ "room": room, "user": username, "text": message }),
                ),
                RoomEvent::Joined { room, users } => Self::new(
                    EventKind::JoinedRoom,
                    json!({ "room": room, "users": users }),
                ),
                RoomEvent::Left { room } => Self::new(EventKind::LeftRoom, json!({ "room": room })),
                RoomEvent::UserJoined { room, username } => Self::new(
                    EventKind::UserJoinedRoom,
                    json!({ "room": room, "user": username }),
                ),
                RoomEvent::UserLeft { room, username } => Self::new(
                    EventKind::UserLeftRoom,
                    json!({ "room": room, "user": username }),
                ),
                _ => return None,
            },
            EngineEvent::UserStatus {
                user,
                status,
                privileged,
            } => Self::new(
                EventKind::UserStatus,
                json!({
                    "user": user,
                    "status": match status {
                        UserStatus::Offline => "offline",
                        UserStatus::Away => "away",
                        UserStatus::Online => "online",
                    },
                    "privileged": privileged,
                }),
            ),
            EngineEvent::UserStats {
                user,
                average_speed,
                files,
                folders,
            } => Self::new(
                EventKind::UserStats,
                json!({
                    "user": user,
                    "averageSpeed": average_speed,
                    "files": files,
                    "folders": folders,
                }),
            ),
            EngineEvent::Reconnecting { .. } => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_event_has_its_own_name_and_bit() {
        let mut mask = 0_u32;
        for kind in EventKind::ALL {
            assert_eq!(EventKind::from_name(kind.name()), Some(kind));
            assert_eq!(mask & kind.bit(), 0, "{} shares a bit", kind.name());
            mask |= kind.bit();
        }
        assert!(EventKind::from_name("nope").is_none());
    }

    #[test]
    fn engine_events_become_script_events() {
        let message = Event::from_engine(&EngineEvent::PrivateMessage {
            user: "bob".into(),
            text: "hi".into(),
            timestamp: 7,
            new: true,
        })
        .unwrap();
        assert_eq!(message.kind, EventKind::PrivateMessage);
        assert_eq!(
            message.payload,
            json!({"user": "bob", "text": "hi", "timestamp": 7, "new": true})
        );

        let done = Event::from_engine(&EngineEvent::Transfer(orf_api::TransferUpdate {
            id: 3,
            user: "bob".into(),
            path: "a\\b.flac".into(),
            state: TransferState::Completed {
                file: "/dl/b.flac".into(),
            },
        }))
        .unwrap();
        assert_eq!(done.kind, EventKind::DownloadFinished);
        assert_eq!(done.payload["file"], "/dl/b.flac");

        // Progress is not an event.
        assert!(
            Event::from_engine(&EngineEvent::Transfer(orf_api::TransferUpdate {
                id: 3,
                user: "bob".into(),
                path: "x".into(),
                state: TransferState::Queued,
            }))
            .is_none()
        );
    }
}
