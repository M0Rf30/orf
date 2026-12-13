// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! What `orfd` does from start to stop: reads the settings, starts the engine and the daemon,
//! serves until told to stop. The desktop runs the same thing inside its own process
//! ([`Embedded`]), on its own `orf.toml` and database.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use orf_core::{Config, Engine};
use tokio::net::TcpListener;
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;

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

fn parse_toml(text: &str, path: &Path) -> Result<toml::Table, String> {
    text.parse()
        .map_err(|error| format!("{} is not valid TOML: {error}", path.display()))
}

/// The daemon's own settings: `slskd.yml` (`yaml`, with its path), then the `[daemon]` table of
/// `orf.toml` (`toml`, with its path), then `SLSKD_*`.
fn server_settings(
    yaml: Option<(&Path, &str)>,
    toml: Option<(&Path, &str)>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<ServerSettings, String> {
    let mut settings = ServerSettings::default();
    if let Some((path, text)) = yaml.filter(|(_, text)| !text.trim().is_empty()) {
        let tree: serde_json::Value = yaml_serde::from_str(text)
            .map_err(|error| format!("{} is not valid YAML: {error}", path.display()))?;
        settings.apply(tree).map_err(|error| error.to_string())?;
    }
    if let Some((path, text)) = toml
        && let Some(daemon) = parse_toml(text, path)?.get("daemon")
    {
        let tree = serde_json::to_value(daemon).map_err(|error| error.to_string())?;
        settings.apply(tree).map_err(|error| error.to_string())?;
    }
    settings.apply_env(env).map_err(|error| error.to_string())?;
    settings
        .relay
        .validate(&settings.instance_name)
        .map_err(|error| error.to_string())?;
    settings.finish();
    Ok(settings)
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
            let mut core = parse_toml(text, &orf_toml)?;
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

    let settings = server_settings(
        yaml_text.as_deref().map(|text| (yaml_path.as_path(), text)),
        toml_text.as_deref().map(|text| (orf_toml.as_path(), text)),
        env,
    )?;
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

/// Reads what a desktop that serves runs on: the Soulseek settings and the database of its own
/// `orf.toml` (not `orf.db` of the application directory, which is `orfd`'s default), and the
/// daemon's settings from the `[daemon]` table and `SLSKD_*`. The application directory is the
/// folder of `orf_toml`.
pub fn load_desktop(
    orf_toml: &Path,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Loaded, String> {
    let text = read(orf_toml)?;
    let config = Config::from_sources(text.as_deref(), env).map_err(|error| error.to_string())?;
    let settings = server_settings(None, text.as_deref().map(|text| (orf_toml, text)), env)?;
    let app_dir = orf_toml
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let log_dir = dirs::state_dir()
        .or_else(dirs::data_dir)
        .map_or_else(|| app_dir.join("logs"), |dir| dir.join("orf").join("logs"));
    Ok(Loaded {
        config,
        settings,
        paths: Paths {
            app_dir,
            orf_toml: orf_toml.to_owned(),
            slskd_yml: None,
            log_dir,
        },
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

/// A daemon that is up and has its port, not yet serving.
struct Running {
    daemon: Arc<Daemon>,
    listener: TcpListener,
    connecting: Option<JoinHandle<()>>,
}

/// Takes the port, then starts the engine and everything that watches it. The port comes
/// first: when it is in use nothing else has started.
async fn start(loaded: Loaded, logs: LogBuffer) -> Result<Running, String> {
    let Loaded {
        config,
        settings,
        paths,
    } = loaded;
    let listener = crate::server::bind(&settings)
        .await
        .map_err(|error| format!("cannot listen on port {}: {error}", settings.http_port))?;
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
    Ok(Running {
        daemon,
        listener,
        connecting,
    })
}

impl Running {
    /// Serves until `stop` resolves or the daemon asks to stop, then shuts everything down.
    /// `Ok(true)` when it stopped to be restarted.
    async fn serve(self, stop: impl Future<Output = ()> + Send + 'static) -> Result<bool, String> {
        let Self {
            daemon,
            listener,
            connecting,
        } = self;
        let stopper = daemon.clone();
        let watcher = tokio::spawn(async move {
            stop.await;
            stopper.request_stop(false);
        });
        let served = crate::server::serve(daemon.clone(), listener).await;
        watcher.abort();
        if let Some(connecting) = connecting {
            connecting.abort();
        }
        daemon.automation.shutdown();
        daemon.scripts.shutdown();
        daemon.shutdown_helpers();
        daemon.relay.shutdown();
        daemon.engine.shutdown().await;
        served.map_err(|error| error.to_string())?;
        Ok(daemon.restart.load(Ordering::Relaxed))
    }
}

/// Runs the daemon until a signal stops it. `Ok(true)` when it stopped to be restarted.
pub async fn run(loaded: Loaded, logs: LogBuffer) -> Result<bool, String> {
    if loaded.settings.auth.generated_password {
        // Not through `tracing`: the log is kept where the API can read it.
        eprintln!(
            "orfd: no password is configured; this one is for this run only: user '{}', password '{}'",
            loaded.settings.auth.username, loaded.settings.auth.password
        );
    }
    start(loaded, logs).await?.serve(wait_for_signal()).await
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

/// The name of the API key a desktop makes up for its own window.
const WINDOW_KEY: &str = "window";

/// How long a desktop that closes waits for its server to end the Soulseek session.
const STOP_WAIT: Duration = Duration::from_secs(10);

/// Where the daemon of a desktop answers, and what the window needs to get in.
#[derive(Debug, Clone)]
pub struct Serving {
    /// What the daemon is bound to.
    pub listening: SocketAddr,
    /// Where the window reaches it: the bound address, or this computer's loopback address
    /// when that is every interface.
    pub local: SocketAddr,
    /// `/base` the API and the web UI are served under; empty for the root.
    pub url_base: String,
    /// An API key with every right that works from this computer only, made up for this run.
    pub api_key: String,
    /// The user name of the web UI.
    pub username: String,
    /// The password of the web UI when none is configured, made up for this run.
    pub generated_password: Option<String>,
}

impl Serving {
    /// Whether the daemon answers from other computers too.
    #[must_use]
    pub fn open_to_network(&self) -> bool {
        !self.listening.ip().is_loopback()
    }
}

/// The daemon of a desktop: everything `orfd` runs, in this process, on the desktop's own
/// `orf.toml` and database. The window talks to it over loopback; it stops when [`Embedded::stop`]
/// is called, and restarts itself when it is asked to (slskd's restart route, settings that
/// only a restart applies).
///
/// The address stays the one the window was given across a restart, so a port changed in the
/// settings applies at the next start of the desktop.
pub struct Embedded {
    stop: watch::Sender<bool>,
    task: JoinHandle<Result<(), String>>,
}

fn process_env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

impl Embedded {
    /// Starts the daemon on `orf_toml` and waits until it listens. Nothing is left running
    /// when it cannot (the port is in use, the database cannot be opened).
    ///
    /// No signal handler is installed: the desktop owns the life of the process.
    pub async fn start(orf_toml: PathBuf, logs: LogBuffer) -> Result<(Self, Serving), String> {
        let (ready, ready_rx) = oneshot::channel();
        let (stop, stop_rx) = watch::channel(false);
        let task = tokio::spawn(keep_running(orf_toml, logs, ready, stop_rx));
        match ready_rx.await {
            Ok(Ok(serving)) => Ok((Self { stop, task }, serving)),
            Ok(Err(error)) => {
                let _ = task.await;
                Err(error)
            }
            Err(_) => match task.await {
                Ok(Err(error)) => Err(error),
                _ => Err("the server stopped before it was ready".to_owned()),
            },
        }
    }

    /// Stops the daemon and waits until the Soulseek session is closed, for a few seconds at
    /// most: the window is closed and nobody waits for a server that does not answer.
    pub async fn stop(self) {
        self.stop.send_replace(true);
        match tokio::time::timeout(STOP_WAIT, self.task).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(error))) => tracing::error!(%error, "the server of this desktop failed"),
            Ok(Err(error)) => tracing::error!(%error, "the server of this desktop did not end"),
            Err(_) => tracing::warn!("the server of this desktop did not stop in time"),
        }
    }
}

/// Reports a failure to whoever waits for the start, or returns it when the start was reported.
fn fail(
    ready: &mut Option<oneshot::Sender<Result<Serving, String>>>,
    error: String,
) -> Result<(), String> {
    match ready.take() {
        Some(ready) => {
            let _ = ready.send(Err(error));
            Ok(())
        }
        None => Err(error),
    }
}

/// The address the window uses for a socket the daemon is bound to.
fn loopback_of(listening: SocketAddr) -> SocketAddr {
    let ip = match listening.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        ip => ip,
    };
    SocketAddr::new(ip, listening.port())
}

/// Starts the daemon, tells `ready`, and serves; starts again each time it is asked to restart.
async fn keep_running(
    orf_toml: PathBuf,
    logs: LogBuffer,
    ready: oneshot::Sender<Result<Serving, String>>,
    stop: watch::Receiver<bool>,
) -> Result<(), String> {
    let mut ready = Some(ready);
    let mut serving: Option<Serving> = None;
    loop {
        let mut loaded = match load_desktop(&orf_toml, &process_env) {
            Ok(loaded) => loaded,
            Err(error) => return fail(&mut ready, error),
        };
        // What the window was given stays true across a restart.
        let api_key = serving
            .as_ref()
            .map_or_else(crate::settings::new_api_key, |known| known.api_key.clone());
        loaded.settings.add_local_key(WINDOW_KEY, api_key.clone());
        if let Some(known) = &serving {
            loaded.settings.http_port = known.listening.port();
            if let Some(password) = known.generated_password.clone()
                && loaded.settings.auth.generated_password
            {
                loaded.settings.auth.password = password;
            }
        }
        let url_base = loaded.settings.base().to_owned();
        let username = loaded.settings.auth.username.clone();
        let generated_password = loaded
            .settings
            .auth
            .generated_password
            .then(|| loaded.settings.auth.password.clone());
        let running = match start(loaded, logs.clone()).await {
            Ok(running) => running,
            Err(error) => return fail(&mut ready, error),
        };
        let listening = match running.listener.local_addr() {
            Ok(address) => address,
            Err(error) => {
                running.serve(std::future::ready(())).await?;
                return fail(&mut ready, error.to_string());
            }
        };
        let now = Serving {
            listening,
            local: loopback_of(listening),
            url_base,
            api_key,
            username,
            generated_password,
        };
        serving = Some(now.clone());
        if let Some(ready) = ready.take() {
            let _ = ready.send(Ok(now));
        }
        let mut stopping = stop.clone();
        let restart = running
            .serve(async move {
                let _ = stopping.wait_for(|stopped| *stopped).await;
            })
            .await?;
        if !restart || *stop.borrow() {
            return Ok(());
        }
        tracing::info!("the server of this desktop restarts");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_env(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn a_desktop_runs_on_its_own_database_and_daemon_table() {
        let dir = tempfile::tempdir().unwrap();
        let orf_toml = dir.path().join("orf.toml");
        std::fs::write(
            &orf_toml,
            "database = \"/music/orf.db\"\n\n[daemon.web]\nport = 6123\n",
        )
        .unwrap();
        let loaded = load_desktop(&orf_toml, &no_env).unwrap();
        assert_eq!(loaded.settings.http_port, 6123);
        assert_eq!(loaded.config.database, Some(PathBuf::from("/music/orf.db")));
        assert_eq!(loaded.paths.app_dir, dir.path());
        assert_eq!(loaded.paths.orf_toml, orf_toml);

        // A desktop that has never been set up still starts: no file is no settings.
        let missing = load_desktop(&dir.path().join("new.toml"), &no_env).unwrap();
        assert_eq!(missing.settings.http_port, 5030);
    }

    #[tokio::test]
    async fn a_port_in_use_ends_the_start_before_anything_else_runs() {
        let taken = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
        let port = taken.local_addr().unwrap().port();
        let dir = tempfile::tempdir().unwrap();
        let orf_toml = dir.path().join("orf.toml");
        std::fs::write(&orf_toml, format!("[daemon.web]\nport = {port}\n")).unwrap();
        let error = Embedded::start(orf_toml, LogBuffer::new())
            .await
            .err()
            .unwrap();
        assert!(
            error.contains(&format!("cannot listen on port {port}")),
            "{error}"
        );
    }
}
