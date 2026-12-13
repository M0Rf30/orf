// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The shares as the API shows and changes them.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};

use orf_api::v1::{ServerEvent, ShareRootInfo, ShareStatus};
use orf_core::shares::ShareRootConfig;
use orf_core::store::{PermissionLevel, ShareRootRow};

use crate::daemon::Daemon;
use crate::error::ApiError;
use crate::settings_file;

fn level_name(level: PermissionLevel) -> &'static str {
    match level {
        PermissionLevel::Public => "public",
        PermissionLevel::Buddy => "buddy",
        PermissionLevel::Trusted => "trusted",
    }
}

/// How many folders and files a root holds.
async fn root_info(daemon: &Daemon, root: ShareRootRow) -> Result<ShareRootInfo, ApiError> {
    let id = root.id;
    let files = daemon.db(move |store| store.share_files(id)).await?;
    let folders: HashSet<&str> = files
        .iter()
        .map(|file| {
            file.rel_path
                .rsplit_once(['/', '\\'])
                .map_or("", |(dir, _)| dir)
        })
        .collect();
    Ok(ShareRootInfo {
        name: root.name,
        path: root.path,
        level: level_name(root.level).to_owned(),
        directories: u32::try_from(folders.len()).unwrap_or(u32::MAX),
        files: u32::try_from(files.len()).unwrap_or(u32::MAX),
    })
}

pub async fn status(daemon: &Daemon) -> Result<ShareStatus, ApiError> {
    let shares = daemon.engine.shares().await?;
    let mut roots = Vec::new();
    for root in shares.roots() {
        roots.push(root_info(daemon, root).await?);
    }
    Ok(ShareStatus {
        scanning: daemon.scanning.load(Ordering::Relaxed),
        directories: u32::try_from(shares.folder_count()).unwrap_or(u32::MAX),
        files: u32::try_from(shares.file_count()).unwrap_or(u32::MAX),
        roots,
    })
}

/// Marks a scan as running for as long as it lives, even when the request that started it is
/// dropped half way.
struct Scanning<'a>(&'a AtomicBool);

impl Drop for Scanning<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Scans the shares; refused while a scan runs.
pub async fn rescan(daemon: &Daemon) -> Result<(), ApiError> {
    if daemon.scanning.swap(true, Ordering::AcqRel) {
        return Err(ApiError::conflict("a scan is already running"));
    }
    let scanning = Scanning(&daemon.scanning);
    let report = daemon.engine.rescan_shares().await;
    drop(scanning);
    report?;
    let shares = daemon.engine.shares().await?;
    daemon.publish(ServerEvent::SharesScanned {
        directories: u32::try_from(shares.folder_count()).unwrap_or(u32::MAX),
        files: u32::try_from(shares.file_count()).unwrap_or(u32::MAX),
    });
    Ok(())
}

fn config_of(rows: &[ShareRootRow]) -> Vec<ShareRootConfig> {
    rows.iter()
        .map(|row| ShareRootConfig {
            path: row.path.clone().into(),
            name: Some(row.name.clone()),
            level: row.level,
        })
        .collect()
}

/// Applies a new list of roots, and keeps it in `orf.toml` so a restart does not undo it.
async fn apply(daemon: &Daemon, roots: Vec<ShareRootConfig>) -> Result<(), ApiError> {
    let shares = daemon.engine.shares().await?;
    let wanted = roots.clone();
    tokio::task::spawn_blocking(move || shares.set_roots(&wanted))
        .await?
        .map_err(orf_core::Error::from)?;
    settings_file::set_share_roots(&daemon.paths.orf_toml, &roots)
}

/// Serialises edits of the root list, which are read-modify-write.
static EDITING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub async fn add_root(daemon: &Daemon, root: ShareRootConfig) -> Result<ShareRootInfo, ApiError> {
    let _editing = EDITING.lock().await;
    if !root.path.is_dir() {
        return Err(ApiError::bad_request(format!(
            "{} is not a directory",
            root.path.display()
        )));
    }
    let shares = daemon.engine.shares().await?;
    let mut roots = config_of(&shares.roots());
    let wanted = root.path.to_string_lossy().into_owned();
    if shares.roots().iter().any(|row| row.path == wanted) {
        return Err(ApiError::conflict("that folder is already shared"));
    }
    roots.push(root);
    apply(daemon, roots).await?;
    let added = shares
        .roots()
        .into_iter()
        .find(|row| row.path == wanted)
        .ok_or_else(|| ApiError::internal("the shared folder was not added"))?;
    let id = added.id;
    let scan = shares.clone();
    tokio::task::spawn_blocking(move || scan.rescan_root(id))
        .await?
        .map_err(orf_core::Error::from)?;
    root_info(daemon, added).await
}

pub async fn remove_root(daemon: &Daemon, name: &str) -> Result<(), ApiError> {
    let _editing = EDITING.lock().await;
    let shares = daemon.engine.shares().await?;
    let rows = shares.roots();
    if !rows.iter().any(|row| row.name == name) {
        return Err(ApiError::not_found(format!(
            "no shared folder named {name}"
        )));
    }
    // One root goes, even when several carry the name.
    let mut rest: Vec<ShareRootRow> = rows;
    if let Some(at) = rest.iter().position(|row| row.name == name) {
        rest.remove(at);
    }
    apply(daemon, config_of(&rest)).await
}
