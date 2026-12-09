// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! End to end: `orf` against a local soulfind server and a Nicotine+ peer. Nothing here touches
//! the real Soulseek network.
//!
//! The tests are `#[ignore]`d, because they need two programs that `cargo test` does not build.
//! Run them with `ORF_E2E=1 just e2e`, which builds soulfind at the commit soulseek-rs's CI pins
//! (`scripts/build-soulfind.sh`) and passes it in `SOULFIND_BIN`. Nicotine+ is the `nicotine`
//! on `PATH`, or `NICOTINE_BIN`; CI installs the pinned release with
//! `pip install --no-deps nicotine-plus==3.3.11` (without its PyGObject dependency, which
//! `--headless` never imports).
//!
//! The peer is Nicotine+ itself rather than a second soulseek-rs-lib client, so what is tested is
//! interoperability with a client that is not built on the same protocol code.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use orf_api::client::{Auth, Client};
use orf_api::v1::{EnqueueFile, EnqueueRequest, TransferInfo};
use orf_api::{SearchHit, SharedFile, TransferState, TransferUpdate};
use orf_core::shares::{PermissionLevel, ShareRootConfig};
use orf_core::store::{ListKind, Store, UserEntry};
use orf_core::{Config, Engine, EngineEvent, RoomEvent};
use serde_json::{Value, json};
use tokio::sync::broadcast;

const ENABLE: &str = "ORF_E2E";
const SHARED_NAME: &str = "orf_e2e_sample.bin";
const SHARED_QUERY: &str = "orf e2e sample";
const PEER: &str = "orf_e2e_peer";
const ME: &str = "orf_e2e_me";
const PASSWORD: &str = "orf-e2e-password";

// Exit codes of the `orf` binary (see `exit.rs`).
const EXIT_NO_RESULTS: i32 = 4;
const EXIT_LOGIN_REJECTED: i32 = 8;

fn require_enabled() {
    assert!(
        std::env::var(ENABLE).is_ok_and(|value| value == "1"),
        "these tests need soulfind and Nicotine+: run them with `{ENABLE}=1 just e2e`"
    );
}

