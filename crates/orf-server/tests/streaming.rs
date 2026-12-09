// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Streaming end to end: a daemon streams from a peer on a loopback soulfind. The peer is a
//! second orf engine sharing files `ffmpeg` made, so FLAC, MP3, Opus and an M4A whose index
//! follows its audio are real. Nothing here touches the real Soulseek network.
//!
//! The tests are `#[ignore]`d: they need soulfind and ffmpeg. Run them with
//! `ORF_E2E=1 SOULFIND_BIN=… cargo test -p orf-server --test streaming -- --ignored`.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use orf_api::client::{Auth, Client};
use orf_api::v1::{Role, StreamInfo, StreamRequest, StreamState};
use orf_core::shares::{PermissionLevel, ShareRootConfig};
use orf_core::{Config, Engine};
use orf_server::daemon::{Daemon, Paths};
use orf_server::logs::LogBuffer;
use orf_server::settings::{ApiKey, ServerSettings};

const PEER: &str = "orf_stream_peer";
const ME: &str = "orf_stream_me";
const PASSWORD: &str = "orf-stream-password";
const KEY: &str = "0123456789abcdefghij";
const MIB: usize = 1024 * 1024;

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn payload_of(len: usize) -> Vec<u8> {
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

struct Soulfind {
    child: Child,
    log: PathBuf,
}

impl Drop for Soulfind {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if std::thread::panicking() {
            eprintln!(
                "--- soulfind ---\n{}",
                std::fs::read_to_string(&self.log).unwrap_or_default()
            );
        }
    }
}

struct Net {
    dir: tempfile::TempDir,
    server_port: u16,
    _soulfind: Soulfind,
}

