// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The HTTP side of the relay: slskd's `/api/v0/relay` routes, and the SignalR hub's two
//! endpoints.

use std::io;
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{FromRequestParts, Path, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures_util::StreamExt;
use orf_api::v1::Role;
use serde_json::json;
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

use super::controller::{self, Hub};
use super::multipart::{self, Reader};
use super::{below, has_traversal};
use crate::auth::{self, Identity, Source};
use crate::daemon::Daemon;
use crate::error::{ApiError, Slskd};
use crate::slskd::{Reply, empty};

/// The biggest share database an agent may send.
const MAX_DATABASE: u64 = 8 * 1024 * 1024 * 1024;
/// The biggest `shares` field.
const MAX_SHARES_JSON: usize = 64 * 1024 * 1024;
/// How long a transfer may stall before it is given up.
const STALL: Duration = Duration::from_secs(120);

const AGENT_HEADER: &str = "x-relay-agent";
const CREDENTIAL_HEADER: &str = "x-relay-credential";
const FILENAME_HEADER: &str = "x-relay-filename-base64";

/// The hub, or why this daemon is not a controller.
fn hub(daemon: &Daemon) -> Result<&Arc<Hub>, ApiError> {
    daemon
        .relay
        .hub()
        .ok_or_else(|| ApiError::forbidden("the relay is not enabled, or this is not a controller"))
}

/// The relay's routes take an API key, as slskd's do, not a login.
fn api_key_only(identity: &Identity) -> Result<(), ApiError> {
    if matches!(identity.source, Source::ApiKey | Source::Anonymous) {
        Ok(())
    } else {
        Err(ApiError::forbidden("the relay needs an API key"))
    }
}

fn token(text: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(text.trim())
        .map_err(|_| ApiError::bad_request("Token is not in a valid format"))
}

fn header_text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

/// The agent and its credential, as the relay's requests carry them.
fn caller(headers: &HeaderMap) -> (&str, &str) {
    (
        header_text(headers, AGENT_HEADER).unwrap_or_default(),
        header_text(headers, CREDENTIAL_HEADER).unwrap_or_default(),
    )
}

/// The reader of a multipart request, or the status to refuse it with.
fn multipart_of(
    request: Request,
) -> Result<
    (
        HeaderMap,
        Reader<impl futures_util::Stream<Item = io::Result<axum::body::Bytes>> + Unpin>,
    ),
    ApiError,
> {
    let boundary = header_text(request.headers(), "content-type")
        .and_then(multipart::boundary)
        .ok_or_else(|| ApiError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, ""))?;
    let (parts, body) = request.into_parts();
    let stream = Box::pin(
        body.into_data_stream()
            .map(|chunk| chunk.map_err(io::Error::other)),
    );
    Ok((parts.headers, Reader::new(stream, &boundary)))
}

/// Copies what is left of the part being read into `path`.
async fn copy_part<S>(reader: &mut Reader<S>, path: &FsPath, limit: u64) -> io::Result<u64>
where
    S: futures_util::Stream<Item = io::Result<axum::body::Bytes>> + Unpin,
{
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let mut file = tokio::fs::File::create(path).await?;
    let mut written = 0_u64;
    loop {
        let chunk = tokio::time::timeout(STALL, reader.chunk())
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "the upload stalled"))??;
        let Some(chunk) = chunk else {
            break;
        };
        written += chunk.len() as u64;
        if written > limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the upload is too big",
            ));
        }
        file.write_all(&chunk).await?;
    }
    file.flush().await?;
    Ok(written)
}

/// `POST /relay/controller/files/{token}`: an agent sends the file the controller asked for.
pub async fn upload_file(
    State(daemon): State<Arc<Daemon>>,
    axum::Extension(identity): axum::Extension<Identity>,
    Path(id): Path<String>,
    request: Request,
) -> Reply {
    let hub = hub(&daemon)?;
    api_key_only(&identity)?;
    identity.require(Role::ReadWrite)?;
    let id = token(&id)?;
    let (headers, mut reader) = multipart_of(request)?;
    let (agent, credential) = caller(&headers);
    if !hub.is_connected(agent) || credential.is_empty() {
        return Err(ApiError::unauthorized("").into());
    }
    let part = reader
        .next_part()
        .await
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    let filename = part
        .and_then(|part| part.filename)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| ApiError::bad_request("the upload has no file name"))?;
    if has_traversal(&filename) {
        tracing::warn!(%filename, "relay: an upload names a path with '.' or '..' in it");
        return Err(ApiError::bad_request("").into());
    }
    let Some(claimed) = hub.claim_file(id, agent, &filename, credential) else {
        tracing::warn!(agent, %id, "relay: the upload is not one the controller asked for");
        return Err(ApiError::unauthorized("").into());
    };
    let copied = copy_part(&mut reader, &claimed.destination, u64::MAX).await;
    match copied {
        Ok(bytes) => {
            tracing::info!(agent, %filename, bytes, "relay: the agent's file arrived");
            claimed.finish(Ok(()));
            Ok(empty(StatusCode::OK))
        }
        Err(error) => {
            let reason = error.to_string();
            claimed.finish(Err(reason.clone()));
            Err(ApiError::bad_request(reason).into())
        }
    }
}

