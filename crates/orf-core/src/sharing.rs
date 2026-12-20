// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Everything the engine needs to share files and serve uploads: the store's lists, the share
//! index with its permission levels, and the upload policy.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::config::Config;
use crate::error::{ConfigError, Error, Result};
use crate::relay::RelayGate;
use crate::shares::{BuddyAccess, ScanReport, ShareWatcher, Shares, TagcoreProbe};
use crate::store::Store;
use crate::uploads::{NetworkFilter, StandardUploadPolicy, UploadLedger, geoblock_from_settings};

/// How the watcher is built: the debounce and what to call after a rescan.
type WatchParams = (Duration, Arc<dyn Fn() + Send + Sync>);

pub(crate) struct Sharing {
    pub store: Arc<Store>,
    pub access: Arc<BuddyAccess>,
    pub filter: Arc<NetworkFilter>,
    pub shares: Arc<Shares>,
    pub policy: Arc<StandardUploadPolicy>,
    /// The policy as installed: `policy`, with the files of relay agents held back until copied.
    pub gate: Arc<RelayGate>,
    /// Whether the scan the settings ask for at startup is still to be done.
    startup_scan: AtomicBool,
    watcher: Mutex<Option<ShareWatcher>>,
}

impl Sharing {
    /// Opens the lists and the shares the store holds and applies the roots of the settings,
    /// without scanning the disk. `username` is ours: we are never a stranger to ourselves.
    pub fn open(config: &Config, store: Arc<Store>, username: Option<&str>) -> Result<Self> {
        let access = Arc::new(BuddyAccess::new(username));
        access.refresh(&store)?;
        let filter = Arc::new(NetworkFilter::default());
        filter.load(&store)?;

        let shares = Shares::new(
            store.clone(),
            access.clone(),
            Arc::new(TagcoreProbe),
            &config.shares,
        )?
        .with_incoming_searches(&config.search)?;
        shares.set_roots(&config.shares.roots)?;
        let shares = Arc::new(shares);

        let geoblock = geoblock_from_settings(&config.uploads.geoblock).map_err(|error| {
            ConfigError::Invalid {
                key: "uploads.geoblock",
                reason: error.to_string(),
            }
        })?;
        let policy = Arc::new(
            StandardUploadPolicy::new(
                config.uploads.clone(),
                filter.clone(),
                access.clone(),
                Arc::new(UploadLedger::new()),
            )
            .with_geoblock(geoblock),
        );
        // How many of the agents' files may sit copied or being copied while peers wait for slots.
        let window = match config.uploads.slots {
            0 => 16,
            slots => usize::try_from(slots)
                .unwrap_or(16)
                .saturating_mul(2)
                .clamp(4, 16),
        };
        let gate = RelayGate::new(policy.clone(), shares.clone(), window);
        Ok(Self {
            store,
            access,
            filter,
            shares,
            policy,
            gate,
            startup_scan: AtomicBool::new(config.shares.scan_on_startup),
            watcher: Mutex::new(None),
        })
    }

    /// Reads the buddies and the bans again from the store.
    pub fn refresh_lists(&self) -> Result<()> {
        self.access.refresh(&self.store)?;
        self.filter.load(&self.store)?;
        Ok(())
    }

    /// Whether the startup scan has not been claimed yet; claims it.
    pub fn take_startup_scan(&self) -> bool {
        self.startup_scan.swap(false, Ordering::AcqRel)
    }

