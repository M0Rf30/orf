// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;
use std::time::Duration;

use axum::Extension;
use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::HeaderMap;
use axum::response::Response;
use orf_api::v1::ServerEvent;
use tokio::sync::broadcast::error::RecvError;

use crate::auth::{self, Identity, Session, Source};
use crate::daemon::Daemon;
use crate::error::{ApiError, NativeResult};
use orf_hooks::time;

const NEVER: Duration = Duration::from_secs(10 * 365 * 24 * 3600);

/// How often a socket checks that its login was not ended.
const REVOCATION_CHECK: Duration = Duration::from_secs(5);

/// Streams the daemon's events as JSON text frames, starting with a `hello`. A page that signs
/// in with the session cookie must come from the daemon's own host or a configured origin;
/// the socket lasts as long as the login does.
pub async fn upgrade(
    State(daemon): State<Arc<Daemon>>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> NativeResult<Response> {
    if matches!(identity.source, Source::Cookie) && !auth::origin_allowed(&daemon, &headers) {
        return Err(ApiError::forbidden("this origin may not open the event stream").into());
    }
    Ok(ws.on_upgrade(move |socket| stream(daemon, socket, identity.session)))
}

async fn send(socket: &mut WebSocket, event: &ServerEvent) -> bool {
    match serde_json::to_string(event) {
        Ok(text) => socket.send(Message::Text(text.into())).await.is_ok(),
        Err(_) => true,
    }
}

async fn stream(daemon: Arc<Daemon>, mut socket: WebSocket, session: Option<Session>) {
    // Subscribe first, so nothing between the hello and the first event is lost.
    let mut events = daemon.live.subscribe();
    let hello = ServerEvent::Hello {
        session: daemon.session_info().await,
    };
    if !send(&mut socket, &hello).await {
        return;
    }
    // Without a login token there is nothing that expires.
    let lifetime = session.as_ref().map_or(NEVER, |session| {
        Duration::from_secs(u64::try_from(session.expires_at - time::now_secs()).unwrap_or(0))
    });
    let expires = tokio::time::sleep(lifetime);
    tokio::pin!(expires);
    let mut revocation = tokio::time::interval(REVOCATION_CHECK);
    loop {
        tokio::select! {
            event = events.recv() => match event {
                Ok(event) => {
                    if !send(&mut socket, &event).await {
                        return;
                    }
                }
                // Events were lost: the hello makes the client fetch its state again.
                Err(RecvError::Lagged(_)) => {
                    let hello = ServerEvent::Hello {
                        session: daemon.session_info().await,
                    };
                    if !send(&mut socket, &hello).await {
                        return;
                    }
                }
                Err(RecvError::Closed) => return,
            },
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Close(_)) | Err(_)) | None => return,
                Some(Ok(_)) => {}
            },
            () = &mut expires => return,
            _ = revocation.tick() => {
                if session.as_ref().is_some_and(|session| daemon.revoked.is_revoked(session)) {
                    return;
                }
            }
        }
    }
}