/// Removes the file when dropped.
struct Temporary(PathBuf);

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        for suffix in ["-wal", "-shm", "-journal"] {
            let mut sidecar = self.0.clone().into_os_string();
            sidecar.push(suffix);
            let _ = std::fs::remove_file(sidecar);
        }
    }
}

/// `POST /relay/controller/shares/{token}`: an agent sends its shares.
pub async fn upload_shares(
    State(daemon): State<Arc<Daemon>>,
    axum::Extension(identity): axum::Extension<Identity>,
    Path(id): Path<String>,
    request: Request,
) -> Reply {
    let hub = hub(&daemon)?;
    api_key_only(&identity)?;
    identity.require(Role::ReadWrite)?;
    let id = token(&id)?;
    let (headers, mut reader) = multipart_of(request)?;
    let (agent, credential) = caller(&headers);
    if !hub.is_connected(agent) || credential.is_empty() {
        return Err(ApiError::unauthorized("").into());
    }
    if !hub.claim_share_token(id, agent, credential) {
        tracing::warn!(agent, %id, "relay: a share upload with a token that is not the agent's");
        return Err(ApiError::unauthorized("").into());
    }
    let mut listed = None;
    let mut database: Option<Temporary> = None;
    let bad = |error: io::Error| ApiError::bad_request(error.to_string());
    while let Some(part) = reader.next_part().await.map_err(bad)? {
        if part.filename.is_some() && database.is_none() {
            let path = hub
                .incoming_dir()
                .join(format!("shares-{}.db", Uuid::new_v4()));
            let file = Temporary(path);
            copy_part(&mut reader, &file.0, MAX_DATABASE)
                .await
                .map_err(bad)?;
            database = Some(file);
        } else if part.name.as_deref() == Some("shares") {
            listed = Some(reader.text(MAX_SHARES_JSON).await.map_err(bad)?);
        }
    }
    let listed = listed.ok_or_else(|| ApiError::bad_request("the shares are missing"))?;
    if !serde_json::from_str::<serde_json::Value>(&listed).is_ok_and(|value| value.is_array()) {
        return Err(ApiError::bad_request("the shares are not a list").into());
    }
    let database = database.ok_or_else(|| ApiError::bad_request("the database is missing"))?;
    let path = database.0.clone();
    let files = tokio::task::spawn_blocking(move || orf_core::relay::database::read(&path)).await?;
    // The database is read; it is no longer needed.
    drop(database);
    let files = files.map_err(|error| ApiError::bad_request(error.to_string()))?;
    hub.accept_shares(agent, &files);
    Ok(empty(StatusCode::OK))
}

