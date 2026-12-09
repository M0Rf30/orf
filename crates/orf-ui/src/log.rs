// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The Log screen's source: a `tracing` layer that keeps the last lines in memory and hands new
//! ones to subscribers.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, PoisonError};
use web_time::{SystemTime, UNIX_EPOCH};

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::Context;

use crate::model::{Level as UiLevel, LogLine};

/// How many lines are kept.
const KEEP: usize = 5000;

#[derive(Default)]
struct Shared {
    lines: VecDeque<LogLine>,
    subscribers: Vec<UnboundedSender<LogLine>>,
}

/// The in-memory log. Cheap to clone.
#[derive(Clone, Default)]
pub struct LogHub {
    shared: Arc<Mutex<Shared>>,
}

impl LogHub {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The `tracing` layer that feeds this hub.
    #[must_use]
    pub fn layer(&self) -> LogLayer {
        LogLayer { hub: self.clone() }
    }

    /// Adds a line.
    pub fn push(&self, line: LogLine) {
        let mut shared = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        if shared.lines.len() == KEEP {
            shared.lines.pop_front();
        }
        shared
            .subscribers
            .retain(|subscriber| subscriber.unbounded_send(line.clone()).is_ok());
        shared.lines.push_back(line);
    }

    /// What is kept now, and the lines that follow.
    #[must_use]
    pub fn subscribe(&self) -> (Vec<LogLine>, UnboundedReceiver<LogLine>) {
        let (tx, rx) = unbounded();
        let mut shared = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        shared.subscribers.push(tx);
        (shared.lines.iter().cloned().collect(), rx)
    }
}

pub struct LogLayer {
    hub: LogHub,
}

#[derive(Default)]
struct Message(String);

impl Visit for Message {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            let _ = write!(self.0, "{value:?}");
        } else {
            let _ = write!(self.0, " {}={value:?}", field.name());
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.0.push_str(value);
        } else {
            let _ = write!(self.0, " {}={value}", field.name());
        }
    }
}

fn level(level: &Level) -> UiLevel {
    match *level {
        Level::ERROR => UiLevel::Error,
        Level::WARN => UiLevel::Warn,
        Level::INFO => UiLevel::Info,
        _ => UiLevel::Debug,
    }
}

/// Unix milliseconds now.
#[must_use]
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

impl<S: Subscriber> Layer<S> for LogLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let mut message = Message::default();
        event.record(&mut message);
        self.hub.push(LogLine {
            at: now_ms(),
            level: level(event.metadata().level()),
            target: event.metadata().target().to_owned(),
            message: message.0,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracing_subscriber::layer::SubscriberExt;

    #[test]
    fn events_reach_the_snapshot_and_subscribers() {
        let hub = LogHub::new();
        let subscriber = tracing_subscriber::registry().with(hub.layer());
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!("first");
            let (kept, mut live) = hub.subscribe();
            assert_eq!(kept.len(), 1);
            assert_eq!(kept[0].message, "first");
            tracing::warn!(user = "bob", "second");
            let line = live.try_recv().expect("a live line");
            assert_eq!(line.level, UiLevel::Warn);
            assert_eq!(line.message, "second user=bob");
        });
    }
}
