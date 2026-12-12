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

    /// Starts watching the roots for changes, once.
    pub fn watch(&self, debounce: Duration, on_rescan: impl Fn() + Send + 'static) -> Result<()> {
        let mut watcher = self.watcher.lock().unwrap_or_else(PoisonError::into_inner);
        if watcher.is_none() && !self.shares.roots().is_empty() {
            *watcher = Some(
                self.shares
                    .watch(debounce, on_rescan)
                    .map_err(Error::from)?,
            );
        }
        Ok(())
    }

    pub fn rescan(&self) -> ScanReport {
        self.shares.rescan()
    }
}
