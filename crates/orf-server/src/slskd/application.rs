// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! `ApplicationController`, `SessionController`, `ServerController`, `LogsController` and
//! `EventsController`.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::Extensions;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::IntoResponse;
use orf_api::v1::Role;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Reply, empty, json};
use crate::SLSKD_VERSION;
use crate::auth::{self, Identity};
use crate::daemon::Daemon;
use crate::error::ApiError;
use orf_hooks::events::EVENT_VALUES;
use orf_hooks::{ids, time};

/// `Soulseek.SoulseekClientStates`, as .NET writes the flags.
fn client_states(connected: bool) -> &'static str {
    if connected {
        "Connected, LoggedIn"
    } else {
        "Disconnected"
    }
}

fn server_state(daemon: &Daemon) -> Value {
    let connected = daemon.engine.is_connected();
    json!({
        "address": daemon.config().server,
        "state": client_states(connected),
        "isConnected": connected,
        "isConnecting": false,
        "isLoggedIn": connected,
        "isLoggingIn": false,
        "isTransitioning": false,
        "username": daemon.config().username,
    })
}

fn count(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

/// `GET /application`: `slskd.State`.
pub async fn state(State(daemon): State<Arc<Daemon>>) -> Reply {
    let (files, folders, scanning, hosts) = match daemon.engine.shares().await {
        Ok(shares) => (
            count(shares.file_count()),
            count(shares.folder_count()),
            daemon.scanning.load(Ordering::Relaxed),
            std::iter::once("local".to_owned())
                .chain(shares.hosts().into_iter().map(|(name, _)| name))
                .collect::<Vec<_>>(),
        ),
        Err(_) => (0, 0, false, vec!["local".to_owned()]),
    };
    let uploads = daemon
        .db(|store| store.transfers(orf_core::store::Direction::Upload, None))
        .await
        .map_or(0, |rows| {
            rows.iter().filter(|row| row.state.is_succeeded()).count()
        });
    Ok(json(&json!({
        "version": {
            "full": SLSKD_VERSION,
            "current": SLSKD_VERSION,
            "isCanary": false,
            "isDevelopment": false,
        },
        "pendingReconnect": false,
        "pendingRestart": daemon.pending_restart.load(Ordering::Relaxed),
        "server": server_state(&daemon),
        "connectionWatchdog": {
            "isEnabled": true,
            "isAttemptingConnection": false,
            "isAwaitingVpn": false,
        },
        "vpn": {"isReady": false, "isConnected": false},
        "relay": daemon.relay.state(daemon.settings.relay.mode),
        "health": {"search": {"incoming": {"latency": 0.0, "queueDepth": 0, "dropRate": 0.0}}},
        "user": {
            "username": daemon.config().username,
            "privileges": {"isPrivileged": false, "privilegesRemaining": 0},
            "statistics": {
                "averageSpeed": 0,
                "directoryCount": folders,
                "fileCount": files,
                "uploadCount": uploads,
            },
        },
        "distributedNetwork": {
            "branchLevel": 0,
            "canAcceptChildren": false,
            "childLimit": 0,
            "children": [],
            "hasParent": false,
            "isBranchRoot": false,
        },
        "shares": {
            "scanPending": false,
            "scanning": scanning,
            "ready": !scanning,
            "faulted": false,
            "cancelled": false,
            "scanProgress": if scanning { 0.0 } else { 1.0 },
            "hosts": hosts,
            "directories": folders,
            "files": files,
        },
        "rooms": daemon.chat.joined(),
        "users": [],
    })))
}

/// `DELETE /application`.
pub async fn shutdown(
    State(daemon): State<Arc<Daemon>>,
    axum::Extension(identity): axum::Extension<Identity>,
) -> Reply {
    identity.require_login_admin()?;
    daemon.request_stop(false);
    Ok(empty(StatusCode::NO_CONTENT))
}

/// `PUT /application`: the process ends and the supervisor (systemd, Docker) starts it again.
pub async fn restart(
    State(daemon): State<Arc<Daemon>>,
    axum::Extension(identity): axum::Extension<Identity>,
) -> Reply {
    identity.require_login_admin()?;
    daemon.request_stop(true);
    Ok(empty(StatusCode::NO_CONTENT))
}

/// `GET /application/version`: a bare JSON string.
pub async fn version() -> Reply {
    Ok(json(&SLSKD_VERSION))
}

#[derive(Debug, Deserialize)]
pub struct LatestQuery {
    #[serde(
        default,
        deserialize_with = "super::lenient_bool",
        rename = "forceCheck"
    )]
    force_check: bool,
}

