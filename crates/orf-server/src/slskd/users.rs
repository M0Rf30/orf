// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! `UsersController`. Every route asks for `ReadWrite`, status and info included, as slskd's
//! does.

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use orf_api::SharedFile;
use orf_api::v1::{DirectoryRequest, Presence, Role};
use serde_json::{Value, json};

use super::{Reply, dto, json};
use crate::auth::Identity;
use crate::daemon::Daemon;
use crate::error::ApiError;
use orf_hooks::payload::remote_directory;

const STATUS_TIMEOUT: Duration = Duration::from_secs(15);
const BROWSE_TIMEOUT: Duration = Duration::from_secs(90);
const DIRECTORY_TIMEOUT: Duration = Duration::from_secs(30);

pub async fn endpoint(
    axum::Extension(identity): axum::Extension<Identity>,
    Path(username): Path<String>,
) -> Reply {
    identity.require(Role::ReadWrite)?;
    // The protocol library keeps a peer's address to itself.
    Err(ApiError::new(
        StatusCode::NOT_IMPLEMENTED,
        format!("The address of {username} is not available"),
    )
    .into())
}

/// The directories a list of files makes, in order of first appearance.
fn directories(files: &[SharedFile]) -> Vec<Value> {
    let mut groups: Vec<(&str, Vec<SharedFile>)> = Vec::new();
    for file in files {
        let dir = remote_directory(&file.path);
        match groups.iter_mut().find(|(name, _)| *name == dir) {
            Some((_, group)) => group.push(file.clone()),
            None => groups.push((dir, vec![file.clone()])),
        }
    }
    groups
        .iter()
        .map(|(name, group)| dto::directory(name, group))
        .collect()
}

pub async fn browse(
    State(daemon): State<Arc<Daemon>>,
    axum::Extension(identity): axum::Extension<Identity>,
    Path(username): Path<String>,
) -> Reply {
    identity.require(Role::ReadWrite)?;
    let listing = daemon
        .engine
        .browse(&username, BROWSE_TIMEOUT)
        .await
        .map_err(ApiError::from)?;
    let open = directories(&listing.files);
    let locked = directories(&listing.locked_files);
    Ok(json(&json!({
        "directories": open,
        "directoryCount": open.len(),
        "lockedDirectories": locked,
        "lockedDirectoryCount": locked.len(),
    })))
}

/// Browses are not tracked, so there is no progress to tell.
pub async fn browse_status(Path(_): Path<String>) -> Reply {
    Err(ApiError::not_found("").into())
}

pub async fn directory(
    State(daemon): State<Arc<Daemon>>,
    axum::Extension(identity): axum::Extension<Identity>,
    Path(username): Path<String>,
    Json(request): Json<DirectoryRequest>,
) -> Reply {
    identity.require(Role::ReadWrite)?;
    if request.directory.is_empty() {
        return Err(ApiError::bad_request("").into());
    }
    let found = daemon
        .engine
        .folder_contents(&username, &request.directory, DIRECTORY_TIMEOUT)
        .await
        .map_err(ApiError::from)?;
    Ok(json(
        &found
            .iter()
            .map(|directory| dto::directory(&directory.name, &directory.files))
            .collect::<Vec<_>>(),
    ))
}

pub async fn info(
    State(daemon): State<Arc<Daemon>>,
    axum::Extension(identity): axum::Extension<Identity>,
    Path(username): Path<String>,
) -> Reply {
    identity.require(Role::ReadWrite)?;
    let profile = daemon
        .engine
        .peer_profile(&username, STATUS_TIMEOUT)
        .await
        .map_err(ApiError::from)?;
    Ok(json(&json!({
        "description": profile.description,
        "hasFreeUploadSlot": profile.free_slot,
        "hasPicture": profile.has_picture,
        "queueLength": profile.queue_length,
        "uploadSlots": profile.upload_slots,
    })))
}

pub async fn status(
    State(daemon): State<Arc<Daemon>>,
    axum::Extension(identity): axum::Extension<Identity>,
    Path(username): Path<String>,
) -> Reply {
    identity.require(Role::ReadWrite)?;
    let status = daemon
        .engine
        .user_status(&username, STATUS_TIMEOUT)
        .await
        .map_err(ApiError::from)?;
    Ok(json(&json!({
        "isPrivileged": status.privileged,
        "presence": match status.presence {
            Presence::Offline | Presence::Unknown => "Offline",
            Presence::Away => "Away",
            Presence::Online => "Online",
        },
    })))
}
