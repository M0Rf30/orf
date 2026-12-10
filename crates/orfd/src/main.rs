// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! `orfd`: the headless orf daemon. It serves the native `/api/orf/v1` and slskd's `/api/v0`.

use std::process::ExitCode;

use orf_server::bootstrap;
use orf_server::logs::LogBuffer;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

fn main() -> ExitCode {
    if std::env::args()
        .skip(1)
        .any(|arg| arg == "--version" || arg == "-V")
    {
        println!("orfd {}", orf_server::VERSION);
        return ExitCode::SUCCESS;
    }
    if std::env::args()
        .skip(1)
        .any(|arg| arg == "--help" || arg == "-h")
    {
        println!(
            "orfd {}\n\nThe orf daemon. Settings: orf.toml and slskd.yml in the application \
             directory (SLSKD_APP_DIR, /app, or ~/.config/orf), ORF_* and SLSKD_* variables.\n\n\
             Options:\n  -V, --version  print the version\n  -h, --help     print this help",
            orf_server::VERSION
        );
        return ExitCode::SUCCESS;
    }
    if let Some(argument) = std::env::args().nth(1) {
        eprintln!("orfd: unknown argument {argument:?}; see --help");
        return ExitCode::from(2);
    }
    let logs = LogBuffer::new();
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr))
        .with(logs.layer())
        .init();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("orfd: cannot start the runtime: {error}");
            return ExitCode::FAILURE;
        }
    };
    let result = runtime.block_on(async {
        let loaded = bootstrap::load(&env)?;
        bootstrap::run(loaded, logs).await
    });
    match result {
        // A restart is the supervisor's to do: systemd and Docker start the process again after
        // a failure exit, so a restart exits with one.
        Ok(true) => ExitCode::from(75),
        Ok(false) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("orfd: {error}");
            ExitCode::FAILURE
        }
    }
}
