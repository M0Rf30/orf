// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use orf_api::SearchResponse;
use orf_api::v1::{SearchInfo, SearchRequest};

use crate::daemon::Daemon;
use crate::error::{ApiError, NativeResult};
use crate::searches::{SearchEntry, SearchParams};

const DEFAULT_TIMEOUT_SECS: u32 = 15;

fn entry(daemon: &Daemon, id: &str) -> Result<Arc<SearchEntry>, ApiError> {
    daemon
        .searches
        .get(id)
        .ok_or_else(|| ApiError::not_found(format!("no search {id}")))
}

pub async fn list(State(daemon): State<Arc<Daemon>>) -> Json<Vec<SearchInfo>> {
    Json(daemon.searches.all().iter().map(|e| e.info()).collect())
}

pub async fn start(
    State(daemon): State<Arc<Daemon>>,
    Json(request): Json<SearchRequest>,
) -> NativeResult<(StatusCode, Json<SearchInfo>)> {
    let limits = &daemon.config().search;
    let params = SearchParams {
        id: None,
        query: request.query,
        timeout: Duration::from_secs(u64::from(
            request.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS).max(1),
        )),
        response_limit: request.response_limit.unwrap_or(limits.response_limit),
        file_limit: request.file_limit.unwrap_or(limits.file_limit),
        filter_responses: true,
        min_file_count: request.min_file_count.unwrap_or(1),
        max_queue_length: request.max_queue_length.unwrap_or(u32::MAX),
        min_upload_speed: request.min_upload_speed.unwrap_or(0),
    };
    let entry = daemon.start_search(params)?;
    Ok((StatusCode::CREATED, Json(entry.info())))
}

pub async fn one(
    State(daemon): State<Arc<Daemon>>,
    Path(id): Path<String>,
) -> NativeResult<Json<SearchInfo>> {
    Ok(Json(entry(&daemon, &id)?.info()))
}

pub async fn responses(
    State(daemon): State<Arc<Daemon>>,
    Path(id): Path<String>,
) -> NativeResult<Json<Vec<SearchResponse>>> {
    let entry = entry(&daemon, &id)?;
    let stored = daemon.search_responses(&entry).await?;
    Ok(Json(
        stored
            .into_iter()
            .map(|r| SearchResponse {
                user: r.user,
                free_slot: r.free_slot,
                upload_speed: r.upload_speed,
                files: r.files,
                locked_files: r.locked_files,
            })
            .collect(),
    ))
}

pub async fn cancel(
    State(daemon): State<Arc<Daemon>>,
    Path(id): Path<String>,
) -> NativeResult<Json<SearchInfo>> {
    let entry = entry(&daemon, &id)?;
    // A search that is over is left as it is.
    let _ = daemon.cancel_search(&id);
    Ok(Json(entry.info()))
}

pub async fn remove(
    State(daemon): State<Arc<Daemon>>,
    Path(id): Path<String>,
) -> NativeResult<StatusCode> {
    if daemon.delete_search(&id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found(format!("no search {id}")).into())
    }
}
