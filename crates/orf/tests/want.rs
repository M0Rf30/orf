// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The `orf want` commands, run as the binary against a database of their own and, for the
//! MusicBrainz ones, a MusicBrainz of their own.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Output};

use serde_json::Value;

const RELEASE: &str = include_str!("../../orf-automation/tests/fixtures/musicbrainz/release.json");
const RELEASE_SEARCH: &str =
    include_str!("../../orf-automation/tests/fixtures/musicbrainz/release-search.json");
const ARTIST: &str = include_str!("../../orf-automation/tests/fixtures/musicbrainz/artist.json");
const ARTIST_SEARCH: &str =
    include_str!("../../orf-automation/tests/fixtures/musicbrainz/artist-search.json");

const RELEASE_ID: &str = "6a09041b-0f79-3278-88d9-0552dd28d37f";
const ARTIST_ID: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";

fn orf(dir: &tempfile::TempDir, args: &[&str]) -> Output {
    let config = dir.path().join("orf.toml");
    if !config.exists() {
        std::fs::write(&config, "").unwrap();
    }
    Command::new(env!("CARGO_BIN_EXE_orf"))
        .env_clear()
        .env("ORF_DATABASE", dir.path().join("orf.db"))
        .arg("--config")
        .arg(&config)
        .args(args)
        .output()
        .unwrap()
}

fn stdout(output: &Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn code(dir: &tempfile::TempDir, args: &[&str]) -> Option<i32> {
    orf(dir, args).status.code()
}

/// A MusicBrainz that answers from a table of (request path fragment, body), and 404 otherwise;
/// the directory's settings point at it.
fn musicbrainz(dir: &tempfile::TempDir, routes: Vec<(&'static str, &'static str)>) {
    let port = serve(routes);
    std::fs::write(
        dir.path().join("orf.toml"),
        format!("[automation]\nmusicbrainz_url = \"http://127.0.0.1:{port}\"\n"),
    )
    .unwrap();
}

/// A web server on a free port that answers from a table of (request path fragment, body), and
/// 404 otherwise.
fn serve(routes: Vec<(&'static str, &'static str)>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut request = Vec::new();
            let mut chunk = [0u8; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => request.extend_from_slice(&chunk[..n]),
                }
            }
            let text = String::from_utf8_lossy(&request).into_owned();
            let target = text
                .lines()
                .next()
                .and_then(|line| line.split(' ').nth(1))
                .unwrap_or_default();
            let (status, body) = routes
                .iter()
                .find(|(fragment, _)| target.contains(fragment))
                .map_or(("404 Not Found", "{}"), |(_, body)| ("200 OK", *body));
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    port
}

fn json_lines(text: &str) -> Vec<Value> {
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn a_query_want_is_added_listed_disabled_and_removed_between_runs() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        stdout(&orf(
            &dir,
            &["want", "add", "--query", "  radiohead   ok computer "]
        )),
        "1\tquery\tenabled\tpending\tradiohead ok computer\t\t-\n"
    );
    // The same text again is the same want.
    assert_eq!(
        stdout(&orf(
            &dir,
            &["want", "add", "--query", "radiohead ok computer"]
        )),
        "1\tquery\tenabled\tpending\tradiohead ok computer\t\t-\n"
    );
    stdout(&orf(&dir, &["want", "add", "--query", "boards of canada"]));
    assert_eq!(
        stdout(&orf(&dir, &["want", "list"])),
        "1\tquery\tenabled\tpending\tradiohead ok computer\t\t-\n\
         2\tquery\tenabled\tpending\tboards of canada\t\t-\n"
    );

    assert_eq!(
        stdout(&orf(&dir, &["want", "disable", "1"])),
        "want 1 disabled\n"
    );
    let wants = json_lines(&stdout(&orf(&dir, &["want", "list", "--json"])));
    assert_eq!(wants.len(), 2);
    let first = &wants[0];
    assert_eq!(first["id"], 1);
    assert_eq!(first["kind"], "query");
    assert_eq!(first["target"], "radiohead ok computer");
    assert_eq!(first["title"], "radiohead ok computer");
    assert_eq!(first["enabled"], false);
    assert_eq!(first["fulfilled"], false);
    assert!(first["stage"].is_null());
    assert_eq!(wants[1]["enabled"], true);

    stdout(&orf(&dir, &["want", "enable", "1"]));
    assert!(stdout(&orf(&dir, &["want", "list"])).starts_with("1\tquery\tenabled\t"));
    assert_eq!(stdout(&orf(&dir, &["want", "rm", "1"])), "want 1 removed\n");
    assert_eq!(
        stdout(&orf(&dir, &["want", "list"])),
        "2\tquery\tenabled\tpending\tboards of canada\t\t-\n"
    );
}

