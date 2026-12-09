// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use orf_api::v1::{StreamInfo, StreamRequest, TransferInfo};

use crate::convert::transfer_info;
use crate::daemon::Daemon;
use crate::error::{ApiError, NativeResult};

fn info(daemon: &Daemon, id: &str) -> Result<StreamInfo, ApiError> {
    daemon
        .streams
        .get(id)
        .map(|stream| stream.info())
        .ok_or_else(|| ApiError::not_found(format!("no stream {id}")))
}

pub async fn start(
    State(daemon): State<Arc<Daemon>>,
    Json(request): Json<StreamRequest>,
) -> NativeResult<(StatusCode, Json<StreamInfo>)> {
    if request.user.trim().is_empty() || request.path.trim().is_empty() {
        return Err(ApiError::bad_request("the user and the path must not be blank").into());
    }
    let stream = daemon
        .open_stream(
            request.user.trim(),
            &request.path,
            request.size,
            request.free_slot,
            &request.next,
        )
        .await?;
    Ok((StatusCode::CREATED, Json(stream.info())))
}

pub async fn list(State(daemon): State<Arc<Daemon>>) -> Json<Vec<StreamInfo>> {
    Json(daemon.streams.list().iter().map(|s| s.info()).collect())
}

pub async fn one(
    State(daemon): State<Arc<Daemon>>,
    Path(id): Path<String>,
) -> NativeResult<Json<StreamInfo>> {
    Ok(Json(info(&daemon, &id)?))
}

pub async fn cancel(
    State(daemon): State<Arc<Daemon>>,
    Path(id): Path<String>,
) -> NativeResult<StatusCode> {
    if daemon.streams.cancel(&id) {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found(format!("no stream {id}")).into())
    }
}

pub async fn keep(
    State(daemon): State<Arc<Daemon>>,
    Path(id): Path<String>,
) -> NativeResult<Json<TransferInfo>> {
    let record = daemon.keep_stream(&id).await?;
    Ok(Json(transfer_info(&record)))
}
