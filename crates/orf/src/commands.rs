// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

use std::io::Write;
use std::time::{Duration, Instant};

use orf_api::{SearchHit, SharedFile, TransferState, TransferUpdate};
use orf_core::store::ListKind;
use orf_core::{DownloadRequest, Engine, EngineEvent};
use tokio::sync::broadcast::error::RecvError;

use crate::Command;
use crate::exit::{Exit, Failure};
use crate::people;

pub async fn run(engine: &Engine, command: Command) -> Result<(), Failure> {
    match command {
        Command::Login { json } => login(engine, json).await,
        Command::Search {
            query,
            timeout,
            json,
        } => search(engine, &query, Duration::from_secs(timeout), json).await,
        Command::Get {
            user,
            path,
            dir,
            size,
            timeout,
            json,
        } => {
            let request = DownloadRequest {
                user,
                path,
                size,
                dir: dir.unwrap_or_else(|| engine.config().download_dir.clone()),
                timeout: timeout.map(Duration::from_secs),
            };
            get(engine, request, json).await
        }
        Command::Browse {
            user,
            timeout,
            json,
        } => browse(engine, &user, Duration::from_secs(timeout), json).await,
        Command::Serve { json } => serve(engine, json).await,
        Command::Share { .. } => crate::share::rescan(engine).await,
        Command::Buddy { .. }
        | Command::Ban(_)
        | Command::Unban { .. }
        | Command::Ignore(_)
        | Command::Unignore { .. }
        | Command::IpBlock { .. } => lists(engine, command).await,
        // Handled before the engine exists, in main.
        Command::Import { .. } | Command::Want { .. } => Ok(()),
    }
}

async fn login(engine: &Engine, json: bool) -> Result<(), Failure> {
    engine.connect().await?;
    let username = engine.config().username.as_deref().unwrap_or_default();
    if json {
        print_json(&serde_json::json!({ "event": "logged_in", "username": username }));
    } else {
        emit(&format!("logged in as {username}"));
    }
    Ok(())
}

async fn search(
    engine: &Engine,
    query: &str,
    timeout: Duration,
    json: bool,
) -> Result<(), Failure> {
    engine.connect().await?;
    let mut stream = engine.search(query, timeout)?;
    let mut hits = 0_usize;
    while let Some(response) = stream.next().await {
        for hit in response?.hits() {
            hits += 1;
            if json {
                print_json(&hit);
            } else {
                emit(&hit_line(&hit));
            }
        }
    }
    if hits == 0 {
        return Err(Failure::no_results(format!("nothing found for '{query}'")));
    }
    Ok(())
}

async fn get(engine: &Engine, request: DownloadRequest, json: bool) -> Result<(), Failure> {
    engine.connect().await?;
    let mut download = engine.download(request).await?;
    let mut progress = Progress::default();
    while let Some(update) = download.next_update().await {
        if json {
            print_json(&update);
        } else if let Some(line) = progress.line(&update) {
            eprintln!("{line}");
        }
        match update.state {
            TransferState::Completed { file } => {
                if !json {
                    emit(&file);
                }
                return Ok(());
            }
            TransferState::Failed { .. } | TransferState::Cancelled | TransferState::TimedOut => {
                // The same failure, as the engine words it, and its exit code.
                return download.wait().await.map(drop).map_err(Failure::from);
            }
            TransferState::Queued
            | TransferState::Running { .. }
            | TransferState::Paused { .. }
            | TransferState::Unknown => {}
        }
    }
    Err(Failure::from(orf_core::Error::Transfer(
        "the transfer ended without a result".into(),
    )))
}

async fn browse(engine: &Engine, user: &str, timeout: Duration, json: bool) -> Result<(), Failure> {
    engine.connect().await?;
    let listing = engine.browse(user, timeout).await?;
    let open = listing.files.iter().map(|file| (false, file));
    let locked = listing.locked_files.iter().map(|file| (true, file));
    for (locked, file) in open.chain(locked) {
        if json {
            print_json(&serde_json::json!({ "locked": locked, "file": file }));
        } else {
            emit(&file_line(locked, file));
        }
    }
    Ok(())
}

