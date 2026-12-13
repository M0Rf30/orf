// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The `orf` command line: log in, search, download, share and serve uploads.

mod commands;
mod exit;
mod import;
mod people;
mod share;
mod want;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::parser::ValueSource;
use clap::{CommandFactory as _, FromArgMatches as _, Parser, Subcommand};
use orf_core::{Config, Engine};

use exit::{Exit, Failure};

/// A Soulseek client.
///
/// Settings come from orf.toml in the XDG config directory and from ORF_* variables:
/// ORF_SERVER, ORF_USERNAME, ORF_PASSWORD (or ORF_PASSWORD_FILE), ORF_LISTEN_PORT,
/// ORF_DOWNLOAD_DIR, ORF_DATABASE, ORF_SHARED_DIRS, ORF_UPLOAD_SLOTS, ORF_UPLOAD_SPEED_LIMIT,
/// ORF_DOWNLOAD_SPEED_LIMIT, ORF_UPNP, ORF_PORT_CHECK.
///
/// Exit codes: 0 ok, 1 failure, 2 usage or settings, 3 server unreachable, 4 nothing found,
/// 5 timeout, 6 transfer failed, 7 session lost, 8 login refused, 130 interrupted.
#[derive(Debug, Parser)]
#[command(name = "orf", version, subcommand_precedence_over_arg = true)]
struct Cli {
    /// Read this settings file instead of orf.toml in the XDG config directory; give it before
    /// the command (`orf import nicotine` has a `--config` of its own, for Nicotine+'s file).
    #[arg(long, value_name = "FILE", env = "ORF_CONFIG")]
    config: Option<PathBuf>,

    /// Scan and announce the shared folders for a `login`, `search`, `get` or `browse`, which
    /// otherwise leave them alone to be quick (`serve` always shares).
    #[arg(long, global = true)]
    share: bool,

    /// Open the desktop window over the orfd at this address (like `https://nas.lan:5030`)
    /// instead of an engine of its own. The window asks for the sign-in it needs and remembers
    /// it; Preferences > Daemon makes the attachment stick without this option.
    #[arg(long, value_name = "URL", env = "ORF_REMOTE")]
    remote: Option<String>,

    /// An API key of that orfd, for `--remote`.
    #[arg(
        long,
        value_name = "KEY",
        env = "ORF_REMOTE_API_KEY",
        hide_env_values = true
    )]
    remote_api_key: Option<String>,

    /// `slsk://user/path` links to browse in the desktop window (the desktop file passes the
    /// ones the system hands to orf); an open window takes them and this launch ends.
    #[arg(value_name = "LINK", value_parser = slsk_link)]
    links: Vec<String>,

    /// Without a command the desktop window opens.
    #[command(subcommand)]
    command: Option<Command>,
}

/// A command line argument that is not a command has to be a `slsk://` link; the window reads
/// the rest of it and says when the link names nobody.
fn slsk_link(argument: &str) -> Result<String, String> {
    match argument.get(..7) {
        Some(scheme) if scheme.eq_ignore_ascii_case("slsk://") => Ok(argument.to_owned()),
        _ => Err("not a command, and not a slsk:// link".to_owned()),
    }
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Log in to the server and report the result.
    Login {
        /// Print a JSON line instead of text.
        #[arg(long)]
        json: bool,
    },
    /// Search the network. Prints one hit per line: user, size, bitrate, path (tab separated).
    Search {
        query: String,
        /// Seconds to collect answers for.
        #[arg(long, default_value_t = 10, value_name = "SECONDS")]
        timeout: u64,
        /// Print one JSON object per hit.
        #[arg(long)]
        json: bool,
    },
    /// Download a file from a user, as `orf search` prints it.
    Get {
        user: String,
        /// The peer-side path.
        path: String,
        /// Where to put the file [default: download_dir of the settings].
        #[arg(long, value_name = "DIR")]
        dir: Option<PathBuf>,
        /// The file's size in bytes; without it the user's share listing is browsed for it.
        #[arg(long)]
        size: Option<u64>,
        /// Give up after this many seconds, however long the peer's queue is.
        #[arg(long, value_name = "SECONDS")]
        timeout: Option<u64>,
        /// Print one JSON object per state change instead of progress text.
        #[arg(long)]
        json: bool,
    },
    /// List the files a user shares, locked ones included: state (open or locked), size, bitrate,
    /// path (tab separated).
    Browse {
        user: String,
        /// Seconds to wait for the user's list.
        #[arg(long, default_value_t = 30, value_name = "SECONDS")]
        timeout: u64,
        /// Print one JSON object per file.
        #[arg(long)]
        json: bool,
    },
    /// Log in and serve uploads of the shared folders until interrupted. SIGHUP reads the
    /// buddies and bans again and rescans the shared folders.
    Serve {
        /// Print one JSON object per upload, message and room event.
        #[arg(long)]
        json: bool,
    },
    /// Choose which folders are shared, and with whom.
    Share {
        #[command(subcommand)]
        action: share::Share,
    },
    /// Manage the buddy list. Edits the database; a running `orf serve` reads it again at SIGHUP.
    Buddy {
        #[command(subcommand)]
        action: people::Buddy,
    },
    /// Refuse a user's downloads, or with --list show who is refused.
    Ban(people::UserList),
    /// Lift a ban.
    Unban { user: String },
    /// Hide a user's messages and search results, or with --list show who is hidden.
    Ignore(people::UserList),
    /// Stop ignoring a user.
    Unignore { user: String },
    /// Refuse connections from addresses.
    IpBlock {
        #[command(subcommand)]
        action: people::IpBlock,
    },
    /// Manage what automation gets: wants (a release, an artist to follow, or text to search for),
    /// the jobs that fulfil them, and MusicBrainz searches to add wants from. Edits the database;
    /// the desktop app or `orfd` that runs automation picks a change up at its next scheduler tick.
    Want {
        #[command(subcommand)]
        action: want::Want,
    },
    /// Bring the settings, buddies, ban lists, wishlist and transfer history of another client
    /// into orf. Writes orf.toml (the previous file is kept as orf.toml.bak) and the database.
    Import {
        #[command(subcommand)]
        source: import::Source,
    },
}