impl Net {
    fn start() -> Self {
        assert!(
            std::env::var("ORF_E2E").is_ok_and(|v| v == "1"),
            "these tests need soulfind: run them with ORF_E2E=1 and SOULFIND_BIN"
        );
        let dir = tempfile::tempdir().unwrap();
        let server_port = free_port();
        let log = dir.path().join("soulfind.log");
        let out = std::fs::File::create(&log).unwrap();
        let child = Command::new(std::env::var_os("SOULFIND_BIN").expect("SOULFIND_BIN"))
            .args(["-p", &server_port.to_string(), "-d"])
            .arg(dir.path().join("soulfind.db"))
            .stdout(out.try_clone().unwrap())
            .stderr(out)
            .stdin(Stdio::null())
            .spawn()
            .expect("soulfind starts");
        let soulfind = Soulfind { child, log };
        let deadline = Instant::now() + Duration::from_secs(20);
        while TcpStream::connect(("127.0.0.1", server_port)).is_err() {
            assert!(Instant::now() < deadline, "soulfind never listened");
            std::thread::sleep(Duration::from_millis(100));
        }
        Self {
            dir,
            server_port,
            _soulfind: soulfind,
        }
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    /// An engine logged in as `name`, sharing `roots`.
    async fn engine(
        &self,
        name: &str,
        roots: Vec<ShareRootConfig>,
        tweak: impl FnOnce(&mut Config),
    ) -> Engine {
        let home = self.root().join(format!("home-{name}"));
        std::fs::create_dir_all(&home).unwrap();
        let mut config = Config {
            server: format!("127.0.0.1:{}", self.server_port),
            username: Some(name.to_owned()),
            password: Some(PASSWORD.to_owned()),
            listen_port: free_port(),
            download_dir: home.join("downloads"),
            database: Some(home.join("orf.db")),
            ..Config::default()
        };
        config.streaming.cache_dir = Some(home.join("stream-cache"));
        config.shares.roots = roots;
        config.shares.scan_on_startup = false;
        config.shares.watch = false;
        config.network.upnp = false;
        config.network.nat_pmp = false;
        config.network.port_check = false;
        tweak(&mut config);
        let engine = Engine::new(config);
        engine.store().await.unwrap();
        engine.rescan_shares().await.unwrap();
        engine.connect().await.unwrap();
        engine
    }
}

/// A peer that is a process of its own, so that it can really vanish: `orf serve`.
struct PeerProcess {
    child: Child,
    log: PathBuf,
}

impl PeerProcess {
    fn start(net: &Net, music: &Path, upload_kib: u64, tag: &str) -> Self {
        let home = net.root().join(format!("peer-process-{tag}"));
        std::fs::create_dir_all(home.join("config").join("orf")).unwrap();
        std::fs::write(
            home.join("config").join("orf").join("orf.toml"),
            "[network]\nupnp = false\nnat_pmp = false\nport_check = false\n",
        )
        .unwrap();
        let orf = orf_binary();
        let command = |args: &[&str]| {
            let mut command = Command::new(&orf);
            command
                .args(args)
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                .env("XDG_CONFIG_HOME", home.join("config"))
                .env("XDG_DATA_HOME", home.join("data"))
                .env("HOME", &home)
                .env("ORF_SERVER", format!("127.0.0.1:{}", net.server_port))
                .env("ORF_USERNAME", PEER)
                .env("ORF_PASSWORD", PASSWORD)
                .env("ORF_LISTEN_PORT", free_port().to_string())
                .env("ORF_UPLOAD_SPEED_LIMIT", upload_kib.to_string())
                .env("ORF_DOWNLOAD_DIR", home.join("downloads"));
            command
        };
        let added = command(&["share", "add", music.to_str().unwrap(), "--name", "music"])
            .output()
            .unwrap();
        assert!(added.status.success(), "{added:?}");
        let log = home.join("serve.log");
        let out = std::fs::File::create(&log).unwrap();
        let child = command(&["serve"])
            .stdout(out.try_clone().unwrap())
            .stderr(out)
            .stdin(Stdio::null())
            .spawn()
            .expect("orf serve starts");
        let peer = Self { child, log };
        let deadline = Instant::now() + Duration::from_secs(30);
        while !peer.log().contains("serving as") {
            assert!(
                Instant::now() < deadline,
                "orf serve never logged in:\n{}",
                peer.log()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
        peer
    }

    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    /// Kills the process: its connections break the way a peer's do when it vanishes.
    fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for PeerProcess {
    fn drop(&mut self) {
        self.kill();
    }
}

/// `orf`, built beside this test; `cargo test -p orf-server` does not build it.
fn orf_binary() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let dir = exe
        .ancestors()
        .find(|dir| {
            dir.file_name()
                .is_some_and(|n| n == "debug" || n == "release")
        })
        .expect("the test sits in a target directory")
        .to_owned();
    let orf = dir.join("orf");
    if !orf.exists() {
        let built = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
            .args(["build", "-p", "orf", "--no-default-features", "--offline"])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .status()
            .unwrap();
        assert!(built.success(), "cannot build orf");
    }
    orf
}

fn ffmpeg(dir: &Path, name: &str, codec: &[&str]) {
    let status = Command::new("ffmpeg")
        .args(["-y", "-v", "error", "-f", "lavfi", "-i"])
        .arg("anoisesrc=d=5:c=pink:r=44100:a=0.3")
        .args(codec)
        .arg(dir.join(name))
        .status()
        .expect("ffmpeg runs");
    assert!(status.success(), "ffmpeg could not make {name}");
}

/// The files the peer shares, under `music/album` and `music/big`.
fn make_music(dir: &Path, big: usize) {
    let album = dir.join("album");
    std::fs::create_dir_all(&album).unwrap();
    ffmpeg(&album, "01 - Tone.flac", &["-c:a", "flac"]);
    ffmpeg(
        &album,
        "02 - Tone.mp3",
        &["-c:a", "libmp3lame", "-b:a", "128k"],
    );
    ffmpeg(
        &album,
        "03 - Tone.opus",
        &["-c:a", "libopus", "-b:a", "96k"],
    );
    // No `+faststart`: the `moov` atom follows the audio.
    ffmpeg(&album, "04 - Tone.m4a", &["-c:a", "aac", "-b:a", "128k"]);
    let status = Command::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=red:s=64x64",
        ])
        .args(["-frames:v", "1"])
        .arg(album.join("cover.png"))
        .status()
        .expect("ffmpeg runs");
    assert!(status.success());
    let bigdir = dir.join("big");
    std::fs::create_dir_all(&bigdir).unwrap();
    std::fs::write(bigdir.join("noise.flac"), payload_of(big)).unwrap();
}

fn music_root(dir: &Path) -> ShareRootConfig {
    ShareRootConfig {
        path: dir.to_owned(),
        name: Some("music".to_owned()),
        level: PermissionLevel::Public,
    }
}

struct Daemons {
    daemon: Arc<Daemon>,
    base: String,
    client: Client,
    _server: tokio::task::JoinHandle<()>,
}

async fn start_daemon(net: &Net, tweak: impl FnOnce(&mut Config)) -> Daemons {
    let engine = net.engine(ME, Vec::new(), tweak).await;
    let dir = net.root().join("daemon");
    std::fs::create_dir_all(&dir).unwrap();
    let mut settings = ServerSettings::default();
    settings.auth.password = "secret".to_owned();
    settings.auth.api_keys.push(ApiKey {
        name: "admin".to_owned(),
        key: KEY.to_owned(),
        role: Role::Administrator,
        cidrs: vec!["0.0.0.0/0".parse().unwrap(), "::/0".parse().unwrap()],
    });
    settings.finish();
    let paths = Paths {
        app_dir: dir.clone(),
        orf_toml: dir.join("orf.toml"),
        slskd_yml: None,
        log_dir: dir.join("logs"),
    };
    let daemon = Daemon::start(engine, settings, paths, LogBuffer::new())
        .await
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = orf_server::server::app(&daemon);
    let server = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    let client = Client::new(&base, Auth::ApiKey(KEY.to_owned()));
    Daemons {
        daemon,
        base,
        client,
        _server: server,
    }
}

/// What the daemon's engine lists for the peer, once the peer has scanned.
async fn browse_peer(daemon: &Daemon) -> orf_api::SharedListing {
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        if let Ok(listing) = daemon.engine.browse(PEER, Duration::from_secs(15)).await
            && !listing.files.is_empty()
        {
            return listing;
        }
        assert!(Instant::now() < deadline, "the peer never shared anything");
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

fn find(listing: &orf_api::SharedListing, suffix: &str) -> orf_api::SharedFile {
    listing
        .files
        .iter()
        .find(|file| file.path.ends_with(suffix))
        .unwrap_or_else(|| panic!("the peer shares no {suffix}"))
        .clone()
}

async fn start_stream(d: &Daemons, file: &orf_api::SharedFile, free_slot: bool) -> StreamInfo {
    d.client
        .start_stream(&StreamRequest {
            user: PEER.to_owned(),
            path: file.path.clone(),
            size: Some(file.size),
            free_slot,
            next: Vec::new(),
        })
        .await
        .unwrap()
}

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .build()
        .unwrap()
}

async fn get(url: &str, range: Option<&str>) -> reqwest::Response {
    let mut request = http().get(url);
    if let Some(range) = range {
        request = request.header("range", range);
    }
    request.send().await.unwrap()
}

async fn wait_for(what: &str, secs: u64, mut done: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while !done().await {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs soulfind and ffmpeg: ORF_E2E=1 SOULFIND_BIN=…"]
async fn flac_mp3_opus_and_a_moov_at_the_end_m4a_stream_and_decode() {
    let net = Net::start();
    let music = net.root().join("music");
    make_music(&music, MIB);
    let _peer = net.engine(PEER, vec![music_root(&music)], |_| {}).await;
    let d = start_daemon(&net, |_| {}).await;
    let listing = browse_peer(&d.daemon).await;

    for name in [
        "01 - Tone.flac",
        "02 - Tone.mp3",
        "03 - Tone.opus",
        "04 - Tone.m4a",
    ] {
        let file = find(&listing, name);
        let local = std::fs::read(music.join("album").join(name)).unwrap();
        let info = start_stream(&d, &file, false).await;
        assert_eq!(info.size, local.len() as u64);
        let url = d.client.stream_url(&info);

        let whole = get(&url, None).await;
        assert_eq!(whole.status(), 200);
        assert!(whole.headers().contains_key("x-orf-progressive"), "{name}");
        assert_eq!(whole.bytes().await.unwrap().as_ref(), local.as_slice());

        let middle = get(&url, Some("bytes=100-199")).await;
        assert_eq!(middle.status(), 206);
        assert_eq!(
            middle.headers()["content-range"],
            format!("bytes 100-199/{}", local.len())
        );
        assert_eq!(middle.bytes().await.unwrap().as_ref(), &local[100..200]);
        let tail = get(&url, Some("bytes=-64")).await;
        assert_eq!(tail.status(), 206);
        assert_eq!(
            tail.bytes().await.unwrap().as_ref(),
            &local[local.len() - 64..]
        );
        let past = get(&url, Some(&format!("bytes={}-", local.len()))).await;
        assert_eq!(past.status(), 416);

        // A player reads it over HTTP, seeking as its demuxer likes.
        let decoded = Command::new("ffmpeg")
            .args(["-v", "error", "-i", &url, "-f", "null", "-"])
            .output()
            .unwrap();
        assert!(
            decoded.status.success() && decoded.stderr.is_empty(),
            "{name} did not decode: {}",
            String::from_utf8_lossy(&decoded.stderr)
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs soulfind and ffmpeg: ORF_E2E=1 SOULFIND_BIN=…"]
async fn seeks_inside_at_and_past_the_frontier_of_a_slow_peer() {
    let net = Net::start();
    let music = net.root().join("music");
    let size = 12 * MIB;
    make_music(&music, size);
    let _peer = net
        .engine(PEER, vec![music_root(&music)], |config| {
            config.uploads.speed_limit = 1024;
        })
        .await;
    let d = start_daemon(&net, |config| config.streaming.restart_gap_mib = 2).await;
    let listing = browse_peer(&d.daemon).await;
    let file = find(&listing, "noise.flac");
    let local = std::fs::read(music.join("big").join("noise.flac")).unwrap();
    let info = start_stream(&d, &file, true).await;
    let url = d.client.stream_url(&info);
    let range = |from: usize, len: usize| format!("bytes={from}-{}", from + len - 1);

    // The start is served as it arrives.
    let head = get(&url, Some(&range(0, 4096))).await;
    assert_eq!(head.bytes().await.unwrap().as_ref(), &local[..4096]);

    // Inside what is cached: at once.
    let stream_id = info.id.clone();
    wait_for("2 MiB in the cache", 30, async || {
        d.client.stream(&stream_id).await.unwrap().buffered > 2 * MIB as u64
    })
    .await;
    let started = Instant::now();
    let inside = get(&url, Some(&range(MIB, 4096))).await;
    assert_eq!(
        inside.bytes().await.unwrap().as_ref(),
        &local[MIB..MIB + 4096]
    );
    assert!(started.elapsed() < Duration::from_secs(2));

    // At the frontier: waits for the transfer to get there.
    let buffered = usize::try_from(d.client.stream(&stream_id).await.unwrap().buffered).unwrap();
    let at = get(&url, Some(&range(buffered, 4096))).await;
    assert_eq!(
        at.bytes().await.unwrap().as_ref(),
        &local[buffered..buffered + 4096]
    );

    // Far past it: the transfer restarts there, so the answer does not wait for 6 MiB.
    let far = 11 * MIB;
    let started = Instant::now();
    let past = get(&url, Some(&range(far, 4096))).await;
    let past = past.bytes().await;
    assert_eq!(past.unwrap().as_ref(), &local[far..far + 4096]);
    assert!(
        started.elapsed() < Duration::from_secs(6),
        "the far seek took {:?}",
        started.elapsed()
    );

    // Whatever the restart skipped is fetched afterwards: the file ends up whole.
    wait_for("the stream to complete", 90, async || {
        d.client.stream(&stream_id).await.unwrap().state == StreamState::Complete
    })
    .await;
    let whole = get(&url, None).await;
    assert!(whole.bytes().await.unwrap().as_ref() == local.as_slice());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs soulfind and ffmpeg: ORF_E2E=1 SOULFIND_BIN=…"]
async fn without_a_free_slot_a_far_seek_waits_for_the_frontier() {
    let net = Net::start();
    let music = net.root().join("music");
    make_music(&music, 4 * MIB);
    let _peer = net
        .engine(PEER, vec![music_root(&music)], |config| {
            config.uploads.speed_limit = 1024;
        })
        .await;
    let d = start_daemon(&net, |config| config.streaming.restart_gap_mib = 1).await;
    let listing = browse_peer(&d.daemon).await;
    let file = find(&listing, "noise.flac");
    let local = std::fs::read(music.join("big").join("noise.flac")).unwrap();
    let info = start_stream(&d, &file, false).await;
    let url = d.client.stream_url(&info);
    let at = 3 * MIB + MIB / 2;
    let past = get(&url, Some(&format!("bytes={at}-{}", at + 4095))).await;
    assert_eq!(past.status(), 206);
    assert_eq!(past.bytes().await.unwrap().as_ref(), &local[at..at + 4096]);
    let all = get(&url, None).await.bytes().await.unwrap();
    assert!(all.as_ref() == local.as_slice());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs soulfind and ffmpeg: ORF_E2E=1 SOULFIND_BIN=…"]
async fn a_peer_that_drops_mid_stream_fails_the_stream_and_a_later_read_resumes() {
    let net = Net::start();
    let music = net.root().join("music");
    let size = 6 * MIB;
    make_music(&music, size);
    let mut peer = PeerProcess::start(&net, &music, 512, "first");
    let d = start_daemon(&net, |_| {}).await;
    let listing = browse_peer(&d.daemon).await;
    let file = find(&listing, "noise.flac");
    let local = std::fs::read(music.join("big").join("noise.flac")).unwrap();
    let info = start_stream(&d, &file, false).await;
    let url = d.client.stream_url(&info);

    let mut response = get(&url, None).await;
    let mut got = 0usize;
    while got < MIB {
        let chunk = response
            .chunk()
            .await
            .unwrap()
            .expect("data before the drop");
        got += chunk.len();
    }
    peer.kill();
    // The body ends early or breaks; it never hangs and is never wrong.
    let ended = tokio::time::timeout(Duration::from_secs(40), async {
        while let Ok(Some(chunk)) = response.chunk().await {
            got += chunk.len();
        }
    })
    .await;
    assert!(ended.is_ok(), "the body hung after the peer dropped");
    assert!(got < size);
    let stream_id = info.id.clone();
    wait_for("the stream to fail", 30, async || {
        d.client.stream(&stream_id).await.unwrap().state == StreamState::Failed
    })
    .await;
    assert!(d.client.stream(&stream_id).await.unwrap().error.is_some());

    // The peer comes back; the next read starts the transfer again.
    let _peer = PeerProcess::start(&net, &music, 0, "second");
    browse_peer(&d.daemon).await;
    let at = 5 * MIB;
    let resumed = get(&url, Some(&format!("bytes={at}-{}", at + 4095))).await;
    assert_eq!(resumed.status(), 206);
    assert_eq!(
        resumed.bytes().await.unwrap().as_ref(),
        &local[at..at + 4096]
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs soulfind and ffmpeg: ORF_E2E=1 SOULFIND_BIN=…"]
async fn a_finished_stream_is_kept_as_a_download() {
    let net = Net::start();
    let music = net.root().join("music");
    make_music(&music, MIB);
    let _peer = net.engine(PEER, vec![music_root(&music)], |_| {}).await;
    let d = start_daemon(&net, |_| {}).await;
    let listing = browse_peer(&d.daemon).await;
    let file = find(&listing, "01 - Tone.flac");
    let local = std::fs::read(music.join("album").join("01 - Tone.flac")).unwrap();
    let info = start_stream(&d, &file, false).await;
    // Not complete yet is a conflict; once the file is whole, keep copies it.
    let id = info.id.clone();
    get(&d.client.stream_url(&info), None)
        .await
        .bytes()
        .await
        .unwrap();
    wait_for("the stream to complete", 30, async || {
        d.client.stream(&id).await.unwrap().state == StreamState::Complete
    })
    .await;
    let kept = d.client.keep_stream(&id).await.unwrap();
    let path = kept.local_path.expect("a local path");
    assert_eq!(std::fs::read(&path).unwrap(), local);
    assert_eq!(
        d.client.stream(&id).await.unwrap().kept.as_deref(),
        Some(path.as_str())
    );
    let record = d.client.transfer(kept.id).await.unwrap();
    assert_eq!(
        (record.path.as_str(), record.user.as_str()),
        (file.path.as_str(), PEER)
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs soulfind and ffmpeg: ORF_E2E=1 SOULFIND_BIN=…"]
async fn an_opensubsonic_client_searches_browses_and_plays() {
    use opensubsonic::{Auth as SubAuth, Client as Sub, Search3Options, StreamOptions};

    let net = Net::start();
    let music = net.root().join("music");
    make_music(&music, MIB);
    let _peer = net.engine(PEER, vec![music_root(&music)], |_| {}).await;
    let d = start_daemon(&net, |_| {}).await;
    browse_peer(&d.daemon).await;

    let sub = Sub::new(&d.base, SubAuth::token("orf", "secret")).unwrap();
    sub.ping().await.unwrap();
    let keyed = Sub::new(&d.base, SubAuth::api_key(KEY)).unwrap();
    keyed.ping().await.unwrap();
    let wrong = Sub::new(&d.base, SubAuth::token("orf", "nope")).unwrap();
    assert!(wrong.ping().await.is_err());

    // A search takes its time on a young network: ask until the peer answers.
    let mut result = None;
    for _ in 0..30 {
        let found = sub.search3("tone", &Search3Options::new()).await.unwrap();
        if found.song.len() >= 4 {
            result = Some(found);
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let result = result.expect("the search found the peer's songs");
    let flac = result
        .song
        .iter()
        .find(|song| song.title == "Tone" && song.suffix.as_deref() == Some("flac"))
        .expect("the flac");
    assert_eq!(flac.artist.as_deref(), Some(PEER));
    assert!(!result.album.is_empty());

    // The folder is an album; the directory lists the same songs and the cover.
    let folder = flac.parent.clone().expect("a parent folder");
    let album = sub.get_album(&folder).await.unwrap();
    assert_eq!(album.song.len(), 4);
    let directory = sub.get_music_directory(&folder).await.unwrap();
    assert_eq!(directory.child.len(), 4);
    let song = sub.get_song(&flac.id).await.unwrap();
    assert_eq!(song.size, flac.size);

    let local = std::fs::read(music.join("album").join("01 - Tone.flac")).unwrap();
    let played = sub.stream(&flac.id, &StreamOptions::new()).await.unwrap();
    assert!(played.as_ref() == local.as_slice());
    let cover = sub.get_cover_art(&folder, None).await.unwrap();
    assert!(cover.as_ref() == std::fs::read(music.join("album").join("cover.png")).unwrap());

    // XML for the clients that ask for it.
    let xml = http()
        .get(format!(
            "{}/rest/getMusicDirectory.view?u=orf&p=secret&id={folder}",
            d.base
        ))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(xml.contains("<subsonic-response") && xml.contains("status=\"ok\""));
    assert!(xml.contains("<child"));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs soulfind and ffmpeg: ORF_E2E=1 SOULFIND_BIN=…"]
async fn a_moov_at_the_end_m4a_is_held_until_it_is_whole_and_says_so() {
    let net = Net::start();
    let music = net.root().join("music");
    make_music(&music, MIB);
    // A minute of noise: about a megabyte, which a slow peer takes seconds to send.
    let status = Command::new("ffmpeg")
        .args(["-y", "-v", "error", "-f", "lavfi", "-i"])
        .arg("anoisesrc=d=60:c=white:r=44100:a=0.3")
        .args(["-c:a", "aac", "-b:a", "128k"])
        .arg(music.join("album").join("05 - Long.m4a"))
        .status()
        .unwrap();
    assert!(status.success());
    let _peer = net
        .engine(PEER, vec![music_root(&music)], |config| {
            config.uploads.speed_limit = 256;
        })
        .await;
    let d = start_daemon(&net, |_| {}).await;
    let listing = browse_peer(&d.daemon).await;
    let file = find(&listing, "05 - Long.m4a");
    let local = std::fs::read(music.join("album").join("05 - Long.m4a")).unwrap();
    let info = start_stream(&d, &file, false).await;
    let url = d.client.stream_url(&info);
    let id = info.id.clone();

    // A read waits for the whole file; the answer says it is not progressive.
    let first = get(&url, Some("bytes=0-1023")).await;
    assert_eq!(first.status(), 206);
    assert!(!first.headers().contains_key("x-orf-progressive"));
    assert_eq!(first.bytes().await.unwrap().as_ref(), &local[..1024]);
    let done = d.client.stream(&id).await.unwrap();
    assert_eq!(done.state, StreamState::Complete);
    assert_eq!(done.downloaded, local.len() as u64);
}