    /// Starts watching the roots for changes, and keeps the watch on the roots as they change:
    /// each `set_roots` has the watch rebuilt.
    ///
    /// A thread of its own sets the watches up: a recursive watch adds one inotify watch per
    /// folder, and on a network share each of those is a round trip to the server (minutes for
    /// a large library), which must hold up neither the login nor an edit of the roots. A
    /// change of the roots only wakes that thread, which then reads the roots as they are by
    /// then, so a burst of changes costs one rebuild. The thread ends with `self`.
    pub fn watch(
        self: &Arc<Self>,
        debounce: Duration,
        on_rescan: impl Fn() + Send + Sync + 'static,
    ) -> Result<()> {
        let params: WatchParams = (debounce, Arc::new(on_rescan));
        let (wake, woken) = mpsc::channel::<()>();
        let this = Arc::downgrade(self);
        std::thread::Builder::new()
            .name("share-watch-arm".to_owned())
            .spawn(move || {
                // The first watch is due at once; after that, one per wake.
                loop {
                    let Some(this) = this.upgrade() else { return };
                    if let Err(error) = this.arm(&params) {
                        tracing::warn!(%error, "cannot watch the share roots");
                    }
                    drop(this);
                    // A closed channel means the shares are gone.
                    if woken.recv().is_err() {
                        return;
                    }
                    // Wakes that piled up while arming are served by the one rebuild.
                    while woken.try_recv().is_ok() {}
                }
            })
            .map_err(|source| Error::Io {
                context: "cannot start watching the share roots".into(),
                source,
            })?;
        self.shares.on_roots_changed(move || {
            // The thread may be gone; then there is nothing to wake.
            let _ = wake.send(());
        });
        Ok(())
    }

    /// Replaces the watcher with one over the current roots; none when there are none. The
    /// lock is held only to swap, never while a watch is set up or torn down.
    fn arm(&self, params: &WatchParams) -> Result<()> {
        // The old watch goes first: two over one root would rescan twice. Dropping it waits
        // for its worker, which may be rescanning.
        let old = self
            .watcher
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        drop(old);
        let new = if self.shares.roots().is_empty() {
            None
        } else {
            let on_rescan = params.1.clone();
            Some(
                self.shares
                    .watch(params.0, move || on_rescan())
                    .map_err(Error::from)?,
            )
        };
        *self.watcher.lock().unwrap_or_else(PoisonError::into_inner) = new;
        Ok(())
    }

    pub fn rescan(&self) -> ScanReport {
        self.shares.rescan()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::Instant;

    use super::*;
    use crate::shares::{PermissionLevel, ShareRootConfig};

    fn root(path: &std::path::Path) -> ShareRootConfig {
        ShareRootConfig {
            path: path.to_owned(),
            name: None,
            level: PermissionLevel::Public,
        }
    }

    fn eventually(mut check: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if check() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    #[test]
    fn changing_the_roots_does_not_wait_for_the_watch_and_ends_up_watching_the_new_root() {
        let dir = tempfile::tempdir().unwrap();
        let (first, second) = (dir.path().join("first"), dir.path().join("second"));
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();
        let store = Arc::new(Store::open_in_memory().unwrap());
        let sharing = Arc::new(Sharing::open(&Config::default(), store, None).unwrap());
        sharing.shares.set_roots(&[root(&first)]).unwrap();
        sharing.shares.rescan();
        sharing.watch(Duration::from_millis(50), || {}).unwrap();
        assert!(eventually(|| {
            sharing
                .watcher
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_some()
        }));

        // A re-arm in progress holds the watcher slot; the edit must not wait for it.
        let slow = sharing
            .watcher
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let (done, finished) = mpsc::channel();
        let edit = {
            let sharing = sharing.clone();
            let second = second.clone();
            std::thread::spawn(move || {
                sharing.shares.set_roots(&[root(&second)]).unwrap();
                done.send(()).unwrap();
            })
        };
        assert!(
            finished.recv_timeout(Duration::from_secs(5)).is_ok(),
            "set_roots waited for the watcher"
        );
        edit.join().unwrap();
        drop(slow);

        // Files written before the new watch is in place are not seen, so keep writing.
        let mut written = 0;
        assert!(
            eventually(|| {
                written += 1;
                fs::write(
                    second.join(format!("late arrival {written}.mp3")),
                    [0_u8; 4],
                )
                .unwrap();
                sharing.shares.file_count() > 0
            }),
            "the new root is watched"
        );
    }
}