/// Shares and serves until the process is interrupted (see `main`). A session the server took
/// away for good, because another login used the name, ends it.
async fn serve(engine: &Engine, json: bool) -> Result<(), Failure> {
    let mut events = engine.subscribe();
    // Installed before the login: a SIGHUP during it must not take the default action.
    let mut hangup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())
        .map_err(|error| {
            Failure::new(Exit::Failure, format!("cannot listen for SIGHUP: {error}"))
        })?;
    engine.connect().await?;
    let username = engine.config().username.as_deref().unwrap_or_default();
    eprintln!("serving as {username}");
    // After a drop the engine says it is reconnecting right away, or it is not going to.
    let mut dropped: Option<(Instant, String)> = None;
    loop {
        let grace = async {
            match &dropped {
                Some((at, _)) => {
                    tokio::time::sleep_until((*at + Duration::from_secs(5)).into()).await
                }
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            _ = hangup.recv() => {
                engine.refresh_lists().await?;
                let report = engine.rescan_shares().await?;
                eprintln!(
                    "rescanned: {} added, {} updated, {} removed",
                    report.added, report.updated, report.removed
                );
            }
            () = grace => {
                let reason = dropped.take().map(|(_, reason)| reason).unwrap_or_default();
                return Err(Failure::new(Exit::SessionLost, format!("session lost: {reason}")));
            }
            event = events.recv() => match event {
                Ok(event) => {
                    match &event {
                        EngineEvent::Disconnected { reason } => {
                            dropped = Some((Instant::now(), reason.clone()));
                        }
                        EngineEvent::Reconnecting { .. } | EngineEvent::Connected { .. } => {
                            dropped = None;
                        }
                        _ => {}
                    }
                    print_event(&event, json);
                }
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return Ok(()),
            },
        }
    }
}

fn print_event(event: &EngineEvent, json: bool) {
    match event {
        EngineEvent::Upload(update) if json => print_json(update),
        EngineEvent::PrivateMessage { user, text, .. } if json => {
            print_json(
                &serde_json::json!({ "event": "private_message", "user": user, "text": text }),
            );
        }
        EngineEvent::Upload(update) => {
            use orf_api::UploadState::{Cancelled, Completed, Failed, Queued, Running};
            let what = match &update.state {
                Queued { place } => format!("queued at {place}"),
                Running { .. } => return,
                Completed => "done".to_owned(),
                Cancelled => "cancelled".to_owned(),
                Failed { reason } => format!("failed: {}", flat(reason)),
            };
            eprintln!(
                "upload to {}: {} {what}",
                flat(&update.user),
                flat(&update.path)
            );
        }
        EngineEvent::PrivateMessage { user, text, .. } => {
            eprintln!("message from {}: {}", flat(user), flat(text));
        }
        EngineEvent::Disconnected { reason } => eprintln!("disconnected: {}", flat(reason)),
        EngineEvent::Connected { username } => eprintln!("connected as {username}"),
        _ => {}
    }
}

/// State, size, bitrate (`-` if unknown), path.
fn file_line(locked: bool, file: &SharedFile) -> String {
    let bitrate = file
        .bitrate
        .map_or_else(|| "-".to_owned(), |kbps| kbps.to_string());
    format!(
        "{}\t{}\t{}\t{}",
        if locked { "locked" } else { "open" },
        file.size,
        bitrate,
        flat(&file.path)
    )
}

/// One line per hit: user, size, bitrate (`-` if unknown), path.
fn hit_line(hit: &SearchHit) -> String {
    let bitrate = hit
        .bitrate
        .map_or_else(|| "-".to_owned(), |kbps| kbps.to_string());
    format!(
        "{}\t{}\t{}\t{}",
        flat(&hit.user),
        hit.size,
        bitrate,
        flat(&hit.path)
    )
}

/// Peers choose these strings; a tab or newline in one would break the columns, and an escape
/// sequence would reach the terminal. Every control character becomes a space.
pub fn flat(text: &str) -> String {
    text.replace(char::is_control, " ")
}

pub fn print_json<T: serde::Serialize>(value: &T) {
    if let Ok(line) = serde_json::to_string(value) {
        emit(&line);
    }
}

