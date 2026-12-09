// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use orf_api::v1::{
    BatchFailure, BatchResult, EnqueueFailure, EnqueueRequest, EnqueueResult, TransferAction,
    TransferBatch, TransferInfo, UploadQueue,
};
use orf_core::store::Direction;
use serde::Deserialize;

use crate::convert::transfer_info;
use crate::daemon::Daemon;
use crate::error::{ApiError, NativeResult};
use crate::transfers::{Clearing, FileRequest};

async fn all(daemon: &Daemon, direction: Direction) -> NativeResult<Json<Vec<TransferInfo>>> {
    let rows = daemon
        .db(move |store| store.transfers(direction, None))
        .await?;
    Ok(Json(rows.iter().map(transfer_info).collect()))
}

pub async fn downloads(State(daemon): State<Arc<Daemon>>) -> NativeResult<Json<Vec<TransferInfo>>> {
    all(&daemon, Direction::Download).await
}

pub async fn uploads(State(daemon): State<Arc<Daemon>>) -> NativeResult<Json<Vec<TransferInfo>>> {
    all(&daemon, Direction::Upload).await
}

pub async fn enqueue(
    State(daemon): State<Arc<Daemon>>,
    Json(request): Json<EnqueueRequest>,
) -> NativeResult<(StatusCode, Json<EnqueueResult>)> {
    if request.user.trim().is_empty() {
        return Err(ApiError::bad_request("the user must not be blank").into());
    }
    if request.files.is_empty() {
        return Err(ApiError::bad_request("no files were given").into());
    }
    let files = request
        .files
        .into_iter()
        .map(|file| FileRequest {
            path: file.path,
            size: file.size,
        })
        .collect();
    let done = daemon
        .enqueue_downloads(request.user.trim(), files, None)
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(EnqueueResult {
            enqueued: done.enqueued.iter().map(transfer_info).collect(),
            failed: done
                .failed
                .into_iter()
                .map(|(path, message)| EnqueueFailure { path, message })
                .collect(),
        }),
    ))
}

pub async fn one(
    State(daemon): State<Arc<Daemon>>,
    Path(id): Path<i64>,
) -> NativeResult<Json<TransferInfo>> {
    let row = daemon.db(move |store| store.transfer(id)).await?;
    row.map(|row| Json(transfer_info(&row)))
        .ok_or_else(|| ApiError::not_found(format!("no transfer {id}")).into())
}

#[derive(Debug, Deserialize)]
pub struct CancelQuery {
    #[serde(default)]
    remove: bool,
}

pub async fn cancel(
    State(daemon): State<Arc<Daemon>>,
    Path(id): Path<i64>,
    Query(query): Query<CancelQuery>,
) -> NativeResult<StatusCode> {
    let found = if query.remove {
        daemon.remove_transfer(id).await?
    } else {
        daemon.cancel_transfer(id).await?
    };
    if found {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found(format!("no transfer {id}")).into())
    }
}

pub async fn retry(
    State(daemon): State<Arc<Daemon>>,
    Path(id): Path<i64>,
) -> NativeResult<Json<TransferInfo>> {
    daemon
        .retry_transfer(id)
        .await?
        .map(|row| Json(transfer_info(&row)))
        .ok_or_else(|| ApiError::not_found(format!("no transfer {id}")).into())
}

pub async fn pause(
    State(daemon): State<Arc<Daemon>>,
    Path(id): Path<i64>,
) -> NativeResult<Json<TransferInfo>> {
    daemon
        .pause_transfer(id)
        .await?
        .map(|row| Json(transfer_info(&row)))
        .ok_or_else(|| ApiError::not_found(format!("no transfer {id}")).into())
}

pub async fn resume(
    State(daemon): State<Arc<Daemon>>,
    Path(id): Path<i64>,
) -> NativeResult<Json<TransferInfo>> {
    daemon
        .resume_transfer(id)
        .await?
        .map(|row| Json(transfer_info(&row)))
        .ok_or_else(|| ApiError::not_found(format!("no transfer {id}")).into())
}

/// Does `action` to the transfer `id`; false when there is no such transfer.
async fn act(daemon: &Arc<Daemon>, action: TransferAction, id: i64) -> Result<bool, ApiError> {
    Ok(match action {
        TransferAction::Pause => daemon.pause_transfer(id).await?.is_some(),
        TransferAction::Resume => daemon.resume_transfer(id).await?.is_some(),
        TransferAction::Retry => daemon.retry_transfer(id).await?.is_some(),
        TransferAction::Cancel => daemon.cancel_transfer(id).await?,
        TransferAction::Remove => daemon.remove_transfer(id).await?,
    })
}

pub async fn batch(
    State(daemon): State<Arc<Daemon>>,
    Json(request): Json<TransferBatch>,
) -> NativeResult<Json<BatchResult>> {
    if request.ids.is_empty() {
        return Err(ApiError::bad_request("no transfers were given").into());
    }
    let mut done = 0;
    let mut failed = Vec::new();
    for id in request.ids {
        match act(&daemon, request.action, id).await {
            Ok(true) => done += 1,
            Ok(false) => failed.push(BatchFailure {
                id,
                message: format!("no transfer {id}"),
            }),
            Err(error) => failed.push(BatchFailure {
                id,
                message: error.to_string(),
            }),
        }
    }
    Ok(Json(BatchResult { done, failed }))
}

async fn clear_some(daemon: &Daemon, direction: &str, which: Clearing) -> NativeResult<StatusCode> {
    let direction = match direction {
        "downloads" => Direction::Download,
        "uploads" => Direction::Upload,
        other => return Err(ApiError::not_found(format!("no transfers named {other}")).into()),
    };
    daemon.clear_transfers(direction, which).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn clear(
    State(daemon): State<Arc<Daemon>>,
    Path(direction): Path<String>,
) -> NativeResult<StatusCode> {
    clear_some(&daemon, &direction, Clearing::Completed).await
}

pub async fn clear_succeeded(
    State(daemon): State<Arc<Daemon>>,
    Path(direction): Path<String>,
) -> NativeResult<StatusCode> {
    clear_some(&daemon, &direction, Clearing::Succeeded).await
}

pub async fn clear_failed(
    State(daemon): State<Arc<Daemon>>,
    Path(direction): Path<String>,
) -> NativeResult<StatusCode> {
    clear_some(&daemon, &direction, Clearing::Failed).await
}

pub async fn upload_queue(State(daemon): State<Arc<Daemon>>) -> Json<UploadQueue> {
    Json(UploadQueue {
        paused: daemon.uploads_paused(),
    })
}

pub async fn pause_uploads(State(daemon): State<Arc<Daemon>>) -> Json<UploadQueue> {
    daemon.set_uploads_paused(true);
    Json(UploadQueue { paused: true })
}

pub async fn resume_uploads(State(daemon): State<Arc<Daemon>>) -> Json<UploadQueue> {
    daemon.set_uploads_paused(false);
    Json(UploadQueue { paused: false })
}
