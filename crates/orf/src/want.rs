// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! `orf want`: the automation wants and jobs, read and edited in the database without logging in.
//! A running desktop app or `orfd` picks a change up at its next scheduler tick.

use std::path::PathBuf;

use clap::{Args, Subcommand};
use orf_api::v1::{JobInfo, JobStage, MusicBrainzHit, WantInfo, WantKind};
use orf_automation::convert::{job_info, progress, want_info};
use orf_automation::loved::{self, Service};
use orf_automation::musicbrainz;
use orf_core::settings::AutomationSettings;
use orf_core::store::{NewWant, Store, StoreError, WantRecord, now};
use orf_core::{Config, Error};
use serde::Serialize;

use crate::commands::{emit, flat, print_json};
use crate::exit::{Exit, Failure};

#[derive(Debug, Subcommand)]
pub enum Want {
    /// Want a release, follow an artist, follow a ListenBrainz or Last.fm user's loved tracks or
    /// search for some text. A release or artist is looked up on MusicBrainz for its title,
    /// artist and date, a user on the service they are on; one that is already wanted is printed
    /// as it is. Prints the want like `list` does.
    Add {
        #[command(flatten)]
        what: What,
        /// Print a JSON object instead of text.
        #[arg(long)]
        json: bool,
    },
    /// List the wants: id, kind, enabled or disabled, fulfilled or pending, title, artist and the
    /// stage of the latest job (`-` for none), tab separated.
    List {
        /// Print one JSON object per want.
        #[arg(long)]
        json: bool,
    },
    /// Remove a want with its jobs. A job that is running in the desktop app or `orfd` is not
    /// stopped; cancel it there first.
    Rm { id: i64 },
    /// Delete a finished job from the history. A job that is still running, or the last try of a
    /// want that is still pending and enabled, stays: cancel it, or disable the want, first.
    RmJob { id: i64 },
    /// Let automation work on a want again.
    Enable { id: i64 },
    /// Keep automation from starting jobs for a want. A job that is running in the desktop app or
    /// `orfd` carries on; cancel it there.
    Disable { id: i64 },
    /// List the 50 most recent jobs, newest first: id, want id, stage, title, artist, error and
    /// the library folder it was imported to (`-` for none), tab separated.
    Jobs {
        /// Print one JSON object per job.
        #[arg(long)]
        json: bool,
    },
    /// Search MusicBrainz for a release to want: MBID, title, artist, date and track count, tab
    /// separated.
    SearchRelease {
        text: String,
        /// Print one JSON object per hit.
        #[arg(long)]
        json: bool,
    },
    /// Search MusicBrainz for an artist to follow: MBID, name, disambiguation and date, tab
    /// separated.
    SearchArtist {
        text: String,
        /// Print one JSON object per hit.
        #[arg(long)]
        json: bool,
    },
}

/// What to want: exactly one of these.
#[derive(Debug, Args)]
#[group(required = true, multiple = false)]
pub struct What {
    /// A MusicBrainz release, as an MBID or a musicbrainz.org URL.
    #[arg(long, value_name = "MBID|URL")]
    release: Option<String>,
    /// A MusicBrainz artist to follow, as an MBID or a musicbrainz.org URL: each of their new
    /// releases becomes a release want.
    #[arg(long, value_name = "MBID|URL")]
    artist: Option<String>,
    /// A ListenBrainz user to follow: each track they love becomes a query want.
    #[arg(long, value_name = "USER")]
    listenbrainz: Option<String>,
    /// A Last.fm user to follow: each track they love becomes a query want. Needs
    /// `lastfm_api_key` in `[automation]`.
    #[arg(long, value_name = "USER")]
    lastfm: Option<String>,
    /// Free text, searched as it is.
    #[arg(long, value_name = "TEXT")]
    query: Option<String>,
}

/// A want as `--json` shows it: the API's, with what the text columns say.
#[derive(Serialize)]
struct WantRow {
    #[serde(flatten)]
    want: WantInfo,
    fulfilled: bool,
    /// The stage of the latest job.
    stage: Option<JobStage>,
}