#[test]
fn jobs_are_listed_with_their_stage_and_the_wants_show_the_latest() {
    let dir = tempfile::tempdir().unwrap();
    stdout(&orf(&dir, &["want", "add", "--query", "aphex twin"]));
    {
        let store = orf_core::Store::open(&dir.path().join("orf.db")).unwrap();
        store.insert_job(1, 100).unwrap();
        let mut job = store
            .job(store.insert_job(1, 200).unwrap())
            .unwrap()
            .unwrap();
        job.stage = orf_api::v1::JobStage::Failed;
        job.error = Some("no folder matched".to_owned());
        store.save_job(&job).unwrap();
    }
    assert_eq!(
        stdout(&orf(&dir, &["want", "list"])),
        "1\tquery\tenabled\tpending\taphex twin\t\tfailed\n"
    );
    assert_eq!(
        stdout(&orf(&dir, &["want", "jobs"])),
        "2\t1\tfailed\taphex twin\t\tno folder matched\t-\n\
         1\t1\tqueued\taphex twin\t\t-\t-\n"
    );
    let jobs = json_lines(&stdout(&orf(&dir, &["want", "jobs", "--json"])));
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[0]["stage"], "failed");
    assert_eq!(jobs[0]["error"], "no folder matched");
    assert_eq!(jobs[1]["stage"], "queued");
}

#[test]
fn a_finished_job_is_deleted_and_the_last_try_of_a_pending_want_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    stdout(&orf(&dir, &["want", "add", "--query", "aphex twin"]));
    {
        let store = orf_core::Store::open(&dir.path().join("orf.db")).unwrap();
        for at in [100, 200] {
            let mut job = store
                .job(store.insert_job(1, at).unwrap())
                .unwrap()
                .unwrap();
            job.stage = orf_api::v1::JobStage::Failed;
            store.save_job(&job).unwrap();
        }
        store.insert_job(1, 300).unwrap();
    }
    // Job 3 is active, so it stays; job 99 is no job.
    assert_eq!(code(&dir, &["want", "rm-job", "3"]), Some(2));
    assert_eq!(code(&dir, &["want", "rm-job", "99"]), Some(2));
    assert_eq!(
        stdout(&orf(&dir, &["want", "rm-job", "1"])),
        "job 1 removed\n"
    );
    let jobs = stdout(&orf(&dir, &["want", "jobs"]));
    assert_eq!(jobs.lines().count(), 2, "{jobs}");
}

#[test]
fn a_listenbrainz_user_is_followed_once_the_service_knows_them() {
    let dir = tempfile::tempdir().unwrap();
    let port = serve(vec![(
        "/1/feedback/user/alice/",
        r#"{"feedback":[{"score":1,"track_metadata":{"artist_name":"Aphex Twin","track_name":"Xtal"}}]}"#,
    )]);
    std::fs::write(
        dir.path().join("orf.toml"),
        format!(
            "[automation]\nlistenbrainz_url = \"http://127.0.0.1:{port}\"\nlastfm_url = \"http://127.0.0.1:{port}\"\n"
        ),
    )
    .unwrap();
    assert_eq!(
        stdout(&orf(&dir, &["want", "add", "--listenbrainz", " alice "])),
        "1\tlistenbrainz\tenabled\tpending\talice\tListenBrainz\t-\n"
    );
    // The same user is the same want.
    stdout(&orf(&dir, &["want", "add", "--listenbrainz", "alice"]));
    assert_eq!(stdout(&orf(&dir, &["want", "list"])).lines().count(), 1);
    // A user the service does not know is refused; so is Last.fm without a key, and nothing is added.
    assert_eq!(
        code(&dir, &["want", "add", "--listenbrainz", "bob"]),
        Some(1)
    );
    assert_eq!(code(&dir, &["want", "add", "--lastfm", "alice"]), Some(1));
    assert_eq!(
        code(&dir, &["want", "add", "--listenbrainz", "  "]),
        Some(2)
    );
    assert_eq!(stdout(&orf(&dir, &["want", "list"])).lines().count(), 1);
}

