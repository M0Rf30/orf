// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Rescans a share root when something below it changes.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use super::{ShareError, Shares, read};

/// Watches the share roots; dropping it stops the watch.
pub struct ShareWatcher {
    watcher: Option<RecommendedWatcher>,
    worker: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for ShareWatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShareWatcher").finish_non_exhaustive()
    }
}

impl ShareWatcher {
    pub(super) fn start(
        shares: Arc<Shares>,
        debounce: Duration,
        on_rescan: impl Fn() + Send + 'static,
    ) -> Result<Self, ShareError> {
        let roots: Vec<(i64, PathBuf)> = read(&shares.roots)
            .iter()
            .map(|root| (root.id, PathBuf::from(&root.path)))
            .collect();
        let (sender, receiver) = mpsc::channel::<i64>();
        let event_roots = roots.clone();
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                let Ok(event) = event else { return };
                if matches!(event.kind, EventKind::Access(_)) {
                    return;
                }
                for (id, root) in &event_roots {
                    if event.paths.iter().any(|path| path.starts_with(root)) {
                        let _ = sender.send(*id);
                    }
                }
            })
            .map_err(|source| ShareError::Watch {
                path: PathBuf::new(),
                source,
            })?;
        for (_, root) in &roots {
            // A root that is gone (an unmounted drive) must not stop the others from being
            // watched; the scan reports it as unreadable.
            if let Err(error) = watcher.watch(root, RecursiveMode::Recursive) {
                tracing::warn!(root = %root.display(), %error, "cannot watch a share root");
            }
        }
        let worker = std::thread::Builder::new()
            .name("share-watcher".to_owned())
            .spawn(move || {
                // The loop ends when the watcher (and with it the sender) is dropped.
                while let Ok(first) = receiver.recv() {
                    let mut dirty = HashSet::from([first]);
                    // Continuous writes must not postpone the rescan forever.
                    let deadline = Instant::now() + debounce.saturating_mul(10);
                    loop {
                        let wait = debounce.min(deadline.saturating_duration_since(Instant::now()));
                        if wait.is_zero() {
                            break;
                        }
                        match receiver.recv_timeout(wait) {
                            Ok(id) => {
                                dirty.insert(id);
                            }
                            Err(RecvTimeoutError::Timeout) => break,
                            Err(RecvTimeoutError::Disconnected) => return,
                        }
                    }
                    for id in dirty {
                        if let Err(error) = shares.rescan_root(id) {
                            tracing::warn!("rescan after a change failed: {error}");
                        }
                    }
                    on_rescan();
                }
            })
            .map_err(|source| ShareError::Watch {
                path: PathBuf::new(),
                source: notify::Error::io(source),
            })?;
        Ok(Self {
            watcher: Some(watcher),
            worker: Some(worker),
        })
    }
}

impl Drop for ShareWatcher {
    fn drop(&mut self) {
        // Dropping the watcher drops the event handler and its sender, which ends the worker.
        self.watcher.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
