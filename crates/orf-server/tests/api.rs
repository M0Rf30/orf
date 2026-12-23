// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The daemon's HTTP surface, driven in-process without a Soulseek server.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use orf_core::{Config, Engine};
use orf_server::daemon::{Daemon, Paths};
use orf_server::logs::LogBuffer;
use orf_server::settings::{ApiKey, ServerSettings};
use serde_json::{Value, json};
use tower::ServiceExt;

const KEY: &str = "0123456789abcdefghij";
const WRITER: &str = "9876543210zyxwvutsrq";
const PAGES: &str = "https://m0rf30.github.io";

async fn daemon(dir: &std::path::Path) -> Arc<Daemon> {
    daemon_at(dir, "").await
}

/// A daemon behind `url_base` (empty for none).
async fn daemon_at(dir: &std::path::Path, url_base: &str) -> Arc<Daemon> {
    let config = Config {
        database: Some(dir.join("orf.db")),
        download_dir: dir.join("downloads"),
        ..Config::default()
    };
    let mut settings = ServerSettings::default();
    settings.auth.password = "secret".to_owned();
    settings.cors_allowed_origins = vec![PAGES.to_owned()];
    settings.url_base = url_base.to_owned();
    settings.auth.api_keys.push(ApiKey {
        name: "admin".to_owned(),
        key: KEY.to_owned(),
        role: orf_api::v1::Role::Administrator,
        cidrs: vec![
            "0.0.0.0/0".parse().expect("a network"),
            "::/0".parse().expect("a network"),
        ],
    });
    settings.auth.api_keys.push(ApiKey {
        name: "writer".to_owned(),
        key: WRITER.to_owned(),
        role: orf_api::v1::Role::ReadWrite,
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

async fn call(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, String) {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("x-api-key", KEY);
    let body = match body {
        Some(value) => {
            request = request.header(header::CONTENT_TYPE, "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let response = app
        .clone()
        .oneshot(request.body(body).expect("a request"))
        .await
        .expect("a response");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("a body")
        .to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

#[tokio::test]
async fn every_native_route_is_in_the_spec_and_back() {
    let spec: openapiv3::OpenAPI =
        yaml_serde::from_str(orf_server::native::OPENAPI).expect("the spec parses");
    let mut documented = BTreeSet::new();
    for (path, item) in &spec.paths.paths {
        let openapiv3::ReferenceOr::Item(item) = item else {
            panic!("{path} is a reference");
        };
        for (method, _) in item.iter() {
            documented.insert((method.to_owned(), path.clone()));
        }
    }
    let served: BTreeSet<(String, String)> = orf_server::native::route_table()
        .into_iter()
        .map(|(method, path)| (method.to_owned(), path.to_owned()))
        .collect();
    assert_eq!(served, documented);
}

/// The spec's operation for `method` at `path`.
fn operation<'a>(
    spec: &'a openapiv3::OpenAPI,
    method: &str,
    path: &str,
) -> &'a openapiv3::Operation {
    let Some(openapiv3::ReferenceOr::Item(item)) = spec.paths.paths.get(path) else {
        panic!("{path} is not in the spec");
    };
    item.iter()
        .find(|(name, _)| *name == method)
        .map(|(_, operation)| operation)
        .unwrap_or_else(|| panic!("{method} {path} is not in the spec"))
}

fn query_names(operation: &openapiv3::Operation) -> BTreeSet<String> {
    operation
        .parameters
        .iter()
        .filter_map(|parameter| match parameter {
            openapiv3::ReferenceOr::Item(openapiv3::Parameter::Query {
                parameter_data, ..
            }) => Some(parameter_data.name.clone()),
            _ => None,
        })
        .collect()
}

/// What the routes answer is what the spec promises: the status code is a documented one, and
/// every query parameter the request carries is declared.
#[tokio::test]
async fn answers_match_the_documented_status_codes_and_queries() {
    let spec: openapiv3::OpenAPI =
        yaml_serde::from_str(orf_server::native::OPENAPI).expect("the spec parses");
    let dir = tempfile::tempdir().expect("a directory");
    let daemon = daemon(dir.path()).await;
    let app = orf_server::server::app(&daemon);
    let calls: [(&str, &str, &str, Option<Value>); 8] = [
        ("get", "/session", "/session", None),
        ("post", "/session/disconnect", "/session/disconnect", None),
        ("post", "/shares/rescan", "/shares/rescan", None),
        ("get", "/events", "/events?after=0&limit=5", None),
        ("get", "/transfers/downloads", "/transfers/downloads", None),
        (
            "delete",
            "/transfers/{id}",
            "/transfers/9999?remove=true",
            None,
        ),
        (
            "post",
            "/transfers/downloads",
            "/transfers/downloads",
            Some(json!({"user": "peer", "files": []})),
        ),
        ("get", "/transfers/{id}", "/transfers/9999", None),
    ];
    for (method, template, uri, body) in calls {
        let operation = operation(&spec, method, template);
        let (status, _) = call(
            &app,
            &method.to_uppercase(),
            &format!("/api/orf/v1{uri}"),
            body,
        )
        .await;
        let documented = operation
            .responses
            .responses
            .contains_key(&openapiv3::StatusCode::Code(status.as_u16()));
        // A failure is covered by `default`; a success has to be listed.
        assert!(
            documented || (!status.is_success() && operation.responses.default.is_some()),
            "{method} {template} answered {status}, which the spec does not list"
        );
        if status.is_success() {
            assert!(documented, "{method} {template} answered {status}");
        }
        let declared = query_names(operation);
        if let Some((_, query)) = uri.split_once('?') {
            for pair in query.split('&') {
                let name = pair.split('=').next().unwrap_or_default();
                assert!(
                    declared.contains(name),
                    "{method} {template} takes ?{name}, which the spec does not declare"
                );
            }
        }
    }
}

#[tokio::test]
async fn framework_errors_are_json_like_the_rest() {
    let dir = tempfile::tempdir().expect("a directory");
    let daemon = daemon(dir.path()).await;
    let app = orf_server::server::app(&daemon);
    let cases = [
        (
            "POST",
            "/api/orf/v1/transfers/downloads",
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            "GET",
            "/api/orf/v1/transfers/not-a-number",
            StatusCode::BAD_REQUEST,
        ),
        ("PUT", "/api/orf/v1/session", StatusCode::METHOD_NOT_ALLOWED),
        ("GET", "/api/orf/v1/nowhere", StatusCode::NOT_FOUND),
    ];
    for (method, uri, expected) in cases {
        // A body that is not JSON for the first; none is needed for the others.
        let body = (method == "POST").then(|| Value::String("x".to_owned()));
        let (status, text) = call(&app, method, uri, body).await;
        assert!(
            status == expected || status == StatusCode::BAD_REQUEST,
            "{method} {uri}: {status}"
        );
        let parsed: Value = serde_json::from_str(&text)
            .unwrap_or_else(|_| panic!("{method} {uri} answered {text:?}, not JSON"));
        assert!(parsed["error"].is_string(), "{method} {uri}: {text}");
    }
}

#[tokio::test]
async fn the_routers_build_and_answer() {
    let dir = tempfile::tempdir().expect("a directory");
    let daemon = daemon(dir.path()).await;
    let app = orf_server::server::app(&daemon);

    let (status, body) = call(&app, "GET", "/api/v0/application/version", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, format!("\"{}\"", orf_server::SLSKD_VERSION));

    // Both methods of one path are served: the merged routes must not shadow each other.
    let (status, _) = call(&app, "GET", "/api/v0/searches", None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(
        &app,
        "POST",
        "/api/v0/searches",
        Some(json!({"searchText": " "})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, body) = call(&app, "GET", "/api/orf/v1/session", None).await;
    assert_eq!(status, StatusCode::OK);
    let session: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(session["connected"], json!(false));

    let (status, body) = call(&app, "GET", "/api/orf/v1/openapi.yaml", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.starts_with("openapi: 3"));
}

#[tokio::test]
async fn a_request_without_credentials_is_refused() {
    let dir = tempfile::tempdir().expect("a directory");
    let app = orf_server::server::app(&daemon(dir.path()).await);
    for uri in ["/api/v0/application", "/api/orf/v1/session"] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .body(Body::empty())
                    .expect("a request"),
            )
            .await
            .expect("a response");
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{uri}");
    }
}

#[tokio::test]
async fn a_download_enqueued_while_offline_is_refused_not_lost() {
    let dir = tempfile::tempdir().expect("a directory");
    let app = orf_server::server::app(&daemon(dir.path()).await);
    let (status, _) = call(
        &app,
        "POST",
        "/api/v0/transfers/downloads/bob",
        Some(json!([{"filename": "a\\..\\b.mp3", "size": 1}])),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(
        &app,
        "POST",
        "/api/v0/transfers/downloads/bob",
        Some(json!([])),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// What the transfer endpoints refuse and what they leave alone, on rows the store holds.
#[tokio::test]
async fn transfers_are_paused_resumed_cleared_and_batched_by_state() {
    use orf_core::store::{Direction, NewTransfer, TransferStates as S};
    let dir = tempfile::tempdir().expect("a directory");
    let daemon = daemon(dir.path()).await;
    let app = orf_server::server::app(&daemon);
    let add = |direction, state: S, path: &'static str| {
        let daemon = daemon.clone();
        async move {
            let mut new = NewTransfer::new(direction, "bob", path, 100);
            new.state = state;
            daemon
                .db(move |store| store.insert_transfer(&new))
                .await
                .expect("a row")
        }
    };
    let done = add(
        Direction::Download,
        S::COMPLETED | S::SUCCEEDED,
        "m\\done.mp3",
    )
    .await;
    let failed = add(
        Direction::Download,
        S::COMPLETED | S::ERRORED,
        "m\\failed.mp3",
    )
    .await;
    let paused = add(
        Direction::Download,
        S::QUEUED | S::LOCALLY | S::PAUSED,
        "m\\paused.mp3",
    )
    .await;
    let upload = add(Direction::Upload, S::QUEUED | S::LOCALLY, "m\\up.mp3").await;
    let base = "/api/orf/v1/transfers";

    let (status, body) = call(&app, "GET", &format!("{base}/{paused}"), None).await;
    assert_eq!(status, StatusCode::OK);
    let info: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(info["state"], json!("paused"), "{body}");

    // Pausing is for downloads that are not over; resuming for paused ones.
    let (status, _) = call(&app, "POST", &format!("{base}/{done}/pause"), None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = call(&app, "POST", &format!("{base}/{upload}/pause"), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(&app, "POST", &format!("{base}/{failed}/resume"), None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = call(&app, "POST", "/api/orf/v1/transfers/9999/pause", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A batch reports what it did and what it could not.
    let (status, body) = call(
        &app,
        "POST",
        &format!("{base}/batch"),
        Some(json!({"action": "pause", "ids": [paused, done, 9999]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let result: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(result["done"], json!(1), "{body}");
    assert_eq!(result["failed"].as_array().map(Vec::len), Some(2), "{body}");
    let (status, _) = call(
        &app,
        "POST",
        &format!("{base}/batch"),
        Some(json!({"action": "remove", "ids": []})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Clearing takes the failed or the successful ones, not both.
    let (status, _) = call(&app, "DELETE", &format!("{base}/downloads/failed"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, body) = call(&app, "GET", &format!("{base}/downloads"), None).await;
    let rows: Vec<Value> = serde_json::from_str(&body).expect("json");
    let ids: Vec<i64> = rows.iter().filter_map(|row| row["id"].as_i64()).collect();
    assert_eq!(ids.len(), 2);
    assert!(ids.contains(&done) && ids.contains(&paused) && !ids.contains(&failed));
    let (status, _) = call(&app, "DELETE", &format!("{base}/downloads/succeeded"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, body) = call(&app, "GET", &format!("{base}/downloads"), None).await;
    let rows: Vec<Value> = serde_json::from_str(&body).expect("json");
    assert_eq!(rows.len(), 1);

    // A paused download that is removed is gone.
    let (status, _) = call(
        &app,
        "DELETE",
        &format!("{base}/{paused}?remove=true"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = call(&app, "GET", &format!("{base}/{paused}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // The upload queue is held for all of it, and says so.
    let (_, body) = call(&app, "GET", &format!("{base}/uploads/queue"), None).await;
    assert_eq!(body, r#"{"paused":false}"#);
    let (status, body) = call(&app, "POST", &format!("{base}/uploads/queue/pause"), None).await;
    assert_eq!(
        (status, body.as_str()),
        (StatusCode::OK, r#"{"paused":true}"#)
    );
    let (_, body) = call(&app, "GET", &format!("{base}/uploads/queue"), None).await;
    assert_eq!(body, r#"{"paused":true}"#);
    let (_, body) = call(&app, "POST", &format!("{base}/uploads/queue/resume"), None).await;
    assert_eq!(body, r#"{"paused":false}"#);
    // The routes with a name for a segment still reach the ones with an id.
    let (status, _) = call(&app, "POST", &format!("{base}/{failed}/retry"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// slskd's clients (slskd-api) send Python booleans, `False`, in the query.
#[tokio::test]
async fn query_booleans_are_read_in_any_case() {
    let dir = tempfile::tempdir().expect("a directory");
    let daemon = daemon(dir.path()).await;
    let app = orf_server::server::app(&daemon);
    let unknown = "51c9b072-f32b-11f1-bc9b-629bb06adcee";
    for value in ["False", "false", "True", "1"] {
        let uri = format!("/api/v0/searches/{unknown}?includeResponses={value}");
        let (status, _) = call(&app, "GET", &uri, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "includeResponses={value}");
    }
    let (status, _) = call(
        &app,
        "GET",
        &format!("/api/v0/searches/{unknown}?includeResponses=maybe"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// One request with exactly these headers: the UI and CORS take no credentials.
async fn raw(
    app: &Router,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let mut request = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::empty()).expect("a request"))
        .await
        .expect("a response");
    let (parts, body) = response.into_parts();
    let bytes = body.collect().await.expect("a body").to_bytes();
    (parts.status, parts.headers, bytes.to_vec())
}

#[tokio::test]
async fn the_web_ui_is_served_at_the_root_and_its_pages_fall_back_to_it() {
    let dir = tempfile::tempdir().expect("a directory");
    let app = orf_server::server::app(&daemon(dir.path()).await);

    let (status, headers, plain) = raw(&app, "GET", "/", &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "text/html; charset=utf-8");
    assert!(headers.get(header::CONTENT_ENCODING).is_none());
    let html = String::from_utf8(plain.clone()).expect("the page is text");
    assert!(html.to_ascii_lowercase().starts_with("<!doctype html"));

    // A page of the UI's own is the same document; a missing file and an unknown API path
    // are not.
    let (status, _, page) = raw(&app, "GET", "/downloads", &[]).await;
    assert_eq!((status, page), (StatusCode::OK, plain));
    let (status, _, _) = raw(&app, "GET", "/missing.js", &[]).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = raw(&app, "GET", "/api/orf/v1/nope", &[("x-api-key", KEY)]).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = raw(&app, "POST", "/downloads", &[]).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn the_web_ui_is_served_under_the_url_base_with_or_without_its_slash() {
    let dir = tempfile::tempdir().expect("a directory");
    let app = orf_server::server::app(&daemon_at(dir.path(), "/download").await);

    let (status, headers, _) = raw(&app, "GET", "/download?x=1", &[]).await;
    assert_eq!(status, StatusCode::PERMANENT_REDIRECT);
    assert_eq!(headers[header::LOCATION], "/download/?x=1");
    let (status, headers, _) = raw(&app, "HEAD", "/download", &[]).await;
    assert_eq!(status, StatusCode::PERMANENT_REDIRECT);
    assert_eq!(headers[header::LOCATION], "/download/");
    let (status, _, page) = raw(&app, "GET", "/download/", &[]).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, slashed) = raw(&app, "GET", "/download/", &[]).await;
    assert_eq!((status, slashed), (StatusCode::OK, page.clone()));
    let (status, _, deeper) = raw(&app, "GET", "/download/downloads", &[]).await;
    assert_eq!((status, deeper), (StatusCode::OK, page));
    let (status, _, _) = raw(&app, "GET", "/", &[]).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = raw(&app, "POST", "/download/", &[]).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn session_cookies_are_scoped_to_the_url_base() {
    let dir = tempfile::tempdir().expect("a directory");
    let app = orf_server::server::app(&daemon_at(dir.path(), "/download").await);
    let request = Request::builder()
        .method("POST")
        .uri("/download/api/orf/v1/session/login")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({"username": "orf", "password": "secret"}).to_string(),
        ))
        .expect("a request");
    let response = app.oneshot(request).await.expect("a response");
    assert_eq!(response.status(), StatusCode::OK);
    let cookies: Vec<_> = response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|value| value.to_str().expect("text").to_owned())
        .collect();
    assert_eq!(cookies.len(), 2);
    assert!(cookies.iter().all(|c| c.contains("; Path=/download/;")));
}

#[tokio::test]
async fn the_web_ui_goes_out_compressed_to_those_who_take_it() {
    let dir = tempfile::tempdir().expect("a directory");
    let app = orf_server::server::app(&daemon(dir.path()).await);

    let (_, _, plain) = raw(&app, "GET", "/", &[]).await;
    let (status, headers, packed) = raw(&app, "GET", "/", &[("accept-encoding", "gzip, br")]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_ENCODING], "br");
    assert_eq!(headers[header::VARY], "Accept-Encoding");
    // CORS adds to what the response already varies on, it does not replace it.
    let varies: Vec<_> = headers.get_all(header::VARY).iter().collect();
    assert_eq!(varies, ["Accept-Encoding", "Origin"]);
    let mut unpacked = Vec::new();
    brotli_decompressor::BrotliDecompress(&mut packed.as_slice(), &mut unpacked)
        .expect("valid brotli");
    assert_eq!(unpacked, plain);

    // Browsers on plain HTTP offer gzip but not brotli.
    let gzip = ("accept-encoding", "gzip, deflate");
    let (status, zipped_headers, zipped) = raw(&app, "GET", "/", &[gzip]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(zipped_headers[header::CONTENT_ENCODING], "gzip");
    let mut unzipped = Vec::new();
    std::io::Read::read_to_end(
        &mut flate2::read::GzDecoder::new(zipped.as_slice()),
        &mut unzipped,
    )
    .expect("valid gzip");
    assert_eq!(unzipped, plain);
    let tag = zipped_headers[header::ETAG].to_str().expect("a tag");
    let (status, _, _) = raw(&app, "GET", "/", &[gzip, ("if-none-match", tag)]).await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);

    // The tag of the document answers a second ask with nothing to send.
    let etag = headers[header::ETAG].to_str().expect("a tag").to_owned();
    let (status, _, body) = raw(&app, "GET", "/", &[("if-none-match", etag.as_str())]).await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);
    assert!(body.is_empty());
    let (status, _, body) = raw(&app, "HEAD", "/", &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.is_empty());
}

#[tokio::test]
async fn a_page_on_another_origin_may_reach_a_private_daemon_when_listed() {
    let dir = tempfile::tempdir().expect("a directory");
    let app = orf_server::server::app(&daemon(dir.path()).await);
    let preflight = [
        ("origin", PAGES),
        ("access-control-request-method", "GET"),
        ("access-control-request-headers", "x-api-key"),
        ("access-control-request-private-network", "true"),
    ];

    let (status, headers, _) = raw(&app, "OPTIONS", "/api/orf/v1/session", &preflight).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(headers["access-control-allow-origin"], PAGES);
    assert_eq!(headers["access-control-allow-credentials"], "true");
    assert_eq!(headers["access-control-allow-private-network"], "true");

    // An origin that is not listed gets nothing.
    let strange = [("origin", "https://example.org")];
    let (_, headers, _) = raw(&app, "OPTIONS", "/api/orf/v1/session", &strange).await;
    assert!(headers.get("access-control-allow-origin").is_none());
}

/// A request with a bearer token and no API key, and its JSON body.
async fn with_token(
    app: &Router,
    method: &str,
    uri: &str,
    token: &str,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    raw(
        app,
        method,
        uri,
        &[("authorization", &format!("Bearer {token}"))],
    )
    .await
}

async fn login(app: &Router) -> String {
    let request = Request::builder()
        .method("POST")
        .uri("/api/orf/v1/session/login")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({"username": "orf", "password": "secret"}).to_string(),
        ))
        .expect("a request");
    let response = app.clone().oneshot(request).await.expect("a response");
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("a body")
        .to_bytes();
    let body: Value = serde_json::from_slice(&bytes).expect("json");
    body.get("token")
        .and_then(Value::as_str)
        .expect("a token")
        .to_owned()
}

#[tokio::test]
async fn stale_tokens_do_not_lock_the_address_out_of_logging_in() {
    let dir = tempfile::tempdir().expect("a directory");
    let app = orf_server::server::app(&daemon(dir.path()).await);
    for _ in 0..10 {
        let (status, _, _) =
            with_token(&app, "GET", "/api/orf/v1/session", "stale.token.here").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    login(&app).await;
}

#[tokio::test]
async fn logging_out_ends_the_token_on_the_daemon() {
    let dir = tempfile::tempdir().expect("a directory");
    let app = orf_server::server::app(&daemon(dir.path()).await);
    let token = login(&app).await;
    let (status, _, _) = with_token(&app, "GET", "/api/orf/v1/session", &token).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = with_token(&app, "POST", "/api/orf/v1/session/logout", &token).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _, _) = with_token(&app, "GET", "/api/orf/v1/session", &token).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn only_an_administrator_changes_what_is_shared() {
    let dir = tempfile::tempdir().expect("a directory");
    let app = orf_server::server::app(&daemon(dir.path()).await);
    let request = |key: &str, method: &str, uri: &str| {
        Request::builder()
            .method(method)
            .uri(uri)
            .header("x-api-key", key)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"path": dir.path().to_str().unwrap()}).to_string(),
            ))
            .expect("a request")
    };
    let status = |key: &'static str, method: &'static str, uri: &'static str| {
        let app = app.clone();
        let request = request(key, method, uri);
        async move { app.oneshot(request).await.expect("a response").status() }
    };
    assert_eq!(
        status(WRITER, "POST", "/api/orf/v1/shares/roots").await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        status(WRITER, "DELETE", "/api/orf/v1/shares/roots/x").await,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn scripts_are_listed_and_switched_on_by_a_login_and_kept_in_orf_toml() {
    let dir = tempfile::tempdir().expect("a directory");
    std::fs::create_dir(dir.path().join("scripts")).expect("a folder");
    std::fs::write(
        dir.path().join("scripts/hello.rhai"),
        r#"on("connected", || log("hello"));"#,
    )
    .expect("a script");
    std::fs::write(dir.path().join("scripts/broken.rhai"), "on(").expect("a script");
    let app = orf_server::server::app(&daemon(dir.path()).await);

    let (status, body) = call(&app, "GET", "/api/orf/v1/scripts", None).await;
    assert_eq!(status, StatusCode::OK);
    let scripts: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(scripts[0]["name"], "broken.rhai");
    assert_eq!(scripts[1]["name"], "hello.rhai");
    assert_eq!(scripts[1]["state"], "disabled");

    // Scripts act as the account: an API key may look but not switch.
    let (status, _) = call(
        &app,
        "PATCH",
        "/api/orf/v1/scripts/hello.rhai",
        Some(json!({"enabled": true})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let token = login(&app).await;
    let patch = |name: &str, enabled: bool| {
        Request::builder()
            .method("PATCH")
            .uri(format!("/api/orf/v1/scripts/{name}"))
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "enabled": enabled }).to_string()))
            .expect("a request")
    };
    let send = |request: Request<Body>| {
        let app = app.clone();
        async move {
            let response = app.oneshot(request).await.expect("a response");
            let status = response.status();
            let bytes = response.into_body().collect().await.expect("a body");
            let body: Value = serde_json::from_slice(&bytes.to_bytes()).unwrap_or(Value::Null);
            (status, body)
        }
    };

    let (status, script) = send(patch("hello.rhai", true)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(script["state"], "running");
    assert_eq!(script["events"], json!(["connected"]));
    let kept = std::fs::read_to_string(dir.path().join("orf.toml")).expect("orf.toml");
    assert!(kept.contains("hello.rhai"), "{kept}");

    let (status, script) = send(patch("broken.rhai", true)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(script["state"], "failed");
    assert!(script["error"].is_string());

    let (status, _) = send(patch("missing.rhai", true)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, script) = send(patch("hello.rhai", false)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(script["state"], "disabled");
    let kept = std::fs::read_to_string(dir.path().join("orf.toml")).expect("orf.toml");
    assert!(!kept.contains("hello.rhai"), "{kept}");
}
