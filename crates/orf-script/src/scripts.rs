// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use orf_api::v1::{ScriptInfo, ScriptState};
use orf_core::EngineEvent;
use orf_core::settings::ScriptSettings;
use tokio::sync::broadcast::{self, error::RecvError};
use tokio::task::JoinHandle;

use crate::error::{Error, Result};
use crate::event::{Event, EventKind};
use crate::host::Host;
use crate::worker::{Limits, Worker};

/// The longest script that is loaded, in bytes.
const SOURCE_MAX: u64 = 1024 * 1024;

/// A script file in the folder.
struct Slot {
    /// `Err` when the file could not be read.
    source: std::result::Result<String, String>,
    running: Option<Worker>,
    /// Why it could not be loaded.
    failure: Option<String>,
}

struct State {
    /// The `[scripts] enabled` names, whether their files exist or not.
    enabled: BTreeSet<String>,
    slots: BTreeMap<String, Slot>,
}

struct Inner {
    host: Arc<dyn Host>,
    dir: PathBuf,
    limits: Limits,
    state: Mutex<State>,
    follower: Mutex<Option<JoinHandle<()>>>,
}

impl Inner {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts the script `name` (when it is on) and waits for it to load.
    async fn start(&self, name: &str) {
        let spawned = {
            let mut state = self.state();
            let on = state.enabled.contains(name);
            let Some(slot) = state.slots.get_mut(name) else {
                return;
            };
            slot.running = None;
            slot.failure = None;
            match (&slot.source, on) {
                (_, false) => None,
                (Err(error), true) => {
                    slot.failure = Some(error.clone());
                    None
                }
                (Ok(source), true) => {
                    let (worker, loaded) =
                        Worker::spawn(name, source.clone(), self.limits, self.host.clone());
                    let shared = worker.shared.clone();
                    slot.running = Some(worker);
                    Some((loaded, shared))
                }
            }
        };
        let Some((loaded, shared)) = spawned else {
            return;
        };
        let outcome = loaded
            .await
            .unwrap_or_else(|_| Err("the script's thread ended while it loaded".to_owned()));
        if let Err(error) = outcome {
            tracing::warn!(script = name, %error, "a script could not be loaded");
            let mut state = self.state();
            // Only the worker that failed: a newer one may have replaced it while it loaded.
            if let Some(slot) = state.slots.get_mut(name)
                && slot
                    .running
                    .as_ref()
                    .is_some_and(|worker| Arc::ptr_eq(&worker.shared, &shared))
            {
                slot.running = None;
                slot.failure = Some(error);
            }
        }
    }

    fn info(&self, state: &State, name: &str, slot: &Slot) -> ScriptInfo {
        let enabled = state.enabled.contains(name);
        let (mut error, log) = slot
            .running
            .as_ref()
            .map(|worker| worker.shared.notes_snapshot())
            .unwrap_or_default();
        if let Some(failure) = &slot.failure {
            error = Some(failure.clone());
        }
        let (events, handled, errors) =
            slot.running.as_ref().map_or((Vec::new(), 0, 0), |worker| {
                let mask = worker.shared.subscribed.load(Ordering::Relaxed);
                (
                    EventKind::ALL
                        .iter()
                        .filter(|kind| mask & kind.bit() != 0)
                        .map(|kind| kind.name().to_owned())
                        .collect(),
                    worker.shared.handled.load(Ordering::Relaxed),
                    worker.shared.errors.load(Ordering::Relaxed),
                )
            });
        ScriptInfo {
            name: name.to_owned(),
            enabled,
            state: if slot.running.is_some() {
                ScriptState::Running
            } else if enabled {
                ScriptState::Failed
            } else {
                ScriptState::Disabled
            },
            error,
            events,
            handled,
            errors,
            log,
        }
    }
}

/// The scripts of one process: the folder's `*.rhai` files, which of them run, and the events
/// they are told about.
///
/// Dropping the last clone stops every script.
#[derive(Clone)]
pub struct Scripts {
    inner: Arc<Inner>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        if let Some(follower) = self
            .follower
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            follower.abort();
        }
    }
}

impl Scripts {
    /// The scripts of the folder `dir`, with the limits and the enabled list of `settings`.
    /// Nothing runs and nothing is read until [`start`](Self::start).
    #[must_use]
    pub fn new(host: Arc<dyn Host>, settings: &ScriptSettings, dir: PathBuf) -> Self {
        let timeout = settings.timeout_ms.clamp(
            *ScriptSettings::TIMEOUT_RANGE_MS.start(),
            *ScriptSettings::TIMEOUT_RANGE_MS.end(),
        );
        let memory_mb = settings.memory_limit_mb.clamp(
            *ScriptSettings::MEMORY_RANGE_MB.start(),
            *ScriptSettings::MEMORY_RANGE_MB.end(),
        );
        Self {
            inner: Arc::new(Inner {
                host,
                dir,
                limits: Limits {
                    timeout: Duration::from_millis(timeout),
                    memory: memory_mb as usize * 1024 * 1024,
                    actions_per_minute: settings.actions_per_minute,
                },
                state: Mutex::new(State {
                    enabled: settings.enabled.iter().cloned().collect(),
                    slots: BTreeMap::new(),
                }),
                follower: Mutex::new(None),
            }),
        }
    }

    /// Reads the folder, starts the scripts that are on and waits for them to load, then hands
    /// them the events of `events`, the engine's stream: every one that scripts know of goes to
    /// the scripts subscribed to it. A process that has events of its own (automation's) passes
    /// them to [`dispatch`](Self::dispatch). Must be called inside a tokio runtime.
    pub async fn start(&self, events: broadcast::Receiver<EngineEvent>) {
        self.reload().await;
        self.attach(events);
    }

