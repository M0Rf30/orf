// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! `TransfersController`.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use orf_api::v1::Role;
use orf_core::store::{Direction, TransferRecord};
use serde::Deserialize;
use serde_json::{Value, json};

use orf_hooks::payload::{self, remote_directory};

use super::{Reply, empty, guid, json};
use crate::auth::Identity;
use crate::daemon::Daemon;
use crate::error::ApiError;
use crate::transfers::{Batch, Clearing, FileRequest};
use orf_hooks::{ids, time};

/// One user's transfers, by remote directory.
type UserGroup<'a> = (&'a str, Vec<(&'a str, Vec<&'a TransferRecord>)>);

/// `UserResponse`s: the transfers grouped by user and then by remote directory.
fn grouped(rows: &[TransferRecord], only: Option<&str>) -> Vec<Value> {
    let mut users: Vec<UserGroup<'_>> = Vec::new();
    for row in rows
        .iter()
        .filter(|row| only.is_none_or(|u| row.username == u))
    {
        let dir = remote_directory(&row.remote_path);
        let at = match users.iter().position(|(user, _)| *user == row.username) {
            Some(at) => at,
            None => {
                users.push((&row.username, Vec::new()));
                users.len() - 1
            }
        };
        let Some((_, dirs)) = users.get_mut(at) else {
            continue;
        };
        match dirs.iter_mut().find(|(d, _)| *d == dir) {
            Some((_, files)) => files.push(row),
            None => dirs.push((dir, vec![row])),
        }
    }
    users
        .into_iter()
        .map(|(user, dirs)| {
            json!({
                "username": user,
                "directories": dirs.into_iter().map(|(dir, files)| json!({
                    "directory": dir,
                    "fileCount": files.len(),
                    "files": files.into_iter().map(payload::transfer).collect::<Vec<_>>(),
                })).collect::<Vec<_>>(),
            })
        })
        .collect()
}

async fn all(daemon: &Daemon, direction: Direction) -> Result<Vec<TransferRecord>, ApiError> {
    daemon
        .db(move |store| store.transfers(direction, None))
        .await
}

pub async fn downloads(State(daemon): State<Arc<Daemon>>) -> Reply {
    Ok(json(&grouped(
        &all(&daemon, Direction::Download).await?,
        None,
    )))
}

pub async fn uploads(State(daemon): State<Arc<Daemon>>) -> Reply {
    Ok(json(&grouped(
        &all(&daemon, Direction::Upload).await?,
        None,
    )))
}

async fn of_user(daemon: &Daemon, direction: Direction, user: &str) -> Reply {
    let rows = all(daemon, direction).await?;
    let users = grouped(&rows, Some(user));
    match users.into_iter().next() {
        Some(user) => Ok(json(&user)),
        None => Err(ApiError::not_found("").into()),
    }
}

pub async fn downloads_of(State(daemon): State<Arc<Daemon>>, Path(user): Path<String>) -> Reply {
    of_user(&daemon, Direction::Download, &user).await
}

pub async fn uploads_of(State(daemon): State<Arc<Daemon>>, Path(user): Path<String>) -> Reply {
    of_user(&daemon, Direction::Upload, &user).await
}

/// The row a GUID names, if it is of `direction`.
async fn find(daemon: &Daemon, direction: Direction, id: &str) -> Result<TransferRecord, ApiError> {
    let id = guid(id)?;
    let row = match ids::unguid(&id) {
        Some(row) => daemon.db(move |store| store.transfer(row)).await?,
        None => None,
    };
    row.filter(|row| row.direction == direction)
        .ok_or_else(|| ApiError::not_found(""))
}

pub async fn download(
    State(daemon): State<Arc<Daemon>>,
    Path((_, id)): Path<(String, String)>,
) -> Reply {
    Ok(json(&payload::transfer(
        &find(&daemon, Direction::Download, &id).await?,
    )))
}

pub async fn upload(
    State(daemon): State<Arc<Daemon>>,
    Path((_, id)): Path<(String, String)>,
) -> Reply {
    Ok(json(&payload::transfer(
        &find(&daemon, Direction::Upload, &id).await?,
    )))
}

