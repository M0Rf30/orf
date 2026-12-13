// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The automation routes, the settings that configure it, and the daemon as its host, driven
//! in-process with automation switched off and no Soulseek server.

#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::path::Path;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use orf_api::v1::CandidateFile;
use orf_automation::Host;
use orf_core::settings::{AutomationSettings, MpdTarget};
use orf_core::{Config, Engine};
use orf_server::automation::DaemonHost;
use orf_server::daemon::{Daemon, Paths};
use orf_server::logs::LogBuffer;
use orf_server::settings::{ApiKey, ServerSettings};
use serde_json::{Value, json};
use tower::ServiceExt;

const KEY: &str = "0123456789abcdefghij";

async fn daemon_with(dir: &Path, config: Config) -> Arc<Daemon> {
    let mut settings = ServerSettings::default();
    settings.auth.password = "secret".to_owned();
    settings.auth.api_keys.push(ApiKey {
        name: "admin".to_owned(),
        key: KEY.to_owned(),
        role: orf_api::v1::Role::Administrator,
        cidrs: vec!["0.0.0.0/0".parse().expect("a network")],
    });
    settings.finish();
    let paths = Paths {
        app_dir: dir.to_path_buf(),
        orf_toml: dir.join("orf.toml"),
        slskd_yml: None,
        log_dir: dir.join("logs"),
    };
    Daemon::start(Engine::new(config), settings, paths, LogBuffer::new())
        .await
        .expect("the daemon starts")
}

async fn daemon(dir: &Path) -> Arc<Daemon> {
    daemon_with(
        dir,
        Config {
            database: Some(dir.join("orf.db")),
            download_dir: dir.join("downloads"),
            ..Config::default()
        },
    )
    .await
}

async fn send(app: &Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = app.clone().oneshot(request).await.expect("a response");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("a body")
        .to_bytes();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, body)
}

async fn call(app: &Router, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(format!("/api/orf/v1{path}"))
        .header("x-api-key", KEY);
    let body = match body {
        Some(value) => {
            request = request.header(header::CONTENT_TYPE, "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    send(app, request.body(body).expect("a request")).await
}

/// Settings are changed with a login, not an API key.
async fn patch_settings_as_admin(app: &Router, patch: Value) -> (StatusCode, Value) {
    let login = Request::builder()
        .method("POST")
        .uri("/api/orf/v1/session/login")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({"username": "orf", "password": "secret"}).to_string(),
        ))
        .expect("a request");
    let (status, body) = send(app, login).await;
    assert_eq!(status, StatusCode::OK);
    let token = body["token"].as_str().expect("a token").to_owned();
    let request = Request::builder()
        .method("PATCH")
        .uri("/api/orf/v1/settings")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(patch.to_string()))
        .expect("a request");
    send(app, request).await
}

