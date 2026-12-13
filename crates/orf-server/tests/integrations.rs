// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! `/integrations`, and the secrets of `/settings`, driven in-process.

#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use orf_core::{Config, Engine};
use orf_hooks::settings::Webhook;
use orf_server::daemon::{Daemon, Paths};
use orf_server::logs::LogBuffer;
use orf_server::settings::{ApiKey, ServerSettings};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tower::ServiceExt;

const KEY: &str = "0123456789abcdefghij";

/// An endpoint answering every request with `status`, and what it was sent.
async fn endpoint(status: u16) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/hook", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let kept = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let kept = kept.clone();
            tokio::spawn(async move {
                let mut buffer = vec![0u8; 8192];
                let mut text = String::new();
                while !text.trim_end().ends_with('}') {
                    let Ok(read) = socket.read(&mut buffer).await else {
                        return;
                    };
                    if read == 0 {
                        break;
                    }
                    text.push_str(&String::from_utf8_lossy(&buffer[..read]));
                }
                kept.lock().unwrap().push(text);
                let reply = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = socket.write_all(reply.as_bytes()).await;
            });
        }
    });
    (url, seen)
}

async fn daemon(dir: &std::path::Path, config: Config, webhooks: Vec<Webhook>) -> Arc<Daemon> {
    let mut settings = ServerSettings::default();
    settings.auth.password = "secret".to_owned();
    settings.auth.api_keys.push(ApiKey {
        name: "admin".to_owned(),
        key: KEY.to_owned(),
        role: orf_api::v1::Role::Administrator,
        cidrs: vec!["0.0.0.0/0".parse().unwrap()],
    });
    settings.webhooks = webhooks;
    settings.finish();
    let paths = Paths {
        app_dir: dir.to_path_buf(),
        orf_toml: dir.join("orf.toml"),
        slskd_yml: None,
        log_dir: dir.join("logs"),
    };
    let config = Config {
        database: Some(dir.join("orf.db")),
        download_dir: dir.join("downloads"),
        ..config
    };
    Daemon::start(Engine::new(config), settings, paths, LogBuffer::new())
        .await
        .unwrap()
}

async fn send(app: &Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn login(app: &Router) -> String {
    let request = Request::builder()
        .method("POST")
        .uri("/api/orf/v1/session/login")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({"username": "orf", "password": "secret"}).to_string(),
        ))
        .unwrap();
    let (status, body) = send(app, request).await;
    assert_eq!(status, StatusCode::OK);
    body["token"].as_str().unwrap().to_owned()
}

