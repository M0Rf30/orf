// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! `ReportsController` and `MetricsController`: reports computed from the transfer history.
//! Times in the store are in seconds; reports take and give instants.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::IntoResponse;
use orf_core::store::{Direction, TransferRecord, TransferStates};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{Reply, json};
use crate::daemon::Daemon;
use crate::error::ApiError;
use crate::metrics;
use orf_hooks::payload::remote_directory;
use orf_hooks::payload::states_string;
use orf_hooks::{ids, time};

/// Every query parameter the reports take; each report reads its own.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Params {
    start: Option<String>,
    end: Option<String>,
    direction: Option<String>,
    username: Option<String>,
    buckets: Option<i64>,
    interval: Option<i64>,
    sort_by: Option<String>,
    sort_order: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
}

const WEEK_MS: i64 = 7 * 86_400_000;
/// The most buckets a histogram may hold.
const MAX_BUCKETS: i64 = 10_000;

fn bad(message: &str) -> ApiError {
    ApiError::bad_request(message)
}

fn instant(text: Option<&String>) -> Result<Option<i64>, ApiError> {
    text.filter(|text| !text.trim().is_empty())
        .map(|text| time::parse_iso(text).ok_or_else(|| bad("The date is not valid")))
        .transpose()
}

/// `(start, end)` in milliseconds.
fn window(params: &Params, default_start: i64, default_end: i64) -> Result<(i64, i64), ApiError> {
    let start = instant(params.start.as_ref())?.unwrap_or(default_start);
    let end = instant(params.end.as_ref())?.unwrap_or(default_end);
    if start >= end {
        return Err(bad("End time must be later than start time"));
    }
    Ok((start, end))
}

fn direction(params: &Params, required: bool) -> Result<Option<Direction>, ApiError> {
    match params.direction.as_deref().filter(|d| !d.trim().is_empty()) {
        None if required => Err(bad("Direction is required")),
        None => Ok(None),
        Some(text) if text.eq_ignore_ascii_case("download") => Ok(Some(Direction::Download)),
        Some(text) if text.eq_ignore_ascii_case("upload") => Ok(Some(Direction::Upload)),
        Some(_) => Err(bad("Invalid direction; expected one of: Download, Upload")),
    }
}

fn paging(params: &Params) -> Result<(usize, usize), ApiError> {
    let limit = params.limit.unwrap_or(25);
    let offset = params.offset.unwrap_or(0);
    if limit <= 0 {
        return Err(bad("Limit must be greater than zero"));
    }
    if offset < 0 {
        return Err(bad("Offset must be greater than or equal to zero"));
    }
    Ok((
        usize::try_from(limit).unwrap_or(usize::MAX),
        usize::try_from(offset).unwrap_or(usize::MAX),
    ))
}

fn descending(params: &Params) -> Result<bool, ApiError> {
    match params.sort_order.as_deref().unwrap_or("DESC") {
        "DESC" => Ok(true),
        "ASC" => Ok(false),
        _ => Err(bad("Invalid sortOrder; expected one of: ASC, DESC")),
    }
}

/// The finished transfers of the report's window.
async fn finished(
    daemon: &Daemon,
    direction: Option<Direction>,
    username: Option<&str>,
    (start, end): (i64, i64),
) -> Result<Vec<TransferRecord>, ApiError> {
    let mut rows = Vec::new();
    for dir in [Direction::Download, Direction::Upload] {
        if direction.is_some_and(|wanted| wanted != dir) {
            continue;
        }
        rows.extend(daemon.db(move |store| store.transfers(dir, None)).await?);
    }
    rows.retain(|row| {
        row.state.is_completed()
            && row.ended_at.is_some_and(|at| {
                let ms = at.saturating_mul(1000);
                ms >= start && ms <= end
            })
            && username.is_none_or(|name| row.username == name)
    });
    Ok(rows)
}

fn average(values: impl Iterator<Item = f64>) -> f64 {
    let (sum, count) = values.fold((0.0, 0_u32), |(sum, count), v| (sum + v, count + 1));
    if count == 0 {
        0.0
    } else {
        sum / f64::from(count)
    }
}