/// `GET /application/version/latest`: orf looks nothing up, so no update is ever known.
pub async fn latest(
    axum::Extension(identity): axum::Extension<Identity>,
    Query(query): Query<LatestQuery>,
) -> Reply {
    if query.force_check {
        identity.require(Role::ReadWrite)?;
    }
    Ok(json(&json!({
        "full": SLSKD_VERSION,
        "current": SLSKD_VERSION,
        "isCanary": false,
        "isDevelopment": false,
    })))
}

/// `GET /session`.
pub async fn check() -> Reply {
    Ok(empty(StatusCode::OK))
}

/// `GET /session/enabled`.
pub async fn enabled(State(daemon): State<Arc<Daemon>>) -> Json<bool> {
    Json(!daemon.settings.auth.disabled)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Login {
    username: Option<String>,
    password: Option<String>,
}

/// `POST /session`: a token in slskd's `TokenResponse`.
pub async fn login(
    State(daemon): State<Arc<Daemon>>,
    extensions: Extensions,
    Json(login): Json<Login>,
) -> Reply {
    let (Some(username), Some(password)) = (login.username, login.password) else {
        return Err(ApiError::bad_request("No credentials provided").into());
    };
    if username.trim().is_empty() || password.trim().is_empty() {
        return Err(ApiError::bad_request("Username and/or Password missing or invalid").into());
    }
    let ip = auth::client_ip(&extensions);
    let (token, _) = auth::login(&daemon, ip, &username, &password)?;
    Ok(json(&json!({
        "expires": token.expires_ms / 1000,
        "issued": token.issued_ms / 1000,
        "name": username,
        "notBefore": token.issued_ms / 1000,
        "token": token.token,
        "tokenType": "Bearer",
    })))
}

/// `GET /server`.
pub async fn server(State(daemon): State<Arc<Daemon>>) -> Reply {
    Ok(json(&server_state(&daemon)))
}

/// `PUT /server`: `200` after connecting, `205` when it was connected already.
pub async fn connect(State(daemon): State<Arc<Daemon>>) -> Reply {
    if daemon.engine.is_connected() {
        return Ok(empty(StatusCode::RESET_CONTENT));
    }
    daemon.engine.connect().await.map_err(ApiError::from)?;
    Ok(empty(StatusCode::OK))
}

/// `DELETE /server`: the body is a message for the log.
pub async fn disconnect(State(daemon): State<Arc<Daemon>>, _message: Bytes) -> Reply {
    daemon.engine.shutdown().await;
    Ok(empty(StatusCode::NO_CONTENT))
}

/// `GET /logs/live`.
pub async fn live_logs(
    State(daemon): State<Arc<Daemon>>,
    axum::Extension(identity): axum::Extension<Identity>,
) -> Reply {
    identity.require(Role::Administrator)?;
    Ok(json(&daemon.logs.records()))
}

/// `GET /logs/files`.
pub async fn log_files(
    State(daemon): State<Arc<Daemon>>,
    axum::Extension(identity): axum::Extension<Identity>,
) -> Reply {
    identity.require(Role::Administrator)?;
    let dir = daemon.paths.log_dir.clone();
    let read =
        std::fs::read_dir(&dir).map_err(|_| ApiError::not_found("there is no log directory"))?;
    let mut files = Vec::new();
    for entry in read.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_file() && name.to_ascii_lowercase().ends_with(".log") {
            files.push(super::files::entry(&name, &name, &meta));
        }
    }
    files.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    Ok(json(&files))
}

/// `GET /logs/files/{filename}`.
pub async fn log_file(
    State(daemon): State<Arc<Daemon>>,
    axum::Extension(identity): axum::Extension<Identity>,
    Path(filename): Path<String>,
) -> Reply {
    identity.require(Role::Administrator)?;
    if filename.trim().is_empty() {
        return Err(ApiError::bad_request("Filename is required").into());
    }
    if filename.contains(['/', '\\']) {
        return Err(ApiError::bad_request("Filename must not contain a path").into());
    }
    if filename.contains(|c: char| c.is_control() || "<>:\"|?*".contains(c)) || filename == ".." {
        return Err(
            ApiError::bad_request("Filename contains one or more invalid characters").into(),
        );
    }
    if !filename.to_ascii_lowercase().ends_with(".log") {
        return Err(ApiError::forbidden("Only .log files may be retrieved").into());
    }
    let path = daemon.paths.log_dir.join(&filename);
    let body = tokio::fs::read(&path)
        .await
        .map_err(|_| ApiError::not_found("no such log file"))?;
    let mut response = body.into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    Ok(response)
}

