// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Automation: wants, the jobs that fulfil them, and MusicBrainz lookups to add wants from.

use std::collections::HashSet;
use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use orf_api::v1::{
    AddWant, AutomationStatus, JobDetail, JobInfo, MusicBrainzHit, WantInfo, WantPatch,
};
use orf_automation::convert;
use orf_core::store::JobRecord;
use serde::Deserialize;

use crate::daemon::Daemon;
use crate::error::{ApiError, NativeResult};

/// Jobs listed when the caller names no limit.
const DEFAULT_JOBS: u32 = 200;
/// The most jobs one call lists.
const MAX_JOBS: u32 = 1000;

/// A job as the API shows it, with its download's progress.
async fn info(daemon: &Daemon, job: JobRecord) -> NativeResult<JobInfo> {
    let (job, (bytes, total)) = daemon
        .db(move |store| {
            let progress = convert::progress(store, &job)?;
            Ok((job, progress))
        })
        .await?;
    Ok(convert::job_info(&job, bytes, total))
}

pub async fn status(State(daemon): State<Arc<Daemon>>) -> NativeResult<Json<AutomationStatus>> {
    let automation = daemon.automation.clone();
    let status = tokio::task::spawn_blocking(move || automation.status())
        .await
        .map_err(ApiError::from)??;
    Ok(Json(status))
}

pub async fn wants(State(daemon): State<Arc<Daemon>>) -> NativeResult<Json<Vec<WantInfo>>> {
    let wants = daemon.db(|store| store.wants()).await?;
    Ok(Json(wants.iter().map(convert::want_info).collect()))
}

pub async fn add_want(
    State(daemon): State<Arc<Daemon>>,
    Json(body): Json<AddWant>,
) -> NativeResult<(StatusCode, Json<WantInfo>)> {
    let known: HashSet<i64> = daemon
        .db(|store| store.wants())
        .await?
        .into_iter()
        .map(|want| want.id)
        .collect();
    let want = daemon.automation.add_want(body.kind, &body.target).await?;
    let status = if known.contains(&want.id) {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    Ok((status, Json(convert::want_info(&want))))
}

pub async fn set_want(
    State(daemon): State<Arc<Daemon>>,
    Path(id): Path<i64>,
    Json(body): Json<WantPatch>,
) -> NativeResult<Json<WantInfo>> {
    let want = daemon.automation.set_want_enabled(id, body.enabled).await?;
    Ok(Json(convert::want_info(&want)))
}

pub async fn remove_want(
    State(daemon): State<Arc<Daemon>>,
    Path(id): Path<i64>,
) -> NativeResult<StatusCode> {
    daemon.automation.remove_want(id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
pub struct JobsQuery {
    limit: Option<u32>,
}

pub async fn jobs(
    State(daemon): State<Arc<Daemon>>,
    Query(query): Query<JobsQuery>,
) -> NativeResult<Json<Vec<JobInfo>>> {
    let limit = query.limit.unwrap_or(DEFAULT_JOBS).clamp(1, MAX_JOBS);
    let listed = daemon
        .db(move |store| {
            let jobs = store.jobs(limit)?;
            jobs.into_iter()
                .map(|job| {
                    let progress = convert::progress(store, &job)?;
                    Ok((job, progress))
                })
                .collect::<Result<Vec<_>, _>>()
        })
        .await?;
    Ok(Json(
        listed
            .iter()
            .map(|(job, (bytes, total))| convert::job_info(job, *bytes, *total))
            .collect(),
    ))
}

pub async fn job(
    State(daemon): State<Arc<Daemon>>,
    Path(id): Path<i64>,
) -> NativeResult<Json<JobDetail>> {
    let found = daemon
        .db(move |store| {
            let Some(job) = store.job(id)? else {
                return Ok(None);
            };
            let progress = convert::progress(store, &job)?;
            let candidates = store.candidates(id)?;
            Ok(Some((job, progress, candidates)))
        })
        .await?;
    let (job, (bytes, total), candidates) =
        found.ok_or_else(|| ApiError::not_found(format!("no job {id}")))?;
    Ok(Json(JobDetail {
        job: convert::job_info(&job, bytes, total),
        candidates: candidates.iter().map(convert::candidate_info).collect(),
    }))
}

pub async fn remove_job(
    State(daemon): State<Arc<Daemon>>,
    Path(id): Path<i64>,
) -> NativeResult<StatusCode> {
    daemon.automation.remove_job(id).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn retry(
    State(daemon): State<Arc<Daemon>>,
    Path(id): Path<i64>,
) -> NativeResult<Json<JobInfo>> {
    let job = daemon.automation.retry_job(id).await?;
    Ok(Json(info(&daemon, job).await?))
}

pub async fn cancel(
    State(daemon): State<Arc<Daemon>>,
    Path(id): Path<i64>,
) -> NativeResult<Json<JobInfo>> {
    let job = daemon.automation.cancel_job(id).await?;
    Ok(Json(info(&daemon, job).await?))
}

pub async fn skip(
    State(daemon): State<Arc<Daemon>>,
    Path(id): Path<i64>,
) -> NativeResult<Json<JobInfo>> {
    let job = daemon.automation.skip_candidate(id).await?;
    Ok(Json(info(&daemon, job).await?))
}

#[derive(Debug, Deserialize)]
pub struct HitsQuery {
    #[serde(default)]
    q: String,
}

fn text(query: &HitsQuery) -> Result<&str, ApiError> {
    let text = query.q.trim();
    if text.is_empty() {
        return Err(ApiError::bad_request("q must not be blank"));
    }
    Ok(text)
}

pub async fn releases(
    State(daemon): State<Arc<Daemon>>,
    Query(query): Query<HitsQuery>,
) -> NativeResult<Json<Vec<MusicBrainzHit>>> {
    Ok(Json(
        daemon.automation.search_releases(text(&query)?).await?,
    ))
}

pub async fn artists(
    State(daemon): State<Arc<Daemon>>,
    Query(query): Query<HitsQuery>,
) -> NativeResult<Json<Vec<MusicBrainzHit>>> {
    Ok(Json(daemon.automation.search_artists(text(&query)?).await?))
}