#[allow(clippy::cast_precision_loss)]
fn summarize(rows: &[&TransferRecord], histogram: bool) -> Map<String, Value> {
    let total: u64 = rows.iter().map(|row| row.size).sum();
    let users: BTreeSet<&str> = rows.iter().map(|row| row.username.as_str()).collect();
    let wait = average(
        rows.iter()
            .filter_map(|row| Some((row.started_at? - row.enqueued_at?) as f64)),
    );
    let durations: Vec<f64> = rows
        .iter()
        .filter_map(|row| Some((row.ended_at? - row.started_at?) as f64))
        .collect();
    let speed = if histogram {
        let seconds: f64 = durations.iter().sum();
        if seconds > 0.0 {
            total as f64 / seconds
        } else {
            0.0
        }
    } else {
        average(rows.iter().map(|row| row.average_speed as f64))
    };
    let mut out = Map::new();
    out.insert("totalBytes".to_owned(), json!(total));
    out.insert("count".to_owned(), json!(rows.len()));
    out.insert("distinctUsers".to_owned(), json!(users.len()));
    out.insert("averageSpeed".to_owned(), json!(speed));
    out.insert("averageWait".to_owned(), json!(wait));
    out.insert(
        "averageDuration".to_owned(),
        json!(average(durations.into_iter())),
    );
    out
}

/// `{Download: {state: summary}, Upload: {…}}`, states without the `Completed` flag.
fn by_direction(rows: &[&TransferRecord], histogram: bool) -> Value {
    let mut out = Map::new();
    for (name, dir) in [
        ("Download", Direction::Download),
        ("Upload", Direction::Upload),
    ] {
        let mut groups: BTreeMap<u32, Vec<&TransferRecord>> = BTreeMap::new();
        for row in rows.iter().filter(|row| row.direction == dir) {
            groups
                .entry(row.state.0 & !TransferStates::COMPLETED.0)
                .or_default()
                .push(row);
        }
        let states: Map<String, Value> = groups
            .into_iter()
            .map(|(state, group)| {
                (
                    states_string(TransferStates(state)),
                    Value::Object(summarize(&group, histogram)),
                )
            })
            .collect();
        out.insert(name.to_owned(), Value::Object(states));
    }
    Value::Object(out)
}

pub async fn summary(State(daemon): State<Arc<Daemon>>, Query(params): Query<Params>) -> Reply {
    let now = time::now_ms();
    let range = window(&params, now - WEEK_MS, now)?;
    let wanted = direction(&params, false)?;
    let rows = finished(&daemon, wanted, params.username.as_deref(), range).await?;
    let refs: Vec<&TransferRecord> = rows.iter().collect();
    Ok(json(&by_direction(&refs, false)))
}

/// A year, in minutes: the longest interval a histogram takes.
const MAX_INTERVAL_MINUTES: i64 = 525_600;

pub async fn histogram(State(daemon): State<Arc<Daemon>>, Query(params): Query<Params>) -> Reply {
    let now = time::now_ms();
    let (start, end) = window(&params, now - WEEK_MS, now)?;
    if params.buckets.is_some() && params.interval.is_some() {
        return Err(bad("Specify either interval or buckets, not both").into());
    }
    if params.buckets.is_some_and(|b| !(1..=1000).contains(&b)) {
        return Err(bad("Buckets must be between 1 and 1000, if specified").into());
    }
    if params.interval.is_some_and(|i| i <= 1) {
        return Err(bad("Interval must be greater than 1").into());
    }
    if params.interval.is_some_and(|i| i > MAX_INTERVAL_MINUTES) {
        return Err(bad("Interval must not be longer than a year").into());
    }
    let wanted = direction(&params, false)?;
    let seconds = match params.interval {
        Some(minutes) => minutes * 60,
        None => ((end - start) / 1000 / params.buckets.unwrap_or(100)).max(1),
    };
    if (end - start) / 1000 / seconds >= MAX_BUCKETS {
        return Err(bad(
            "The window holds too many intervals; widen the interval or narrow the window",
        )
        .into());
    }
    let rows = finished(&daemon, wanted, params.username.as_deref(), (start, end)).await?;
    let mut buckets: BTreeMap<i64, Vec<&TransferRecord>> = BTreeMap::new();
    let mut at = start / 1000 / seconds * seconds;
    while at * 1000 < end {
        buckets.insert(at, Vec::new());
        at += seconds;
    }
    for row in &rows {
        if let Some(ended) = row.ended_at {
            buckets
                .entry(ended / seconds * seconds)
                .or_default()
                .push(row);
        }
    }
    let out: Map<String, Value> = buckets
        .into_iter()
        .map(|(at, group)| {
            let key = time::iso(at * 1000);
            (
                key.trim_end_matches('Z').to_owned(),
                by_direction(&group, true),
            )
        })
        .collect();
    Ok(json(&Value::Object(out)))
}