#[test]
fn a_bad_target_or_an_unknown_want_exits_with_the_usage_code() {
    let dir = tempfile::tempdir().unwrap();
    for args in [
        &["want", "add", "--release", "not-an-mbid"][..],
        &[
            "want",
            "add",
            "--artist",
            "https://example.com/artist/a74b1b7f-71a5-4011-9441-d0b5e4122711",
        ],
        &["want", "add", "--query", "  "],
        // Exactly one of the three.
        &["want", "add"],
        &["want", "add", "--query", "a", "--release", RELEASE_ID],
        &["want", "rm", "42"],
        &["want", "enable", "42"],
        &["want", "disable", "42"],
    ] {
        assert_eq!(code(&dir, args), Some(2), "{args:?}");
    }
    assert_eq!(stdout(&orf(&dir, &["want", "list"])), "");
}

#[test]
fn a_release_and_an_artist_are_filled_in_from_musicbrainz() {
    let dir = tempfile::tempdir().unwrap();
    musicbrainz(
        &dir,
        vec![("/ws/2/release/", RELEASE), ("/ws/2/artist/", ARTIST)],
    );
    assert_eq!(
        stdout(&orf(
            &dir,
            &[
                "want",
                "add",
                "--release",
                &format!(
                    "https://musicbrainz.org/release/{}",
                    RELEASE_ID.to_uppercase()
                ),
            ]
        )),
        "1\trelease\tenabled\tpending\tOK Computer\tRadiohead\t-\n"
    );
    let artist = json_lines(&stdout(&orf(
        &dir,
        &["want", "add", "--artist", ARTIST_ID, "--json"],
    )));
    assert_eq!(artist[0]["kind"], "artist");
    assert_eq!(artist[0]["target"], ARTIST_ID);
    assert_eq!(artist[0]["title"], "Radiohead");
    let wants = json_lines(&stdout(&orf(&dir, &["want", "list", "--json"])));
    assert_eq!(wants[0]["target"], RELEASE_ID);
    assert_eq!(wants[0]["date"], "1997-07-01");
}

#[test]
fn a_release_musicbrainz_does_not_know_exits_with_the_not_found_code() {
    let dir = tempfile::tempdir().unwrap();
    musicbrainz(&dir, Vec::new());
    assert_eq!(
        code(&dir, &["want", "add", "--release", RELEASE_ID]),
        Some(4)
    );
    assert_eq!(code(&dir, &["want", "add", "--artist", ARTIST_ID]), Some(4));
    assert_eq!(stdout(&orf(&dir, &["want", "list"])), "");
}

#[test]
fn musicbrainz_searches_print_their_hits() {
    let dir = tempfile::tempdir().unwrap();
    musicbrainz(
        &dir,
        vec![
            ("/ws/2/release", RELEASE_SEARCH),
            ("/ws/2/artist", ARTIST_SEARCH),
        ],
    );
    let releases = stdout(&orf(&dir, &["want", "search-release", "ok computer"]));
    let first: Vec<&str> = releases.lines().next().unwrap().split('\t').collect();
    assert_eq!(first.len(), 5, "{releases}");
    assert_eq!(first[..3], [RELEASE_ID, "OK Computer", "Radiohead"]);
    assert_eq!(first[4], "12");
    let artists = json_lines(&stdout(&orf(
        &dir,
        &["want", "search-artist", "radiohead", "--json"],
    )));
    assert_eq!(artists[0]["mbid"], ARTIST_ID);
    assert_eq!(artists[0]["title"], "Radiohead");
}
