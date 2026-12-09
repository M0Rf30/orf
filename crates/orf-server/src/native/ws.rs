// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;

use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::response::Response;
use orf_api::v1::ServerEvent;
use tokio::sync::broadcast::error::RecvError;

use crate::daemon::Daemon;

/// Streams the daemon's events as JSON text frames, starting with a `hello`.
pub async fn upgrade(State(daemon): State<Arc<Daemon>>, ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(move |socket| stream(daemon, socket))
}

async fn send(socket: &mut WebSocket, event: &ServerEvent) -> bool {
    match serde_json::to_string(event) {
        Ok(text) => socket.send(Message::Text(text.into())).await.is_ok(),
        Err(_) => true,
    }
}

async fn stream(daemon: Arc<Daemon>, mut socket: WebSocket) {
    // Subscribe first, so nothing between the hello and the first event is lost.
    let mut events = daemon.live.subscribe();
    let hello = ServerEvent::Hello {
        session: daemon.session_info().await,
    };
    if !send(&mut socket, &hello).await {
        return;
    }
    loop {
        tokio::select! {
            event = events.recv() => match event {
                Ok(event) => {
                    if !send(&mut socket, &event).await {
                        return;
                    }
                }
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return,
            },
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Close(_)) | Err(_)) | None => return,
                Some(Ok(_)) => {}
            },
        }
    }
}