pub async fn leaderboard(State(daemon): State<Arc<Daemon>>, Query(params): Query<Params>) -> Reply {
    let Some(wanted) = direction(&params, true)? else {
        return Err(bad("Direction is required").into());
    };
    let range = window(&params, 0, time::now_ms())?;
    let sort_by = params.sort_by.as_deref().unwrap_or("Count");
    if !["Count", "TotalBytes", "AverageSpeed"].contains(&sort_by) {
        return Err(bad("Invalid sortBy; expected one of: Count, TotalBytes, AverageSpeed").into());
    }
    let down = descending(&params)?;
    let (limit, offset) = paging(&params)?;
    let rows = finished(&daemon, Some(wanted), None, range).await?;
    let mut users: BTreeMap<&str, Vec<&TransferRecord>> = BTreeMap::new();
    for row in rows
        .iter()
        .filter(|row| row.state == TransferStates::COMPLETED | TransferStates::SUCCEEDED)
    {
        users.entry(&row.username).or_default().push(row);
    }
    let mut entries: Vec<(&str, Map<String, Value>)> = users
        .into_iter()
        .map(|(user, group)| (user, summarize(&group, false)))
        .collect();
    let key = |entry: &Map<String, Value>| {
        let field = match sort_by {
            "TotalBytes" => "totalBytes",
            "AverageSpeed" => "averageSpeed",
            _ => "count",
        };
        entry.get(field).and_then(Value::as_f64).unwrap_or(0.0)
    };
    entries.sort_by(|(a_user, a), (b_user, b)| {
        let order = key(a).total_cmp(&key(b));
        let order = if down { order.reverse() } else { order };
        order.then_with(|| b_user.cmp(a_user))
    });
    let page: Vec<Value> = entries
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|(user, mut entry)| {
            entry.insert("username".to_owned(), json!(user));
            entry.insert("distinctUsers".to_owned(), json!(0));
            Value::Object(entry)
        })
        .collect();
    Ok(json(&page))
}

/// What follows the first `: ` of an exception, as slskd's reports show it.
fn exception_text(text: &str) -> &str {
    text.find(':')
        .and_then(|at| text.get(at + 2..))
        .unwrap_or(text)
}

fn failures(rows: &[TransferRecord]) -> impl Iterator<Item = &TransferRecord> {
    rows.iter().filter(|row| {
        row.state.0 & !(TransferStates::COMPLETED.0 | TransferStates::SUCCEEDED.0) != 0
    })
}

#[allow(clippy::cast_precision_loss)]
fn exception_detail(row: &TransferRecord) -> Value {
    let at = |seconds: i64| time::iso(seconds.saturating_mul(1000));
    let mut out = Map::new();
    out.insert("id".to_owned(), json!(ids::guid(row.id)));
    out.insert("username".to_owned(), json!(row.username));
    out.insert(
        "direction".to_owned(),
        json!(if row.direction == Direction::Download {
            "Download"
        } else {
            "Upload"
        }),
    );
    out.insert("filename".to_owned(), json!(row.remote_path));
    out.insert("size".to_owned(), json!(row.size));
    out.insert("state".to_owned(), json!(states_string(row.state)));
    out.insert("requestedAt".to_owned(), json!(at(row.requested_at)));
    out.insert("enqueuedAt".to_owned(), json!(row.enqueued_at.map(at)));
    out.insert("startedAt".to_owned(), json!(row.started_at.map(at)));
    out.insert("endedAt".to_owned(), json!(row.ended_at.map(at)));
    out.insert("bytesTransferred".to_owned(), json!(row.bytes_transferred));
    out.insert("averageSpeed".to_owned(), json!(row.average_speed as f64));
    out.insert(
        "exception".to_owned(),
        json!(row.exception.as_deref().map(exception_text)),
    );
    Value::Object(out)
}

pub async fn exceptions(State(daemon): State<Arc<Daemon>>, Query(params): Query<Params>) -> Reply {
    let Some(wanted) = direction(&params, true)? else {
        return Err(bad("Direction is required").into());
    };
    let range = window(&params, 0, i64::MAX / 2)?;
    let down = descending(&params)?;
    let (limit, offset) = paging(&params)?;
    let rows = finished(&daemon, Some(wanted), params.username.as_deref(), range).await?;
    let mut failed: Vec<&TransferRecord> = failures(&rows).collect();
    failed.sort_by_key(|row| row.ended_at);
    if down {
        failed.reverse();
    }
    Ok(json(
        &failed
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(exception_detail)
            .collect::<Vec<_>>(),
    ))
}

