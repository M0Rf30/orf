// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Everything the engine needs to share files and serve uploads: the store's lists, the share
//! index with its permission levels, and the upload policy.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::config::Config;
use crate::error::{ConfigError, Error, Result};
use crate::relay::RelayGate;
use crate::shares::{BuddyAccess, ScanReport, ShareWatcher, Shares, TagcoreProbe};
use crate::store::Store;
use crate::uploads::{NetworkFilter, StandardUploadPolicy, UploadLedger, geoblock_from_settings};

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
    /// each `set_roots` replaces it.
    ///
    /// The first watch is set up on a thread of its own: a recursive watch adds one inotify
    /// watch per folder, and on a network share each of those is a round trip to the server
    /// (minutes for a large library), which must not hold up the login that waits for this.
    pub fn watch(
        self: &Arc<Self>,
        debounce: Duration,
        on_rescan: impl Fn() + Send + Sync + 'static,
    ) -> Result<()> {
        let on_rescan: Arc<dyn Fn() + Send + Sync> = Arc::new(on_rescan);
        let params = (debounce, on_rescan);
        let (this, first) = (Arc::downgrade(self), params.clone());
        std::thread::Builder::new()
            .name("share-watch-setup".to_owned())
            .spawn(move || {
                if let Some(this) = this.upgrade()
                    && let Err(error) = this.arm(&first)
                {
                    tracing::warn!(%error, "cannot watch the share roots");
                }
            })
            .map_err(|source| Error::Io {
                context: "cannot start watching the share roots".into(),
                source,
            })?;
        let this = Arc::downgrade(self);
        self.shares.on_roots_changed(move || {
            if let Some(this) = this.upgrade()
                && let Err(error) = this.arm(&params)
            {
                tracing::warn!(%error, "cannot watch the changed share roots");
            }
        });
        Ok(())
    }

    /// Replaces the watcher with one over the current roots; none when there are none.
    fn arm(&self, params: &(Duration, Arc<dyn Fn() + Send + Sync>)) -> Result<()> {
        let mut watcher = self.watcher.lock().unwrap_or_else(PoisonError::into_inner);
        // The old watch goes first: two over one root would rescan twice.
        *watcher = None;
        if !self.shares.roots().is_empty() {
            let on_rescan = params.1.clone();
            *watcher = Some(
                self.shares
                    .watch(params.0, move || on_rescan())
                    .map_err(Error::from)?,
            );
        }
        Ok(())
    }

    pub fn rescan(&self) -> ScanReport {
        self.shares.rescan()
    }
}