pub async fn position(
    State(daemon): State<Arc<Daemon>>,
    axum::Extension(identity): axum::Extension<Identity>,
    Path((_, id)): Path<(String, String)>,
) -> Reply {
    identity.require(Role::ReadWrite)?;
    let row = find(&daemon, Direction::Download, &id).await?;
    match row.queue_position {
        Some(place) => Ok(json(&place)),
        None => Err(ApiError::not_found("").into()),
    }
}

#[derive(Debug, Deserialize)]
pub struct CancelQuery {
    #[serde(default, deserialize_with = "super::lenient_bool")]
    remove: bool,
}

async fn cancel(daemon: &Daemon, direction: Direction, id: &str, remove: bool) -> Reply {
    let row = find(daemon, direction, id).await;
    if remove {
        let row = row?;
        daemon.remove_transfer(row.id).await?;
    } else if let Ok(row) = row {
        daemon.cancel_transfer(row.id).await?;
    }
    Ok(empty(StatusCode::NO_CONTENT))
}

pub async fn cancel_download(
    State(daemon): State<Arc<Daemon>>,
    Path((_, id)): Path<(String, String)>,
    Query(query): Query<CancelQuery>,
) -> Reply {
    cancel(&daemon, Direction::Download, &id, query.remove).await
}

pub async fn cancel_upload(
    State(daemon): State<Arc<Daemon>>,
    Path((_, id)): Path<(String, String)>,
    Query(query): Query<CancelQuery>,
) -> Reply {
    cancel(&daemon, Direction::Upload, &id, query.remove).await
}

pub async fn clear_downloads(State(daemon): State<Arc<Daemon>>) -> Reply {
    daemon
        .clear_transfers(Direction::Download, Clearing::Completed)
        .await?;
    Ok(empty(StatusCode::NO_CONTENT))
}

pub async fn clear_uploads(State(daemon): State<Arc<Daemon>>) -> Reply {
    daemon
        .clear_transfers(Direction::Upload, Clearing::Completed)
        .await?;
    Ok(empty(StatusCode::NO_CONTENT))
}

/// `QueueDownloadRequest`.
#[derive(Debug, Deserialize)]
pub struct QueueRequest {
    filename: Option<String>,
    #[serde(default)]
    size: u64,
}

/// Whether a path has a `..` or `.` segment.
fn traverses(path: &str) -> bool {
    path.split(['/', '\\'])
        .any(|segment| segment == ".." || segment == ".")
}