/// Failures counted by what went wrong.
fn pareto_of(rows: &[TransferRecord], limit: usize, offset: usize) -> Vec<Value> {
    let mut groups: BTreeMap<&str, (u64, BTreeSet<&str>)> = BTreeMap::new();
    for row in failures(rows) {
        let text = row.exception.as_deref().map_or("", exception_text);
        let entry = groups.entry(text).or_default();
        entry.0 += 1;
        entry.1.insert(&row.username);
    }
    let mut list: Vec<_> = groups.into_iter().collect();
    list.sort_by(|a, b| b.1.0.cmp(&a.1.0).then_with(|| a.0.cmp(b.0)));
    list.into_iter()
        .skip(offset)
        .take(limit)
        .map(|(text, (count, users))| {
            json!({"exception": text, "count": count, "distinctUsers": users.len()})
        })
        .collect()
}

pub async fn pareto(State(daemon): State<Arc<Daemon>>, Query(params): Query<Params>) -> Reply {
    let Some(wanted) = direction(&params, true)? else {
        return Err(bad("Direction is required").into());
    };
    let range = window(&params, 0, i64::MAX / 2)?;
    let (limit, offset) = paging(&params)?;
    let rows = finished(&daemon, Some(wanted), params.username.as_deref(), range).await?;
    Ok(json(&pareto_of(&rows, limit, offset)))
}

pub async fn directories(State(daemon): State<Arc<Daemon>>, Query(params): Query<Params>) -> Reply {
    let range = window(&params, 0, i64::MAX / 2)?;
    let (limit, offset) = paging(&params)?;
    let rows = finished(
        &daemon,
        Some(Direction::Upload),
        params.username.as_deref(),
        range,
    )
    .await?;
    let mut groups: BTreeMap<&str, (u64, BTreeSet<&str>)> = BTreeMap::new();
    for row in &rows {
        let entry = groups
            .entry(remote_directory(&row.remote_path))
            .or_default();
        entry.0 += 1;
        entry.1.insert(&row.username);
    }
    let mut list: Vec<_> = groups.into_iter().collect();
    list.sort_by(|a, b| b.1.0.cmp(&a.1.0).then_with(|| a.0.cmp(b.0)));
    Ok(json(
        &list
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|(dir, (count, users))| {
                json!({"directory": dir, "count": count, "distinctUsers": users.len()})
            })
            .collect::<Vec<_>>(),
    ))
}

pub async fn user(
    State(daemon): State<Arc<Daemon>>,
    Path(username): Path<String>,
    Query(params): Query<Params>,
) -> Reply {
    if username.trim().is_empty() {
        return Err(bad("Username is required").into());
    }
    let range = window(&params, 0, time::now_ms())?;
    let rows = finished(&daemon, None, Some(&username), range).await?;
    let mut out = Map::new();
    for (name, dir) in [
        ("Upload", Direction::Upload),
        ("Download", Direction::Download),
    ] {
        let mine: Vec<TransferRecord> = rows
            .iter()
            .filter(|r| r.direction == dir)
            .cloned()
            .collect();
        let refs: Vec<&TransferRecord> = mine.iter().collect();
        let summary = by_direction(&refs, false);
        let states = summary.get(name).cloned().unwrap_or(Value::Null);
        let count = |keys: &[&str]| -> u64 {
            keys.iter()
                .filter_map(|key| states.get(*key)?.get("count")?.as_u64())
                .sum()
        };
        let total: u64 = states.as_object().map_or(0, |map| {
            map.values().filter_map(|v| v.get("count")?.as_u64()).sum()
        });
        out.insert(
            name.to_owned(),
            json!({
                "summary": states,
                "statistics": {
                    "total": total,
                    "successful": count(&["Succeeded"]),
                    "errored": count(&["Errored", "TimedOut", "Rejected", "Aborted"]),
                    "cancelled": count(&["Cancelled"]),
                },
                "exceptions": pareto_of(&mine, 25, 0),
            }),
        );
    }
    Ok(json(&Value::Object(out)))
}

/// `GET /telemetry/metrics`: Prometheus text, or JSON when asked for.
pub async fn metrics(State(daemon): State<Arc<Daemon>>, headers: HeaderMap) -> Reply {
    let all = metrics::collect(&daemon).await?;
    let wants_json = headers
        .get(header::ACCEPT)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|accept| accept.contains("application/json"));
    if wants_json {
        return Ok(json(&metrics::as_json(&all)));
    }
    let mut response = metrics::prometheus(&all).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; version=0.0.4; charset=utf-8"),
    );
    Ok(response)
}

pub async fn kpis(State(daemon): State<Arc<Daemon>>) -> Reply {
    Ok(json(&metrics::kpis(&metrics::collect(&daemon).await?)))
}
