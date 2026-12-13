// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! slskd's relay: one daemon (the *controller*) is logged in to Soulseek and shares the files of
//! others (the *agents*), which hold the disks and need no connection to the network.
//!
//! The protocol is slskd's, so an orf controller takes slskd agents and the other way round:
//! agents connect to the controller's SignalR hub (`/hub/relay`, JSON protocol over WebSockets),
//! answer its challenge with a credential computed from the secret they share, and upload
//! their shares (a database in slskd's schema) and, when a peer wants a file, that file
//! (`POST /api/v0/relay/controller/files/{token}`) over HTTP.

mod agent;
mod controller;
mod crypto;
mod multipart;
mod rest;
mod signalr;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use axum::Router;
use axum::body::Bytes;
use futures_util::Stream;
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio::sync::broadcast::error::RecvError;

pub use agent::{Agent, ClientState};
pub use controller::Hub;
pub use rest::{connect_agent, disconnect_agent, download_file, upload_file, upload_shares};

use crate::daemon::Daemon;

/// What the daemon has of the relay.
#[derive(Default)]
pub struct Relay {
    hub: OnceLock<Arc<Hub>>,
    agent: Agent,
}

impl Relay {
    /// Ends the agent's link to its controller, which would otherwise outlive the daemon that
    /// owns it.
    pub fn shutdown(&self) {
        self.agent.stop();
    }

    /// The controller's hub, once the daemon is one.
    #[must_use]
    pub fn hub(&self) -> Option<&Arc<Hub>> {
        self.hub.get()
    }

    #[must_use]
    pub fn agent(&self) -> &Agent {
        &self.agent
    }

    /// `relay` of `GET /api/v0/application`.
    #[must_use]
    pub fn state(&self, mode: crate::settings::RelayMode) -> Value {
        let agents: Vec<Value> = self
            .hub()
            .map(|hub| hub.agents())
            .unwrap_or_default()
            .into_iter()
            .map(|(name, address)| json!({"name": name, "ipAddress": address.to_string()}))
            .collect();
        json!({
            "mode": mode.api_name(),
            "controller": {"state": self.agent.state().name()},
            "agents": agents,
        })
    }
}

/// Whether a path has a `.` or `..` in it, with either kind of separator.
#[must_use]
pub fn has_traversal(path: &str) -> bool {
    path.split(['/', '\\'])
        .any(|part| part == "." || part == "..")
}

/// `root` and `relative` (with either kind of separator), if `relative` stays below `root`.
#[must_use]
pub fn below(root: &Path, relative: &str) -> Option<PathBuf> {
    if has_traversal(relative) {
        return None;
    }
    let mut path = root.to_path_buf();
    let mut any = false;
    for part in relative.split(['/', '\\']).filter(|part| !part.is_empty()) {
        // A part that names a drive or a stream is no part of a name.
        if part.contains(':') || part.contains('\0') {
            return None;
        }
        path.push(part);
        any = true;
    }
    any.then_some(path)
}

/// A file, read in pieces, for a body that is sent as it is read.
pub(crate) fn file_stream(file: tokio::fs::File) -> impl Stream<Item = io::Result<Bytes>> {
    futures_util::stream::unfold(Some(file), |file| async move {
        let mut file = file?;
        let mut buffer = vec![0_u8; 64 * 1024];
        match file.read(&mut buffer).await {
            Ok(0) => None,
            Ok(read) => {
                buffer.truncate(read);
                Some((Ok(Bytes::from(buffer)), Some(file)))
            }
            Err(error) => Some((Err(error), None)),
        }
    })
}

/// Starts what the settings ask for: the controller, the agent, or both (`debug`).
pub async fn start(daemon: &Arc<Daemon>) -> Result<(), String> {
    let settings = &daemon.settings.relay;
    if !settings.enabled {
        return Ok(());
    }
    if settings.mode.controls() {
        let gate = daemon
            .engine
            .relay()
            .await
            .map_err(|error| error.to_string())?;
        let hub = Hub::new(
            settings.clone(),
            gate,
            tokio::runtime::Handle::current(),
            &daemon.paths.app_dir.join("relay"),
            daemon.config().download_dir.clone(),
        );
        hub.install()
            .map_err(|error| format!("cannot set up the relay's directories: {error}"))?;
        if daemon.relay.hub.set(hub).is_ok() {
            spawn_download_notifier(daemon);
        }
        tracing::info!("relay: this daemon is a controller; agents connect to /hub/relay");
    }
    if settings.mode.is_agent() {
        daemon.relay.agent.start(daemon);
    }
    Ok(())
}

/// Tells the agents what the controller finishes downloading.
fn spawn_download_notifier(daemon: &Arc<Daemon>) {
    let mut events = daemon.bus.subscribe();
    let daemon = daemon.clone();
    tokio::spawn(async move {
        loop {
            let event = match events.recv().await {
                Ok(event) => event,
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => return,
            };
            if event.kind != "DownloadFileComplete" {
                continue;
            }
            let Some(hub) = daemon.relay.hub() else {
                return;
            };
            let relative = event
                .fields
                .get("localFilename")
                .and_then(Value::as_str)
                .and_then(|local| Path::new(local).strip_prefix(hub.download_dir()).ok())
                .map(|path| {
                    path.components()
                        .map(|part| part.as_os_str().to_string_lossy())
                        .collect::<Vec<_>>()
                        .join("/")
                })
                .filter(|path| !path.is_empty());
            if let Some(relative) = relative {
                hub.announce_download(&relative);
            }
        }
    });
}

/// The SignalR hub's routes; they live outside `/api/v0`.
pub fn hub_routes(daemon: &Arc<Daemon>) -> Router {
    rest::hub_router(daemon)
}