fn main() -> ExitCode {
    let matches = Cli::command().get_matches();
    let cli = match Cli::from_arg_matches(&matches) {
        Ok(cli) => cli,
        Err(error) => error.exit(),
    };
    if cli.command.is_none() {
        return desktop(cli.config, cli.remote, cli.remote_api_key, cli.links);
    }
    if !cli.links.is_empty() {
        eprintln!("orf: links open in the desktop window and go without a command");
        return Exit::Usage.into();
    }
    // The desktop window is the only thing that attaches to an orfd. A variable exported in the
    // shell is left alone, but the option on a command line would be silently ignored.
    let on_command_line = |id| matches.value_source(id) == Some(ValueSource::CommandLine);
    if on_command_line("remote") || on_command_line("remote_api_key") {
        eprintln!(
            "orf: --remote and --remote-api-key apply to the desktop window, not to a command"
        );
        return Exit::Usage.into();
    }
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("orf: cannot start the async runtime: {error}");
            return Exit::Failure.into();
        }
    };
    match runtime.block_on(run(cli)) {
        Ok(()) => Exit::Ok.into(),
        Err(failure) => {
            eprintln!("orf: {failure}");
            failure.exit.into()
        }
    }
}

/// Opens the desktop window over an in-process engine, or over an orfd when `--remote` or the
/// saved preferences say so. With `serve` in the preferences the engine runs as the API and web
/// UI server of this process and the window attaches to it.
#[cfg(feature = "gui")]
fn desktop(
    config_path: Option<PathBuf>,
    remote: Option<String>,
    api_key: Option<String>,
    links: Vec<String>,
) -> ExitCode {
    use tracing_subscriber::Layer as _;
    use tracing_subscriber::layer::SubscriberExt as _;
    use tracing_subscriber::util::SubscriberInitExt as _;

    let prefs = orf_ui::uiprefs::UiPrefs::load();
    let attach = remote.is_some() || (prefs.remote.enabled && !prefs.remote.url.is_empty());
    // Attaching to an orfd wins over serving: the window is then only a window.
    let serve = prefs.serve && !attach;
    let log = orf_ui::log::LogHub::new();
    // The server's own log, which its API shows, is filled only while there is a server.
    let server_log = orf_server::logs::LogBuffer::new();
    let console = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn"));
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(std::io::stderr)
                .with_filter(console),
        )
        .with(log.layer().with_filter(tracing_subscriber::EnvFilter::new(
            "info,orf_core=debug,orf_ui=debug",
        )))
        .with(serve.then(|| {
            server_log
                .layer()
                .with_filter(tracing_subscriber::EnvFilter::new("info"))
        }))
        .init();
    // One desktop window per session: a launch while another is open hands it the links, or just
    // asks it to come forward, and ends.
    let links = match orf_ui::instance::claim(links) {
        Ok(orf_ui::instance::Claim::Owner(links)) => links,
        Ok(orf_ui::instance::Claim::Forwarded) => return Exit::Ok.into(),
        Err(message) => {
            eprintln!("orf: {message}");
            return Exit::Failure.into();
        }
    };
    let config = if attach {
        None
    } else {
        let config = match &config_path {
            Some(path) => Config::load_from(path),
            None => Config::load(),
        };
        match config {
            Ok(config) => Some(config),
            Err(error) => {
                eprintln!("orf: {error}");
                return Exit::Usage.into();
            }
        }
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("orf: cannot start the async runtime: {error}");
            return Exit::Failure.into();
        }
    };
    let _inside = runtime.enter();
    let Some(config) = config else {
        orf_ui::run_remote(
            orf_ui::Boot {
                origin: None,
                url: remote,
                api_key,
                served: None,
            },
            log,
            runtime.handle().clone(),
            links,
        );
        return Exit::Ok.into();
    };
    let mut serve_error = None;
    if serve {
        match serve_from_here(&runtime, config_path.clone(), server_log) {
            // The engine lives in the server; the window attaches to it like to any orfd, and
            // the server ends, closing the Soulseek session, when the window has closed.
            Ok((server, served)) => {
                orf_ui::run_remote(
                    orf_ui::Boot {
                        served: Some(served),
                        ..orf_ui::Boot::default()
                    },
                    log,
                    runtime.handle().clone(),
                    links,
                );
                runtime.block_on(server.stop());
                return Exit::Ok.into();
            }
            // Two engines on one database would take the same transfers twice, so the window
            // runs the engine itself this time and says why.
            Err(error) => {
                eprintln!("orf: the API and web UI are not served this time: {error}");
                serve_error = Some(error);
            }
        }
    }
    orf_ui::run(
        config,
        config_path.or_else(Config::path),
        log,
        runtime.handle().clone(),
        links,
        serve_error,
    );
    Exit::Ok.into()
}

