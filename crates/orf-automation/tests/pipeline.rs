// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! A want goes through the whole pipeline against fakes of everything outside it: a Soulseek
//! host whose peers "upload" a one-second FLAC, a MusicBrainz that serves one release, and an
//! MPD server that records what it is told.

// Test helpers outside the test functions may panic on a broken fixture too.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use orf_api::v1::{CandidateFile, CandidateState, JobStage, WantKind};
use orf_api::{SearchResponse, SharedFile};
use orf_automation::{Automation, Error, Event, Host};
use orf_core::Store;
use orf_core::settings::{AutomationSettings, MpdTarget};
use orf_core::store::{Direction, JobRecord, NewTransfer, TransferStates, now};
use tempfile::TempDir;

const FLAC: &[u8] = include_bytes!("fixtures/pipeline/silence.flac");
const RELEASE: &str = include_str!("fixtures/pipeline/release.json");
/// "Double Album": three tracks on disc 1, two on disc 2.
const DISC_RELEASE: &str = include_str!("fixtures/pipeline/release-2disc.json");
const DISC_RELEASE_ID: &str = "7c1d2e3f-4a5b-4c6d-8e7f-9a0b1c2d3e4f";
const RELEASE_ID: &str = "0f1d2c3b-4a59-4687-b6a5-948372615040";
const ARTIST_ID: &str = "3f2c0a62-6c41-4b0b-8a0e-0d7a2f1c9e11";
const GROUP_ID: &str = "5e6f7a8b-9c0d-4e1f-a2b3-c4d5e6f70819";
/// What a transfer says when the connection to the server drops under it.
const DROPPED: &str = "session lost: the connection to the server dropped";
const TRACKS: [&str; 3] = ["01 One.flac", "02 Two.flac", "03 Three.flac"];

// ---------------------------------------------------------------------------------------------
// MusicBrainz: one release, one artist with one album, shared by every test (tagcore's server
// setting is process-wide).
// ---------------------------------------------------------------------------------------------

/// The origin of the fake MusicBrainz, started on first use.
static MUSICBRAINZ: LazyLock<String> = LazyLock::new(|| {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            thread::spawn(move || serve_musicbrainz(stream));
        }
    });
    url
});

fn serve_musicbrainz(mut stream: TcpStream) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut request = String::new();
    reader.read_line(&mut request).unwrap();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
            break;
        }
    }
    let target = request.split_whitespace().nth(1).unwrap_or_default();
    let credit = format!(
        r#"[{{"name":"Test Artist","joinphrase":"","artist":{{"id":"{ARTIST_ID}","name":"Test Artist"}}}}]"#
    );
    let artist =
        format!(r#"{{"id":"{ARTIST_ID}","name":"Test Artist","sort-name":"Test Artist"}}"#);
    let groups = format!(
        r#"{{"release-group-count":1,"release-group-offset":0,"release-groups":[{{"id":"{GROUP_ID}","title":"Test Album","primary-type":"Album","secondary-types":[],"first-release-date":"2001-05-04"}}]}}"#
    );
    let releases = format!(
        r#"{{"release-count":1,"release-offset":0,"releases":[{{"id":"{RELEASE_ID}","title":"Test Album","status":"Official","date":"2001-05-04","artist-credit":{credit}}}]}}"#
    );
    let body = if target.starts_with(&format!("/ws/2/release/{RELEASE_ID}")) {
        Some(RELEASE.to_owned())
    } else if target.starts_with(&format!("/ws/2/release/{DISC_RELEASE_ID}")) {
        Some(DISC_RELEASE.to_owned())
    } else if target.starts_with(&format!("/ws/2/artist/{ARTIST_ID}")) {
        Some(artist)
    } else if target.starts_with("/ws/2/release-group?") && target.contains(ARTIST_ID) {
        Some(groups)
    } else if target.starts_with("/ws/2/release?") && target.contains(GROUP_ID) {
        Some(releases)
    } else {
        None
    };
    let (status, body) = match body {
        Some(body) => ("200 OK", body),
        None => ("404 Not Found", r#"{"error":"Not Found"}"#.to_owned()),
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

// ---------------------------------------------------------------------------------------------
// ListenBrainz: "alice" loved two tracks; nobody else exists.
// ---------------------------------------------------------------------------------------------

/// The origin of the fake ListenBrainz, started on first use.
static LISTENBRAINZ: LazyLock<String> = LazyLock::new(|| {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            thread::spawn(move || serve_listenbrainz(stream));
        }
    });
    url
});

fn serve_listenbrainz(mut stream: TcpStream) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut request = String::new();
    reader.read_line(&mut request).unwrap();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
            break;
        }
    }
    let (status, body) = if request.starts_with("GET /1/feedback/user/alice/get-feedback?") {
        (
            "200 OK",
            r#"{"feedback":[
                {"score":1,"track_metadata":{"artist_name":"Boards of Canada","track_name":"Roygbiv"}},
                {"score":1,"track_metadata":{"artist_name":"Aphex Twin","track_name":"Xtal"}}
            ]}"#,
        )
    } else {
        (
            "404 Not Found",
            r#"{"code":404,"error":"Cannot find user"}"#,
        )
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

// ---------------------------------------------------------------------------------------------
// MPD: says hello, records every command line and says OK.
// ---------------------------------------------------------------------------------------------

struct Mpd {
    address: String,
    commands: Arc<Mutex<Vec<String>>>,
}

impl Mpd {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let commands = Arc::new(Mutex::new(Vec::new()));
        let log = commands.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let log = log.clone();
                thread::spawn(move || {
                    let mut writer = stream.try_clone().unwrap();
                    writer.write_all(b"OK MPD 0.23.5\n").unwrap();
                    for line in BufReader::new(stream).lines().map_while(Result::ok) {
                        let reply: &[u8] = if line.starts_with("update") {
                            b"updating_db: 1\nOK\n"
                        } else {
                            b"OK\n"
                        };
                        log.lock().unwrap().push(line);
                        if writer.write_all(reply).is_err() {
                            break;
                        }
                    }
                });
            }
        });
        Self { address, commands }
    }

    fn commands(&self) -> Vec<String> {
        self.commands.lock().unwrap().clone()
    }
}

