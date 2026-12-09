// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! `SearchesController`.

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use serde::Deserialize;

use super::{Reply, dto, empty, guid, json};
use crate::daemon::Daemon;
use crate::error::ApiError;
use crate::searches::{SearchEntry, SearchParams};

/// `slskd.Search.API.SearchRequest`; `searchTimeout` is in milliseconds.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchRequest {
    id: Option<String>,
    file_limit: Option<u32>,
    filter_responses: Option<bool>,
    maximum_peer_queue_length: Option<u32>,
    minimum_peer_upload_speed: Option<u32>,
    minimum_response_file_count: Option<u32>,
    response_limit: Option<u32>,
    search_text: Option<String>,
    search_timeout: Option<u64>,
}

/// `SearchOptions` defaults of Soulseek.NET.
const TIMEOUT_MS: u64 = 15_000;
const RESPONSE_LIMIT: u32 = 100;
const FILE_LIMIT: u32 = 10_000;

fn entry(daemon: &Daemon, id: &str) -> Result<Arc<SearchEntry>, ApiError> {
    let id = guid(id)?;
    daemon
        .searches
        .get(&id)
        .ok_or_else(|| ApiError::not_found(""))
}

pub async fn start(State(daemon): State<Arc<Daemon>>, Json(request): Json<SearchRequest>) -> Reply {
    let text = request.search_text.unwrap_or_default();
    if text.trim().is_empty() {
        return Err(ApiError::bad_request(
            "The field SearchText can not be null, empty, or consist of only whitespace",
        )
        .into());
    }
    let timeout = request.search_timeout.unwrap_or(TIMEOUT_MS);
    if timeout < 5 {
        return Err(ApiError::bad_request(
            "The field SearchTimeout must be between 5 and 2147483647.",
        )
        .into());
    }
    let id = request.id.as_deref().map(guid).transpose()?;
    let params = SearchParams {
        id,
        query: text,
        timeout: Duration::from_millis(timeout),
        response_limit: request.response_limit.unwrap_or(RESPONSE_LIMIT),
        file_limit: request.file_limit.unwrap_or(FILE_LIMIT),
        filter_responses: request.filter_responses.unwrap_or(true),
        min_file_count: request.minimum_response_file_count.unwrap_or(1),
        max_queue_length: request.maximum_peer_queue_length.unwrap_or(1_000_000),
        min_upload_speed: request.minimum_peer_upload_speed.unwrap_or(0),
    };
    let entry = daemon.start_search(params)?;
    Ok(json(&dto::search(&entry, None)))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OneQuery {
    #[serde(default, deserialize_with = "super::lenient_bool")]
    include_responses: bool,
}

pub async fn one(
    State(daemon): State<Arc<Daemon>>,
    Path(id): Path<String>,
    Query(query): Query<OneQuery>,
) -> Reply {
    let entry = entry(&daemon, &id)?;
    if query.include_responses {
        let responses = daemon.search_responses(&entry).await?;
        Ok(json(&dto::search(&entry, Some(&responses))))
    } else {
        Ok(json(&dto::search(&entry, None)))
    }
}

pub async fn responses(State(daemon): State<Arc<Daemon>>, Path(id): Path<String>) -> Reply {
    let entry = entry(&daemon, &id)?;
    let responses = daemon.search_responses(&entry).await?;
    Ok(json(
        &responses
            .iter()
            .map(|response| dto::response(entry.token, response))
            .collect::<Vec<_>>(),
    ))
}

pub async fn list(State(daemon): State<Arc<Daemon>>) -> Reply {
    let mut entries = daemon.searches.all();
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.started_at_ms));
    Ok(json(
        &entries
            .iter()
            .map(|entry| dto::search(entry, None))
            .collect::<Vec<_>>(),
    ))
}

pub async fn cancel(State(daemon): State<Arc<Daemon>>, Path(id): Path<String>) -> Reply {
    let entry = entry(&daemon, &id)?;
    let _ = daemon.cancel_search(&entry.id);
    Ok(empty(StatusCode::OK))
}

pub async fn remove(State(daemon): State<Arc<Daemon>>, Path(id): Path<String>) -> Reply {
    let entry = entry(&daemon, &id)?;
    daemon.delete_search(&entry.id).await?;
    Ok(empty(StatusCode::NO_CONTENT))
}
