// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! `SharesController`: the share roots as slskd's `Share`s.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use orf_api::SharedFile;
use orf_core::store::ShareRootRow;
use serde_json::{Value, json};
use sha1::{Digest, Sha1};

use super::{Reply, dto, empty, json};
use crate::daemon::Daemon;
use crate::error::ApiError;
use crate::share_state;

/// slskd's id for a share: the SHA-1 of its alias, in hex.
fn share_id(alias: &str) -> String {
    Sha1::digest(alias.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

async fn counts(daemon: &Daemon, root: &ShareRootRow) -> Result<(usize, usize), ApiError> {
    let id = root.id;
    let files = daemon.db(move |store| store.share_files(id)).await?;
    let folders: std::collections::HashSet<&str> = files
        .iter()
        .map(|file| file.rel_path.rsplit_once('/').map_or("", |(dir, _)| dir))
        .collect();
    Ok((folders.len(), files.len()))
}

async fn share_json(daemon: &Daemon, root: &ShareRootRow) -> Result<Value, ApiError> {
    let (directories, files) = counts(daemon, root).await?;
    Ok(json!({
        "id": share_id(&root.name),
        "alias": root.name,
        "isExcluded": false,
        "localPath": root.path,
        "raw": format!("[{}]{}", root.name, root.path),
        "remotePath": root.name,
        "directories": directories,
        "files": files,
    }))
}

async fn roots(daemon: &Daemon) -> Result<Vec<ShareRootRow>, ApiError> {
    Ok(daemon.engine.shares().await?.roots())
}

pub async fn list(State(daemon): State<Arc<Daemon>>) -> Reply {
    let mut shares = Vec::new();
    for root in roots(&daemon).await? {
        shares.push(share_json(&daemon, &root).await?);
    }
    Ok(json(&json!({"local": shares})))
}

async fn find(daemon: &Daemon, id: &str) -> Result<ShareRootRow, ApiError> {
    roots(daemon)
        .await?
        .into_iter()
        .find(|root| share_id(&root.name).eq_ignore_ascii_case(id))
        .ok_or_else(|| ApiError::not_found(""))
}

pub async fn one(State(daemon): State<Arc<Daemon>>, Path(id): Path<String>) -> Reply {
    let root = find(&daemon, &id).await?;
    Ok(json(&share_json(&daemon, &root).await?))
}

/// The directories of a root, named like slskd's: `alias\sub\folder`.
async fn directories(daemon: &Daemon, root: &ShareRootRow) -> Result<Vec<Value>, ApiError> {
    let id = root.id;
    let rows = daemon.db(move |store| store.share_files(id)).await?;
    let mut groups: BTreeMap<String, Vec<SharedFile>> = BTreeMap::new();
    for row in rows {
        let (dir, name) = row.rel_path.rsplit_once('/').unwrap_or(("", &row.rel_path));
        let full = if dir.is_empty() {
            root.name.clone()
        } else {
            format!("{}\\{}", root.name, dir.replace('/', "\\"))
        };
        groups.entry(full).or_default().push(SharedFile {
            path: name.to_owned(),
            size: row.size,
            bitrate: row.attributes.bitrate,
            duration: row.attributes.duration,
            sample_rate: row.attributes.sample_rate,
            bit_depth: row.attributes.bit_depth,
        });
    }
    Ok(groups
        .iter()
        .map(|(name, files)| dto::directory(name, files))
        .collect())
}

pub async fn contents(State(daemon): State<Arc<Daemon>>) -> Reply {
    let mut all = Vec::new();
    for root in roots(&daemon).await? {
        all.extend(directories(&daemon, &root).await?);
    }
    Ok(json(&all))
}

pub async fn contents_of(State(daemon): State<Arc<Daemon>>, Path(id): Path<String>) -> Reply {
    let root = find(&daemon, &id).await?;
    Ok(json(&directories(&daemon, &root).await?))
}

pub async fn rescan(State(daemon): State<Arc<Daemon>>) -> Reply {
    share_state::rescan(&daemon).await.map_err(|error| {
        if error.status == StatusCode::CONFLICT {
            ApiError::conflict("A share scan is already in progress")
        } else {
            error
        }
    })?;
    Ok(empty(StatusCode::OK))
}

/// A scan cannot be stopped midway; with none running, there is nothing to cancel either way.
pub async fn cancel_scan(State(daemon): State<Arc<Daemon>>) -> Reply {
    if daemon.scanning.load(Ordering::Relaxed) {
        return Err(ApiError::new(
            StatusCode::NOT_IMPLEMENTED,
            "A share scan can not be cancelled",
        )
        .into());
    }
    Err(ApiError::not_found("No scan is in progress").into())
}