/// Starts the server of this desktop on its `orf.toml` and database, and waits until it listens:
/// the daemon `orfd` is, inside this process.
#[cfg(feature = "gui")]
fn serve_from_here(
    runtime: &tokio::runtime::Runtime,
    config_path: Option<PathBuf>,
    logs: orf_server::logs::LogBuffer,
) -> Result<(orf_server::bootstrap::Embedded, orf_ui::backend::Served), String> {
    let orf_toml = config_path
        .or_else(Config::path)
        .ok_or("there is no folder for orf.toml")?;
    let (server, serving) =
        runtime.block_on(orf_server::bootstrap::Embedded::start(orf_toml, logs))?;
    let served = orf_ui::backend::Served {
        url: format!("http://{}{}", serving.local, serving.url_base),
        port: serving.listening.port(),
        open_to_network: serving.open_to_network(),
        url_base: serving.url_base,
        api_key: serving.api_key,
        username: serving.username,
        generated_password: serving.generated_password,
    };
    Ok((server, served))
}

#[cfg(not(feature = "gui"))]
fn desktop(
    _config: Option<PathBuf>,
    _remote: Option<String>,
    _api_key: Option<String>,
    _links: Vec<String>,
) -> ExitCode {
    eprintln!("orf: this build has no desktop window; give a command (see --help)");
    Exit::Usage.into()
}

async fn run(cli: Cli) -> Result<(), Failure> {
    let Some(command) = cli.command else {
        return Ok(());
    };
    let command = match command {
        Command::Import { source } => return import::run(cli.config, source),
        // MusicBrainz is asked with a blocking client, which must stay off the async threads.
        Command::Want { action } => {
            let settings = cli.config;
            return tokio::task::spawn_blocking(move || want::run(settings, action))
                .await
                .map_err(|error| Failure::new(Exit::Failure, error.to_string()))?;
        }
        Command::Share { action } if !matches!(action, share::Share::Rescan) => {
            return share::edit(cli.config, action);
        }
        command => command,
    };
    let config = match &cli.config {
        Some(path) => Config::load_from(path),
        None => Config::load(),
    }
    .map_err(orf_core::Error::from)?;
    // Only a command that serves, or one that is asked to, opens and scans the shares.
    let shares = cli.share || matches!(command, Command::Serve { .. } | Command::Share { .. });
    let engine = if shares {
        Engine::new(config)
    } else {
        Engine::one_shot(config)
    };

    // Ctrl-C or SIGTERM (`docker stop`, `systemctl stop`) ends the command, with the session
    // closed so the server frees the name at once.
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|error| {
        Failure::new(Exit::Failure, format!("cannot listen for SIGTERM: {error}"))
    })?;
    // Stopping a server is how it ends; any other command stopped that way did not finish.
    let serving = matches!(command, Command::Serve { .. });
    let outcome = tokio::select! {
        outcome = commands::run(&engine, command) => outcome,
        _ = tokio::signal::ctrl_c() => Err(Failure::new(Exit::Interrupted, "interrupted")),
        _ = terminate.recv() => {
            if serving {
                Ok(())
            } else {
                Err(Failure::new(Exit::Interrupted, "terminated"))
            }
        }
    };
    engine.shutdown().await;
    outcome
}
