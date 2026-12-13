// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! slskd's relay, in-process: an agent connects to a controller over a real socket, logs in,
//! uploads its shares, and sends a file when the controller asks for it. No Soulseek server
//! is involved: the controller's side of the network is what `Hub::request_file` stands for.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use orf_core::shares::{PermissionLevel, ShareRootConfig};
use orf_core::{Config, Engine};
use orf_server::daemon::{Daemon, Paths};
use orf_server::logs::LogBuffer;
use orf_server::settings::{
    ApiKey, RelayAgent, RelayController, RelayMode, RelaySettings, ServerSettings,
};

const KEY: &str = "0123456789abcdefghij";
const SECRET: &str = "a secret that is long enough";

fn payload(len: usize) -> Vec<u8> {
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    (0..len)
        .map(|_| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 56) as u8
        })
        .collect()
}

async fn daemon(
    dir: &Path,
    name: &str,
    relay: RelaySettings,
    roots: Vec<ShareRootConfig>,
) -> Arc<Daemon> {
    let mut config = Config {
        database: Some(dir.join("orf.db")),
        download_dir: dir.join("downloads"),
        ..Config::default()
    };
    config.shares.roots = roots;
    config.shares.scan_on_startup = false;
    config.shares.watch = false;
    config.network.upnp = false;
    config.network.nat_pmp = false;
    config.network.port_check = false;
    let mut settings = ServerSettings {
        instance_name: name.to_owned(),
        ..ServerSettings::default()
    };
    settings.auth.password = "password".to_owned();
    settings.auth.api_keys.push(ApiKey {
        name: "relay".to_owned(),
        key: KEY.to_owned(),
        role: orf_api::v1::Role::ReadWrite,
        cidrs: vec![
            "0.0.0.0/0".parse().expect("a network"),
            "::/0".parse().expect("a network"),
        ],
    });
    settings.relay = relay;
    settings
        .relay
        .validate(&settings.instance_name)
        .expect("valid relay settings");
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

/// A controller serving on a loopback port; `agents` may connect.
async fn controller(dir: &Path, agents: Vec<RelayAgent>) -> (Arc<Daemon>, SocketAddr) {
    let relay = RelaySettings {
        enabled: true,
        mode: RelayMode::Controller,
        agents,
        ..RelaySettings::default()
    };
    let daemon = daemon(dir, "controller", relay, Vec::new()).await;
    orf_server::relay::start(&daemon)
        .await
        .expect("the hub starts");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = orf_server::server::app(&daemon);
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    (daemon, address)
}

fn entry(name: &str, secret: &str) -> RelayAgent {
    RelayAgent {
        instance_name: name.to_owned(),
        secret: secret.to_owned(),
        cidrs: vec![
            "0.0.0.0/0".parse().expect("a network"),
            "::/0".parse().expect("a network"),
        ],
    }
}

/// An agent of `controller` that shares `music`.
async fn agent(
    dir: &Path,
    name: &str,
    secret: &str,
    controller: SocketAddr,
    music: &Path,
) -> Arc<Daemon> {
    let relay = RelaySettings {
        enabled: true,
        mode: RelayMode::Agent,
        controller: RelayController {
            address: format!("http://{controller}"),
            api_key: KEY.to_owned(),
            secret: secret.to_owned(),
            ..RelayController::default()
        },
        ..RelaySettings::default()
    };
    let roots = vec![ShareRootConfig {
        path: music.to_owned(),
        name: Some("music".to_owned()),
        level: PermissionLevel::Public,
    }];
    let daemon = daemon(dir, name, relay, roots).await;
    orf_server::relay::start(&daemon)
        .await
        .expect("the agent starts");
    daemon
}

async fn until<F: Fn() -> bool>(what: &str, seconds: u64, condition: F) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(seconds);
    while !condition() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Asks the controller's hub for an agent's file, the way its gate does for a peer.
async fn fetch(daemon: &Daemon, virtual_path: &str, destination: &Path) -> Result<(), String> {
    let hub = daemon.relay.hub().expect("a controller");
    let (done, result) = tokio::sync::oneshot::channel();
    let location = daemon
        .engine
        .shares()
        .await
        .unwrap()
        .remote_location(virtual_path)
        .expect("an agent's file");
    hub.request_file(
        &location.host,
        &location.virtual_path,
        destination,
        Box::new(move |outcome| {
            let _ = done.send(outcome);
        }),
    );
    result.await.expect("the outcome")
}

#[tokio::test]
async fn an_agent_logs_in_shares_its_files_and_sends_one_on_request() {
    let temp = tempfile::tempdir().unwrap();
    let music = temp.path().join("music");
    std::fs::create_dir_all(music.join("album")).unwrap();
    let song = payload(3 * 1024 * 1024 + 17);
    std::fs::write(music.join("album").join("song.mp3"), &song).unwrap();
    std::fs::write(music.join("notes.txt"), b"hello").unwrap();

    let (controller, address) = controller(
        &temp.path().join("controller"),
        vec![entry("agent-a", SECRET)],
    )
    .await;
    let agent = agent(
        &temp.path().join("agent"),
        "agent-a",
        SECRET,
        address,
        &music,
    )
    .await;

    let hub = controller.relay.hub().expect("a controller");
    until("the agent to log in", 20, || hub.is_connected("agent-a")).await;
    assert_eq!(hub.agents().len(), 1);
    until("the agent to know it", 20, || {
        agent.relay.agent().state().name() == "Connected"
    })
    .await;

    // Its shares arrive, and are searchable beside the controller's own.
    let shares = controller.engine.shares().await.unwrap();
    until("the shares to arrive", 20, || !shares.hosts().is_empty()).await;
    assert_eq!(shares.hosts(), vec![("agent-a".to_owned(), 2)]);

    // A file is sent when asked for.
    let spool = temp.path().join("copy.mp3");
    fetch(&controller, "music\\album\\song.mp3", &spool)
        .await
        .expect("the file arrives");
    assert_eq!(std::fs::read(&spool).unwrap(), song);

    // What is not shared, or reaches out of the shares, is not.
    for path in ["music\\missing.mp3", "music\\..\\..\\secret"] {
        let refused = tokio::time::timeout(Duration::from_secs(10), async {
            fetch_unlisted(&controller, "agent-a", path, &temp.path().join("none")).await
        })
        .await
        .expect("an answer");
        assert!(refused.is_err(), "{path} was sent");
    }
    assert!(!temp.path().join("none").exists());
    agent.relay.agent().stop();
}

/// Like [`fetch`], for a path the controller does not list.
async fn fetch_unlisted(
    daemon: &Daemon,
    host: &str,
    virtual_path: &str,
    destination: &Path,
) -> Result<(), String> {
    let hub = daemon.relay.hub().expect("a controller");
    let (done, result) = tokio::sync::oneshot::channel();
    hub.request_file(
        host,
        virtual_path,
        destination,
        Box::new(move |outcome| {
            let _ = done.send(outcome);
        }),
    );
    result.await.expect("the outcome")
}

#[tokio::test]
async fn an_agent_that_does_not_know_the_secret_or_comes_from_elsewhere_is_refused() {
    let temp = tempfile::tempdir().unwrap();
    let music = temp.path().join("music");
    std::fs::create_dir_all(&music).unwrap();
    std::fs::write(music.join("a.txt"), b"a").unwrap();

    let mut elsewhere = entry("elsewhere", SECRET);
    elsewhere.cidrs = vec!["10.0.0.0/8".parse().expect("a network")];
    let (controller, address) = controller(
        &temp.path().join("controller"),
        vec![entry("guesser", SECRET), elsewhere, entry("good", SECRET)],
    )
    .await;
    let guesser = agent(
        &temp.path().join("g"),
        "guesser",
        "not the secret at all!!",
        address,
        &music,
    )
    .await;
    let wrong_network = agent(&temp.path().join("e"), "elsewhere", SECRET, address, &music).await;
    let good = agent(&temp.path().join("ok"), "good", SECRET, address, &music).await;

    let hub = controller.relay.hub().expect("a controller");
    until("the good agent", 20, || {
        good.relay.agent().state().name() == "Connected"
    })
    .await;
    // The others had as long as the good one to get in.
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(hub.agents().len(), 1);
    for refused in [&guesser, &wrong_network] {
        assert_ne!(refused.relay.agent().state().name(), "Connected");
    }
    assert_eq!(good.relay.agent().state().name(), "Connected");
}

#[tokio::test]
async fn the_relay_routes_refuse_what_is_not_an_agents_own() {
    let temp = tempfile::tempdir().unwrap();
    let music = temp.path().join("music");
    std::fs::create_dir_all(&music).unwrap();
    std::fs::write(music.join("a.txt"), b"a").unwrap();
    let (controller, address) = controller(
        &temp.path().join("controller"),
        vec![entry("agent-a", SECRET)],
    )
    .await;
    let _agent = agent(
        &temp.path().join("agent"),
        "agent-a",
        SECRET,
        address,
        &music,
    )
    .await;
    let hub = controller.relay.hub().expect("a controller");
    until("the agent to log in", 20, || hub.is_connected("agent-a")).await;

    let http = reqwest::Client::new();
    let guid = "5d1b1c3e-0a4b-4a52-9c3c-0f8a3f1f9e11";
    let multipart = |filename: &str| {
        format!(
            "--b\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\n\r\ndata\r\n--b--\r\n"
        )
    };
    let post = |path: String, body: String, agent: Option<&str>| {
        let mut request = http
            .post(format!("http://{address}/api/v0/relay/controller/{path}"))
            .header("x-api-key", KEY)
            .header("content-type", "multipart/form-data; boundary=b")
            .body(body);
        if let Some(agent) = agent {
            request = request
                .header("x-relay-agent", agent)
                .header("x-relay-credential", "anything");
        }
        async move { request.send().await.unwrap().status().as_u16() }
    };
    // Not an agent that is connected.
    assert_eq!(
        post(format!("files/{guid}"), multipart("music\\a.txt"), None).await,
        401
    );
    assert_eq!(
        post(
            format!("files/{guid}"),
            multipart("music\\a.txt"),
            Some("nobody")
        )
        .await,
        401
    );
    // A token the controller never gave.
    assert_eq!(
        post(
            format!("files/{guid}"),
            multipart("music\\a.txt"),
            Some("agent-a")
        )
        .await,
        401
    );
    assert_eq!(
        post(
            format!("shares/{guid}"),
            multipart("shares"),
            Some("agent-a")
        )
        .await,
        401
    );
    // A path that climbs out.
    assert_eq!(
        post(
            format!("files/{guid}"),
            multipart("music\\..\\a.txt"),
            Some("agent-a")
        )
        .await,
        400
    );
    assert_eq!(
        post(
            "files/not-a-guid".to_owned(),
            multipart("a"),
            Some("agent-a")
        )
        .await,
        400
    );

    // Taking a download needs the right to it too, and no path out of the download folder.
    let get = |filename: &str| {
        let encoded = base64_of(filename);
        let request = http
            .get(format!(
                "http://{address}/api/v0/relay/controller/downloads/{guid}"
            ))
            .header("x-api-key", KEY)
            .header("x-relay-agent", "agent-a")
            .header("x-relay-credential", "anything")
            .header("x-relay-filename-base64", encoded);
        async move { request.send().await.unwrap().status().as_u16() }
    };
    assert_eq!(get("a/b.flac").await, 401);
    assert_eq!(get("a/../../b.flac").await, 400);
    let no_key = http
        .get(format!(
            "http://{address}/api/v0/relay/controller/downloads/{guid}"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(no_key.status().as_u16(), 401);
}

fn base64_of(text: &str) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(text)
}