/// `token` logs in; without one the admin API key is used.
async fn call(
    app: &Router,
    token: Option<&str>,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(format!("/api/orf/v1{path}"));
    request = match token {
        Some(token) => request.header(header::AUTHORIZATION, format!("Bearer {token}")),
        None => request.header("x-api-key", KEY),
    };
    let body = match body {
        Some(value) => {
            request = request.header(header::CONTENT_TYPE, "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    send(app, request.body(body).unwrap()).await
}

fn running_hook(url: &str) -> Webhook {
    Webhook {
        name: "notify".to_owned(),
        on: vec!["any".to_owned()],
        url: url.to_owned(),
        headers: vec![("Authorization".to_owned(), "s3cret".to_owned())],
        ignore_certificate_errors: false,
        timeout_ms: 2000,
        attempts: 1,
    }
}

fn saved_toml(url: &str) -> String {
    format!(
        "[daemon.web]\nport = 5031\n\n[daemon.integration.webhooks.notify]\non = [\"Any\"]\n\n[daemon.integration.webhooks.notify.call]\nurl = \"{url}\"\nheaders = [{{ name = \"Authorization\", value = \"s3cret\" }}]\n"
    )
}

#[tokio::test]
async fn integrations_are_shown_redacted_and_saved_with_the_header_values_kept() {
    let dir = tempfile::tempdir().unwrap();
    let (url, _) = endpoint(200).await;
    std::fs::write(dir.path().join("orf.toml"), saved_toml(&url)).unwrap();
    let app = orf_server::server::app(
        &daemon(dir.path(), Config::default(), vec![running_hook(&url)]).await,
    );

    let (status, shown) = call(&app, None, "GET", "/integrations", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!shown.to_string().contains("s3cret"));
    assert_eq!(shown["webhooks"][0]["name"], "notify");
    assert_eq!(shown["webhooks"][0]["on"], json!(["Any"]));
    assert_eq!(shown["webhooks"][0]["headers"][0]["value"], "*****");
    assert_eq!(shown["webhooks"][0]["timeout_ms"], 2000);

    // An API key may look, not change.
    let (status, _) = call(&app, None, "PUT", "/integrations", Some(shown.clone())).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // The client sends back what it saw, with a script added and the url changed.
    let token = login(&app).await;
    let mut edited = shown.clone();
    edited["webhooks"][0]["url"] = json!("http://127.0.0.1:9/changed");
    edited["webhooks"][0]["headers"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name": "X-New", "value": "fresh"}));
    edited["scripts"] = json!([{
        "name": "shell",
        "on": ["DownloadFileComplete", "WantAdded"],
        "run": {"type": "executable", "executable": "/bin/true", "args": ["a b"]}
    }]);
    let (status, answer) = call(&app, Some(&token), "PUT", "/integrations", Some(edited)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(answer, json!({"restart_required": true}));

    let file: toml::Table = std::fs::read_to_string(dir.path().join("orf.toml"))
        .unwrap()
        .parse()
        .unwrap();
    // The rest of [daemon] is left alone.
    assert_eq!(file["daemon"]["web"]["port"].as_integer(), Some(5031));
    let hook = &file["daemon"]["integration"]["webhooks"]["notify"];
    assert_eq!(
        hook["call"]["url"].as_str(),
        Some("http://127.0.0.1:9/changed")
    );
    assert_eq!(hook["call"]["headers"][0]["value"].as_str(), Some("s3cret"));
    assert_eq!(hook["call"]["headers"][1]["value"].as_str(), Some("fresh"));
    assert_eq!(
        file["daemon"]["integration"]["scripts"]["shell"]["run"]["arglist"][0].as_str(),
        Some("a b")
    );

    // What the daemon would refuse to load is refused, and the file stays as it was.
    let before = std::fs::read_to_string(dir.path().join("orf.toml")).unwrap();
    let mut short = shown.clone();
    short["webhooks"][0]["timeout_ms"] = json!(100);
    let (status, _) = call(&app, Some(&token), "PUT", "/integrations", Some(short)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let mut unknown_header = shown.clone();
    unknown_header["webhooks"][0]["name"] = json!("other");
    let (status, answer) = call(
        &app,
        Some(&token),
        "PUT",
        "/integrations",
        Some(unknown_header),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("orf.toml")).unwrap(),
        before
    );

    // Saving nothing removes them.
    let (status, _) = call(
        &app,
        Some(&token),
        "PUT",
        "/integrations",
        Some(json!({"webhooks": [], "scripts": []})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let file: toml::Table = std::fs::read_to_string(dir.path().join("orf.toml"))
        .unwrap()
        .parse()
        .unwrap();
    assert!(file["daemon"].get("integration").is_none());
}

#[tokio::test]
async fn a_webhook_test_reports_the_call_and_the_last_deliveries_are_listed() {
    let dir = tempfile::tempdir().unwrap();
    let (url, seen) = endpoint(200).await;
    let dead = {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        format!("http://{}/hook", listener.local_addr().unwrap())
    };
    let app = orf_server::server::app(
        &daemon(dir.path(), Config::default(), vec![running_hook(&url)]).await,
    );
    let token = login(&app).await;

    let (_, deliveries) = call(&app, None, "GET", "/integrations/deliveries", None).await;
    assert_eq!(deliveries, json!([]));

    // An API key may not make the daemon call out.
    let (_, shown) = call(&app, None, "GET", "/integrations", None).await;
    let hook = shown["webhooks"][0].clone();
    let (status, _) = call(
        &app,
        None,
        "POST",
        "/integrations/webhooks/test",
        Some(hook.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // The redacted header goes out with its real value; the result is the hook's last delivery.
    let (status, done) = call(
        &app,
        Some(&token),
        "POST",
        "/integrations/webhooks/test",
        Some(hook.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(done["ok"], true, "{done}");
    assert_eq!(done["status"], 200);
    assert_eq!(done["event"], "Noop");
    assert_eq!(done["attempts"], 1);
    let request = seen.lock().unwrap()[0].to_ascii_lowercase();
    assert!(request.contains("authorization: s3cret"), "{request}");
    let (_, deliveries) = call(&app, None, "GET", "/integrations/deliveries", None).await;
    assert_eq!(deliveries[0]["name"], "notify");
    assert_eq!(deliveries[0]["ok"], true);
    assert_eq!(deliveries[0]["at_ms"], done["at_ms"]);

    // A dead endpoint is a failed delivery, not an error of the route.
    let mut failing = hook.clone();
    failing["url"] = json!(dead);
    let (status, done) = call(
        &app,
        Some(&token),
        "POST",
        "/integrations/webhooks/test",
        Some(failing),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(done["ok"], false);
    assert!(done["status"].is_null());
    assert!(done["error"].is_string());
    let (_, deliveries) = call(&app, None, "GET", "/integrations/deliveries", None).await;
    assert_eq!(deliveries[0]["ok"], false);

    // A webhook the daemon does not run is tested but not remembered.
    let mut stranger = hook;
    stranger["name"] = json!("stranger");
    stranger["headers"] = json!([]);
    let (status, done) = call(
        &app,
        Some(&token),
        "POST",
        "/integrations/webhooks/test",
        Some(stranger),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(done["ok"], true);
    let (_, deliveries) = call(&app, None, "GET", "/integrations/deliveries", None).await;
    assert_eq!(deliveries.as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn the_lastfm_key_of_now_playing_is_hidden_and_the_daemon_table_is_not_shown() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("orf.toml"),
        "[now_playing]\nsource = \"lastfm\"\nlastfm_api_key = \"lf-secret\"\n\n[daemon.web]\nport = 5031\n",
    )
    .unwrap();
    let mut config = Config::default();
    config.now_playing.lastfm_api_key = Some("lf-secret".to_owned());
    config.daemon = Some("[web]\nport = 5031\n".parse().unwrap());
    let app = orf_server::server::app(&daemon(dir.path(), config, Vec::new()).await);

    let (status, shown) = call(&app, None, "GET", "/settings", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!shown.to_string().contains("lf-secret"));
    assert_eq!(shown["now_playing"]["lastfm_api_key"], "*****");
    assert!(shown.get("daemon").is_none(), "{shown}");

    // The settings come back with a user name changed and the placeholder kept.
    let token = login(&app).await;
    let mut edited = shown["now_playing"].clone();
    edited["username"] = json!("me");
    let (status, _) = call(
        &app,
        Some(&token),
        "PATCH",
        "/settings",
        Some(json!({"now_playing": edited})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let file: toml::Table = std::fs::read_to_string(dir.path().join("orf.toml"))
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(
        file["now_playing"]["lastfm_api_key"].as_str(),
        Some("lf-secret")
    );
    assert_eq!(file["now_playing"]["username"].as_str(), Some("me"));
    assert_eq!(file["daemon"]["web"]["port"].as_integer(), Some(5031));
}

#[tokio::test]
async fn now_playing_is_previewed_from_given_or_saved_settings_and_a_failing_source_is_a_502() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = Config::default();
    config.now_playing.source = orf_core::settings::NowPlayingSource::Command;
    config.now_playing.command = "echo Artist - Title".to_owned();
    config.now_playing.format = "np: $n".to_owned();
    let app = orf_server::server::app(&daemon(dir.path(), config, Vec::new()).await);

    let (status, saved) = call(&app, None, "POST", "/now-playing/preview", Some(json!({}))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(saved, json!({"text": "np: Artist - Title"}));

    let given =
        json!({"now_playing": {"source": "command", "command": "echo Other", "format": "$n!"}});
    let (status, text) = call(&app, None, "POST", "/now-playing/preview", Some(given)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(text, json!({"text": "Other!"}));

    let silent = json!({"now_playing": {"source": "command", "command": "true"}});
    let (_, text) = call(&app, None, "POST", "/now-playing/preview", Some(silent)).await;
    assert_eq!(text, json!({"text": null}));

    let failing = json!({"now_playing": {"source": "command", "command": ""}});
    let (status, error) = call(&app, None, "POST", "/now-playing/preview", Some(failing)).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(
        error["error"].as_str().unwrap().contains("command"),
        "{error}"
    );

    let bad = json!({"now_playing": {"source": "nope"}});
    let (status, _) = call(&app, None, "POST", "/now-playing/preview", Some(bad)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // A room we are not in is refused before anything is sent.
    let (status, _) = call(
        &app,
        None,
        "POST",
        "/now-playing/say",
        Some(json!({"room": "nowhere"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