// ---------------------------------------------------------------------------------------------
// The Soulseek side.
// ---------------------------------------------------------------------------------------------

/// What a peer does when asked for its files.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Behaviour {
    /// The files arrive at once.
    Succeed,
    /// The transfers end in an error that may pass: the peer went offline, and still is when
    /// they are retried.
    Fail,
    /// The peer refuses the files.
    Refuse,
    /// The transfers run until the test lets them finish.
    Hold,
}

struct FakeHost {
    store: Arc<Store>,
    responses: Vec<SearchResponse>,
    behaviours: Mutex<HashMap<String, Behaviour>>,
    connected: AtomicBool,
    wishlist_interval: Duration,
    searches: Mutex<Vec<String>>,
    downloads: Mutex<Vec<String>>,
    /// The folder of every `download` call.
    download_dirs: Mutex<Vec<PathBuf>>,
    held: Mutex<Vec<(i64, PathBuf)>>,
    cancelled: Mutex<Vec<i64>>,
    wishes: Mutex<Vec<String>>,
    events: Mutex<Vec<Event>>,
    /// File names that fail this many more times (with a dropped connection) before they
    /// arrive.
    flaky: Mutex<HashMap<String, u32>>,
    /// The transfer ids `retry` was asked for.
    retries: Mutex<Vec<i64>>,
    /// Every file that arrived, by name, once per time it was downloaded.
    fetched: Mutex<Vec<String>>,
    /// A retry starts a new row instead of restarting the failed one.
    retry_in_new_row: AtomicBool,
}

impl FakeHost {
    /// `name` fails `times` times before it arrives.
    fn flake(&self, name: &str, times: u32) {
        self.flaky.lock().unwrap().insert(name.to_owned(), times);
    }

    fn retries(&self) -> Vec<i64> {
        self.retries.lock().unwrap().clone()
    }

    fn fetched(&self) -> Vec<String> {
        let mut names = self.fetched.lock().unwrap().clone();
        names.sort();
        names
    }

    /// Whether `name` has a failure left to give, which it uses up.
    fn flakes(&self, name: &str) -> bool {
        let mut flaky = self.flaky.lock().unwrap();
        match flaky.get_mut(name) {
            Some(left) if *left > 0 => {
                *left -= 1;
                true
            }
            _ => false,
        }
    }

    fn behave(&self, user: &str, behaviour: Behaviour) {
        self.behaviours
            .lock()
            .unwrap()
            .insert(user.to_owned(), behaviour);
    }

    fn set_connected(&self, connected: bool) {
        self.connected.store(connected, Ordering::SeqCst);
    }

    /// Lets the held transfers finish.
    fn complete_held(&self) {
        for (id, path) in self.held.lock().unwrap().drain(..) {
            std::fs::write(&path, FLAC).unwrap();
            self.store
                .set_transfer_local_path(id, &path.to_string_lossy())
                .unwrap();
            self.store
                .set_transfer_progress(id, FLAC.len() as u64, 0, None)
                .unwrap();
            self.store
                .set_transfer_state(
                    id,
                    TransferStates::COMPLETED | TransferStates::SUCCEEDED,
                    None,
                    now(),
                )
                .unwrap();
        }
    }

    fn searches(&self) -> Vec<String> {
        self.searches.lock().unwrap().clone()
    }

    fn downloads(&self) -> Vec<String> {
        self.downloads.lock().unwrap().clone()
    }

    fn download_dirs(&self) -> Vec<PathBuf> {
        self.download_dirs.lock().unwrap().clone()
    }

    fn cancelled(&self) -> Vec<i64> {
        self.cancelled.lock().unwrap().clone()
    }

    fn events(&self) -> Vec<Event> {
        self.events.lock().unwrap().clone()
    }
}

impl Host for FakeHost {
    async fn search(&self, query: &str, _timeout: Duration) -> Result<Vec<SearchResponse>, String> {
        self.searches.lock().unwrap().push(query.to_owned());
        Ok(self.responses.clone())
    }

    async fn download(
        &self,
        user: &str,
        files: &[CandidateFile],
        dir: &Path,
    ) -> Result<Vec<i64>, String> {
        self.downloads.lock().unwrap().push(user.to_owned());
        self.download_dirs.lock().unwrap().push(dir.to_path_buf());
        let behaviour = self
            .behaviours
            .lock()
            .unwrap()
            .get(user)
            .copied()
            .unwrap_or(Behaviour::Succeed);
        std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
        let mut ids = Vec::new();
        for file in files {
            let name = file.path.rsplit('\\').next().unwrap_or(&file.path);
            let target = dir.join(name);
            let mut new = NewTransfer::new(Direction::Download, user, &file.path, file.size);
            let id = match behaviour {
                Behaviour::Succeed if self.flakes(name) => {
                    new.local_path = Some(target.to_string_lossy().into_owned());
                    new.state = TransferStates::COMPLETED | TransferStates::ERRORED;
                    let id = self.store.insert_transfer(&new).unwrap();
                    self.store
                        .set_transfer_state(id, new.state, Some(DROPPED), now())
                        .unwrap();
                    id
                }
                Behaviour::Succeed => {
                    std::fs::write(&target, FLAC).map_err(|error| error.to_string())?;
                    self.fetched.lock().unwrap().push(name.to_owned());
                    new.local_path = Some(target.to_string_lossy().into_owned());
                    new.state = TransferStates::COMPLETED | TransferStates::SUCCEEDED;
                    let id = self.store.insert_transfer(&new).unwrap();
                    self.store
                        .set_transfer_progress(id, file.size, 0, None)
                        .unwrap();
                    id
                }
                Behaviour::Fail | Behaviour::Refuse => {
                    new.local_path = Some(target.to_string_lossy().into_owned());
                    new.state = TransferStates::COMPLETED | TransferStates::ERRORED;
                    let reason = if behaviour == Behaviour::Fail {
                        "peer went offline"
                    } else {
                        "File not shared."
                    };
                    let id = self.store.insert_transfer(&new).unwrap();
                    self.store
                        .set_transfer_state(id, new.state, Some(reason), now())
                        .unwrap();
                    id
                }
                Behaviour::Hold => {
                    new.state = TransferStates::IN_PROGRESS;
                    let id = self.store.insert_transfer(&new).unwrap();
                    self.held.lock().unwrap().push((id, target));
                    id
                }
            };
            ids.push(id);
        }
        Ok(ids)
    }

