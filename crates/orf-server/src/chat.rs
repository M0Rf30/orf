// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Chat the daemon keeps: private messages and rooms. One task follows the engine's events,
//! records them in the store and tells the listeners.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use orf_api::v1::{JoinedRoom, Presence, PrivateMessage, RoomMessage, ServerEvent};
use orf_core::store::{MessageKind, MessageRecord, NewMessage};
use orf_core::{EngineEvent, RoomEvent, UserStatus};
use serde_json::json;
use tokio::sync::broadcast::error::RecvError;

use crate::daemon::Daemon;
use crate::error::ApiError;
use crate::slskd::dto;
use crate::time;

/// What the daemon knows of a room it joined.
#[derive(Debug, Clone, Default)]
pub struct RoomView {
    pub operators: Vec<String>,
    pub private: bool,
}

#[derive(Default)]
pub struct Chat {
    rooms: Mutex<BTreeMap<String, RoomView>>,
}

impl Chat {
    fn rooms(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, RoomView>> {
        self.rooms.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The rooms we are in.
    #[must_use]
    pub fn joined(&self) -> Vec<String> {
        self.rooms().keys().cloned().collect()
    }

    #[must_use]
    pub fn view(&self, room: &str) -> Option<RoomView> {
        self.rooms().get(room).cloned()
    }
}

#[must_use]
pub fn private_message(record: &MessageRecord) -> PrivateMessage {
    PrivateMessage {
        id: record.id,
        user: record.peer.clone(),
        text: record.text.clone(),
        incoming: record.incoming,
        at: record.sent_at,
        read: record.read,
    }
}

#[must_use]
pub fn room_message(record: &MessageRecord, own: &str) -> RoomMessage {
    RoomMessage {
        room: record.room.clone().unwrap_or_default(),
        user: record.peer.clone(),
        text: record.text.clone(),
        at: record.sent_at,
        own: record.peer == own,
    }
}

impl Daemon {
    /// Our own user name, empty before the first login.
    #[must_use]
    pub fn own_name(&self) -> String {
        self.config().username.clone().unwrap_or_default()
    }

    /// Asks the server to keep us told about every buddy, which it answers with status and
    /// statistics events.
    pub async fn watch_buddies(&self) {
        let Ok(buddies) = self.db(|store| store.users(true)).await else {
            return;
        };
        for buddy in buddies {
            let _ = self.engine.watch_user(&buddy.username);
        }
    }

    /// Sends a private message and records it.
    pub async fn send_private(&self, user: &str, text: &str) -> Result<MessageRecord, ApiError> {
        if text.trim().is_empty() {
            return Err(ApiError::bad_request("the message must not be blank"));
        }
        self.engine.send_private_message(user, text)?;
        let new = NewMessage {
            kind: MessageKind::Private,
            peer: user.to_owned(),
            room: None,
            text: text.to_owned(),
            incoming: false,
            sent_at: time::now_secs(),
            server_id: None,
        };
        let peer = user.to_owned();
        self.db(move |store| {
            store.insert_message(&new)?;
            Ok(store.private_messages(&peer, 1)?.pop())
        })
        .await?
        .ok_or_else(|| ApiError::internal("the message was not recorded"))
    }

    /// A joined room as the API shows it.
    pub fn joined_room(&self, name: &str) -> JoinedRoom {
        JoinedRoom {
            name: name.to_owned(),
            users: self.engine.room_members(name).unwrap_or_default(),
            tickers: self.engine.room_tickers(name).unwrap_or_default(),
        }
    }

    async fn on_private(&self, user: String, text: String, timestamp: u32) {
        let sent_at = i64::from(timestamp);
        let (peer, body) = (user.clone(), text.clone());
        // A message the server held for us arrives again after a reconnect; keep it once.
        let known = self
            .db(move |store| {
                Ok(store
                    .private_messages(&peer, 50)?
                    .iter()
                    .any(|m| m.incoming && m.sent_at == sent_at && m.text == body))
            })
            .await
            .unwrap_or(false);
        if known {
            return;
        }
        let new = NewMessage {
            kind: MessageKind::Private,
            peer: user.clone(),
            room: None,
            text,
            incoming: true,
            sent_at,
            server_id: None,
        };
        let peer = user.clone();
        let Ok(Some(record)) = self
            .db(move |store| {
                store.insert_message(&new)?;
                Ok(store.private_messages(&peer, 1)?.pop())
            })
            .await
        else {
            return;
        };
        self.publish(ServerEvent::PrivateMessage {
            message: private_message(&record),
        });
        self.bus
            .raise(
                "PrivateMessageReceived",
                json!({"message": dto::private_message(&record, &self.own_name())}),
            )
            .await;
    }

    async fn on_room_message(&self, room: String, user: String, text: String) {
        let new = NewMessage {
            kind: MessageKind::Room,
            peer: user,
            room: Some(room.clone()),
            text,
            incoming: true,
            sent_at: time::now_secs(),
            server_id: None,
        };
        let Ok(Some(record)) = self
            .db(move |store| {
                store.insert_message(&new)?;
                Ok(store.room_messages(&room, 1)?.pop())
            })
            .await
        else {
            return;
        };
        let own = self.own_name();
        self.publish(ServerEvent::RoomMessage {
            message: room_message(&record, &own),
        });
        self.bus
            .raise(
                "RoomMessageReceived",
                json!({"message": dto::room_message(&record, &own)}),
            )
            .await;
    }

    fn on_room(&self, event: RoomEvent) -> Option<(String, String, String)> {
        match event {
            RoomEvent::Joined { room, .. } => {
                let private = self
                    .engine
                    .private_rooms()
                    .is_ok_and(|rooms| rooms.contains(&room));
                self.chat.rooms().entry(room.clone()).or_default().private = private;
                self.publish(ServerEvent::RoomJoined {
                    room: self.joined_room(&room),
                });
            }
            RoomEvent::Left { room } => {
                self.chat.rooms().remove(&room);
                self.publish(ServerEvent::RoomLeft { name: room });
            }
            RoomEvent::UserJoined { room, username } => {
                self.publish(ServerEvent::RoomUserJoined {
                    room,
                    user: username,
                });
            }
            RoomEvent::UserLeft { room, username } => {
                self.publish(ServerEvent::RoomUserLeft {
                    room,
                    user: username,
                });
            }
            RoomEvent::PrivateOperators { room, users } => {
                self.chat.rooms().entry(room).or_default().operators = users;
            }
            RoomEvent::Message {
                room,
                username,
                message,
            } => return Some((room, username, message)),
            _ => {}
        }
        None
    }
}

/// Follows the engine for as long as the daemon lives.
pub fn spawn_tracker(daemon: &Arc<Daemon>) {
    let daemon = daemon.clone();
    let mut events = daemon.engine.subscribe();
    tokio::spawn(async move {
        loop {
            let event = match events.recv().await {
                Ok(event) => event,
                Err(RecvError::Lagged(missed)) => {
                    tracing::warn!(missed, "the daemon fell behind the engine's events");
                    continue;
                }
                Err(RecvError::Closed) => return,
            };
            match event {
                EngineEvent::Connected { username } => {
                    daemon.publish(ServerEvent::Connected {
                        username: username.clone(),
                    });
                    let config = daemon.config();
                    daemon
                        .bus
                        .raise(
                            "SoulseekClientConnected",
                            json!({
                                "address": config.server,
                                "ipEndPoint": null,
                                "username": username,
                            }),
                        )
                        .await;
                    daemon.watch_buddies().await;
                }
                EngineEvent::UserStatus {
                    user,
                    status,
                    privileged,
                } => daemon.publish(ServerEvent::Presence {
                    user,
                    presence: match status {
                        UserStatus::Offline => Presence::Offline,
                        UserStatus::Away => Presence::Away,
                        UserStatus::Online => Presence::Online,
                    },
                    privileged,
                }),
                EngineEvent::UserStats {
                    user,
                    average_speed,
                    files,
                    folders,
                } => daemon.publish(ServerEvent::UserStats {
                    user,
                    average_speed,
                    files,
                    directories: folders,
                }),
                EngineEvent::Disconnected { reason } => {
                    daemon.publish(ServerEvent::Disconnected {
                        reason: reason.clone(),
                    });
                    daemon
                        .bus
                        .raise(
                            "SoulseekClientDisconnected",
                            json!({"message": reason, "exception": null}),
                        )
                        .await;
                }
                EngineEvent::Upload(update) => daemon.track_upload(update).await,
                EngineEvent::PrivateMessage {
                    user,
                    text,
                    timestamp,
                    ..
                } => daemon.on_private(user, text, timestamp).await,
                EngineEvent::Room(event) => {
                    if let Some((room, user, text)) = daemon.on_room(event) {
                        daemon.on_room_message(room, user, text).await;
                    }
                }
                _ => {}
            }
        }
    });
}