/// `GET /relay/controller/downloads/{token}`: an agent takes a file the controller downloaded.
pub async fn download_file(
    State(daemon): State<Arc<Daemon>>,
    axum::Extension(identity): axum::Extension<Identity>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Reply {
    let hub = hub(&daemon)?;
    api_key_only(&identity)?;
    let id = token(&id)?;
    let (agent, credential) = caller(&headers);
    if !hub.is_connected(agent) || credential.is_empty() {
        return Err(ApiError::unauthorized("").into());
    }
    let filename = header_text(&headers, FILENAME_HEADER)
        .and_then(|text| STANDARD.decode(text.trim()).ok())
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .filter(|name| !name.is_empty())
        .ok_or_else(|| ApiError::bad_request(""))?;
    if has_traversal(&filename) {
        tracing::warn!(%filename, "relay: a download names a path with '.' or '..' in it");
        return Err(ApiError::bad_request("").into());
    }
    if !hub.verify_download(id, agent, &filename, credential) {
        tracing::warn!(agent, %id, "relay: a download with a token that is not the agent's");
        return Err(ApiError::unauthorized("").into());
    }
    let path = below(hub.download_dir(), &filename).ok_or_else(|| ApiError::bad_request(""))?;
    let file = tokio::fs::File::open(&path)
        .await
        .map_err(|_| ApiError::not_found("the file is not there"))?;
    let length = file.metadata().await.map(|meta| meta.len()).ok();
    let mut response = Response::new(Body::from_stream(super::file_stream(file)));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    if let Some(length) = length {
        response
            .headers_mut()
            .insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    }
    Ok(response)
}

/// `PUT /relay/agent`: connects to the controller.
pub async fn connect_agent(
    State(daemon): State<Arc<Daemon>>,
    axum::Extension(identity): axum::Extension<Identity>,
) -> Reply {
    identity.require_login_admin()?;
    agent_mode(&daemon)?;
    daemon.relay.agent().start(&daemon);
    Ok(empty(StatusCode::OK))
}

/// `DELETE /relay/agent`: disconnects from the controller.
pub async fn disconnect_agent(
    State(daemon): State<Arc<Daemon>>,
    axum::Extension(identity): axum::Extension<Identity>,
) -> Reply {
    identity.require_login_admin()?;
    agent_mode(&daemon)?;
    daemon.relay.agent().stop();
    Ok(empty(StatusCode::NO_CONTENT))
}

fn agent_mode(daemon: &Daemon) -> Result<(), ApiError> {
    let relay = &daemon.settings.relay;
    if relay.enabled && relay.mode.is_agent() {
        Ok(())
    } else {
        Err(ApiError::forbidden(
            "the relay is not enabled, or this is not an agent",
        ))
    }
}

/// Who is calling the hub: the API key may come as `X-API-Key`, as a bearer token, or as the
/// `access_token` of the query (a WebSocket cannot set headers from a browser, and SignalR's
/// clients send it there).
fn authenticated(daemon: &Daemon, request: &mut Request) -> Result<Identity, ApiError> {
    if request.headers().get(auth::API_KEY_HEADER).is_none() {
        let from_query = request.uri().query().and_then(|query| {
            query
                .split('&')
                .filter_map(|pair| pair.split_once('='))
                .find_map(|(key, value)| {
                    (key == "access_token").then(|| auth::percent_decode(value))
                })
        });
        let bearer = || {
            header_text(request.headers(), "authorization")
                .and_then(|value| {
                    value
                        .strip_prefix("Bearer ")
                        .or_else(|| value.strip_prefix("bearer "))
                })
                .map(|value| value.trim().to_owned())
        };
        if let Some(key) = from_query.or_else(bearer)
            && let Ok(value) = HeaderValue::from_str(&key)
        {
            request
                .headers_mut()
                .insert(HeaderName::from_static(auth::API_KEY_HEADER), value);
        }
    }
    let ip = auth::client_ip(request.extensions());
    let identity = auth::authenticate(daemon, ip, request)?;
    identity.require(Role::ReadWrite)?;
    Ok(identity)
}

/// `POST /hub/relay/negotiate`: SignalR's first request. Only WebSockets are offered.
async fn negotiate(State(daemon): State<Arc<Daemon>>, mut request: Request) -> Response {
    let checked = hub(&daemon).and_then(|_| authenticated(&daemon, &mut request));
    if let Err(error) = checked {
        return Slskd(error).into_response();
    }
    let connection = Uuid::new_v4().simple().to_string();
    axum::Json(json!({
        "negotiateVersion": 1,
        "connectionId": connection,
        "connectionToken": Uuid::new_v4().simple().to_string(),
        "availableTransports": [{"transport": "WebSockets", "transferFormats": ["Text", "Binary"]}],
    }))
    .into_response()
}

/// `GET /hub/relay`: the WebSocket an agent talks over.
async fn connect(State(daemon): State<Arc<Daemon>>, mut request: Request) -> Response {
    let hub = match hub(&daemon) {
        Ok(hub) => hub.clone(),
        Err(error) => return Slskd(error).into_response(),
    };
    if let Err(error) = authenticated(&daemon, &mut request) {
        return Slskd(error).into_response();
    }
    let address = auth::client_ip(request.extensions());
    let (mut parts, _) = request.into_parts();
    match WebSocketUpgrade::from_request_parts(&mut parts, &()).await {
        Ok(upgrade) => {
            upgrade.on_upgrade(move |socket| controller::serve_socket(hub, socket, address))
        }
        Err(rejection) => rejection.into_response(),
    }
}

/// The SignalR hub, outside `/api/v0`.
pub fn hub_router(daemon: &Arc<Daemon>) -> Router {
    Router::new()
        .route("/hub/relay/negotiate", post(negotiate))
        .route("/hub/relay", get(connect))
        .with_state(daemon.clone())
}