    async fn retry(&self, transfer_id: i64) -> Result<i64, String> {
        self.retries.lock().unwrap().push(transfer_id);
        let row = self
            .store
            .transfer(transfer_id)
            .unwrap()
            .ok_or("the transfer is gone")?;
        let name = row
            .remote_path
            .rsplit('\\')
            .next()
            .unwrap_or_default()
            .to_owned();
        let behaviour = self
            .behaviours
            .lock()
            .unwrap()
            .get(&row.username)
            .copied()
            .unwrap_or(Behaviour::Succeed);
        if behaviour != Behaviour::Succeed || self.flakes(&name) {
            // Still failing, as the row says.
            return Ok(transfer_id);
        }
        let path = PathBuf::from(row.local_path.clone().ok_or("the row has no folder")?);
        std::fs::write(&path, FLAC).map_err(|error| error.to_string())?;
        self.fetched.lock().unwrap().push(name);
        let id = if self.retry_in_new_row.load(Ordering::SeqCst) {
            let mut new = NewTransfer::new(
                Direction::Download,
                &row.username,
                &row.remote_path,
                row.size,
            );
            new.local_path = row.local_path.clone();
            self.store.insert_transfer(&new).unwrap()
        } else {
            transfer_id
        };
        self.store
            .set_transfer_progress(id, row.size, 0, None)
            .unwrap();
        self.store
            .set_transfer_state(
                id,
                TransferStates::COMPLETED | TransferStates::SUCCEEDED,
                None,
                now(),
            )
            .unwrap();
        Ok(id)
    }

    async fn cancel(&self, transfer_ids: &[i64]) {
        self.cancelled
            .lock()
            .unwrap()
            .extend_from_slice(transfer_ids);
        self.held
            .lock()
            .unwrap()
            .retain(|(id, _)| !transfer_ids.contains(id));
        for id in transfer_ids {
            self.store.remove_transfer(*id).unwrap();
        }
    }

    async fn wishlist_search(&self, query: &str) -> Result<(), String> {
        self.wishes.lock().unwrap().push(query.to_owned());
        Ok(())
    }

    fn wishlist_interval(&self) -> Duration {
        self.wishlist_interval
    }

    fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }

    fn emit(&self, event: Event) {
        self.events.lock().unwrap().push(event);
    }
}

/// What `user` shares under `directory`: the album's three files and `extra` more.
fn folder(
    user: &str,
    free_slot: bool,
    upload_speed: u32,
    directory: &str,
    extra: &[&str],
) -> SearchResponse {
    SearchResponse {
        user: user.to_owned(),
        free_slot,
        upload_speed,
        locked_files: Vec::new(),
        files: TRACKS
            .iter()
            .chain(extra)
            .map(|name| SharedFile {
                path: format!("@@{user}\\Music\\{directory}\\{name}"),
                size: FLAC.len() as u64,
                bitrate: None,
                duration: Some(1),
                sample_rate: Some(44_100),
                bit_depth: Some(16),
            })
            .collect(),
    }
}

// ---------------------------------------------------------------------------------------------
// The environment of one test.
// ---------------------------------------------------------------------------------------------

struct Env {
    dir: TempDir,
    store: Arc<Store>,
    host: Arc<FakeHost>,
    mpd: Mpd,
    settings: AutomationSettings,
}

impl Env {
    fn new(responses: Vec<SearchResponse>) -> Self {
        Self::with(responses, |_| {})
    }

    fn with(responses: Vec<SearchResponse>, adjust: impl FnOnce(&mut AutomationSettings)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&dir.path().join("orf.db")).unwrap());
        let mpd = Mpd::start();
        let mut settings = AutomationSettings {
            enabled: true,
            library_dir: Some(dir.path().join("library")),
            staging_dir: Some(dir.path().join("staging")),
            cover_art: false,
            musicbrainz_url: MUSICBRAINZ.clone(),
            search_timeout_secs: 1,
            artist_release_types: vec!["album".to_owned()],
            mpd: vec![MpdTarget {
                address: mpd.address.clone(),
                ..MpdTarget::default()
            }],
            ..AutomationSettings::default()
        };
        adjust(&mut settings);
        let host = Arc::new(FakeHost {
            store: store.clone(),
            responses,
            behaviours: Mutex::new(HashMap::new()),
            connected: AtomicBool::new(true),
            wishlist_interval: Duration::from_secs(60),
            searches: Mutex::new(Vec::new()),
            downloads: Mutex::new(Vec::new()),
            download_dirs: Mutex::new(Vec::new()),
            held: Mutex::new(Vec::new()),
            cancelled: Mutex::new(Vec::new()),
            wishes: Mutex::new(Vec::new()),
            events: Mutex::new(Vec::new()),
            flaky: Mutex::new(HashMap::new()),
            retries: Mutex::new(Vec::new()),
            fetched: Mutex::new(Vec::new()),
            retry_in_new_row: AtomicBool::new(false),
        });
        Self {
            dir,
            store,
            host,
            mpd,
            settings,
        }
    }

    fn start(&self) -> Automation {
        Automation::start(
            self.host.clone(),
            self.store.clone(),
            self.settings.clone(),
            self.dir.path().join("downloads"),
        )
    }

    fn library(&self) -> PathBuf {
        self.dir.path().join("library")
    }

    fn staging_of(&self, job: &JobRecord) -> PathBuf {
        self.dir.path().join("staging").join(job.id.to_string())
    }

    fn jobs(&self, want_id: i64) -> Vec<JobRecord> {
        self.store.jobs_of_want(want_id).unwrap()
    }

    /// The want's newest job, once `done` holds for it.
    async fn job_where(
        &self,
        want_id: i64,
        what: &str,
        done: impl Fn(&JobRecord) -> bool,
    ) -> JobRecord {
        eventually(what, || {
            self.jobs(want_id)
                .into_iter()
                .next()
                .filter(|job| done(job))
        })
        .await
    }

    async fn finished(&self, want_id: i64) -> JobRecord {
        self.job_where(want_id, "the job to end", |job| job.stage.is_final())
            .await
    }

    /// The job once it is downloading from a peer that holds its transfers back.
    async fn downloading(&self, want_id: i64) -> JobRecord {
        self.job_where(want_id, "the download to start", |job| {
            job.stage == JobStage::Downloading && !job.transfer_ids.is_empty()
        })
        .await
    }
}

