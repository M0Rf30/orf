// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! What `orfd` does from start to stop: reads the settings, starts the engine and the daemon,
//! serves until told to stop.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use orf_core::{Config, Engine};

use crate::daemon::{Daemon, Paths};
use crate::logs::LogBuffer;
use crate::settings::ServerSettings;

/// Everything read from files and the environment.
pub struct Loaded {
    pub config: Config,
    pub settings: ServerSettings,
    pub paths: Paths,
}

fn app_dir(env: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    if let Some(dir) = env("SLSKD_APP_DIR").filter(|dir| !dir.is_empty()) {
        return PathBuf::from(dir);
    }
    if Path::new("/app").is_dir() {
        return PathBuf::from("/app");
    }
    let base = env("XDG_CONFIG_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| env("HOME").map(|home| PathBuf::from(home).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("orf")
}

fn read(path: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("cannot read {}: {error}", path.display())),
    }
}

/// Reads `orf.toml`, `slskd.yml` and the environment.
///
/// The Soulseek settings come from `orf.toml` when it exists; without it they come from
/// `slskd.yml` and `SLSKD_*`. The daemon's own settings come from `slskd.yml`, then the
/// `[daemon]` table of `orf.toml`, then `SLSKD_*`.
pub fn load(env: &dyn Fn(&str) -> Option<String>) -> Result<Loaded, String> {
    let app = app_dir(env);
    let orf_toml = env("ORF_CONFIG")
        .filter(|path| !path.is_empty())
        .map_or_else(|| app.join("orf.toml"), PathBuf::from);
    let yaml_path = env("SLSKD_CONFIG")
        .filter(|path| !path.is_empty())
        .map_or_else(|| app.join("slskd.yml"), PathBuf::from);
    let toml_text = read(&orf_toml)?;
    let yaml_text = read(&yaml_path)?;

    let mut config = match &toml_text {
        Some(text) => {
            let table: toml::Table = text
                .parse()
                .map_err(|error| format!("{} is not valid TOML: {error}", orf_toml.display()))?;
            let mut core = table;
            core.remove("daemon");
            let core = toml::to_string(&core).map_err(|error| error.to_string())?;
            Config::from_sources(Some(&core), env).map_err(|error| error.to_string())?
        }
        None => {
            let base = Config::from_sources(None, env).map_err(|error| error.to_string())?;
            orf_core::import::slskd::import(yaml_text.as_deref(), env, base)
                .map_err(|error| error.to_string())?
                .config
        }
    };
    if config.database.is_none() {
        config.database = Some(app.join("orf.db"));
    }

    let mut settings = ServerSettings::default();
    if let Some(text) = yaml_text.as_deref().filter(|text| !text.trim().is_empty()) {
        let tree: serde_json::Value = yaml_serde::from_str(text)
            .map_err(|error| format!("{} is not valid YAML: {error}", yaml_path.display()))?;
        settings.apply(tree).map_err(|error| error.to_string())?;
    }
    if let Some(text) = &toml_text {
        let table: toml::Table = text
            .parse()
            .map_err(|error| format!("{} is not valid TOML: {error}", orf_toml.display()))?;
        if let Some(daemon) = table.get("daemon") {
            let tree = serde_json::to_value(daemon).map_err(|error| error.to_string())?;
            settings.apply(tree).map_err(|error| error.to_string())?;
        }
    }
    settings.apply_env(env).map_err(|error| error.to_string())?;
    settings
        .relay
        .validate(&settings.instance_name)
        .map_err(|error| error.to_string())?;
    settings.finish();

    let paths = Paths {
        log_dir: app.join("logs"),
        app_dir: app,
        orf_toml,
        slskd_yml: yaml_text.is_some().then_some(yaml_path),
    };
    Ok(Loaded {
        config,
        settings,
        paths,
    })
}

/// Connects to Soulseek, trying again until it works or the daemon stops.
async fn keep_connecting(daemon: Arc<Daemon>) {
    if daemon.config().username.is_none() {
        tracing::warn!("no Soulseek username is configured; the daemon stays offline");
        return;
    }
    loop {
        match daemon.engine.connect().await {
            Ok(()) => return,
            // Trying again would not change the answer, and a server that is asked again and
            // again may ban the account or the address: the engine stops on these too.
            Err(error @ (orf_core::Error::LoginRejected(_) | orf_core::Error::Config(_))) => {
                tracing::error!(%error, "Soulseek refused the login; the daemon stays offline until the settings change");
                return;
            }
            Err(error) => tracing::warn!(%error, "cannot connect to Soulseek yet; retrying"),
        }
        tokio::select! {
            () = tokio::time::sleep(Duration::from_secs(30)) => {}
            () = daemon.stopped() => return,
        }
    }
}

/// Runs the daemon. `Ok(true)` when it stopped to be restarted.
pub async fn run(loaded: Loaded, logs: LogBuffer) -> Result<bool, String> {
    let Loaded {
        config,
        settings,
        paths,
    } = loaded;
    if settings.auth.generated_password {
        // Not through `tracing`: the log is kept where the API can read it.
        eprintln!(
            "orfd: no password is configured; this one is for this run only: user '{}', password '{}'",
            settings.auth.username, settings.auth.password
        );
    }
    let engine = Engine::new(config);
    let daemon = Daemon::start(engine, settings, paths, logs)
        .await
        .map_err(|error| error.to_string())?;
    if let Err(error) = crate::relay::start(&daemon).await {
        tracing::error!(%error, "the relay could not be started");
    }
    // An agent holds files and has no use for Soulseek: its controller is the one that connects.
    let relay = &daemon.settings.relay;
    let agent_only = relay.enabled && relay.mode == crate::settings::RelayMode::Agent;
    let connecting = (!agent_only).then(|| tokio::spawn(keep_connecting(daemon.clone())));
    let signals = daemon.clone();
    tokio::spawn(async move {
        wait_for_signal().await;
        signals.request_stop(false);
    });
    let served = crate::server::serve(daemon.clone()).await;
    if let Some(connecting) = connecting {
        connecting.abort();
    }
    daemon.automation.shutdown();
    daemon.scripts.shutdown();
    daemon.shutdown_helpers();
    daemon.engine.shutdown().await;
    served.map_err(|error| error.to_string())?;
    Ok(daemon.restart.load(Ordering::Relaxed))
}

async fn wait_for_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}