#[derive(Debug, Deserialize)]
pub struct EventsQuery {
    #[serde(default)]
    offset: i64,
    #[serde(default = "hundred")]
    limit: i64,
}

const fn hundred() -> i64 {
    100
}

/// `GET /events`: newest first, with the total in `X-Total-Count`.
pub async fn events(State(daemon): State<Arc<Daemon>>, Query(query): Query<EventsQuery>) -> Reply {
    if query.offset < 0 {
        return Err(ApiError::bad_request("Offset must be greater than or equal to zero").into());
    }
    if query.limit <= 0 {
        return Err(ApiError::bad_request("Limit must be greater than zero").into());
    }
    let (offset, limit) = (
        usize::try_from(query.offset).unwrap_or(0),
        usize::try_from(query.limit.min(1000)).unwrap_or(100),
    );
    let (rows, total) = daemon
        .db(move |store| Ok((store.events_newest(offset, limit)?, store.count_events()?)))
        .await?;
    let records: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            json!({
                "timestamp": time::iso(row.at.saturating_mul(1000)),
                "type": row.kind,
                "data": row.data.to_string(),
                "id": ids::guid(row.id),
            })
        })
        .collect();
    let mut response = json(&records);
    if let Ok(value) = HeaderValue::from_str(&total.to_string()) {
        response.headers_mut().insert("x-total-count", value);
    }
    Ok(response)
}

/// `POST /events/{type}`: raises an event made of the body (a string) and fixed parts.
pub async fn raise_event(
    State(daemon): State<Arc<Daemon>>,
    axum::Extension(identity): axum::Extension<Identity>,
    Path(kind): Path<String>,
    Json(d): Json<String>,
) -> Reply {
    // A test aid: scripts and webhooks receive these events as if real, so only the account
    // owner may raise them, never an API key.
    identity.require_login_admin()?;
    let known = EVENT_VALUES
        .iter()
        .map(|(name, _)| *name)
        .filter(|name| !matches!(*name, "None" | "Any"));
    let Some(name) = known.clone().find(|name| name.eq_ignore_ascii_case(&kind)) else {
        let names: Vec<&str> = known.collect();
        return Err(ApiError::bad_request(format!(
            "Unknown event type '{kind}'; must be one of {}",
            names.join(", ")
        ))
        .into());
    };
    let blank_transfer = json!({
        "id": "00000000-0000-0000-0000-000000000000",
        "direction": "Download",
        "size": 0,
        "state": "None",
        "requestedAt": time::iso(0),
        "bytesTransferred": 0,
        "averageSpeed": 0.0,
        "attempts": 0,
        "removed": false,
        "bytesRemaining": 0,
        "percentComplete": 0.0,
    });
    let fields = match name {
        "DownloadFileComplete" | "UploadFileComplete" => json!({
            "localFilename": format!("{d}local.file"),
            "remoteFilename": format!("{d}remote.file"),
            "transfer": blank_transfer,
        }),
        "DownloadDirectoryComplete" => json!({
            "localDirectoryName": format!("{d}local.directory"),
            "remoteDirectoryName": format!("{d}remote.directory"),
            "username": format!("{d}username"),
        }),
        "PrivateMessageReceived" => json!({"message": {
            "timestamp": time::iso(time::now_ms()),
            "id": 42,
            "username": format!("{d}username"),
            "direction": "In",
            "message": format!("{d}message"),
            "isAcknowledged": false,
            "wasReplayed": false,
        }}),
        "RoomMessageReceived" => json!({"message": {
            "timestamp": time::iso(time::now_ms()),
            "username": format!("{d}username"),
            "message": format!("{d}message"),
            "roomName": format!("{d}room"),
        }}),
        "SoulseekClientConnected" => {
            json!({"address": daemon.config().server, "ipEndPoint": null, "username": daemon.config().username})
        }
        "SoulseekClientDisconnected" => json!({"message": format!("{d}message")}),
        _ => json!({}),
    };
    let Value::Object(fields) = fields else {
        return Err(ApiError::internal("event fields are not an object").into());
    };
    let event = daemon
        .bus
        .raise(name, Value::Object(fields))
        .await
        .ok_or_else(|| ApiError::internal("the event could not be recorded"))?;
    let mut response = json(&event.json());
    *response.status_mut() = StatusCode::CREATED;
    Ok(response)
}