async fn eventually<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(found) = check() {
            return found;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn alice() -> SearchResponse {
    folder("alice", true, 2_000_000, "Test Artist\\Test Album", &[])
}

// ---------------------------------------------------------------------------------------------
// Tests.
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_wanted_release_is_downloaded_tagged_imported_and_announced() {
    // carol is faster but shares a deluxe edition with a track too many.
    let carol = folder(
        "carol",
        true,
        3_000_000,
        "Test Artist\\Test Album (Deluxe)",
        &["04 Bonus.flac"],
    );
    let env = Env::new(vec![carol, alice()]);
    let automation = env.start();

    let want = automation
        .add_want(WantKind::Release, RELEASE_ID)
        .await
        .unwrap();
    assert_eq!(want.title, "Test Album");
    assert_eq!(want.artist, "Test Artist");
    assert_eq!(want.date, "2001-05-04");
    // The same release by another spelling is the same want.
    let again = automation
        .add_want(WantKind::Release, &RELEASE_ID.to_uppercase())
        .await
        .unwrap();
    assert_eq!(again.id, want.id);

    let job = env.finished(want.id).await;
    assert_eq!(job.stage, JobStage::Done, "{:?}", job.error);

    // The files are in the library, named and tagged as the release says.
    let album = env.library().join("Test Artist").join("Test Album (2001)");
    assert_eq!(job.library_dir.as_deref(), Some(album.as_path()));
    for (number, title) in ["One", "Two", "Three"].iter().enumerate() {
        let file = album.join(format!("{:02} {title}.flac", number + 1));
        let loaded = tagcore::file::load(&file).unwrap();
        assert_eq!(loaded.metadata.get("title"), Some(*title), "{file:?}");
        assert_eq!(loaded.metadata.get("album"), Some("Test Album"));
        assert_eq!(loaded.metadata.get("artist"), Some("Test Artist"));
        assert_eq!(loaded.metadata.get("date"), Some("2001-05-04"));
    }
    assert!(!env.staging_of(&job).exists());

    // Only the folder with the right track count was used.
    assert_eq!(env.host.downloads(), ["alice"]);
    assert_eq!(env.host.searches(), ["Test Artist Test Album"]);
    let candidates = env.store.candidates(job.id).unwrap();
    assert_eq!(candidates.len(), 2);
    assert_eq!(candidates[0].username, "alice");
    assert_eq!(candidates[0].state, CandidateState::Chosen);
    assert_eq!(candidates[1].username, "carol");
    assert!(candidates[1].rejected.is_some());

    // MPD was told which folder to scan, the want is fulfilled, and the host heard of both.
    assert_eq!(
        env.mpd.commands(),
        [r#"update "Test Artist/Test Album (2001)""#]
    );
    let stored = env.store.want(want.id).unwrap().unwrap();
    assert!(stored.fulfilled_at.is_some());
    // The job is stored before its events are emitted.
    eventually("the done and fulfilled events", || {
        let events = env.host.events();
        let done = events
            .iter()
            .any(|event| matches!(event, Event::Job { job, .. } if job.stage == JobStage::Done));
        let fulfilled = events
            .iter()
            .any(|event| matches!(event, Event::Want(want) if want.fulfilled_at.is_some()));
        (done && fulfilled).then_some(())
    })
    .await;

    // The search left its mark on the global limit, and nothing is left to do.
    let status = automation.status().unwrap();
    assert!(status.enabled);
    assert_eq!(status.active_jobs, 0);
    assert!(status.next_search_at.is_some());
}

/// What `user` shares of "Double Album": each `(folder, tracks)` holds files named `01.flac`,
/// `02.flac`…, the same names on every disc.
fn discs(user: &str, folders: &[(&str, usize)]) -> SearchResponse {
    SearchResponse {
        user: user.to_owned(),
        free_slot: true,
        upload_speed: 2_000_000,
        locked_files: Vec::new(),
        files: folders
            .iter()
            .flat_map(|(folder, count)| {
                (1..=*count).map(move |n| SharedFile {
                    path: format!(
                        "@@{user}\\Music\\Test Artist\\Double Album\\{folder}\\{n:02}.flac"
                    ),
                    size: FLAC.len() as u64,
                    bitrate: None,
                    duration: Some(1),
                    sample_rate: Some(44_100),
                    bit_depth: Some(16),
                })
            })
            .collect(),
    }
}

#[tokio::test]
async fn a_release_shared_as_disc_folders_is_fetched_folder_by_folder_and_imported_as_one() {
    // Both discs call their files 01, 02…, and the peer lists CD 2 before CD1.
    let env = Env::new(vec![discs("alice", &[("CD 2", 2), ("CD1", 3)])]);
    let automation = env.start();
    let want = automation
        .add_want(WantKind::Release, DISC_RELEASE_ID)
        .await
        .unwrap();

    let job = env.finished(want.id).await;
    assert_eq!(job.stage, JobStage::Done, "{:?}", job.error);

    // One candidate, the two folders together; each was fetched into its own subfolder.
    let candidates = env.store.candidates(job.id).unwrap();
    assert_eq!(candidates.len(), 1);
    assert!(candidates[0].directory.ends_with("Double Album"));
    assert_eq!(candidates[0].state, CandidateState::Chosen);
    let files: Vec<_> = candidates[0]
        .files
        .iter()
        .map(|file| file.path.rsplit('\\').take(2).collect::<Vec<_>>().join("/"))
        .collect();
    assert_eq!(
        files,
        [
            "01.flac/CD1",
            "02.flac/CD1",
            "03.flac/CD1",
            "01.flac/CD 2",
            "02.flac/CD 2"
        ]
    );
    let rank_dir = env.staging_of(&job).join("1");
    assert_eq!(
        env.host.download_dirs(),
        [rank_dir.join("CD1"), rank_dir.join("CD 2")]
    );
    assert_eq!(job.transfer_ids.len(), 5);

    // Nothing was lost to the equal names: five files, numbered by disc as the release has it.
    let album = env
        .library()
        .join("Test Artist")
        .join("Double Album (2001)");
    assert_eq!(job.library_dir.as_deref(), Some(album.as_path()));
    let mut names: Vec<_> = std::fs::read_dir(&album)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "1-01 Alpha.flac",
            "1-02 Beta.flac",
            "1-03 Gamma.flac",
            "2-01 Delta.flac",
            "2-02 Epsilon.flac"
        ]
    );
    let delta = tagcore::file::load(&album.join("2-01 Delta.flac")).unwrap();
    assert_eq!(delta.metadata.get("title"), Some("Delta"));
    assert_eq!(delta.metadata.get("album"), Some("Double Album"));
    assert!(!env.staging_of(&job).exists());
    assert_eq!(
        env.mpd.commands(),
        [r#"update "Test Artist/Double Album (2001)""#]
    );
}

#[tokio::test]
async fn a_failed_disc_folder_fails_the_whole_candidate_and_cancels_the_other_discs() {
    let env = Env::new(vec![discs("alice", &[("CD1", 3), ("CD2", 2)])]);
    env.host.behave("alice", Behaviour::Hold);
    let automation = env.start();
    let want = automation
        .add_want(WantKind::Release, DISC_RELEASE_ID)
        .await
        .unwrap();
    // Each disc folder is queued and saved in turn: wait for both.
    let job = env
        .job_where(want.id, "both discs to be queued", |job| {
            job.stage == JobStage::Downloading && job.transfer_ids.len() == 5
        })
        .await;

    // The second disc's files stop; the first disc's are still going.
    for id in &job.transfer_ids[3..] {
        env.store
            .set_transfer_state(
                *id,
                TransferStates::COMPLETED | TransferStates::ERRORED,
                Some("File not shared."),
                now(),
            )
            .unwrap();
    }
    let job = env.finished(want.id).await;
    assert_eq!(job.stage, JobStage::Failed);
    let candidates = env.store.candidates(job.id).unwrap();
    assert_eq!(candidates[0].state, CandidateState::Failed);
    assert!(
        candidates[0]
            .failure
            .as_deref()
            .unwrap()
            .contains("File not shared.")
    );
    // What was still running was cancelled and nothing is left staged.
    assert_eq!(env.host.cancelled().len(), 3);
    assert!(!env.staging_of(&job).exists());
}

#[tokio::test]
async fn a_failed_download_falls_back_to_the_next_candidate() {
    let bob = folder("bob", false, 100_000, "Test Artist\\Test Album", &[]);
    let env = Env::new(vec![alice(), bob]);
    env.host.behave("alice", Behaviour::Refuse);
    let automation = env.start();

    let want = automation
        .add_want(WantKind::Release, RELEASE_ID)
        .await
        .unwrap();
    let job = env.finished(want.id).await;
    assert_eq!(job.stage, JobStage::Done, "{:?}", job.error);

    // A refusal is final: nothing was retried.
    assert!(env.host.retries().is_empty());
    assert_eq!(env.host.downloads(), ["alice", "bob"]);
    let candidates = env.store.candidates(job.id).unwrap();
    assert_eq!(candidates[0].username, "alice");
    assert_eq!(candidates[0].state, CandidateState::Failed);
    assert!(
        candidates[0]
            .failure
            .as_deref()
            .is_some_and(|failure| failure.contains("File not shared.")),
        "{:?}",
        candidates[0].failure
    );
    assert_eq!(candidates[1].username, "bob");
    assert_eq!(candidates[1].state, CandidateState::Chosen);
    let album = env.library().join("Test Artist").join("Test Album (2001)");
    assert!(album.join("01 One.flac").is_file());
    // alice's failed attempt left nothing behind.
    assert!(!env.staging_of(&job).exists());
}

/// A file that fails once on a dropped connection is started again; the candidate carries on
/// and the other files are not fetched twice. Time is paused so the pause before the retry
/// passes at once.
#[tokio::test(start_paused = true)]
async fn a_file_that_fails_on_a_dropped_connection_is_retried_and_the_candidate_kept() {
    let bob = folder("bob", false, 100_000, "Test Artist\\Test Album", &[]);
    let env = Env::new(vec![alice(), bob]);
    env.host.flake("02 Two.flac", 1);
    let automation = env.start();

    let want = automation
        .add_want(WantKind::Release, RELEASE_ID)
        .await
        .unwrap();
    let job = env.finished(want.id).await;
    assert_eq!(job.stage, JobStage::Done, "{:?}", job.error);

    // No fallback: one candidate, one download call, one retry, every file fetched once.
    assert_eq!(env.host.downloads(), ["alice"]);
    assert_eq!(env.host.retries().len(), 1);
    assert_eq!(
        env.host.fetched(),
        ["01 One.flac", "02 Two.flac", "03 Three.flac"]
    );
    let candidates = env.store.candidates(job.id).unwrap();
    assert_eq!(candidates[0].state, CandidateState::Chosen);
    assert_eq!(candidates[1].state, CandidateState::Pending);
    let album = env.library().join("Test Artist").join("Test Album (2001)");
    for track in TRACKS {
        assert!(album.join(track).is_file(), "{track}");
    }
}

/// A host that continues a failed file in a row of its own is followed to the new row.
#[tokio::test(start_paused = true)]
async fn a_retry_that_starts_a_new_row_is_followed_to_it() {
    let env = Env::new(vec![alice()]);
    env.host.retry_in_new_row.store(true, Ordering::SeqCst);
    env.host.flake("01 One.flac", 1);
    let automation = env.start();

    let want = automation
        .add_want(WantKind::Release, RELEASE_ID)
        .await
        .unwrap();
    let job = env.finished(want.id).await;
    assert_eq!(job.stage, JobStage::Done, "{:?}", job.error);
    assert_eq!(env.host.retries().len(), 1);
    assert_eq!(env.host.downloads(), ["alice"]);
}

/// A file that keeps failing is retried a few times, then the candidate falls back.
#[tokio::test(start_paused = true)]
async fn a_file_that_keeps_failing_is_given_up_on_after_its_retries() {
    let bob = folder("bob", false, 100_000, "Test Artist\\Test Album", &[]);
    let env = Env::new(vec![alice(), bob]);
    env.host.behave("alice", Behaviour::Fail);
    let automation = env.start();

    let want = automation
        .add_want(WantKind::Release, RELEASE_ID)
        .await
        .unwrap();
    let job = env.finished(want.id).await;
    assert_eq!(job.stage, JobStage::Done, "{:?}", job.error);

    assert_eq!(env.host.downloads(), ["alice", "bob"]);
    // Three files, four retries each.
    assert_eq!(env.host.retries().len(), 12);
    let candidates = env.store.candidates(job.id).unwrap();
    assert_eq!(candidates[0].state, CandidateState::Failed);
    assert!(
        candidates[0]
            .failure
            .as_deref()
            .is_some_and(
                |failure| failure.contains("peer went offline") && failure.contains("4 retries")
            ),
        "{:?}",
        candidates[0].failure
    );
    assert_eq!(candidates[1].state, CandidateState::Chosen);
}

/// Time is paused, so the minute of silence passes at once.
#[tokio::test(start_paused = true)]
async fn a_download_that_stops_moving_is_given_up_on() {
    let env = Env::with(vec![alice()], |settings| settings.stall_minutes = 1);
    env.host.behave("alice", Behaviour::Hold);
    let automation = env.start();
    let want = automation
        .add_want(WantKind::Release, RELEASE_ID)
        .await
        .unwrap();
    let job = env.downloading(want.id).await;

    // alice is the only candidate, and she never moves: the job fails, her transfers are
    // stopped.
    let ended = env.finished(want.id).await;
    assert_eq!(ended.stage, JobStage::Failed);
    let candidates = env.store.candidates(job.id).unwrap();
    assert_eq!(candidates[0].state, CandidateState::Failed);
    assert!(
        candidates[0]
            .failure
            .as_deref()
            .is_some_and(|failure| failure.contains("no progress for 1 minutes")),
        "{:?}",
        candidates[0].failure
    );
    assert_eq!(env.host.cancelled(), job.transfer_ids);
    assert!(!env.staging_of(&job).exists());
}

#[tokio::test]
async fn skipping_a_candidate_moves_on_to_the_next() {
    let bob = folder("bob", false, 100_000, "Test Artist\\Test Album", &[]);
    let env = Env::new(vec![alice(), bob]);
    env.host.behave("alice", Behaviour::Hold);
    let automation = env.start();

    let want = automation
        .add_want(WantKind::Release, RELEASE_ID)
        .await
        .unwrap();
    let job = env.downloading(want.id).await;
    assert_eq!(job.candidate, Some(1));
    let held = job.transfer_ids.clone();

    automation.skip_candidate(job.id).await.unwrap();
    let job = env.finished(want.id).await;
    assert_eq!(job.stage, JobStage::Done, "{:?}", job.error);

    let candidates = env.store.candidates(job.id).unwrap();
    assert_eq!(candidates[0].state, CandidateState::Failed);
    assert_eq!(candidates[1].state, CandidateState::Chosen);
    assert_eq!(env.host.downloads(), ["alice", "bob"]);
    // alice's transfers were stopped.
    assert_eq!(env.host.cancelled(), held);
    // A job that is over cannot be skipped.
    assert!(matches!(
        automation.skip_candidate(job.id).await,
        Err(Error::Invalid(_))
    ));
}

#[tokio::test]
async fn a_download_in_flight_resumes_after_a_restart() {
    let env = Env::new(vec![alice()]);
    env.host.behave("alice", Behaviour::Hold);
    let automation = env.start();
    let want = automation
        .add_want(WantKind::Release, RELEASE_ID)
        .await
        .unwrap();
    let job = env.downloading(want.id).await;

    // Orf quits; the files arrive while it is gone.
    drop(automation);
    env.host.complete_held();
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let during = env.store.job(job.id).unwrap().unwrap();
    assert_eq!(
        during.stage,
        JobStage::Downloading,
        "something still works on the job"
    );

    // On the next start the same job picks up the stored transfers instead of downloading
    // again.
    let automation = env.start();
    let done = env.finished(want.id).await;
    assert_eq!(done.id, job.id);
    assert_eq!(done.stage, JobStage::Done, "{:?}", done.error);
    assert_eq!(env.host.downloads(), ["alice"]);
    assert_eq!(env.jobs(want.id).len(), 1);
    assert!(
        env.library()
            .join("Test Artist")
            .join("Test Album (2001)")
            .join("02 Two.flac")
            .is_file()
    );
    drop(automation);
}

#[tokio::test]
async fn cancelling_a_job_stops_its_downloads_and_clears_the_staging_folder() {
    let env = Env::new(vec![alice()]);
    env.host.behave("alice", Behaviour::Hold);
    let automation = env.start();
    let want = automation
        .add_want(WantKind::Release, RELEASE_ID)
        .await
        .unwrap();
    let job = env.downloading(want.id).await;
    assert!(env.staging_of(&job).exists());

    let cancelled = automation.cancel_job(job.id).await.unwrap();
    assert_eq!(cancelled.stage, JobStage::Cancelled);
    assert_eq!(env.host.cancelled(), job.transfer_ids);
    assert!(!env.staging_of(&job).exists());
    assert!(!env.library().exists() || env.library().read_dir().unwrap().next().is_none());
    let stored = env.store.want(want.id).unwrap().unwrap();
    assert!(stored.fulfilled_at.is_none());
    // Over is over.
    assert!(matches!(
        automation.cancel_job(job.id).await,
        Err(Error::Invalid(_))
    ));
}

#[tokio::test]
async fn turning_a_want_off_cancels_its_job_and_turning_it_on_starts_another() {
    let env = Env::new(vec![alice()]);
    env.host.behave("alice", Behaviour::Hold);
    let automation = env.start();
    let want = automation
        .add_want(WantKind::Release, RELEASE_ID)
        .await
        .unwrap();
    let first = env.downloading(want.id).await;

    let off = automation.set_want_enabled(want.id, false).await.unwrap();
    assert!(!off.enabled);
    assert_eq!(
        env.store.job(first.id).unwrap().unwrap().stage,
        JobStage::Cancelled
    );

    let on = automation.set_want_enabled(want.id, true).await.unwrap();
    assert!(on.enabled);
    let jobs = env.jobs(want.id);
    assert_eq!(jobs.len(), 2);
    assert!(!jobs[0].stage.is_final());
    assert!(matches!(
        automation.set_want_enabled(9999, true).await,
        Err(Error::NotFound(_))
    ));
}

#[tokio::test]
async fn removing_a_want_cancels_its_job_and_forgets_it() {
    let env = Env::new(vec![alice()]);
    env.host.behave("alice", Behaviour::Hold);
    let automation = env.start();
    let want = automation
        .add_want(WantKind::Release, RELEASE_ID)
        .await
        .unwrap();
    let job = env.downloading(want.id).await;

    automation.remove_want(want.id).await.unwrap();
    assert!(env.store.want(want.id).unwrap().is_none());
    assert!(env.jobs(want.id).is_empty());
    assert_eq!(env.host.cancelled(), job.transfer_ids);
    assert!(!env.staging_of(&job).exists());
    assert!(env.host.events().contains(&Event::WantRemoved(want.id)));
    assert!(matches!(
        automation.remove_want(want.id).await,
        Err(Error::NotFound(_))
    ));
}

#[tokio::test]
async fn a_failed_job_can_be_retried_but_not_while_one_is_active() {
    // The folder everyone shares has no audio of the right count: nothing usable.
    let env = Env::with(Vec::new(), |settings| {
        settings.queries = vec!["%album%".to_owned()];
    });
    let automation = env.start();
    let want = automation
        .add_want(WantKind::Release, RELEASE_ID)
        .await
        .unwrap();
    let failed = env.finished(want.id).await;
    assert_eq!(failed.stage, JobStage::Failed);
    assert!(failed.error.is_some());

    let retried = automation.retry_job(failed.id).await.unwrap();
    assert_ne!(retried.id, failed.id);
    assert!(!retried.stage.is_final());
    assert_eq!(env.jobs(want.id).len(), 2);
    // The new job is active, so neither it nor the old one can be retried now.
    assert!(matches!(
        automation.retry_job(retried.id).await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        automation.retry_job(failed.id).await,
        Err(Error::Invalid(_))
    ));
}

#[tokio::test]
async fn jobs_wait_for_the_engine_to_log_in() {
    let env = Env::new(vec![alice()]);
    env.host.set_connected(false);
    let automation = env.start();
    let want = automation
        .add_want(WantKind::Release, RELEASE_ID)
        .await
        .unwrap();
    let queued = env
        .job_where(want.id, "the job to be queued", |_| true)
        .await;
    assert_eq!(queued.stage, JobStage::Queued);
    assert_eq!(automation.status().unwrap().active_jobs, 1);

    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(env.host.searches().is_empty());
    assert_eq!(
        env.store.job(queued.id).unwrap().unwrap().stage,
        JobStage::Queued
    );

    env.host.set_connected(true);
    let done = env.finished(want.id).await;
    assert_eq!(done.id, queued.id);
    assert_eq!(done.stage, JobStage::Done, "{:?}", done.error);
}

#[tokio::test]
async fn with_automation_off_wants_are_kept_and_nothing_is_searched() {
    let env = Env::with(vec![alice()], |settings| settings.enabled = false);
    let automation = env.start();
    assert!(!automation.enabled());
    assert!(!automation.status().unwrap().enabled);

    let want = automation
        .add_want(WantKind::Query, "  some   song ")
        .await
        .unwrap();
    assert_eq!(want.kind, WantKind::Query);
    assert_eq!(want.target, "some song");
    assert_eq!(want.title, "some song");
    // An empty query or release target is no want.
    assert!(matches!(
        automation.add_want(WantKind::Query, "   ").await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        automation.add_want(WantKind::Release, "not an id").await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        automation.search_releases("  ").await,
        Err(Error::Invalid(_))
    ));

    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(env.jobs(want.id).is_empty());
    assert!(env.host.searches().is_empty());
}

#[tokio::test]
async fn the_wishlist_is_searched_even_with_automation_off() {
    let env = Env::with(Vec::new(), |settings| settings.enabled = false);
    env.store.add_wish("some song").unwrap();
    let automation = env.start();

    eventually("the wish to be searched", || {
        (!env.host.wishes.lock().unwrap().is_empty()).then_some(())
    })
    .await;
    let wish = env.store.wishlist().unwrap().remove(0);
    assert!(wish.last_searched.is_some());
    // The interval is a minute: it is not searched again at once.
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(*env.host.wishes.lock().unwrap(), ["some song"]);
    drop(automation);
}

#[tokio::test]
async fn a_followed_artist_gets_its_albums_wanted_and_fetched() {
    let env = Env::new(vec![alice()]);
    let automation = env.start();

    let artist = automation
        .add_want(WantKind::Artist, ARTIST_ID)
        .await
        .unwrap();
    assert_eq!(artist.title, "Test Artist");

    let album = eventually("the album to be wanted", || {
        env.store
            .want_by_target(WantKind::Release, RELEASE_ID)
            .unwrap()
    })
    .await;
    assert_eq!(album.parent_id, Some(artist.id));
    assert_eq!(album.title, "Test Album");
    let job = env.finished(album.id).await;
    assert_eq!(job.stage, JobStage::Done, "{:?}", job.error);
    let checked = env.store.want(artist.id).unwrap().unwrap();
    assert!(checked.checked_at.is_some());
    // An artist is never searched for itself.
    assert!(env.jobs(artist.id).is_empty());
}

#[tokio::test]
async fn a_followed_listenbrainz_user_gets_each_loved_track_wanted() {
    let env = Env::with(Vec::new(), |settings| {
        settings.listenbrainz_url = LISTENBRAINZ.clone();
    });
    let automation = env.start();

    let feed = automation
        .add_want(WantKind::ListenBrainz, " alice ")
        .await
        .unwrap();
    assert_eq!(
        (feed.target.as_str(), feed.artist.as_str()),
        ("alice", "ListenBrainz")
    );

    let track = eventually("the loved track to be wanted", || {
        env.store
            .want_by_target(WantKind::Query, "Boards of Canada Roygbiv")
            .unwrap()
    })
    .await;
    assert_eq!(track.parent_id, Some(feed.id));
    assert_eq!(track.artist, "Boards of Canada");
    let second = eventually("the second track to be wanted", || {
        env.store
            .want_by_target(WantKind::Query, "Aphex Twin Xtal")
            .unwrap()
    })
    .await;
    eventually("the feed to be checked", || {
        env.store
            .want(feed.id)
            .unwrap()
            .filter(|feed| feed.checked_at.is_some())
    })
    .await;
    // A feed is never searched for itself, and its tracks are searched as the text they are.
    assert!(env.jobs(feed.id).is_empty());
    // The two tracks share the global search limit: whichever goes first ends first.
    let (want, job) = eventually("a track's job to end", || {
        [&track, &second].into_iter().find_map(|want| {
            let job = env.jobs(want.id).into_iter().next()?;
            job.stage.is_final().then_some((want.target.clone(), job))
        })
    })
    .await;
    assert_eq!(job.title, want);
}

#[tokio::test]
async fn a_feed_needs_a_user_the_service_knows_and_a_key_where_one_is_required() {
    let env = Env::with(Vec::new(), |settings| {
        settings.listenbrainz_url = LISTENBRAINZ.clone();
        settings.lastfm_url = LISTENBRAINZ.clone();
    });
    let automation = env.start();
    assert!(matches!(
        automation.add_want(WantKind::ListenBrainz, "nobody").await,
        Err(Error::Service(_))
    ));
    assert!(matches!(
        automation.add_want(WantKind::ListenBrainz, "  ").await,
        Err(Error::Invalid(_))
    ));
    let Err(Error::Service(message)) = automation.add_want(WantKind::LastFm, "alice").await else {
        panic!("Last.fm without a key must be refused");
    };
    assert!(message.contains("lastfm_api_key"), "{message}");
    assert!(env.store.wants().unwrap().is_empty());
}

#[tokio::test]
async fn a_finished_job_can_be_deleted_unless_it_would_start_its_want_again() {
    let env = Env::with(Vec::new(), |settings| {
        settings.queries = vec!["%album%".to_owned()];
    });
    let automation = env.start();
    let want = automation
        .add_want(WantKind::Release, RELEASE_ID)
        .await
        .unwrap();
    let failed = env.finished(want.id).await;
    assert_eq!(failed.stage, JobStage::Failed);

    // The last try of a want that is still wanted stays, or a new one would start at once.
    assert!(matches!(
        automation.remove_job(failed.id).await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        automation.remove_job(failed.id + 1000).await,
        Err(Error::NotFound(_))
    ));

    // An older job of the want goes; an active one does not.
    let retried = automation.retry_job(failed.id).await.unwrap();
    assert!(matches!(
        automation.remove_job(retried.id).await,
        Err(Error::Invalid(_))
    ));
    automation.remove_job(failed.id).await.unwrap();
    assert!(env.store.job(failed.id).unwrap().is_none());
    assert!(env.host.events().contains(&Event::JobRemoved(failed.id)));

    // With the want off, even its last job can go.
    automation.set_want_enabled(want.id, false).await.unwrap();
    let last = env.jobs(want.id);
    let last = last.first().unwrap();
    assert!(last.stage.is_final());
    automation.remove_job(last.id).await.unwrap();
    assert!(env.jobs(want.id).is_empty());
}