fn env_path(name: &str) -> PathBuf {
    let value =
        std::env::var_os(name).unwrap_or_else(|| panic!("{name} is not set; `just e2e` sets it"));
    PathBuf::from(value)
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// A deterministic, incompressible-looking payload large enough to span many progress updates.
fn payload() -> Vec<u8> {
    payload_of(2 * 1024 * 1024)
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

/// Kills the child on drop, and shows its log if the test is failing.
struct Process {
    child: Child,
    name: &'static str,
    log: PathBuf,
}

impl Process {
    fn spawn(name: &'static str, mut command: Command, log: PathBuf) -> Self {
        let out = std::fs::File::create(&log).unwrap();
        command
            .stdout(out.try_clone().unwrap())
            .stderr(out)
            .stdin(Stdio::null());
        let child = command
            .spawn()
            .unwrap_or_else(|error| panic!("cannot start {name}: {error}"));
        Self { child, name, log }
    }

    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    fn assert_running(&mut self) {
        if let Some(status) = self.child.try_wait().unwrap() {
            panic!("{} exited early ({status}):\n{}", self.name, self.log());
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if std::thread::panicking() {
            eprintln!("--- {} log ---\n{}", self.name, self.log());
        }
    }
}

struct Network {
    dir: tempfile::TempDir,
    server_port: u16,
    shared: Vec<u8>,
    _soulfind: Process,
    _peer: Option<Process>,
}

impl Network {
    /// Starts soulfind, then a Nicotine+ headless peer that shares one file.
    fn start() -> Self {
        Self::launch(true)
    }

    /// Starts soulfind alone.
    fn server_only() -> Self {
        Self::launch(false)
    }

    fn launch(with_peer: bool) -> Self {
        require_enabled();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        let server_port = free_port();
        let mut soulfind = Process::spawn(
            "soulfind",
            {
                let mut command = Command::new(env_path("SOULFIND_BIN"));
                command
                    .args(["-p", &server_port.to_string(), "-d"])
                    .arg(root.join("soulfind.db"));
                command
            },
            root.join("soulfind.log"),
        );
        wait_for_port(server_port, &mut soulfind);

        // Nothing here may reach for a router: the settings file of the test's home turns the
        // port mapping off (the environment cannot, for NAT-PMP).
        let settings = root.join("home").join("config").join("orf");
        std::fs::create_dir_all(&settings).unwrap();
        std::fs::write(
            settings.join("orf.toml"),
            "[network]\nupnp = false\nnat_pmp = false\nport_check = false\n",
        )
        .unwrap();

        let shared = payload();
        let share_dir = root.join("share");
        std::fs::create_dir_all(&share_dir).unwrap();
        std::fs::write(share_dir.join(SHARED_NAME), &shared).unwrap();
        let peer = with_peer.then(|| start_nicotine(root, server_port, &share_dir));

        Self {
            dir,
            server_port,
            shared,
            _soulfind: soulfind,
            _peer: peer,
        }
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    /// `orf` as the user `username`, with settings from the environment and the settings file
    /// of the test's home (see [`Network::launch`]).
    fn orf_command(&self, username: &str, password: &str, args: &[&str]) -> Command {
        let home = self.root().join("home");
        let mut command = Command::new(env!("CARGO_BIN_EXE_orf"));
        command
            .args(args)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("HOME", &home)
            .env("ORF_SERVER", format!("127.0.0.1:{}", self.server_port))
            .env("ORF_USERNAME", username)
            .env("ORF_PASSWORD", password)
            .env("ORF_LISTEN_PORT", free_port().to_string())
            .env("ORF_DOWNLOAD_DIR", self.root().join("default-downloads"));
        command
    }

    /// Runs `orf` as the user `username` to the end.
    fn orf(&self, username: &str, password: &str, args: &[&str]) -> Output {
        self.orf_command(username, password, args).output().unwrap()
    }

    /// Searches until the peer has answered: it needs a few seconds to log in and scan.
    fn find_shared_file(&self) -> SearchHit {
        self.find_file(SHARED_QUERY, SHARED_NAME)
    }

    /// Searches for `query` until a hit's path ends with `suffix`.
    fn find_file(&self, query: &str, suffix: &str) -> SearchHit {
        let deadline = Instant::now() + Duration::from_secs(90);
        loop {
            let output = self.orf(ME, PASSWORD, &["search", query, "--timeout", "3", "--json"]);
            if output.status.success() {
                let hits = json_lines::<SearchHit>(&output);
                if let Some(hit) = hits.into_iter().find(|hit| hit.path.ends_with(suffix)) {
                    return hit;
                }
            }
            assert!(
                Instant::now() < deadline,
                "the peer never answered a search; last attempt: {}",
                describe(&output)
            );
        }
    }
}

/// Writes the settings of a Nicotine+ peer named `login` that sits `dir`; `transfers` are the
/// lines of its `[transfers]` section. Returns the settings file and the data directory.
fn nicotine_files(
    dir: &Path,
    server_port: u16,
    login: &str,
    transfers: &str,
) -> (PathBuf, PathBuf) {
    std::fs::create_dir_all(dir).unwrap();
    let peer_port = free_port();
    let config = dir.join("nicotine-config");
    std::fs::write(
        &config,
        format!(
            "[server]\n\
             server = ('127.0.0.1', {server_port})\n\
             login = {login}\n\
             passw = {PASSWORD}\n\
             auto_connect_startup = True\n\
             upnp = False\n\
             portrange = ({peer_port}, {peer_port})\n\
             \n\
             [transfers]\n\
             rescanonstartup = True\n\
             {transfers}\n\
             \n\
             [ui]\n\
             trayicon = False\n"
        ),
    )
    .unwrap();
    let data = dir.join("nicotine-data");
    std::fs::create_dir_all(&data).unwrap();
    (config, data)
}

fn start_nicotine(root: &Path, server_port: u16, share_dir: &Path) -> Process {
    let (config, data) = nicotine_files(
        root,
        server_port,
        PEER,
        &format!("shared = [('e2e', '{}')]", share_dir.display()),
    );
    let nicotine = std::env::var_os("NICOTINE_BIN").unwrap_or_else(|| "nicotine".into());
    let mut command = Command::new(nicotine);
    command
        .args(["--headless", "--config"])
        .arg(&config)
        .arg("--user-data")
        .arg(&data)
        .env("HOME", root.join("nicotine-home"))
        .env("XDG_DATA_HOME", root.join("nicotine-home"))
        .env("XDG_CONFIG_HOME", root.join("nicotine-home"));
    let mut peer = Process::spawn("nicotine", command, root.join("nicotine.log"));

    // It prints this once its listener is up and the share scan is done.
    let deadline = Instant::now() + Duration::from_secs(60);
    while !peer.log().contains("Rescan complete") {
        peer.assert_running();
        assert!(
            Instant::now() < deadline,
            "Nicotine+ did not finish starting:\n{}",
            peer.log()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    peer
}

fn wait_for_port(port: u16, process: &mut Process) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        process.assert_running();
        assert!(
            Instant::now() < deadline,
            "{} never listened on {port}",
            process.name
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn json_lines<T: serde::de::DeserializeOwned>(output: &Output) -> Vec<T> {
    BufReader::new(output.stdout.as_slice())
        .lines()
        .map(|line| {
            let line = line.unwrap();
            serde_json::from_str(&line).unwrap_or_else(|error| panic!("not JSON ({error}): {line}"))
        })
        .collect()
}

fn describe(output: &Output) -> String {
    format!(
        "{}\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
#[ignore = "needs soulfind and Nicotine+: ORF_E2E=1 just e2e"]
fn get_downloads_a_file_from_a_nicotine_peer_byte_for_byte() {
    let network = Network::start();
    let hit = network.find_shared_file();
    assert_eq!(hit.user, PEER);
    assert_eq!(hit.size, network.shared.len() as u64);

    // The size is not passed: `orf get` has to find it in the peer's share listing.
    let target = network.root().join("downloads");
    let output = network.orf(
        ME,
        PASSWORD,
        &[
            "get",
            &hit.user,
            &hit.path,
            "--dir",
            target.to_str().unwrap(),
            "--timeout",
            "60",
        ],
    );
    assert!(
        output.status.success(),
        "orf get failed: {}",
        describe(&output)
    );

    let file = target.join(SHARED_NAME);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        file.to_str().unwrap()
    );
    assert!(
        std::fs::read(&file).unwrap() == network.shared,
        "the downloaded bytes differ"
    );
    let leftovers: Vec<_> = std::fs::read_dir(&target)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(leftovers, [SHARED_NAME], "no partial file may stay behind");
}

#[test]
#[ignore = "needs soulfind and Nicotine+: ORF_E2E=1 just e2e"]
fn get_with_json_prints_every_state_change_ending_in_completed() {
    let network = Network::start();
    let hit = network.find_shared_file();
    let target = network.root().join("json-downloads");

    let output = network.orf(
        ME,
        PASSWORD,
        &[
            "get",
            &hit.user,
            &hit.path,
            "--size",
            &hit.size.to_string(),
            "--dir",
            target.to_str().unwrap(),
            "--json",
        ],
    );
    assert!(
        output.status.success(),
        "orf get failed: {}",
        describe(&output)
    );

    let updates = json_lines::<TransferUpdate>(&output);
    let last = updates.last().expect("at least the final update");
    assert!(
        matches!(&last.state, TransferState::Completed { file } if file.ends_with(SHARED_NAME)),
        "{last:?}"
    );
    assert_eq!(
        updates
            .iter()
            .filter(|update| update.state.is_terminal())
            .count(),
        1
    );
    assert!(
        updates
            .iter()
            .all(|update| update.user == PEER && update.id == last.id)
    );
    assert_eq!(
        std::fs::read(target.join(SHARED_NAME)).unwrap(),
        network.shared
    );
}

#[test]
#[ignore = "needs soulfind and Nicotine+: ORF_E2E=1 just e2e"]
fn get_of_a_file_the_peer_does_not_share_exits_with_no_results() {
    let network = Network::start();
    let hit = network.find_shared_file();
    let output = network.orf(
        ME,
        PASSWORD,
        &[
            "get",
            &hit.user,
            "e2e\\nothing_here.bin",
            "--dir",
            network.root().to_str().unwrap(),
        ],
    );
    assert_eq!(
        output.status.code(),
        Some(EXIT_NO_RESULTS),
        "{}",
        describe(&output)
    );
}

#[test]
#[ignore = "needs soulfind and Nicotine+: ORF_E2E=1 just e2e"]
fn a_search_nobody_answers_exits_with_no_results() {
    let network = Network::server_only();
    let output = network.orf(
        ME,
        PASSWORD,
        &["search", "zzqx nothing matches this", "--timeout", "2"],
    );
    assert_eq!(
        output.status.code(),
        Some(EXIT_NO_RESULTS),
        "{}",
        describe(&output)
    );
    assert!(output.stdout.is_empty());
}

#[test]
#[ignore = "needs soulfind and Nicotine+: ORF_E2E=1 just e2e"]
fn login_succeeds_and_a_wrong_password_is_refused_with_its_own_exit_code() {
    let network = Network::server_only();
    // soulfind registers a name on its first login and checks the password after.
    let first = network.orf("orf_e2e_login", PASSWORD, &["login", "--json"]);
    assert!(first.status.success(), "{}", describe(&first));
    assert!(String::from_utf8_lossy(&first.stdout).contains("orf_e2e_login"));

    let wrong = network.orf("orf_e2e_login", "not-the-password", &["login"]);
    assert_eq!(
        wrong.status.code(),
        Some(EXIT_LOGIN_REJECTED),
        "{}",
        describe(&wrong)
    );
}

#[test]
#[ignore = "needs soulfind and Nicotine+: ORF_E2E=1 just e2e"]
fn a_one_shot_login_leaves_the_shares_alone_unless_asked() {
    let network = Network::server_only();
    let database = network.root().join("one-shot.db");
    let share = network.root().join("share");
    let login = |extra: &[&str]| {
        let mut args = extra.to_vec();
        args.push("login");
        let mut command = network.orf_command("orf_e2e_oneshot", PASSWORD, &args);
        command
            .env("ORF_DATABASE", &database)
            .env("ORF_SHARED_DIRS", &share);
        command.output().unwrap()
    };
    let plain = login(&[]);
    assert!(plain.status.success(), "{}", describe(&plain));
    assert!(
        !database.exists(),
        "a plain login opened the share database"
    );

    let sharing = login(&["--share"]);
    assert!(sharing.status.success(), "{}", describe(&sharing));
    assert!(database.exists(), "--share did not open the share database");
}

// ---------------------------------------------------------------------------------------------
// M1: sharing, uploads, messages and rooms, against Nicotine+ driven through pynicotine.
// ---------------------------------------------------------------------------------------------

const DRIVER: &str = "tests/nicotine_driver.py";
const WAIT: Duration = Duration::from_secs(60);

/// The Python that runs Nicotine+: the interpreter of the `nicotine` script, which is the one
/// whose environment has pynicotine in it.
fn nicotine_python() -> PathBuf {
    let nicotine = std::env::var_os("NICOTINE_BIN").unwrap_or_else(|| "nicotine".into());
    let script = if Path::new(&nicotine).components().count() > 1 {
        PathBuf::from(nicotine)
    } else {
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .map(|dir| dir.join(&nicotine))
            .find(|candidate| candidate.is_file())
            .unwrap_or_else(|| panic!("no {nicotine:?} on PATH; set NICOTINE_BIN"))
    };
    let text = std::fs::read_to_string(&script).unwrap_or_default();
    let line = text.lines().next().unwrap_or_default();
    let mut words = line.trim_start_matches("#!").split_whitespace();
    match (words.next(), words.next()) {
        (Some(env), Some(python)) if env.ends_with("/env") => PathBuf::from(python),
        (Some(python), _) => PathBuf::from(python),
        _ => PathBuf::from("python3"),
    }
}

/// A Nicotine+ peer run by `nicotine_driver.py`: commands in, events out.
struct Driver {
    child: Child,
    stdin: ChildStdin,
    events: Arc<Mutex<Vec<Value>>>,
    log: Arc<Mutex<String>>,
    name: String,
}

impl Driver {
    /// Starts the peer `login`, with `transfers` as the lines of its `[transfers]` section, and
    /// waits until it is logged in.
    fn start(network: &Network, login: &str, transfers: &str) -> Self {
        let dir = network.root().join(format!("driver-{login}"));
        let (config, data) = nicotine_files(&dir, network.server_port, login, transfers);
        let mut child = Command::new(nicotine_python())
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join(DRIVER))
            .arg("--config")
            .arg(&config)
            .arg("--user-data")
            .arg(&data)
            .env("HOME", dir.join("home"))
            .env("XDG_DATA_HOME", dir.join("home"))
            .env("XDG_CONFIG_HOME", dir.join("home"))
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("cannot start the Nicotine+ driver");
        let stdin = child.stdin.take().unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::new(Mutex::new(String::new()));
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        for (stream, is_stdout) in [
            (Box::new(stdout) as Box<dyn std::io::Read + Send>, true),
            (Box::new(stderr), false),
        ] {
            let (events, log) = (events.clone(), log.clone());
            std::thread::spawn(move || {
                for line in BufReader::new(stream).lines().map_while(Result::ok) {
                    match line.strip_prefix("@@").filter(|_| is_stdout) {
                        Some(json) => match serde_json::from_str(json) {
                            Ok(event) => events.lock().unwrap().push(event),
                            Err(error) => log
                                .lock()
                                .unwrap()
                                .push_str(&format!("bad event {error}: {line}\n")),
                        },
                        None => {
                            let mut log = log.lock().unwrap();
                            log.push_str(&line);
                            log.push('\n');
                        }
                    }
                }
            });
        }
        let driver = Self {
            child,
            stdin,
            events,
            log,
            name: login.to_owned(),
        };
        driver.wait("login", |event| event["event"] == "ready");
        driver
    }

    fn send(&mut self, command: &Value) {
        writeln!(self.stdin, "{command}").unwrap();
        self.stdin.flush().unwrap();
    }

    /// How many events there are so far; [`Driver::wait_after`] looks only past that.
    fn mark(&self) -> usize {
        self.events.lock().unwrap().len()
    }

    fn wait(&self, what: &str, matches: impl Fn(&Value) -> bool) -> Value {
        self.wait_after(0, what, matches)
    }

    fn wait_after(&self, mark: usize, what: &str, matches: impl Fn(&Value) -> bool) -> Value {
        self.wait_within(WAIT, mark, what, matches)
    }

    fn wait_within(
        &self,
        timeout: Duration,
        mark: usize,
        what: &str,
        matches: impl Fn(&Value) -> bool,
    ) -> Value {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(event) = self
                .events
                .lock()
                .unwrap()
                .iter()
                .skip(mark)
                .find(|e| matches(e))
            {
                return event.clone();
            }
            assert!(
                Instant::now() < deadline,
                "{}: no {what} within {timeout:?}\nevents: {:#?}\nlog:\n{}",
                self.name,
                self.events.lock().unwrap(),
                self.log.lock().unwrap()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Asks Nicotine+ for `user`'s share list until one with files in it (or locked ones, with
    /// `locked`) arrives: a peer that has just started has not finished scanning.
    fn browse(&mut self, user: &str) -> (Vec<String>, Vec<String>) {
        let deadline = Instant::now() + Duration::from_secs(90);
        loop {
            let mark = self.mark();
            self.send(&json!({"cmd": "browse", "user": user}));
            let event = self.wait_within(Duration::from_secs(15), mark, "a share list", |event| {
                event["event"] == "browse" && event["user"] == user
            });
            let paths = |key: &str| -> Vec<String> {
                event[key]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|file| file["path"].as_str().unwrap().to_owned())
                    .collect()
            };
            let (open, locked) = (paths("files"), paths("locked"));
            if !(open.is_empty() && locked.is_empty()) || Instant::now() > deadline {
                return (open, locked);
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        let _ = writeln!(self.stdin, r#"{{"cmd": "quit"}}"#);
        let _ = self.stdin.flush();
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.child.try_wait().ok().flatten().is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        if std::thread::panicking() {
            eprintln!(
                "--- {} log ---\n{}\n--- {} events ---\n{:#?}",
                self.name,
                self.log.lock().unwrap(),
                self.name,
                self.events.lock().unwrap()
            );
        }
    }
}

/// An `orf` engine in this process, logged in as `ME`, sharing what it is told to.
struct Orf {
    engine: Engine,
    events: broadcast::Receiver<EngineEvent>,
    store: Arc<Store>,
}

impl Orf {
    /// Logs in and shares `roots`, scanned before the login so that the server hears the counts.
    async fn start(
        network: &Network,
        roots: Vec<ShareRootConfig>,
        tweak: impl FnOnce(&mut Config),
    ) -> Self {
        let home = network.root().join("orf-home");
        std::fs::create_dir_all(&home).unwrap();
        let mut config = Config {
            server: format!("127.0.0.1:{}", network.server_port),
            username: Some(ME.to_owned()),
            password: Some(PASSWORD.to_owned()),
            listen_port: free_port(),
            download_dir: home.join("downloads"),
            database: Some(home.join("orf.db")),
            ..Config::default()
        };
        config.shares.roots = roots;
        config.shares.scan_on_startup = false;
        config.shares.watch = false;
        config.network.upnp = false;
        config.network.nat_pmp = false;
        config.network.port_check = false;
        tweak(&mut config);
        let engine = Engine::new(config);
        let events = engine.subscribe();
        let store = engine.store().await.unwrap();
        let report = engine.rescan_shares().await.unwrap();
        assert_eq!(report.unreadable_roots, 0);
        engine.connect().await.unwrap();
        Self {
            engine,
            events,
            store,
        }
    }

    /// Waits for an engine event `pick` is interested in.
    async fn wait<T>(&mut self, what: &str, mut pick: impl FnMut(&EngineEvent) -> Option<T>) -> T {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            match tokio::time::timeout_at(deadline, self.events.recv()).await {
                Ok(Ok(event)) => {
                    if let Some(found) = pick(&event) {
                        return found;
                    }
                }
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => {}
                Ok(Err(error)) => {
                    panic!("the engine's events ended while waiting for {what}: {error}")
                }
                Err(_) => panic!("no {what} within {WAIT:?}"),
            }
        }
    }

    /// Searches until `matches` finds a response, retrying while the peer is still starting up.
    async fn search_until(&self, query: &str, matches: impl Fn(&SearchHit) -> bool) -> SearchHit {
        let deadline = Instant::now() + Duration::from_secs(90);
        loop {
            let mut stream = self.engine.search(query, Duration::from_secs(3)).unwrap();
            while let Some(response) = stream.next().await {
                if let Some(hit) = response.unwrap().hits().find(&matches) {
                    return hit;
                }
            }
            assert!(Instant::now() < deadline, "no answer for {query:?}");
        }
    }

    /// Browses `user` until the list has files.
    async fn browse_until_files(&self, user: &str) -> orf_api::SharedListing {
        let deadline = Instant::now() + Duration::from_secs(90);
        loop {
            if let Ok(listing) = self.engine.browse(user, Duration::from_secs(15)).await
                && !(listing.files.is_empty() && listing.locked_files.is_empty())
            {
                return listing;
            }
            assert!(Instant::now() < deadline, "{user} never shared anything");
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
}

fn root(path: &Path, name: &str, level: PermissionLevel) -> ShareRootConfig {
    ShareRootConfig {
        path: path.to_owned(),
        name: Some(name.to_owned()),
        level,
    }
}

/// A folder with one file, whose name is two words so a search can find it.
fn folder_with(dir: &Path, folder: &str, file: &str, size: usize) -> (PathBuf, Vec<u8>) {
    let path = dir.join(folder);
    std::fs::create_dir_all(&path).unwrap();
    let bytes = payload_of(size);
    std::fs::write(path.join(file), &bytes).unwrap();
    (path, bytes)
}

fn paths_ending(paths: &[String], file: &str) -> bool {
    paths.iter().any(|path| path.ends_with(file))
}

fn shared_paths(files: &[SharedFile]) -> Vec<String> {
    files.iter().map(|file| file.path.clone()).collect()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs soulfind and Nicotine+: ORF_E2E=1 just e2e"]
async fn search_finds_the_other_side_in_both_directions() {
    let network = Network::server_only();
    let (orf_dir, _) = folder_with(network.root(), "orf-share", "orf_tune_e2e.bin", 3000);
    let (peer_dir, _) = folder_with(network.root(), "peer-share", "peer_song_e2e.bin", 4000);
    let orf = Orf::start(
        &network,
        vec![root(&orf_dir, "orfmusic", PermissionLevel::Public)],
        |_| {},
    )
    .await;
    let mut peer = Driver::start(
        &network,
        PEER,
        &format!("shared = [('peermusic', '{}')]", peer_dir.display()),
    );

    // orf searches Nicotine+.
    let hit = orf
        .search_until("peer song", |hit| hit.path.ends_with("peer_song_e2e.bin"))
        .await;
    assert_eq!((hit.user.as_str(), hit.size), (PEER, 4000));

    // Nicotine+ searches orf.
    let mark = peer.mark();
    peer.send(&json!({"cmd": "search", "term": "orf tune", "user": ME}));
    let started = peer.wait_after(mark, "the search token", |e| e["event"] == "search_started");
    let response = peer.wait_after(mark, "orf's answer", |e| {
        e["event"] == "search_response" && e["token"] == started["token"]
    });
    assert_eq!(response["user"], ME);
    let files: Vec<&str> = response["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert_eq!(files, ["orfmusic\\orf_tune_e2e.bin"]);
    assert_eq!(response["files"][0]["size"], 3000);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs soulfind and Nicotine+: ORF_E2E=1 just e2e"]
async fn nicotine_downloads_from_orf_and_a_banned_user_is_refused() {
    let network = Network::server_only();
    let (dir, first) = folder_with(network.root(), "orf-share", "first_e2e.bin", 300_000);
    std::fs::write(dir.join("second_e2e.bin"), b"never sent").unwrap();
    let orf = Orf::start(
        &network,
        vec![root(&dir, "orfmusic", PermissionLevel::Public)],
        |_| {},
    )
    .await;
    let mut peer = Driver::start(&network, PEER, "");
    let downloads = network.root().join("peer-downloads");

    peer.send(&json!({
        "cmd": "download", "user": ME, "path": "orfmusic\\first_e2e.bin",
        "size": first.len(), "folder": downloads,
    }));
    peer.wait("the download to finish", |e| {
        e["event"] == "transfer"
            && e["kind"] == "download"
            && e["path"] == "orfmusic\\first_e2e.bin"
            && e["status"] == "Finished"
    });
    assert!(std::fs::read(downloads.join("first_e2e.bin")).unwrap() == first);

    // Ban Nicotine+'s user, and ask again: the refusal reaches Nicotine+ as the transfer's state.
    orf.store
        .add_list_entry(ListKind::BannedUsers, PEER, "e2e", 0)
        .unwrap();
    orf.engine.refresh_lists().await.unwrap();
    let mark = peer.mark();
    peer.send(&json!({
        "cmd": "download", "user": ME, "path": "orfmusic\\second_e2e.bin",
        "size": 10, "folder": downloads,
    }));
    let refused = peer.wait_after(mark, "the ban reaching Nicotine+", |e| {
        e["event"] == "transfer"
            && e["kind"] == "download"
            && e["path"] == "orfmusic\\second_e2e.bin"
            && e["status"] == "Banned"
    });
    assert_eq!(refused["user"], ME);
    assert!(!downloads.join("second_e2e.bin").exists());
}

/// The files of a buddy-only share, as a stranger and as a buddy see them.
async fn buddy_share_visibility(reveal: bool) {
    let network = Network::server_only();
    let (open, _) = folder_with(network.root(), "open", "open_e2e.bin", 1000);
    let (club, _) = folder_with(network.root(), "club", "club_e2e.bin", 2000);
    let orf = Orf::start(
        &network,
        vec![
            root(&open, "open", PermissionLevel::Public),
            root(&club, "club", PermissionLevel::Buddy),
        ],
        |config| config.shares.reveal_buddy = reveal,
    )
    .await;
    let mut peer = Driver::start(&network, PEER, "");

    // A stranger: the buddy files are locked when revealed, absent when not.
    let (files, locked) = peer.browse(ME);
    assert!(paths_ending(&files, "open_e2e.bin"), "{files:?}");
    assert!(!paths_ending(&files, "club_e2e.bin"), "{files:?}");
    assert_eq!(paths_ending(&locked, "club_e2e.bin"), reveal, "{locked:?}");

    // A buddy: they are open.
    orf.store.save_user(&UserEntry::buddy(PEER)).unwrap();
    orf.engine.refresh_lists().await.unwrap();
    let (files, locked) = peer.browse(ME);
    assert!(paths_ending(&files, "open_e2e.bin"), "{files:?}");
    assert!(paths_ending(&files, "club_e2e.bin"), "{files:?}");
    assert!(locked.is_empty(), "{locked:?}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs soulfind and Nicotine+: ORF_E2E=1 just e2e"]
async fn a_buddy_only_share_is_locked_to_strangers_and_open_to_buddies() {
    buddy_share_visibility(true).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs soulfind and Nicotine+: ORF_E2E=1 just e2e"]
async fn a_buddy_only_share_that_is_not_revealed_is_invisible_until_the_user_is_a_buddy() {
    buddy_share_visibility(false).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs soulfind and Nicotine+: ORF_E2E=1 just e2e"]
async fn orf_browses_nicotine_and_sees_its_buddy_share_once_nicotine_adds_orf_as_a_buddy() {
    let network = Network::server_only();
    let (open, _) = folder_with(network.root(), "open", "peer_open_e2e.bin", 1000);
    let (club, _) = folder_with(network.root(), "club", "peer_club_e2e.bin", 2000);
    let orf = Orf::start(&network, Vec::new(), |_| {}).await;
    let mut peer = Driver::start(
        &network,
        PEER,
        &format!(
            "shared = [('open', '{}')]\nbuddyshared = [('club', '{}')]\nreveal_buddy_shares = True",
            open.display(),
            club.display()
        ),
    );

    let listing = orf.browse_until_files(PEER).await;
    assert!(paths_ending(
        &shared_paths(&listing.files),
        "peer_open_e2e.bin"
    ));
    assert!(
        paths_ending(&shared_paths(&listing.locked_files), "peer_club_e2e.bin"),
        "{listing:?}"
    );
    assert!(!paths_ending(
        &shared_paths(&listing.files),
        "peer_club_e2e.bin"
    ));

    peer.send(&json!({"cmd": "buddy", "user": ME}));
    peer.wait("the buddy to be added", |e| {
        e["event"] == "buddy_added" && e["user"] == ME
    });
    let listing = orf.browse_until_files(PEER).await;
    assert!(
        paths_ending(&shared_paths(&listing.files), "peer_club_e2e.bin"),
        "{listing:?}"
    );
    assert!(listing.locked_files.is_empty(), "{listing:?}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs soulfind and Nicotine+: ORF_E2E=1 just e2e"]
async fn private_messages_and_room_chat_go_both_ways() {
    let network = Network::server_only();
    let mut orf = Orf::start(&network, Vec::new(), |_| {}).await;
    let mut peer = Driver::start(&network, PEER, "");

    // Private messages.
    orf.engine
        .send_private_message(PEER, "hello from orf")
        .unwrap();
    peer.wait("orf's message", |e| {
        e["event"] == "message" && e["user"] == ME && e["text"] == "hello from orf"
    });
    peer.send(&json!({"cmd": "pm", "user": ME, "text": "hello from Nicotine+"}));
    let text = orf
        .wait("Nicotine+'s message", |event| match event {
            EngineEvent::PrivateMessage { user, text, .. } if user == PEER => Some(text.clone()),
            _ => None,
        })
        .await;
    assert_eq!(text, "hello from Nicotine+");

    // A room: both join it, and each hears the other.
    let room = "orf e2e room";
    orf.engine.join_room(room).unwrap();
    orf.wait("joining the room", |event| {
        matches!(event, EngineEvent::Room(RoomEvent::Joined { room: joined, .. }) if joined == room)
            .then_some(())
    })
    .await;
    peer.send(&json!({"cmd": "join", "room": room}));
    peer.wait("Nicotine+ joining the room", |e| {
        e["event"] == "room_joined" && e["room"] == room
    });

    peer.send(&json!({"cmd": "say", "room": room, "text": "hi room, from Nicotine+"}));
    let said = orf
        .wait("Nicotine+ speaking in the room", |event| match event {
            EngineEvent::Room(RoomEvent::Message {
                room: r,
                username,
                message,
            }) if r == room && username == PEER => Some(message.clone()),
            _ => None,
        })
        .await;
    assert_eq!(said, "hi room, from Nicotine+");

    orf.engine.say_in_room(room, "hi room, from orf").unwrap();
    peer.wait("orf speaking in the room", |e| {
        e["event"] == "room_message"
            && e["room"] == room
            && e["user"] == ME
            && e["text"] == "hi room, from orf"
    });
}

#[test]
#[ignore = "needs soulfind and Nicotine+: ORF_E2E=1 just e2e"]
fn an_interrupted_download_from_nicotine_resumes_where_it_stopped() {
    let network = Network::server_only();
    let size = 4 * 1024 * 1024;
    let (dir, bytes) = folder_with(network.root(), "share", "resume_e2e.bin", size);
    // Slow enough to be stopped half way: about six seconds for the file.
    let _peer = Driver::start(
        &network,
        PEER,
        &format!(
            "shared = [('e2e', '{}')]\nuse_upload_speed_limit = primary\nuploadlimit = 700",
            dir.display()
        ),
    );
    let hit = network.find_file("resume e2e", "resume_e2e.bin");
    let target = network.root().join("resume-downloads");
    let size_arg = size.to_string();
    let args = [
        "get",
        PEER,
        &hit.path,
        "--size",
        &size_arg,
        "--dir",
        target.to_str().unwrap(),
        "--timeout",
        "120",
    ];

    // First attempt: killed once a good part of the file is on disk.
    let mut first = network
        .orf_command(ME, PASSWORD, &args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let part_size = |target: &Path| -> Option<(PathBuf, u64)> {
        std::fs::read_dir(target)
            .ok()?
            .filter_map(Result::ok)
            .find_map(|entry| {
                let path = entry.path();
                (path.extension()? == "part").then(|| {
                    (
                        path.clone(),
                        std::fs::metadata(&path).map_or(0, |m| m.len()),
                    )
                })
            })
    };
    let deadline = Instant::now() + Duration::from_secs(90);
    while part_size(&target).is_none_or(|(_, len)| len < 512 * 1024) {
        assert!(
            first.try_wait().unwrap().is_none(),
            "the first attempt ended before it could be interrupted"
        );
        assert!(Instant::now() < deadline, "no partial file appeared");
        std::thread::sleep(Duration::from_millis(50));
    }
    first.kill().unwrap();
    first.wait().unwrap();
    let (part, kept) = part_size(&target).expect("the partial file stays");
    assert!(0 < kept && kept < size as u64, "{kept} of {size} bytes");
    assert!(!target.join("resume_e2e.bin").exists());

    // Second attempt: continues from the partial file.
    let mut json_args = args.to_vec();
    json_args.push("--json");
    let output = network.orf(ME, PASSWORD, &json_args);
    assert!(output.status.success(), "{}", describe(&output));
    let updates = json_lines::<TransferUpdate>(&output);
    // The library reports the start of the transfer before it says where it continues from.
    let first_running = updates
        .iter()
        .find_map(|update| match update.state {
            TransferState::Running { bytes, .. } if bytes > 0 => Some(bytes),
            _ => None,
        })
        .expect("a running update");
    assert!(
        first_running >= kept,
        "the transfer restarted from {first_running} although {kept} bytes were on disk: {updates:?}"
    );
    assert!(std::fs::read(target.join("resume_e2e.bin")).unwrap() == bytes);
    assert!(
        !part.exists(),
        "the partial file is gone once the download is done"
    );
}

#[test]
#[ignore = "needs soulfind and Nicotine+: ORF_E2E=1 just e2e"]
fn orf_share_and_orf_serve_let_nicotine_download_and_search() {
    let network = Network::server_only();
    let (dir, bytes) = folder_with(network.root(), "cli-share", "served_e2e.bin", 200_000);
    let dir_arg = dir.to_str().unwrap();

    let added = network.orf(ME, PASSWORD, &["share", "add", dir_arg, "--name", "served"]);
    assert!(added.status.success(), "{}", describe(&added));
    let listed = network.orf(ME, PASSWORD, &["share", "list"]);
    let canonical = std::fs::canonicalize(&dir).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&listed.stdout).trim(),
        format!("public\tserved\t{}", canonical.display())
    );
    let scanned = network.orf(ME, PASSWORD, &["share", "rescan"]);
    assert!(scanned.status.success(), "{}", describe(&scanned));
    assert!(
        String::from_utf8_lossy(&scanned.stdout).contains("1 added"),
        "{}",
        describe(&scanned)
    );

    let mut serve = Process::spawn(
        "orf serve",
        network.orf_command(ME, PASSWORD, &["serve"]),
        network.root().join("serve.log"),
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    while !serve.log().contains("serving as") {
        serve.assert_running();
        assert!(
            Instant::now() < deadline,
            "orf serve never logged in:\n{}",
            serve.log()
        );
        std::thread::sleep(Duration::from_millis(100));
    }

    let (peer_dir, _) = folder_with(network.root(), "peer-share", "peer_cli_e2e.bin", 1234);
    let mut peer = Driver::start(
        &network,
        PEER,
        &format!("shared = [('peermusic', '{}')]", peer_dir.display()),
    );
    let downloads = network.root().join("served-downloads");
    peer.send(&json!({
        "cmd": "download", "user": ME, "path": "served\\served_e2e.bin",
        "size": bytes.len(), "folder": downloads,
    }));
    peer.wait("the download from orf serve", |e| {
        e["event"] == "transfer" && e["kind"] == "download" && e["status"] == "Finished"
    });
    assert!(std::fs::read(downloads.join("served_e2e.bin")).unwrap() == bytes);
    assert!(serve.log().contains("upload to"), "{}", serve.log());

    // SIGHUP rescans: a file added now is found by a search.
    std::fs::write(dir.join("later_e2e.bin"), b"added while serving").unwrap();
    let hangup = Command::new("kill")
        .args(["-HUP", &serve.child.id().to_string()])
        .status()
        .unwrap();
    assert!(hangup.success());
    let deadline = Instant::now() + Duration::from_secs(30);
    while !serve.log().contains("rescanned: 1 added") {
        serve.assert_running();
        assert!(
            Instant::now() < deadline,
            "no rescan after SIGHUP:\n{}",
            serve.log()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    let mark = peer.mark();
    peer.send(&json!({"cmd": "search", "term": "later e2e", "user": ME}));
    let started = peer.wait_after(mark, "the search token", |e| e["event"] == "search_started");
    peer.wait_after(mark, "orf's answer", |e| {
        e["event"] == "search_response"
            && e["token"] == started["token"]
            && e["files"][0]["path"] == "served\\later_e2e.bin"
    });

    // `orf browse` lists Nicotine+'s files, from a third user.
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let listing = network.orf("orf_e2e_browser", PASSWORD, &["browse", PEER]);
        if String::from_utf8_lossy(&listing.stdout)
            .contains("open\t1234\t-\tpeermusic\\peer_cli_e2e.bin")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "orf browse never listed the file: {}",
            describe(&listing)
        );
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// A plain `GET` of `path` on `port`, answering the response's text.
fn http_get(port: u16, path: &str, api_key: &str) -> Option<String> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    write!(
        stream,
        "GET {path} HTTP/1.0\r\nHost: localhost\r\nX-API-Key: {api_key}\r\n\r\n"
    )
    .ok()?;
    let mut text = String::new();
    std::io::Read::read_to_string(&mut stream, &mut text).ok()?;
    Some(text)
}

/// Where `orfd` is: next to the `orf` binary of this build (`cargo build -p orfd` puts it there).
fn orfd_binary() -> PathBuf {
    let orf = PathBuf::from(env!("CARGO_BIN_EXE_orf"));
    let orfd = orf.with_file_name("orfd");
    if !orfd.exists() {
        // `cargo test -p orf` does not build the other package's binary.
        let built = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
            .args(["build", "-p", "orfd", "--locked"])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .status()
            .unwrap();
        assert!(built.success(), "cannot build orfd");
    }
    assert!(
        orfd.exists(),
        "{} is missing: `cargo build -p orfd` did not produce it",
        orfd.display()
    );
    orfd
}

/// A virtualenv with slskd-api pinned to the version the API is checked against.
fn slskd_api_python(root: &Path) -> PathBuf {
    if let Some(python) = std::env::var_os("ORF_E2E_SLSKD_API_PYTHON") {
        return PathBuf::from(python);
    }
    let venv = root.join("venv");
    let status = Command::new("python3")
        .args(["-m", "venv"])
        .arg(&venv)
        .status()
        .unwrap();
    assert!(status.success(), "cannot create a virtualenv");
    let python = venv.join("bin").join("python");
    let status = Command::new(&python)
        .args(["-m", "pip", "install", "--quiet", "slskd-api==0.2.4"])
        .status()
        .unwrap();
    assert!(status.success(), "cannot install slskd-api 0.2.4");
    python
}

#[test]
#[ignore = "needs soulfind and Nicotine+: ORF_E2E=1 just e2e"]
fn soularr_s_calls_through_slskd_api_download_a_file_from_orfd() {
    let network = Network::start();
    // The peer needs a few seconds to log in and scan; wait until it answers.
    network.find_shared_file();

    let root = network.root();
    let app = root.join("orfd-app");
    std::fs::create_dir_all(&app).unwrap();
    let api_key = "soularr-e2e-api-key-0123456789";
    std::fs::write(
        app.join("orf.toml"),
        "[network]\nupnp = false\nnat_pmp = false\nport_check = false\n",
    )
    .unwrap();
    std::fs::write(
        app.join("slskd.yml"),
        format!(
            "web:\n  authentication:\n    api_keys:\n      soularr:\n        key: {api_key}\n        role: readwrite\n"
        ),
    )
    .unwrap();
    let http_port = free_port();
    let downloads = root.join("orfd-downloads");
    let mut command = Command::new(orfd_binary());
    command
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", root.join("orfd-home"))
        .env("SLSKD_APP_DIR", &app)
        .env("SLSKD_HTTP_PORT", http_port.to_string())
        .env("SLSKD_USERNAME", "admin")
        .env("SLSKD_PASSWORD", "admin-e2e-password")
        .env("ORF_SERVER", format!("127.0.0.1:{}", network.server_port))
        .env("ORF_USERNAME", ME)
        .env("ORF_PASSWORD", PASSWORD)
        .env("ORF_LISTEN_PORT", free_port().to_string())
        .env("ORF_DOWNLOAD_DIR", &downloads);
    let mut orfd = Process::spawn("orfd", command, root.join("orfd.log"));
    wait_for_port(http_port, &mut orfd);

    // The session must be up before Soularr's first search.
    let deadline = Instant::now() + Duration::from_secs(30);
    while !http_get(http_port, "/api/orf/v1/session", api_key)
        .is_some_and(|text| text.contains("\"connected\":true"))
    {
        orfd.assert_running();
        assert!(
            Instant::now() < deadline,
            "orfd never logged in:\n{}",
            orfd.log()
        );
        std::thread::sleep(Duration::from_millis(200));
    }

    let python = slskd_api_python(root);
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("soularr_sequence.py");
    let output = Command::new(&python)
        .arg(&script)
        .arg(format!("http://127.0.0.1:{http_port}"))
        .arg(api_key)
        .arg(SHARED_QUERY)
        .arg(SHARED_NAME)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "Soularr's call sequence failed: {}\n--- orfd log ---\n{}",
        describe(&output),
        orfd.log()
    );

    let found = std::fs::read_dir(&downloads)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .flat_map(|path| {
            if path.is_dir() {
                std::fs::read_dir(path)
                    .unwrap()
                    .flatten()
                    .map(|e| e.path())
                    .collect::<Vec<_>>()
            } else {
                vec![path]
            }
        })
        .find(|path| path.file_name().is_some_and(|name| name == SHARED_NAME))
        .expect("the downloaded file is in the download directory");
    assert!(
        std::fs::read(found).unwrap() == network.shared,
        "the downloaded bytes differ"
    );
}

/// The API key the daemons of these tests accept.
const DAEMON_KEY: &str = "orf-e2e-daemon-api-key-0123456789";

/// `orfd` logged in as `ME`, with its settings, database and downloads under the network's
/// directory, so that a second daemon started after the first is gone finds what it left.
struct Daemon {
    process: Process,
    client: Client,
    downloads: PathBuf,
}

impl Daemon {
    /// Starts the daemon (the `run`-th of the test) and waits until it is logged in.
    async fn start(network: &Network, run: u32) -> Self {
        let root = network.root();
        let app = root.join("orfd-app");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::write(
            app.join("orf.toml"),
            "[network]\nupnp = false\nnat_pmp = false\nport_check = false\n",
        )
        .unwrap();
        std::fs::write(
            app.join("slskd.yml"),
            format!(
                "web:\n  authentication:\n    api_keys:\n      e2e:\n        key: {DAEMON_KEY}\n        role: readwrite\n"
            ),
        )
        .unwrap();
        let http_port = free_port();
        let downloads = root.join("orfd-downloads");
        let mut command = Command::new(orfd_binary());
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", root.join("orfd-home"))
            .env("SLSKD_APP_DIR", &app)
            .env("SLSKD_HTTP_PORT", http_port.to_string())
            .env("SLSKD_USERNAME", "admin")
            .env("SLSKD_PASSWORD", "admin-e2e-password")
            .env("ORF_SERVER", format!("127.0.0.1:{}", network.server_port))
            .env("ORF_USERNAME", ME)
            .env("ORF_PASSWORD", PASSWORD)
            .env("ORF_LISTEN_PORT", free_port().to_string())
            .env("ORF_DOWNLOAD_DIR", &downloads);
        let mut process = Process::spawn("orfd", command, root.join(format!("orfd-{run}.log")));
        wait_for_port(http_port, &mut process);
        let client = Client::new(
            &format!("http://127.0.0.1:{http_port}"),
            Auth::ApiKey(DAEMON_KEY.to_owned()),
        );
        let daemon = Self {
            process,
            client,
            downloads,
        };
        daemon.logged_in().await;
        daemon
    }

    async fn logged_in(&self) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !self
            .client
            .session()
            .await
            .is_ok_and(|session| session.connected)
        {
            assert!(
                Instant::now() < deadline,
                "orfd never logged in:\n{}",
                self.process.log()
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Queues `path` of the peer and returns its row.
    async fn enqueue(&self, path: &str, size: usize) -> TransferInfo {
        let result = self
            .client
            .enqueue(&EnqueueRequest {
                user: PEER.to_owned(),
                files: vec![EnqueueFile {
                    path: path.to_owned(),
                    size: Some(size as u64),
                }],
            })
            .await
            .unwrap();
        assert!(result.failed.is_empty(), "{:?}", result.failed);
        result.enqueued.into_iter().next().expect("a queued row")
    }

    /// Polls the row `id` until `done` likes it.
    async fn until(
        &self,
        id: i64,
        what: &str,
        done: impl Fn(&TransferInfo) -> bool,
    ) -> TransferInfo {
        let deadline = Instant::now() + Duration::from_secs(90);
        loop {
            let row = self.client.transfer(id).await.unwrap();
            if done(&row) {
                return row;
            }
            assert!(
                Instant::now() < deadline,
                "transfer {id} never {what}; last: {row:?}\n{}",
                self.process.log()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// The partial file of the download of `name` and its length, wherever the daemon keeps it.
    fn part(&self, name: &str) -> Option<(PathBuf, u64)> {
        files_under(&self.downloads).into_iter().find_map(|path| {
            let file = path.file_name()?.to_str()?;
            (file.starts_with(name) && path.extension()? == "part").then(|| {
                (
                    path.clone(),
                    std::fs::metadata(&path).map_or(0, |m| m.len()),
                )
            })
        })
    }

    /// The finished file called `name`.
    fn finished(&self, name: &str) -> Option<PathBuf> {
        files_under(&self.downloads)
            .into_iter()
            .find(|path| path.file_name().is_some_and(|file| file == name))
    }

    /// Waits until the download `id` is done, and returns the bytes of its running reports that
    /// say something.
    async fn run_to_the_end(&self, id: i64) -> Vec<u64> {
        let deadline = Instant::now() + Duration::from_secs(120);
        let mut seen = Vec::new();
        loop {
            let row = self.client.transfer(id).await.unwrap();
            match row.state {
                TransferState::Completed { .. } => return seen,
                TransferState::Running { bytes, .. } if bytes > 0 => seen.push(bytes),
                TransferState::Failed { .. } | TransferState::Cancelled => {
                    panic!("transfer {id} ended badly: {row:?}\n{}", self.process.log())
                }
                _ => {}
            }
            assert!(
                Instant::now() < deadline,
                "transfer {id} never finished: {row:?}"
            );
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }
}

fn files_under(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_owned()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else {
                found.push(path);
            }
        }
    }
    found
}

/// A peer that shares `files` of `size` bytes each, slowly enough to be stopped half way.
fn slow_peer(network: &Network, files: &[&str], size: usize) -> (Driver, Vec<Vec<u8>>) {
    let mut contents = Vec::new();
    let mut dir = PathBuf::new();
    for file in files {
        let (path, bytes) = folder_with(network.root(), "share", file, size);
        dir = path;
        contents.push(bytes);
    }
    let peer = Driver::start(
        network,
        PEER,
        &format!(
            "shared = [('e2e', '{}')]\nuse_upload_speed_limit = primary\nuploadlimit = 700",
            dir.display()
        ),
    );
    (peer, contents)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs soulfind and Nicotine+: ORF_E2E=1 just e2e"]
async fn a_paused_download_keeps_its_partial_file_and_resumes_from_its_length() {
    let network = Network::server_only();
    let size = 4 * 1024 * 1024;
    let (_peer, contents) = slow_peer(&network, &["pause_e2e.bin"], size);
    let hit = network.find_file("pause e2e", "pause_e2e.bin");
    let daemon = Daemon::start(&network, 1).await;
    let id = daemon.enqueue(&hit.path, size).await.id;

    daemon
        .until(
            id,
            "ran",
            |row| matches!(row.state, TransferState::Running { bytes, .. } if bytes >= 512 * 1024),
        )
        .await;
    daemon.client.pause_transfer(id).await.unwrap();
    let paused = daemon
        .until(id, "paused", |row| {
            matches!(row.state, TransferState::Paused { .. })
        })
        .await;
    assert!(
        matches!(paused.state, TransferState::Paused { bytes, .. } if bytes > 0),
        "{paused:?}"
    );

    // Nothing arrives while it is paused, and what arrived stays on disk.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let (_, kept) = daemon
        .part("pause_e2e.bin")
        .expect("the partial file stays");
    assert!(
        512 * 1024 <= kept && kept < size as u64,
        "{kept} of {size} bytes"
    );
    tokio::time::sleep(Duration::from_secs(2)).await;
    let (_, later) = daemon.part("pause_e2e.bin").unwrap();
    assert_eq!(kept, later, "the file grew while the download was paused");
    let still = daemon.client.transfer(id).await.unwrap();
    assert!(
        matches!(still.state, TransferState::Paused { .. }),
        "{still:?}"
    );
    assert!(daemon.finished("pause_e2e.bin").is_none());

    daemon.client.resume_transfer(id).await.unwrap();
    let seen = daemon.run_to_the_end(id).await;
    assert!(
        seen.iter().all(|bytes| *bytes >= kept),
        "the download started over although {kept} bytes were on disk: {seen:?}"
    );
    let done = daemon.finished("pause_e2e.bin").expect("the finished file");
    assert!(std::fs::read(done).unwrap() == contents[0]);
    assert!(
        daemon.part("pause_e2e.bin").is_none(),
        "the partial file is gone once the download is done"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs soulfind and Nicotine+: ORF_E2E=1 just e2e"]
async fn a_killed_daemon_continues_its_downloads_and_leaves_a_paused_one_paused() {
    let network = Network::server_only();
    let size = 3 * 1024 * 1024;
    let (_peer, contents) = slow_peer(&network, &["restart_a.bin", "restart_b.bin"], size);
    let hit_a = network.find_file("restart a", "restart_a.bin");
    let hit_b = network.find_file("restart b", "restart_b.bin");

    let daemon = Daemon::start(&network, 1).await;
    // B is paused half way, A is running when the daemon dies.
    let b = daemon.enqueue(&hit_b.path, size).await.id;
    daemon
        .until(
            b,
            "ran",
            |row| matches!(row.state, TransferState::Running { bytes, .. } if bytes >= 256 * 1024),
        )
        .await;
    daemon.client.pause_transfer(b).await.unwrap();
    daemon
        .until(b, "paused", |row| {
            matches!(row.state, TransferState::Paused { .. })
        })
        .await;
    let a = daemon.enqueue(&hit_a.path, size).await.id;
    daemon
        .until(
            a,
            "ran",
            |row| matches!(row.state, TransferState::Running { bytes, .. } if bytes >= 512 * 1024),
        )
        .await;
    let kept_a = daemon
        .part("restart_a.bin")
        .expect("A has a partial file")
        .1;
    let downloads = daemon.downloads.clone();
    drop(daemon);

    let daemon = Daemon::start(&network, 2).await;
    assert_eq!(daemon.downloads, downloads);
    // Both rows are still there; the one that ran is on its way again, the paused one is not.
    let rows = daemon.client.downloads().await.unwrap();
    let row = |id| {
        rows.iter()
            .find(|row| row.id == id)
            .expect("the row survived")
    };
    assert!(
        !matches!(row(a).state, TransferState::Completed { .. }),
        "{:?}",
        row(a)
    );
    assert!(
        matches!(row(b).state, TransferState::Paused { .. }),
        "{:?}",
        row(b)
    );

    let seen = daemon.run_to_the_end(a).await;
    assert!(
        seen.iter().all(|bytes| *bytes >= kept_a),
        "the download started over although {kept_a} bytes were on disk: {seen:?}"
    );
    assert!(std::fs::read(daemon.finished("restart_a.bin").unwrap()).unwrap() == contents[0]);
    let b_now = daemon.client.transfer(b).await.unwrap();
    assert!(
        matches!(b_now.state, TransferState::Paused { .. }),
        "the paused download moved while the other one ran: {b_now:?}"
    );

    daemon.client.resume_transfer(b).await.unwrap();
    daemon.run_to_the_end(b).await;
    assert!(std::fs::read(daemon.finished("restart_b.bin").unwrap()).unwrap() == contents[1]);
}
