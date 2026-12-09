// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! `/stream/{id}`: the HTTP gateway of a stream.
//!
//! A `Range` request is answered with `206` and a body that follows the download: the part of
//! it that is in the cache is sent at once, the rest as it arrives. The address is the
//! capability: an id nobody can guess, handed out by the authenticated `POST /streams`.
//!
//! Every response carries `X-Orf-Progressive: 1` when the file plays before it is complete.
//! A player that knows orf takes it as the cue to skip the read of the file's last bytes, which
//! would otherwise wait for the whole download.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use orf_core::Stream;
use orf_core::stream::http::{Wanted, content_type, parse_range};

use crate::daemon::Daemon;

/// The header that tells a player the stream plays before it is complete.
pub const PROGRESSIVE_HEADER: &str = "x-orf-progressive";

/// Bytes read from the cache per body chunk.
const CHUNK: usize = 256 * 1024;

struct Cursor {
    stream: Arc<Stream>,
    _reader: orf_core::ReaderGuard,
    at: u64,
    left: u64,
}

/// The response for `stream` to the request's method and headers.
pub async fn serve_stream(
    stream: &Arc<Stream>,
    method: &Method,
    headers: &HeaderMap,
    attachment: bool,
) -> Response {
    stream.settle_head().await;
    let size = stream.size();
    let wanted = parse_range(
        headers.get(header::RANGE).and_then(|v| v.to_str().ok()),
        size,
    );
    let (status, first, length) = match wanted {
        Wanted::Whole => (StatusCode::OK, 0, size),
        Wanted::Bytes(first, last) => (StatusCode::PARTIAL_CONTENT, first, last - first + 1),
        Wanted::Unsatisfiable => {
            let mut response = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
            if let Ok(value) = HeaderValue::from_str(&format!("bytes */{size}")) {
                response.headers_mut().insert(header::CONTENT_RANGE, value);
            }
            return response;
        }
    };
    let mut response = if *method == Method::HEAD || length == 0 {
        Response::new(Body::empty())
    } else {
        let cursor = Cursor {
            stream: stream.clone(),
            _reader: stream.reader(),
            at: first,
            left: length,
        };
        let body = futures_util::stream::unfold(cursor, |mut cursor| async move {
            if cursor.left == 0 {
                return None;
            }
            let want = usize::try_from(cursor.left).map_or(CHUNK, |left| left.min(CHUNK));
            match cursor.stream.read_at(cursor.at, want).await {
                Ok(bytes) if !bytes.is_empty() => {
                    let taken = bytes.len() as u64;
                    cursor.at += taken;
                    cursor.left -= taken;
                    Some((Ok::<_, std::io::Error>(bytes), cursor))
                }
                Ok(_) => None,
                Err(error) => {
                    // The connection breaks: the player sees a short body, not a corrupt one.
                    cursor.left = 0;
                    Some((Err(std::io::Error::other(error.to_string())), cursor))
                }
            }
        });
        Response::new(Body::from_stream(body))
    };
    *response.status_mut() = status;
    let out = response.headers_mut();
    out.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    out.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    out.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(content_type(stream.file_name())),
    );
    out.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    if status == StatusCode::PARTIAL_CONTENT
        && let Ok(value) =
            HeaderValue::from_str(&format!("bytes {first}-{}/{size}", first + length - 1))
    {
        out.insert(header::CONTENT_RANGE, value);
    }
    if !stream.needs_whole_file() {
        out.insert(PROGRESSIVE_HEADER, HeaderValue::from_static("1"));
    }
    if attachment {
        let name: String = stream
            .file_name()
            .chars()
            .map(|c| if c == '"' || c.is_control() { '_' } else { c })
            .collect();
        if let Ok(value) = HeaderValue::from_str(&format!("attachment; filename=\"{name}\"")) {
            out.insert(header::CONTENT_DISPOSITION, value);
        }
    }
    response
}