pub fn run(settings: Option<PathBuf>, action: Want) -> Result<(), Failure> {
    let config = match &settings {
        Some(path) => Config::load_from(path),
        None => Config::load(),
    }
    .map_err(Error::from)?;
    let path = config.database_path().ok_or_else(|| {
        Failure::new(
            Exit::Usage,
            "no database location; set database in orf.toml",
        )
    })?;
    let store = Store::open(&path).map_err(store_failure)?;
    musicbrainz::configure(&config.automation);
    match action {
        Want::Add { what, json } => add(&store, &config.automation, what, json),
        Want::List { json } => list(&store, json),
        Want::Rm { id } => {
            let removed = store.remove_want(id).map_err(store_failure)?;
            changed(removed, id, "removed")
        }
        Want::RmJob { id } => {
            orf_automation::delete_job(&store, id).map_err(|error| match error {
                orf_automation::Error::NotFound(message)
                | orf_automation::Error::Invalid(message) => Failure::new(Exit::Usage, message),
                error => Failure::new(Exit::Failure, error.to_string()),
            })?;
            emit(&format!("job {id} removed"));
            Ok(())
        }
        Want::Enable { id } => {
            let changed_row = store.set_want_enabled(id, true).map_err(store_failure)?;
            changed(changed_row, id, "enabled")
        }
        Want::Disable { id } => {
            let changed_row = store.set_want_enabled(id, false).map_err(store_failure)?;
            changed(changed_row, id, "disabled")
        }
        Want::Jobs { json } => jobs(&store, json),
        Want::SearchRelease { text, json } => hits(
            musicbrainz::search_releases(&text),
            &text,
            json,
            release_hit,
        ),
        Want::SearchArtist { text, json } => {
            hits(musicbrainz::search_artists(&text), &text, json, artist_hit)
        }
    }
}

fn store_failure(error: StoreError) -> Failure {
    Failure::from(Error::from(error))
}

/// A MusicBrainz that did not answer, or said 404.
fn musicbrainz_failure(message: &str) -> Failure {
    if message.contains("404") {
        Failure::no_results(format!("MusicBrainz does not know it: {message}"))
    } else {
        Failure::new(Exit::Failure, format!("MusicBrainz: {message}"))
    }
}

fn changed(changed: bool, id: i64, done: &str) -> Result<(), Failure> {
    if !changed {
        return Err(Failure::new(Exit::Usage, format!("no want {id}")));
    }
    emit(&format!("want {id} {done}"));
    Ok(())
}

/// Asks the service whether it knows `user` (and `settings` hold what it needs), so that a feed
/// is not followed for nothing.
fn check_user(settings: &AutomationSettings, kind: WantKind, user: &str) -> Result<(), Failure> {
    let service = if kind == WantKind::ListenBrainz {
        Service::ListenBrainz(&settings.listenbrainz_url)
    } else {
        Service::LastFm {
            url: &settings.lastfm_url,
            key: &settings.lastfm_api_key,
        }
    };
    // This runs on a thread that may block, so the runtime that started it can be waited on.
    tokio::runtime::Handle::current()
        .block_on(loved::fetch(service, user, 1))
        .map(drop)
        .map_err(|message| Failure::new(Exit::Failure, message))
}