    /// Takes the events from `events` from now on, instead of from the stream it followed before:
    /// a process that replaces its engine points the scripts at the new one. Must be called
    /// inside a tokio runtime.
    pub fn attach(&self, mut events: broadcast::Receiver<EngineEvent>) {
        let inner = Arc::downgrade(&self.inner);
        let task = tokio::spawn(async move {
            loop {
                let event = match events.recv().await {
                    Ok(event) => event,
                    Err(RecvError::Lagged(missed)) => {
                        tracing::warn!(missed, "the scripts missed some of the engine's events");
                        continue;
                    }
                    Err(RecvError::Closed) => return,
                };
                let Some(inner) = inner.upgrade() else {
                    return;
                };
                if let Some(event) = Event::from_engine(&event) {
                    Self { inner }.dispatch(event);
                }
            }
        });
        let old = self
            .inner
            .follower
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(task);
        if let Some(old) = old {
            old.abort();
        }
    }

    /// Hands an event to the scripts that subscribed to it. Never blocks: a script that cannot
    /// keep up loses the event.
    pub fn dispatch(&self, event: Event) {
        let event = Arc::new(event);
        let state = self.inner.state();
        for (name, slot) in &state.slots {
            if let Some(worker) = &slot.running
                && !worker.send(&event)
            {
                tracing::warn!(script = %name, event = event.kind.name(), "a script is too slow; an event was dropped");
            }
        }
    }

    /// Every script file and how it stands, by name.
    #[must_use]
    pub fn list(&self) -> Vec<ScriptInfo> {
        let state = self.inner.state();
        state
            .slots
            .iter()
            .map(|(name, slot)| self.inner.info(&state, name, slot))
            .collect()
    }

    /// The names of the scripts that are switched on, for `[scripts] enabled`.
    #[must_use]
    pub fn enabled(&self) -> Vec<String> {
        self.inner.state().enabled.iter().cloned().collect()
    }

    /// Switches a script on (loading it from its file again) or off, and waits for it to load.
    /// The caller writes the new list ([`enabled`](Self::enabled)) to `orf.toml`.
    pub async fn set_enabled(&self, name: &str, enabled: bool) -> Result<ScriptInfo> {
        {
            let mut state = self.inner.state();
            if !state.slots.contains_key(name) {
                return Err(Error::NotFound(name.to_owned()));
            }
            if enabled {
                state.enabled.insert(name.to_owned());
            } else {
                state.enabled.remove(name);
            }
        }
        if enabled {
            // A script that is on is read again, so an edit is picked up.
            self.rescan_one(name).await;
        }
        self.inner.start(name).await;
        let state = self.inner.state();
        state
            .slots
            .get(name)
            .map(|slot| self.inner.info(&state, name, slot))
            .ok_or_else(|| Error::NotFound(name.to_owned()))
    }

    /// Reads the folder again and starts every script that is on from its file; what was
    /// running is stopped first.
    pub async fn reload(&self) -> Vec<ScriptInfo> {
        let dir = self.inner.dir.clone();
        let found = tokio::task::spawn_blocking(move || scan(&dir))
            .await
            .unwrap_or_default();
        let names: Vec<String> = {
            let mut state = self.inner.state();
            state.slots = found
                .into_iter()
                .map(|(name, source)| {
                    (
                        name,
                        Slot {
                            source,
                            running: None,
                            failure: None,
                        },
                    )
                })
                .collect();
            state.slots.keys().cloned().collect()
        };
        // Started together; each waits for its own load.
        let starts: Vec<_> = names
            .into_iter()
            .map(|name| {
                let inner = self.inner.clone();
                tokio::spawn(async move { inner.start(&name).await })
            })
            .collect();
        for start in starts {
            let _ = start.await;
        }
        self.list()
    }

    async fn rescan_one(&self, name: &str) {
        let path = self.inner.dir.join(name);
        let source = tokio::task::spawn_blocking(move || read(&path))
            .await
            .unwrap_or_else(|_| Err("the file could not be read".to_owned()));
        if let Some(slot) = self.inner.state().slots.get_mut(name) {
            slot.source = source;
        }
    }

    /// Stops every script.
    pub fn shutdown(&self) {
        if let Some(follower) = self
            .inner
            .follower
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            follower.abort();
        }
        for slot in self.inner.state().slots.values_mut() {
            slot.running = None;
        }
    }
}

fn read(path: &Path) -> std::result::Result<String, String> {
    use std::io::Read as _;
    let file =
        std::fs::File::open(path).map_err(|error| format!("cannot read the file: {error}"))?;
    let mut source = String::new();
    file.take(SOURCE_MAX + 1)
        .read_to_string(&mut source)
        .map_err(|error| format!("cannot read the file: {error}"))?;
    if source.len() as u64 > SOURCE_MAX {
        return Err(format!("the file is longer than {SOURCE_MAX} bytes"));
    }
    Ok(source)
}

/// The `*.rhai` files directly in `dir` (hidden ones left out) with their text. A missing folder
/// holds no scripts.
fn scan(dir: &Path) -> Vec<(String, std::result::Result<String, String>)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(std::result::Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let is_script = !name.starts_with('.')
                && Path::new(&name)
                    .extension()
                    .is_some_and(|ext| ext == "rhai")
                && entry.metadata().is_ok_and(|meta| meta.is_file());
            is_script.then(|| {
                let source = read(&entry.path());
                (name, source)
            })
        })
        .collect()
}