async fn serve(
    State(daemon): State<Arc<Daemon>>,
    Path(id): Path<String>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    daemon
        .http_requests
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    match daemon.streams.get(&id) {
        Some(stream) => serve_stream(&stream, &method, &headers, false).await,
        None => (StatusCode::NOT_FOUND, "no such stream").into_response(),
    }
}

/// The router of `/stream/{id}`.
pub fn router(daemon: &Arc<Daemon>) -> Router {
    Router::new()
        .route("/stream/{id}", get(serve))
        .with_state(daemon.clone())
}

impl Daemon {
    /// Starts (or finds) the stream of a file, and queues the file after it with the same peer.
    pub async fn open_stream(
        self: &Arc<Self>,
        user: &str,
        path: &str,
        size: Option<u64>,
        free_slot: bool,
        next: &[orf_api::v1::StreamNext],
    ) -> Result<Arc<Stream>, crate::error::ApiError> {
        let stream = self
            .streams
            .open(orf_core::StreamRequest {
                user: user.to_owned(),
                path: path.to_owned(),
                size,
                free_slot,
            })
            .await?;
        if let Some(after) = next.first() {
            let (daemon, user, after) = (self.clone(), user.to_owned(), after.clone());
            tokio::spawn(async move {
                let queued = daemon
                    .streams
                    .prefetch(orf_core::StreamRequest {
                        user,
                        path: after.path,
                        size: after.size,
                        free_slot,
                    })
                    .await;
                if let Err(error) = queued {
                    tracing::debug!(%error, "the next track could not be queued");
                }
            });
        }
        Ok(stream)
    }

    /// Copies a finished stream into the download directory and records it as a download, so
    /// the hooks and the automation see it like any other.
    pub async fn keep_stream(
        &self,
        id: &str,
    ) -> Result<orf_core::store::TransferRecord, crate::error::ApiError> {
        use crate::error::ApiError;
        use orf_core::store::{Direction, NewTransfer, TransferStates};

        let stream = self
            .streams
            .get(id)
            .ok_or_else(|| ApiError::not_found(format!("no stream {id}")))?;
        let Some(cached) = stream.complete_path().map(std::path::Path::to_path_buf) else {
            return Err(ApiError::conflict("the stream is not complete yet"));
        };
        let dir =
            crate::transfers::local_directory(&self.config().download_dir, stream.path(), None);
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|e| ApiError::internal(format!("cannot create {}: {e}", dir.display())))?;
        let name: String = stream
            .file_name()
            .chars()
            .map(|c| {
                if matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                    '_'
                } else {
                    c
                }
            })
            .collect();
        let target = dir.join(name);
        tokio::fs::copy(&cached, &target)
            .await
            .map_err(|e| ApiError::internal(format!("cannot copy to {}: {e}", target.display())))?;
        stream.set_kept(target.clone());

        let (user, path, size) = (
            stream.user().to_owned(),
            stream.path().to_owned(),
            stream.size(),
        );
        let previous = {
            let (user, path) = (user.clone(), path.clone());
            self.db(move |store| store.transfers(Direction::Download, None))
                .await?
                .into_iter()
                .find(|row| row.username == user && row.remote_path == path)
        };
        if let Some(previous) = previous {
            let old = previous.id;
            self.db(move |store| store.remove_transfer(old)).await?;
        }
        let mut new = NewTransfer::new(Direction::Download, &user, &path, size);
        new.state = TransferStates::QUEUED | TransferStates::LOCALLY;
        let id = self.db(move |store| store.insert_transfer(&new)).await?;
        let local = target.to_string_lossy().into_owned();
        self.db(move |store| {
            store.set_transfer_local_path(id, &local)?;
            store.set_transfer_progress(id, size, 0, None)
        })
        .await?;
        self.settle(
            id,
            TransferStates::COMPLETED | TransferStates::SUCCEEDED,
            None,
        )
        .await;
        self.db(move |store| store.transfer(id))
            .await?
            .ok_or_else(|| ApiError::internal("the kept file's record vanished"))
    }
}
