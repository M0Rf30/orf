// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The last log lines, kept for `GET /api/v0/logs/live`. A `tracing` layer fills it.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, PoisonError};

use serde::Serialize;
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::Context;

const KEEP: usize = 100;

/// What slskd's `LogRecord` holds.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LogRecord {
    pub timestamp: String,
    pub context: String,
    pub sub_context: Option<String>,
    pub level: String,
    pub message: String,
}

#[derive(Clone, Default)]
pub struct LogBuffer(Arc<Mutex<VecDeque<LogRecord>>>);

impl LogBuffer {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The kept lines, oldest first.
    #[must_use]
    pub fn records(&self) -> Vec<LogRecord> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .cloned()
            .collect()
    }

    fn push(&self, record: LogRecord) {
        let mut lines = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if lines.len() >= KEEP {
            lines.pop_front();
        }
        lines.push_back(record);
    }

    /// The layer to install in the subscriber.
    #[must_use]
    pub fn layer(&self) -> BufferLayer {
        BufferLayer(self.clone())
    }
}

pub struct BufferLayer(LogBuffer);

#[derive(Default)]
struct Message(String);

impl Visit for Message {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            let _ = write!(self.0, "{value:?}");
        } else {
            if !self.0.is_empty() {
                self.0.push(' ');
            }
            let _ = write!(self.0, "{}={value:?}", field.name());
        }
    }
}

impl<S: Subscriber> Layer<S> for BufferLayer {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        let mut message = Message::default();
        event.record(&mut message);
        let level = match *event.metadata().level() {
            Level::TRACE => "Verbose",
            Level::DEBUG => "Debug",
            Level::INFO => "Information",
            Level::WARN => "Warning",
            Level::ERROR => "Error",
        };
        self.0.push(LogRecord {
            timestamp: orf_hooks::time::iso(orf_hooks::time::now_ms()),
            context: event.metadata().target().to_owned(),
            sub_context: None,
            level: level.to_owned(),
            message: message.0,
        });
    }
}
