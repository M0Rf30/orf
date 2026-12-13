// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! slskd's events: recorded in the store, handed to webhooks and scripts, listed by
//! `GET /api/v0/events`.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use orf_core::Store;
use serde_json::{Map, Value, json};
use tokio::sync::broadcast;

use crate::ids;
use crate::time;

/// The numeric values slskd gives its event types.
pub const EVENT_VALUES: &[(&str, i64)] = &[
    ("None", 0),
    ("Any", 1),
    ("DownloadFileComplete", 2),
    ("DownloadDirectoryComplete", 3),
    ("UploadFileComplete", 4),
    ("PrivateMessageReceived", 6),
    ("RoomMessageReceived", 7),
    ("SoulseekClientConnected", 50),
    ("SoulseekClientDisconnected", 51),
    ("Noop", 2_147_483_647),
];

#[derive(Debug, Clone)]
pub struct Event {
    /// A GUID standing for the store's row.
    pub id: String,
    pub at_ms: i64,
    /// The slskd name of the type, like `DownloadFileComplete`.
    pub kind: String,
    /// The type's own fields, camelCase.
    pub fields: Map<String, Value>,
}

impl Event {
    /// The JSON slskd gives webhooks and scripts: `{id, timestamp, type, version, …}`.
    #[must_use]
    pub fn json(&self) -> Value {
        let mut out = Map::new();
        out.insert("id".to_owned(), json!(self.id));
        out.insert("timestamp".to_owned(), json!(time::iso(self.at_ms)));
        out.insert("type".to_owned(), json!(self.kind));
        out.insert("version".to_owned(), json!(0));
        for (key, value) in &self.fields {
            out.insert(key.clone(), value.clone());
        }
        Value::Object(out)
    }
}

/// Records events and tells everyone listening.
pub struct Bus {
    store: Arc<Store>,
    tx: broadcast::Sender<Arc<Event>>,
    raised: AtomicU64,
}

impl Bus {
    #[must_use]
    pub fn new(store: Arc<Store>) -> Self {
        Self {
            store,
            tx: broadcast::channel(256).0,
            raised: AtomicU64::new(0),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<Event>> {
        self.tx.subscribe()
    }

    /// How many events this run has raised.
    #[must_use]
    pub fn raised(&self) -> u64 {
        self.raised.load(Ordering::Relaxed)
    }

    /// Records an event and hands it to the listeners.
    pub async fn raise(&self, kind: &str, fields: Value) -> Option<Arc<Event>> {
        let fields = match fields {
            Value::Object(map) => map,
            Value::Null => Map::new(),
            other => {
                let mut map = Map::new();
                map.insert("data".to_owned(), other);
                map
            }
        };
        let at_ms = time::now_ms();
        let store = self.store.clone();
        let name = kind.to_owned();
        let data = Value::Object(fields.clone());
        let id =
            tokio::task::spawn_blocking(move || store.append_event(&name, &data, at_ms / 1000))
                .await
                .ok()?
                .map_err(|error| tracing::warn!(%error, "an event could not be recorded"))
                .ok()?;
        let event = Arc::new(Event {
            id: ids::guid(id),
            at_ms,
            kind: kind.to_owned(),
            fields,
        });
        self.raised.fetch_add(1, Ordering::Relaxed);
        // Nobody listening is not an error.
        let _ = self.tx.send(event.clone());
        Some(event)
    }
}
