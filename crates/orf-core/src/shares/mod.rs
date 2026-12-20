// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! What orf shares: the scanner, the word index and the permission levels.
//!
//! - [`Shares`] owns the share roots (kept in the [`Store`](crate::store::Store)), scans them
//!   incrementally (a file whose size and mtime are unchanged is not read again), and keeps a
//!   [`ShareTable`] in memory. [`Shares::watch`] rescans a root when its directory changes.
//! - The table answers searches by words, the way Nicotine+ does (see [`words`]).
//! - Each root is public, buddy-only or trusted. A user sees the files of their level and
//!   below; with [`Reveal`] they also see, locked, what they may not download.
//! - [`Shares`] implements the protocol library's [`soulseek_rs::ShareIndex`] directly, so the
//!   library asks the word index and the permission levels every question a peer puts about our
//!   files.

mod access;
mod hosts;
mod incoming;
mod scan;
mod table;
mod watcher;
pub mod words;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, RwLock};

use serde::{Deserialize, Serialize};
use soulseek_rs::{ResolvedFile, SharedFileHit, SharesListing};

use incoming::IncomingSearches;

pub use access::{AccessLevels, BuddyAccess};
pub use hosts::{HostUpdate, RemoteLocation};
pub use scan::{AttributeProbe, ScanFilters, ScanReport, TagcoreProbe};
pub use table::{ShareTable, TableFile};
pub use watcher::ShareWatcher;
pub use words::Query;

use crate::settings::SearchSettings;
pub use crate::store::PermissionLevel;
use crate::store::{ShareFileRow, ShareRootRow, Store, StoreError};

/// Why a share operation failed.
#[derive(Debug, thiserror::Error)]
pub enum ShareError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("invalid share filter: {0}")]
    Filter(#[from] regex::Error),
    #[error("cannot read the shared folder {}: {source}", path.display())]
    Root {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("cannot watch {}: {source}", path.display())]
    Watch {
        path: PathBuf,
        source: notify::Error,
    },
    #[error("no such share root")]
    NoSuchRoot,
}

/// Whether a user is shown, locked, the files they may not download.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Reveal {
    /// Show buddy-level files to users below that level.
    pub buddy: bool,
    /// Show trusted-level files to users below that level.
    pub trusted: bool,
}

impl Reveal {
    #[must_use]
    pub const fn shows(self, level: PermissionLevel) -> bool {
        match level {
            PermissionLevel::Public => false,
            PermissionLevel::Buddy => self.buddy,
            PermissionLevel::Trusted => self.trusted,
        }
    }
}

/// A folder to share.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShareRootConfig {
    pub path: PathBuf,
    /// The folder name peers see; the directory's own name when absent.
    pub name: Option<String>,
    #[serde(default)]
    pub level: PermissionLevel,
}

/// Settings of the shares (`[shares]` in `orf.toml`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ShareSettings {
    pub roots: Vec<ShareRootConfig>,
    /// Regular expressions; a file or folder whose path matches one is not shared.
    pub filters: Vec<String>,
    /// Share files and folders whose names start with a dot.
    pub hidden: bool,
    /// Show buddy-only files, locked, to everyone.
    pub reveal_buddy: bool,
    /// Show trusted-only files, locked, to everyone below trusted.
    pub reveal_trusted: bool,
    /// Rescan the roots when orf starts.
    pub scan_on_startup: bool,
    /// Rescan a root when its files change.
    pub watch: bool,
    /// How long a folder must be quiet before the watcher rescans it, in seconds.
    pub watch_debounce_secs: u64,
    /// Share a symlinked file even when it points outside every share root. A link that points
    /// inside a root is always shared.
    pub follow_symlinks: bool,
}

impl Default for ShareSettings {
    fn default() -> Self {
        Self {
            roots: Vec::new(),
            filters: vec![
                r"(?i)\.ini$".to_owned(),
                r"(?i)(^|[/\\])thumbs\.db$".to_owned(),
                r"(?i)\.ds_store$".to_owned(),
            ],
            hidden: false,
            reveal_buddy: false,
            reveal_trusted: false,
            scan_on_startup: true,
            watch: true,
            watch_debounce_secs: 3,
            follow_symlinks: true,
        }
    }
}

impl ShareSettings {
    #[must_use]
    pub const fn reveal(&self) -> Reveal {
        Reveal {
            buddy: self.reveal_buddy,
            trusted: self.reveal_trusted,
        }
    }
}