pub async fn enqueue(
    State(daemon): State<Arc<Daemon>>,
    Path(user): Path<String>,
    Json(requests): Json<Vec<Option<QueueRequest>>>,
) -> Reply {
    if requests.is_empty() {
        return Err(ApiError::bad_request("At least one file is required").into());
    }
    let mut files = Vec::new();
    for request in requests {
        let Some(request) = request else {
            return Err(ApiError::bad_request("One or more files in the request are null").into());
        };
        let Some(filename) = request.filename.filter(|name| !name.trim().is_empty()) else {
            return Err(ApiError::bad_request("The Filename field is required.").into());
        };
        if traverses(&filename) {
            return Err(ApiError::bad_request(
                "One or more files in the request contain a dangerous path traversal segment",
            )
            .into());
        }
        files.push(FileRequest {
            path: filename,
            size: Some(request.size),
        });
    }
    let done = daemon.enqueue_downloads(&user, files, None).await?;
    let mut response = json(&json!({
        "enqueued": done.enqueued.iter().map(payload::transfer).collect::<Vec<_>>(),
        "failed": done.failed.iter().map(|(filename, message)| json!({
            "filename": filename,
            "message": message,
        })).collect::<Vec<_>>(),
    }));
    *response.status_mut() = StatusCode::CREATED;
    Ok(response)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchRequest {
    id: Option<String>,
    search_id: Option<String>,
    username: Option<String>,
    #[serde(default)]
    files: Vec<Option<BatchFile>>,
    #[serde(default)]
    options: BatchOptions,
}

#[derive(Debug, Deserialize)]
pub struct BatchFile {
    filename: Option<String>,
    size: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchOptions {
    destination: Option<String>,
    external_id: Option<String>,
}

fn batch_json(batch: &Batch, external_id: Option<&str>) -> Value {
    let mut options = serde_json::Map::new();
    if let Some(destination) = &batch.destination {
        options.insert("destination".to_owned(), json!(destination));
    }
    if let Some(external) = external_id {
        options.insert("externalId".to_owned(), json!(external));
    }
    let mut out = serde_json::Map::new();
    if let Some(search) = &batch.search_id {
        out.insert("searchId".to_owned(), json!(search));
    }
    out.insert("id".to_owned(), json!(batch.id));
    out.insert("username".to_owned(), json!(batch.username));
    out.insert("direction".to_owned(), json!("Download"));
    out.insert(
        "createdAt".to_owned(),
        json!(time::iso(batch.created_at_ms)),
    );
    out.insert("options".to_owned(), Value::Object(options));
    Value::Object(out)
}

pub async fn enqueue_batch(
    State(daemon): State<Arc<Daemon>>,
    Json(request): Json<BatchRequest>,
) -> Reply {
    let Some(username) = request.username.filter(|name| !name.trim().is_empty()) else {
        return Err(ApiError::bad_request("The Username field is required.").into());
    };
    if request.files.is_empty() {
        return Err(ApiError::bad_request(
            "The field Files must be a string or array type with a minimum length of '1'.",
        )
        .into());
    }
    let mut files = Vec::new();
    for file in request.files {
        let Some(file) = file else {
            return Err(ApiError::bad_request("One or more files in the request are null").into());
        };
        let (Some(filename), Some(size)) =
            (file.filename.filter(|n| !n.trim().is_empty()), file.size)
        else {
            return Err(
                ApiError::bad_request("Filename and Size are required for every file").into(),
            );
        };
        if traverses(&filename) {
            return Err(
                ApiError::bad_request("A filename contains a path traversal segment").into(),
            );
        }
        if files.iter().any(|f: &FileRequest| f.path == filename) {
            return Err(
                ApiError::bad_request("Two or more files in the request are repeated").into(),
            );
        }
        files.push(FileRequest {
            path: filename,
            size: Some(size),
        });
    }
    let destination = request.options.destination.filter(|d| !d.trim().is_empty());
    if let Some(destination) = &destination
        && (traverses(destination)
            || destination.starts_with(['/', '\\'])
            || destination.contains(':'))
    {
        return Err(ApiError::bad_request(
            "The destination must be a relative path without traversal",
        )
        .into());
    }
    let parse = |id: Option<String>| {
        id.filter(|id| !id.trim().is_empty())
            .map(|id| guid(&id))
            .transpose()
            .map_err(|_| {
                ApiError::bad_request("One or more provided identifiers is not a valid GUID/UUID")
            })
    };
    let batch_id = parse(request.id)?.unwrap_or_else(ids::random_guid);
    let search_id = parse(request.search_id)?;
    let batch = Batch {
        id: batch_id.clone(),
        search_id,
        username: username.clone(),
        created_at_ms: time::now_ms(),
        destination,
    };
    if !daemon.add_batch(batch.clone()) {
        return Err(
            ApiError::conflict(format!("A batch with ID {batch_id} already exists")).into(),
        );
    }
    let total = files.len();
    let done = daemon
        .enqueue_downloads(&username, files, Some(batch_id))
        .await?;
    let status = if done.failed.len() == total {
        StatusCode::OK
    } else if done.failed.is_empty() {
        StatusCode::CREATED
    } else {
        StatusCode::MULTI_STATUS
    };
    let mut response = json(&json!({
        "batch": batch_json(&batch, request.options.external_id.as_deref()),
        "failures": done.failed.iter().map(|(filename, message)| json!({
            "filename": filename,
            "message": message,
        })).collect::<Vec<_>>(),
    }));
    *response.status_mut() = status;
    Ok(response)
}

pub async fn batch(State(daemon): State<Arc<Daemon>>, Path(id): Path<String>) -> Reply {
    let id = guid(&id).map_err(|_| {
        ApiError::bad_request(format!("The specified id {id} is not a valid GUID/UUID"))
    })?;
    match daemon.batch(&id) {
        Some(batch) => Ok(json(&batch_json(&batch, None))),
        None => Err(ApiError::not_found("").into()),
    }
}
