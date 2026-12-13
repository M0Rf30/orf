// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The Settings portal on the session bus: one read at startup, then `SettingChanged`.
//!
//! The bus talk runs on a thread of its own; its settings reach the window thread over a
//! channel. An absent portal or key leaves orf as it is, with one line in the debug log.

use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use ashpd::desktop::settings::Settings;
use ashpd::zbus::wire::{OwnedVariant, Variant};
use futures::StreamExt as _;
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use gpui::App;

use super::{Item, NAMESPACES, SystemLook, apply};

/// How long the first frame waits for the first read, so a light desktop does not flash dark.
const FIRST_READ: Duration = Duration::from_millis(300);

/// One setting as the portal reported it.
struct Change {
    namespace: String,
    key: String,
    item: Item,
}

/// Set once the thread has read the settings, or found it cannot.
#[derive(Default)]
struct Ready {
    done: Mutex<bool>,
    signal: Condvar,
}

impl Ready {
    fn set(&self) {
        *self
            .done
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
        self.signal.notify_all();
    }

    fn wait(&self, timeout: Duration) {
        let done = self
            .done
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = self
            .signal
            .wait_timeout_while(done, timeout, |done| !*done)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
    }
}

/// A value of the portal as an [`Item`]; the portal may wrap it in one more variant.
fn item(value: &OwnedVariant) -> Option<Item> {
    let value: &Variant = value;
    let value = match value {
        Variant::Variant(inner) => inner,
        other => other,
    };
    match value {
        Variant::Str(text) => Some(Item::Str(text.to_string())),
        Variant::U32(number) => Some(Item::U32(*number)),
        Variant::F64(number) => Some(Item::F64(*number)),
        Variant::Structure(fields) => match fields.fields() {
            [Variant::F64(r), Variant::F64(g), Variant::F64(b)] => Some(Item::Rgb(*r, *g, *b)),
            _ => None,
        },
        _ => None,
    }
}

fn is_ours(namespace: &str) -> bool {
    NAMESPACES.contains(&namespace)
}

/// Subscribes, reads everything once, hands the settings over, then forwards each change.
async fn run(changes: UnboundedSender<Change>, ready: &Ready) {
    let settings = match Settings::new().await {
        Ok(settings) => settings,
        Err(error) => {
            tracing::debug!(%error, "no settings portal; the look stays orf's own");
            ready.set();
            return;
        }
    };
    // Subscribed before the read, so nothing that changes in between is lost.
    let mut stream = match settings.receive_setting_changed().await {
        Ok(stream) => Box::pin(stream),
        Err(error) => {
            tracing::debug!(%error, "cannot follow the settings portal");
            ready.set();
            return;
        }
    };
    match settings.read_all(&NAMESPACES).await {
        Ok(all) => {
            for (namespace, keys) in all {
                for (key, value) in keys {
                    if let Some(item) = item(&value) {
                        let _ = changes.unbounded_send(Change {
                            namespace: namespace.clone(),
                            key,
                            item,
                        });
                    }
                }
            }
        }
        Err(error) => tracing::debug!(%error, "cannot read the settings portal"),
    }
    ready.set();
    while let Some(setting) = stream.next().await {
        if !is_ours(setting.namespace()) {
            continue;
        }
        let Some(item) = item(setting.value()) else {
            continue;
        };
        let change = Change {
            namespace: setting.namespace().to_owned(),
            key: setting.key().to_owned(),
            item,
        };
        if changes.unbounded_send(change).is_err() {
            break;
        }
    }
}

/// Reads the portal (the first frame waits briefly for it) and keeps the [`SystemLook`] global
/// current from then on.
pub(super) fn start(cx: &mut App) {
    let (sender, mut receiver): (_, UnboundedReceiver<Change>) = unbounded();
    let ready = Arc::new(Ready::default());
    let thread_ready = Arc::clone(&ready);
    let spawned = std::thread::Builder::new()
        .name("orf-portal".into())
        .spawn(move || {
            futures::executor::block_on(run(sender, &thread_ready));
            // The loop ends only with the window, or at once when there is no portal.
            thread_ready.set();
        });
    if let Err(error) = spawned {
        tracing::debug!(%error, "cannot start the settings thread");
        return;
    }
    ready.wait(FIRST_READ);

    let mut look = cx.global::<SystemLook>().clone();
    while let Ok(change) = receiver.try_recv() {
        look.set(&change.namespace, &change.key, &change.item);
    }
    cx.set_global(look);

    cx.spawn(async move |cx| {
        while let Some(first) = receiver.next().await {
            let mut batch = vec![first];
            while let Ok(change) = receiver.try_recv() {
                batch.push(change);
            }
            cx.update(|cx| {
                let mut look = cx.global::<SystemLook>().clone();
                let mut changed = false;
                for change in &batch {
                    changed |= look.set(&change.namespace, &change.key, &change.item);
                }
                if changed {
                    cx.set_global(look);
                    apply(cx);
                }
            });
        }
    })
    .detach();
}