#[tokio::test]
async fn with_automation_off_the_routes_answer_with_nothing_to_show() {
    let dir = tempfile::tempdir().expect("a directory");
    let app = orf_server::server::app(&daemon(dir.path()).await);

    let (status, body) = call(&app, "GET", "/automation/status", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["enabled"], false);
    assert_eq!(body["active_jobs"], 0);

    for path in ["/automation/wants", "/automation/jobs"] {
        let (status, body) = call(&app, "GET", path, None).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert_eq!(body, json!([]), "{path}");
    }
    let (status, _) = call(&app, "GET", "/automation/jobs?limit=5", None).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn a_query_want_is_added_once_switched_and_removed() {
    let dir = tempfile::tempdir().expect("a directory");
    let app = orf_server::server::app(&daemon(dir.path()).await);

    let add = json!({"kind": "query", "target": "boards of canada music has the right"});
    let (status, want) = call(&app, "POST", "/automation/wants", Some(add.clone())).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(want["kind"], "query");
    assert_eq!(want["target"], "boards of canada music has the right");
    assert_eq!(want["enabled"], true);
    let id = want["id"].as_i64().expect("an id");

    // The same want again is the one that exists.
    let (status, again) = call(&app, "POST", "/automation/wants", Some(add)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again["id"], id);
    let (_, all) = call(&app, "GET", "/automation/wants", None).await;
    assert_eq!(all.as_array().map(Vec::len), Some(1));

    let (status, off) = call(
        &app,
        "PATCH",
        &format!("/automation/wants/{id}"),
        Some(json!({"enabled": false})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(off["enabled"], false);

    let (status, _) = call(&app, "DELETE", &format!("/automation/wants/{id}"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, all) = call(&app, "GET", "/automation/wants", None).await;
    assert_eq!(all, json!([]));

    // Once it is gone, it is gone for every call.
    let (status, _) = call(&app, "DELETE", &format!("/automation/wants/{id}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(
        &app,
        "PATCH",
        &format!("/automation/wants/{id}"),
        Some(json!({"enabled": true})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn wants_that_make_no_sense_are_refused() {
    let dir = tempfile::tempdir().expect("a directory");
    let app = orf_server::server::app(&daemon(dir.path()).await);
    for add in [
        json!({"kind": "release", "target": "not-an-mbid"}),
        json!({"kind": "artist", "target": "12345"}),
        json!({"kind": "query", "target": "   "}),
        json!({"kind": "listenbrainz", "target": "   "}),
    ] {
        let (status, body) = call(&app, "POST", "/automation/wants", Some(add.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{add}");
        assert!(body["error"].is_string(), "{add}");
    }
    // Last.fm cannot be asked without a key; the answer is the service's, not the client's fault.
    let (status, body) = call(
        &app,
        "POST",
        "/automation/wants",
        Some(json!({"kind": "lastfm", "target": "someone"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(
        body["error"]
            .as_str()
            .is_some_and(|e| e.contains("lastfm_api_key"))
    );
    let (_, all) = call(&app, "GET", "/automation/wants", None).await;
    assert_eq!(all, json!([]));
}

#[tokio::test]
async fn a_job_is_deleted_once_it_is_over_and_not_before() {
    let dir = tempfile::tempdir().expect("a directory");
    let daemon = daemon(dir.path()).await;
    let app = orf_server::server::app(&daemon);
    let (_, want) = call(
        &app,
        "POST",
        "/automation/wants",
        Some(json!({"kind": "query", "target": "some song"})),
    )
    .await;
    let want_id = want["id"].as_i64().expect("an id");
    let (older, latest) = daemon
        .db(move |store| {
            let mut ids = Vec::new();
            for at in [100, 200] {
                let id = store.insert_job(want_id, at)?;
                let mut job = store.job(id)?.expect("the job");
                job.stage = orf_api::v1::JobStage::Failed;
                store.save_job(&job)?;
                ids.push(id);
            }
            Ok((ids[0], ids[1]))
        })
        .await
        .expect("jobs");

    // The last try of a want that is still wanted stays, or it would start again at once.
    let (status, body) = call(&app, "DELETE", &format!("/automation/jobs/{latest}"), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, _) = call(&app, "DELETE", &format!("/automation/jobs/{older}"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = call(&app, "GET", &format!("/automation/jobs/{older}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(&app, "DELETE", &format!("/automation/jobs/{older}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn jobs_that_do_not_exist_are_not_found() {
    let dir = tempfile::tempdir().expect("a directory");
    let app = orf_server::server::app(&daemon(dir.path()).await);
    let (status, _) = call(&app, "GET", "/automation/jobs/42", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(&app, "DELETE", "/automation/jobs/42", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    for action in ["retry", "cancel", "skip"] {
        let (status, _) = call(&app, "POST", &format!("/automation/jobs/42/{action}"), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{action}");
    }
}

#[tokio::test]
async fn a_musicbrainz_search_needs_something_to_search_for() {
    let dir = tempfile::tempdir().expect("a directory");
    let app = orf_server::server::app(&daemon(dir.path()).await);
    for path in [
        "/automation/musicbrainz/releases",
        "/automation/musicbrainz/artists?q=%20",
    ] {
        let (status, _) = call(&app, "GET", path, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}");
    }
}

fn automation_with_secrets() -> AutomationSettings {
    AutomationSettings {
        acoustid_key: "acoustid-secret".to_owned(),
        lastfm_api_key: "lastfm-secret".to_owned(),
        mpd: vec![MpdTarget {
            address: "mpd.lan:6600".to_owned(),
            password: Some("mpd-secret".to_owned()),
            music_dir: None,
        }],
        ..AutomationSettings::default()
    }
}

#[tokio::test]
async fn automation_settings_are_shown_without_secrets_and_keep_them_when_sent_back() {
    let dir = tempfile::tempdir().expect("a directory");
    std::fs::write(
        dir.path().join("orf.toml"),
        "[automation]\nacoustid_key = \"acoustid-secret\"\nlastfm_api_key = \"lastfm-secret\"\n\n[[automation.mpd]]\naddress = \"mpd.lan:6600\"\npassword = \"mpd-secret\"\n",
    )
    .expect("a settings file");
    let app = orf_server::server::app(
        &daemon_with(
            dir.path(),
            Config {
                database: Some(dir.path().join("orf.db")),
                download_dir: dir.path().join("downloads"),
                automation: automation_with_secrets(),
                ..Config::default()
            },
        )
        .await,
    );

    let (status, shown) = call(&app, "GET", "/settings", None).await;
    assert_eq!(status, StatusCode::OK);
    let text = shown.to_string();
    assert!(
        !text.contains("acoustid-secret")
            && !text.contains("lastfm-secret")
            && !text.contains("mpd-secret")
    );
    assert_eq!(shown["automation"]["acoustid_key"], "*****");
    assert_eq!(shown["automation"]["lastfm_api_key"], "*****");
    assert_eq!(shown["automation"]["mpd"][0]["password"], "*****");
    assert_eq!(shown["automation"]["mpd"][0]["address"], "mpd.lan:6600");

    // A client sends the settings it was shown back with one value changed.
    let mut edited = shown["automation"].clone();
    edited["min_bitrate"] = json!(256);
    let (status, answer) = patch_settings_as_admin(&app, json!({"automation": edited})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(answer["restart_required"], true);

    let saved = std::fs::read_to_string(dir.path().join("orf.toml")).expect("the file");
    let saved: toml::Table = saved.parse().expect("toml");
    let automation = saved["automation"].as_table().expect("a table");
    assert_eq!(automation["min_bitrate"].as_integer(), Some(256));
    assert_eq!(automation["acoustid_key"].as_str(), Some("acoustid-secret"));
    assert_eq!(automation["lastfm_api_key"].as_str(), Some("lastfm-secret"));
    assert_eq!(
        automation["mpd"][0]["password"].as_str(),
        Some("mpd-secret")
    );

    // A change that is not valid is refused and leaves the file as it was.
    let (status, _) = patch_settings_as_admin(&app, json!({"automation": {"naming": "  "}})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

fn file(path: &str) -> CandidateFile {
    CandidateFile {
        path: path.to_owned(),
        size: 1000,
        bitrate: None,
        duration: None,
        sample_rate: None,
        bit_depth: None,
    }
}

#[tokio::test]
async fn the_host_queues_a_folder_into_the_directory_it_is_given() {
    let dir = tempfile::tempdir().expect("a directory");
    let daemon = daemon(dir.path()).await;
    let host = DaemonHost::new(Arc::downgrade(&daemon));
    assert!(!host.is_connected());

    let staging = dir.path().join("staging").join("job-1");
    let ids = host
        .download(
            "bob",
            &[
                file("Music\\Album\\02 b.flac"),
                file("Music\\Album\\01 a.flac"),
            ],
            &staging,
        )
        .await
        .expect("queued");
    assert_eq!(ids.len(), 2);
    let rows = daemon
        .db(move |store| Ok((store.transfer(ids[0])?, store.transfer(ids[1])?)))
        .await
        .expect("rows");
    let (first, second) = (rows.0.expect("a row"), rows.1.expect("a row"));
    // The ids follow the order of the files.
    assert_eq!(first.remote_path, "Music\\Album\\02 b.flac");
    assert_eq!(second.remote_path, "Music\\Album\\01 a.flac");
    // The folder is kept in the rows: the batch that chose it is gone after a restart, and a
    // download resumed then has to land in the staging folder all the same.
    assert_eq!(
        first.local_path.as_deref(),
        Some(staging.join("02 b.flac").to_str().expect("utf-8"))
    );
    assert_eq!(
        second.local_path.as_deref(),
        Some(staging.join("01 a.flac").to_str().expect("utf-8"))
    );
}

#[tokio::test]
async fn the_host_takes_back_a_folder_that_was_only_partly_queued() {
    let dir = tempfile::tempdir().expect("a directory");
    let daemon = daemon(dir.path()).await;
    let host = DaemonHost::new(Arc::downgrade(&daemon));

    let error = host
        .download(
            "bob",
            &[
                file("Music\\Album\\01 a.flac"),
                file("Music\\Album\\01 a.flac"),
            ],
            &dir.path().join("staging"),
        )
        .await
        .expect_err("the same file twice");
    assert!(error.contains("more than once"), "{error}");
    let rows = daemon
        .db(|store| store.transfers(orf_core::store::Direction::Download, None))
        .await
        .expect("rows");
    assert!(rows.is_empty(), "{rows:?}");
}

#[tokio::test]
async fn the_host_cannot_search_or_wish_while_the_engine_is_offline() {
    let dir = tempfile::tempdir().expect("a directory");
    let daemon = daemon(dir.path()).await;
    let host = DaemonHost::new(Arc::downgrade(&daemon));
    assert!(host.wishlist_search("aphex twin").await.is_err());
    assert!(
        host.search("aphex twin", std::time::Duration::from_secs(1))
            .await
            .is_err()
    );
    assert!(daemon.searches.all().is_empty());
}