fn add(
    store: &Store,
    settings: &AutomationSettings,
    what: What,
    json: bool,
) -> Result<(), Failure> {
    let (kind, input) = match what {
        What {
            release: Some(input),
            ..
        } => (WantKind::Release, input),
        What {
            artist: Some(input),
            ..
        } => (WantKind::Artist, input),
        What {
            listenbrainz: Some(input),
            ..
        } => (WantKind::ListenBrainz, input),
        What {
            lastfm: Some(input),
            ..
        } => (WantKind::LastFm, input),
        What {
            query: Some(input), ..
        } => (WantKind::Query, input),
        _ => return Err(Failure::new(Exit::Usage, "say what to want")),
    };
    let target = match kind {
        WantKind::Query => {
            let text = input.split_whitespace().collect::<Vec<_>>().join(" ");
            if text.is_empty() {
                return Err(Failure::new(Exit::Usage, "a query want needs some text"));
            }
            text
        }
        WantKind::ListenBrainz | WantKind::LastFm => {
            let user = input.trim();
            if user.is_empty() {
                return Err(Failure::new(Exit::Usage, "a feed needs a user name"));
            }
            user.to_owned()
        }
        WantKind::Release | WantKind::Artist => {
            musicbrainz::parse_mbid(&input).ok_or_else(|| {
                Failure::new(
                    Exit::Usage,
                    format!(
                        "'{}' is not a MusicBrainz {} id or URL",
                        input.trim(),
                        kind.as_str()
                    ),
                )
            })?
        }
    };
    let want = match store.want_by_target(kind, &target).map_err(store_failure)? {
        Some(existing) => existing,
        None => {
            let (title, artist, date) = match kind {
                WantKind::Query => (target.clone(), String::new(), String::new()),
                WantKind::Release => {
                    let (_, expected) =
                        musicbrainz::release(&target).map_err(|e| musicbrainz_failure(&e))?;
                    (expected.album, expected.artist, expected.date)
                }
                WantKind::Artist => {
                    let name =
                        musicbrainz::artist_name(&target).map_err(|e| musicbrainz_failure(&e))?;
                    (name.clone(), name, String::new())
                }
                WantKind::ListenBrainz | WantKind::LastFm => {
                    check_user(settings, kind, &target)?;
                    let service = if kind == WantKind::ListenBrainz {
                        "ListenBrainz"
                    } else {
                        "Last.fm"
                    };
                    (target.clone(), service.to_owned(), String::new())
                }
            };
            let new = NewWant {
                kind,
                target: target.clone(),
                title,
                artist,
                date,
                parent_id: None,
                added_at: now(),
            };
            // A want added since the check above is the one to show.
            let id = store.add_want(&new).map_err(store_failure)?;
            let want = match id {
                Some(id) => store.want(id),
                None => store.want_by_target(kind, &target),
            }
            .map_err(store_failure)?;
            want.ok_or_else(|| Failure::new(Exit::Failure, "the new want is gone"))?
        }
    };
    show(store, &want, json)
}

fn list(store: &Store, json: bool) -> Result<(), Failure> {
    for want in store.wants().map_err(store_failure)? {
        show(store, &want, json)?;
    }
    Ok(())
}

fn show(store: &Store, want: &WantRecord, json: bool) -> Result<(), Failure> {
    let stage = store
        .jobs_of_want(want.id)
        .map_err(store_failure)?
        .first()
        .map(|job| job.stage);
    let fulfilled = want.fulfilled_at.is_some();
    if json {
        print_json(&WantRow {
            want: want_info(want),
            fulfilled,
            stage,
        });
    } else {
        emit(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}",
            want.id,
            want.kind.as_str(),
            if want.enabled { "enabled" } else { "disabled" },
            if fulfilled { "fulfilled" } else { "pending" },
            flat(&want.title),
            flat(&want.artist),
            stage.map_or("-", JobStage::as_str),
        ));
    }
    Ok(())
}

fn jobs(store: &Store, json: bool) -> Result<(), Failure> {
    for job in store.jobs(50).map_err(store_failure)? {
        let (bytes, total) = progress(store, &job).map_err(store_failure)?;
        let info = job_info(&job, bytes, total);
        if json {
            print_json(&info);
        } else {
            emit(&job_line(&info));
        }
    }
    Ok(())
}

fn job_line(job: &JobInfo) -> String {
    format!(
        "{}\t{}\t{}\t{}\t{}\t{}\t{}",
        job.id,
        job.want_id,
        job.stage.as_str(),
        flat(&job.title),
        flat(&job.artist),
        job.error.as_deref().map_or_else(|| "-".to_owned(), flat),
        job.library_dir
            .as_deref()
            .map_or_else(|| "-".to_owned(), flat),
    )
}

fn hits(
    found: Result<Vec<MusicBrainzHit>, String>,
    text: &str,
    json: bool,
    line: fn(&MusicBrainzHit) -> String,
) -> Result<(), Failure> {
    let found = found.map_err(|e| Failure::new(Exit::Failure, format!("MusicBrainz: {e}")))?;
    if found.is_empty() {
        return Err(Failure::no_results(format!(
            "MusicBrainz found nothing for '{text}'"
        )));
    }
    for hit in &found {
        if json {
            print_json(hit);
        } else {
            emit(&line(hit));
        }
    }
    Ok(())
}

fn release_hit(hit: &MusicBrainzHit) -> String {
    format!(
        "{}\t{}\t{}\t{}\t{}",
        hit.mbid,
        flat(&hit.title),
        flat(&hit.artist),
        flat(&hit.date),
        hit.tracks
    )
}

fn artist_hit(hit: &MusicBrainzHit) -> String {
    format!(
        "{}\t{}\t{}\t{}",
        hit.mbid,
        flat(&hit.title),
        flat(&hit.artist),
        flat(&hit.date)
    )
}
