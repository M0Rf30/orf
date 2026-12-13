// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The daemon: the engine, the store, and everything the HTTP APIs share on top of them.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64};

use orf_api::v1::{ServerEvent, SessionInfo};
use orf_core::{Config, Engine, Store, StoreError, StreamManager};
use tokio::sync::broadcast;

use crate::auth::{Lockouts, Revocations};
use crate::automation::DaemonHost;
use crate::chat::Chat;
use crate::error::ApiError;
use crate::logs::LogBuffer;
use crate::searches::Searches;
use crate::settings::ServerSettings;
use crate::transfers::Transfers;
use orf_hooks::deliver::Deliveries;
use orf_hooks::events::Bus;
use orf_hooks::time;

/// Where the daemon keeps its files.
#[derive(Debug, Clone)]
pub struct Paths {
    /// slskd's application directory.
    pub app_dir: PathBuf,
    /// The `orf.toml` settings are written to.
    pub orf_toml: PathBuf,
    /// A `slskd.yml` that was read, if any.
    pub slskd_yml: Option<PathBuf>,
    /// Where log files are kept (`GET /api/v0/logs/files`).
    pub log_dir: PathBuf,
}

pub struct Daemon {
    pub engine: Engine,
    pub store: Arc<Store>,
    pub settings: ServerSettings,
    pub paths: Paths,
    pub started_at_ms: i64,
    pub bus: Bus,
    /// The last delivery of each webhook.
    pub deliveries: Arc<Deliveries>,
    /// What the WebSocket pushes.
    pub live: broadcast::Sender<ServerEvent>,
    pub searches: Searches,
    pub transfers: Transfers,
    pub streams: StreamManager,
    pub subsonic: crate::subsonic::Cache,
    pub chat: Chat,
    /// Turns wants into tagged files in the library, and runs the wishlist rounds.
    pub automation: orf_automation::Automation,
    /// The user's scripts, which react to what the engine and automation report.
    pub scripts: orf_script::Scripts,
    /// The built-in helpers (now-playing sender, leech detector) while any is enabled.
    helpers: std::sync::Mutex<Option<orf_helpers::Helpers>>,
    pub lockouts: Lockouts,
    /// Login tokens that were logged out.
    pub revoked: Revocations,
    pub logs: LogBuffer,
    /// Requests served, for `/metrics`.
    pub http_requests: AtomicU64,
    /// Set while a share scan runs.
    pub scanning: AtomicBool,
    /// Signals the process to stop.
    stop: tokio::sync::watch::Sender<bool>,
    /// Whether the stop is a restart request (the supervisor starts the process again).
    pub restart: AtomicBool,
    /// Whether a setting changed that only a restart applies.
    pub pending_restart: AtomicBool,
    /// slskd's relay: the controller's hub and the agent's link to its controller.
    pub relay: crate::relay::Relay,
}

impl Daemon {
    /// Opens the store and starts everything that watches the engine.
    pub async fn start(
        engine: Engine,
        settings: ServerSettings,
        paths: Paths,
        logs: LogBuffer,
    ) -> Result<Arc<Self>, orf_core::Error> {
        let store = engine.store().await?;
        // The automation reaches the daemon through its host, which holds it weakly.
        let scripts_dir = engine
            .config()
            .scripts
            .dir(paths.orf_toml.parent().unwrap_or(&paths.app_dir));
        let events = engine.subscribe();
        let daemon = Arc::new_cyclic(|this| Self {
            bus: Bus::new(store.clone()),
            deliveries: Arc::new(Deliveries::default()),
            streams: StreamManager::new(engine.clone()),
            subsonic: crate::subsonic::Cache::default(),
            automation: orf_automation::Automation::start(
                Arc::new(DaemonHost::new(this.clone())),
                store.clone(),
                engine.config().automation.clone(),
                engine.config().download_dir.clone(),
            ),
            scripts: orf_script::Scripts::new(
                Arc::new(crate::scripts::DaemonScriptHost::new(this.clone())),
                &engine.config().scripts,
                scripts_dir,
            ),
            helpers: std::sync::Mutex::new(None),
            engine,
            store,
            settings,
            paths,
            started_at_ms: time::now_ms(),
            live: broadcast::channel(512).0,
            searches: Searches::default(),
            transfers: Transfers::default(),
            chat: Chat::default(),
            lockouts: Lockouts::default(),
            revoked: Revocations::default(),
            logs,
            http_requests: AtomicU64::new(0),
            scanning: AtomicBool::new(false),
            stop: tokio::sync::watch::channel(false).0,
            restart: AtomicBool::new(false),
            pending_restart: AtomicBool::new(false),
            relay: crate::relay::Relay::default(),
        });
        daemon.load_searches().await;
        crate::chat::spawn_tracker(&daemon);
        // The hooks run as long as the daemon does.
        drop(orf_hooks::deliver::spawn(
            &daemon.bus,
            daemon.settings.webhooks.clone(),
            daemon.settings.scripts.clone(),
            daemon.deliveries.clone(),
        ));
        daemon.resume_downloads().await;
        daemon.scripts.start(events).await;
        let helpers = orf_helpers::Helpers::start(
            &daemon.engine,
            daemon.store.clone(),
            &daemon.config().helpers,
            &daemon.config().now_playing,
            &daemon.chat.joined(),
        );
        *daemon
            .helpers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(helpers);
        Ok(daemon)
    }

    #[must_use]
    pub fn config(&self) -> &Config {
        self.engine.config()
    }

    /// Runs a store query off the async threads.
    pub async fn db<T, F>(&self, query: F) -> Result<T, ApiError>
    where
        T: Send + 'static,
        F: FnOnce(&Store) -> Result<T, StoreError> + Send + 'static,
    {
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || query(&store))
            .await?
            .map_err(ApiError::from)
    }

    /// Tells the WebSocket subscribers; nobody listening is fine.
    pub fn publish(&self, event: ServerEvent) {
        let _ = self.live.send(event);
    }

    /// The state of the session, for `GET /session` and the WebSocket's first frame.
    pub async fn session_info(&self) -> SessionInfo {
        let (files, folders) = match self.engine.shares().await {
            Ok(shares) => (shares.file_count(), shares.folder_count()),
            Err(_) => (0, 0),
        };
        let config = self.config();
        SessionInfo {
            version: crate::VERSION.to_owned(),
            connected: self.engine.is_connected(),
            username: config.username.clone(),
            server: config.server.clone(),
            listen_port: config.listen_port,
            started_at: self.started_at_ms / 1000,
            shared_files: u32::try_from(files).unwrap_or(u32::MAX),
            shared_directories: u32::try_from(folders).unwrap_or(u32::MAX),
        }
    }

    /// Stops the helpers.
    pub fn shutdown_helpers(&self) {
        let helpers = self
            .helpers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(helpers) = helpers {
            helpers.shutdown();
        }
    }

    /// Asks the process to stop.
    pub fn request_stop(&self, restart: bool) {
        self.restart
            .store(restart, std::sync::atomic::Ordering::Relaxed);
        self.stop.send_replace(true);
    }

    /// Resolves once the process is asked to stop, however many ask and however late.
    pub async fn stopped(&self) {
        let _ = self.stop.subscribe().wait_for(|stop| *stop).await;
    }
}