/// Writes a line to stdout. A closed pipe (`orf search | head`) ends the output quietly instead
/// of panicking, as `println!` would.
pub fn emit(line: &str) {
    let _ = writeln!(std::io::stdout().lock(), "{line}");
}

/// Decides which updates deserve a progress line: every state change, and running ones once a
/// second.
#[derive(Default)]
struct Progress {
    last: Option<Instant>,
    queued: bool,
}

impl Progress {
    fn line(&mut self, update: &TransferUpdate) -> Option<String> {
        match &update.state {
            TransferState::Queued => {
                if std::mem::replace(&mut self.queued, true) {
                    return None;
                }
                Some(format!("queued behind {}'s uploads", update.user))
            }
            TransferState::Running {
                bytes,
                total,
                speed,
            } => {
                let now = Instant::now();
                if self
                    .last
                    .is_some_and(|last| now.duration_since(last) < Duration::from_secs(1))
                    && bytes < total
                {
                    return None;
                }
                self.last = Some(now);
                let percent = if *total == 0 {
                    100
                } else {
                    bytes.saturating_mul(100) / total
                };
                Some(format!(
                    "{percent:3}%  {bytes}/{total} bytes  {} KiB/s",
                    speed / 1024
                ))
            }
            TransferState::Paused { bytes, total } => {
                Some(format!("paused at {bytes}/{total} bytes"))
            }
            TransferState::Completed { .. } => Some(format!("done: {}", flat(&update.path))),
            TransferState::Failed { reason } => Some(format!(
                "failed: {}",
                reason
                    .as_deref()
                    .map_or_else(|| "no reason given".to_owned(), flat)
            )),
            TransferState::Cancelled => Some("cancelled".to_owned()),
            TransferState::TimedOut => Some("timed out".to_owned()),
            TransferState::Unknown => None,
        }
    }
}

/// The commands that edit the social lists: they need the database, not the server.
async fn lists(engine: &Engine, command: Command) -> Result<(), Failure> {
    let store = engine.store().await?;
    let lines = match command {
        Command::Buddy { action } => people::buddy(&store, action)?,
        Command::Ban(args) => people::user_list(&store, ListKind::BannedUsers, args)?,
        Command::Unban { user } => people::unlist(&store, ListKind::BannedUsers, &user)?,
        Command::Ignore(args) => people::user_list(&store, ListKind::IgnoredUsers, args)?,
        Command::Unignore { user } => people::unlist(&store, ListKind::IgnoredUsers, &user)?,
        Command::IpBlock { action } => people::ip_block(&store, action)?,
        _ => return Ok(()),
    };
    for line in lines {
        emit(&line);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(user: &str, path: &str, bitrate: Option<u32>) -> SearchHit {
        SearchHit {
            user: user.into(),
            path: path.into(),
            size: 42,
            bitrate,
            duration: None,
            sample_rate: None,
            bit_depth: None,
            free_slot: true,
            upload_speed: 0,
        }
    }

    #[test]
    fn a_hit_is_four_tab_separated_columns() {
        assert_eq!(
            hit_line(&hit("bob", "a\\b.mp3", Some(320))),
            "bob\t42\t320\ta\\b.mp3"
        );
        assert_eq!(
            hit_line(&hit("bob", "a\\b.flac", None)),
            "bob\t42\t-\ta\\b.flac"
        );
    }

    #[test]
    fn a_tab_in_a_peers_path_cannot_add_a_column() {
        let line = hit_line(&hit("bob", "a\tb\nc", None));
        assert_eq!(line.split('\t').count(), 4);
        assert!(!line.contains('\n'));
    }

    #[test]
    fn progress_lines_for_running_transfers_are_rate_limited_but_the_last_one_shows() {
        let update = |bytes| TransferUpdate {
            id: 1,
            user: "bob".into(),
            path: "p".into(),
            state: TransferState::Running {
                bytes,
                total: 100,
                speed: 2048,
            },
        };
        let mut progress = Progress::default();
        assert!(progress.line(&update(10)).is_some());
        assert!(progress.line(&update(20)).is_none());
        let last = progress.line(&update(100)).unwrap();
        assert!(last.contains("100%"), "{last}");
    }
}