/// The shares: roots in the store, files in memory.
pub struct Shares {
    store: Arc<Store>,
    access: Arc<dyn AccessLevels>,
    probe: Arc<dyn AttributeProbe>,
    filters: ScanFilters,
    reveal: Reveal,
    incoming: IncomingSearches,
    roots: RwLock<Vec<ShareRootRow>>,
    table: RwLock<ShareTable>,
    /// The files of relay agents, which sit in the table beside our own.
    remote: RwLock<hosts::Remote>,
    /// Counts the changes to the table, so a watcher of it can tell that something changed.
    revision: AtomicU64,
    /// One scan at a time.
    scanning: Mutex<()>,
    /// Called after the roots changed, so a watcher can cover the new ones.
    roots_changed: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
}

impl std::fmt::Debug for Shares {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shares").finish_non_exhaustive()
    }
}

impl Shares {
    /// Opens the shares the store knows about, without touching the disk: the files come from
    /// the store's rows. Call [`Shares::rescan`] to bring them up to date.
    pub fn new(
        store: Arc<Store>,
        access: Arc<dyn AccessLevels>,
        probe: Arc<dyn AttributeProbe>,
        settings: &ShareSettings,
    ) -> Result<Self, ShareError> {
        let shares = Self {
            store,
            access,
            probe,
            filters: ScanFilters::new(
                &settings.filters,
                settings.hidden,
                settings.follow_symlinks,
            )?,
            reveal: settings.reveal(),
            incoming: IncomingSearches::default(),
            roots: RwLock::new(Vec::new()),
            table: RwLock::new(ShareTable::new()),
            remote: RwLock::new(hosts::Remote::default()),
            revision: AtomicU64::new(0),
            scanning: Mutex::new(()),
            roots_changed: Mutex::new(None),
        };
        shares.reload()?;
        Ok(shares)
    }

    /// Answers incoming searches under these filters and cap. Without it every one is answered.
    pub fn with_incoming_searches(mut self, settings: &SearchSettings) -> Result<Self, ShareError> {
        self.incoming = IncomingSearches::new(settings)?;
        Ok(self)
    }

    /// Makes the roots the given ones: adds new ones, renames or re-levels known ones (by path)
    /// and removes the rest, with their files. Does not scan.
    pub fn set_roots(&self, wanted: &[ShareRootConfig]) -> Result<(), ShareError> {
        self.replace_roots(wanted)?;
        if let Some(hook) = lock(&self.roots_changed).as_ref() {
            hook();
        }
        Ok(())
    }

    /// Calls `hook` after every [`Shares::set_roots`], replacing an earlier hook.
    pub fn on_roots_changed(&self, hook: impl Fn() + Send + Sync + 'static) {
        *lock(&self.roots_changed) = Some(Box::new(hook));
    }

    fn replace_roots(&self, wanted: &[ShareRootConfig]) -> Result<(), ShareError> {
        let _scan = lock(&self.scanning);
        let mut names: HashSet<String> = HashSet::new();
        let mut rows = Vec::with_capacity(wanted.len());
        for root in wanted {
            let base = root
                .name
                .as_deref()
                .map_or_else(|| default_root_name(&root.path), clean_root_name);
            let name = unique_name(&base, &names);
            names.insert(name.clone());
            rows.push((name, root.path.to_string_lossy().into_owned(), root.level));
        }
        self.store.replace_share_roots(&rows)?;
        self.reload()
    }

    /// The roots, in the order they were added.
    #[must_use]
    pub fn roots(&self) -> Vec<ShareRootRow> {
        read(&self.roots).clone()
    }

    /// Rebuilds the in-memory index from the store.
    pub fn reload(&self) -> Result<(), ShareError> {
        let roots = self.store.share_roots()?;
        let mut table = ShareTable::new();
        for root in &roots {
            for row in self.store.share_files(root.id)? {
                table.insert(table_file(root, &row));
            }
        }
        // The agents' files are not in the store: they are carried over.
        let mut remote = write(&self.remote);
        remote.carry_over(&read(&self.table), &mut table);
        *write(&self.table) = table;
        *write(&self.roots) = roots;
        drop(remote);
        self.touch();
        Ok(())
    }

    /// How many files are shared.
    #[must_use]
    pub fn file_count(&self) -> usize {
        read(&self.table).len()
    }

    /// How many folders hold shared files.
    #[must_use]
    pub fn folder_count(&self) -> usize {
        read(&self.table).folder_count()
    }

    /// Scans every root incrementally. A root that cannot be read keeps its files and is
    /// counted in [`ScanReport::unreadable_roots`].
    pub fn rescan(&self) -> ScanReport {
        let roots = self.roots();
        let mut total = ScanReport::default();
        for root in roots {
            match self.rescan_root(root.id) {
                Ok(report) => total.merge(&report),
                Err(error) => {
                    tracing::warn!("cannot scan shared folder {}: {error}", root.path);
                    total.unreadable_roots += 1;
                }
            }
        }
        total
    }

    /// Scans one root incrementally.
    pub fn rescan_root(&self, root_id: i64) -> Result<ScanReport, ShareError> {
        let _scan = lock(&self.scanning);
        let root = read(&self.roots)
            .iter()
            .find(|root| root.id == root_id)
            .cloned()
            .ok_or(ShareError::NoSuchRoot)?;
        let known = self.store.share_files(root.id)?;
        let canonical_roots: Vec<PathBuf> = if self.filters.confines_links() {
            read(&self.roots)
                .iter()
                .filter_map(|root| std::fs::canonicalize(&root.path).ok())
                .collect()
        } else {
            Vec::new()
        };
        let outcome = scan::scan_root(
            &root,
            &known,
            &self.filters,
            &canonical_roots,
            self.probe.as_ref(),
        )?;
        self.store
            .apply_share_changes(root.id, &outcome.upserts, &outcome.removed)?;
        let mut table = write(&self.table);
        for row in &outcome.upserts {
            table.insert(table_file(&root, row));
        }
        let virtual_paths: Vec<String> = outcome
            .removed
            .iter()
            .map(|rel| virtual_path(&root.name, rel))
            .collect();
        table.remove_paths(virtual_paths.iter().map(String::as_str));
        drop(table);
        self.touch();
        Ok(outcome.report)
    }

    /// Rescans a root whenever something below it changes, after `debounce` of quiet, then calls
    /// `on_rescan` (once for the roots of one burst of changes). The watch covers the roots as
    /// they are now; [`Shares::set_roots`] does not move it (see [`Shares::on_roots_changed`]).
    pub fn watch(
        self: &Arc<Self>,
        debounce: std::time::Duration,
        on_rescan: impl Fn() + Send + 'static,
    ) -> Result<ShareWatcher, ShareError> {
        ShareWatcher::start(Arc::clone(self), debounce, on_rescan)
    }

    fn level_of(&self, user: &str) -> PermissionLevel {
        self.access.level(user)
    }
}

impl soulseek_rs::ShareIndex for Shares {
    fn search(&self, query: &str, user: &str, limit: usize) -> Vec<SharedFileHit> {
        let Some(_admission) = self.incoming.admit(query) else {
            return Vec::new();
        };
        let query = Query::parse(query);
        read(&self.table).search(&query, self.level_of(user), self.reveal, limit)
    }

    fn browse_listing(&self, user: &str) -> SharesListing {
        read(&self.table).listing(self.level_of(user), self.reveal)
    }

    fn folder_contents(&self, user: &str, folder: &str) -> Option<SharesListing> {
        read(&self.table).folder(folder, self.level_of(user), self.reveal)
    }

    fn resolve(&self, user: &str, virtual_path: &str) -> Option<ResolvedFile> {
        read(&self.table).resolve(virtual_path, self.level_of(user))
    }

    fn counts(&self) -> (u32, u32) {
        let table = read(&self.table);
        (
            u32::try_from(table.folder_count()).unwrap_or(u32::MAX),
            u32::try_from(table.len()).unwrap_or(u32::MAX),
        )
    }
}

fn table_file(root: &ShareRootRow, row: &ShareFileRow) -> TableFile {
    TableFile {
        virtual_path: virtual_path(&root.name, &row.rel_path),
        real_path: Path::new(&root.path).join(&row.rel_path),
        size: row.size,
        attributes: row.attributes,
        level: root.level,
    }
}

/// `Root` and `a/b.mp3` make `Root\a\b.mp3`.
fn virtual_path(root_name: &str, rel_path: &str) -> String {
    let mut path = String::with_capacity(root_name.len() + 1 + rel_path.len());
    path.push_str(root_name);
    path.push('\\');
    path.extend(rel_path.chars().map(|c| if c == '/' { '\\' } else { c }));
    path
}

/// A folder name peers can see: no separators, no path tricks (Nicotine+'s rules).
fn clean_root_name(name: &str) -> String {
    let name = name.replace(['/', '\\'], "_");
    let name = name.trim_matches(|c: char| c == ' ' || c == '"');
    match name {
        "" => "Shared".to_owned(),
        "." | ".." => name.replace('.', "_"),
        other => other.to_owned(),
    }
}

fn default_root_name(path: &Path) -> String {
    clean_root_name(
        &path
            .file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned()),
    )
}

/// `base`, or `base1`, `base2`… until it is not in `taken`.
fn unique_name(base: &str, taken: &HashSet<String>) -> String {
    let mut name = base.to_owned();
    let mut counter = 1;
    while taken.contains(&name) {
        name = format!("{base}{counter}");
        counter += 1;
    }
    name
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn read<T>(lock: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    lock.read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn write<T>(lock: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    lock.write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests;
