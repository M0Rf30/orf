// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the UI knows about the engine: plain data, the same whether the engine runs in this
//! process (`LocalBackend`) or elsewhere (a remote backend).

use orf_api::v1::{
    AutomationStatus, CandidateInfo, JobDetail, JobInfo, MusicBrainzHit, ScriptInfo, StreamInfo,
    WantInfo, WantKind,
};
use orf_api::{SearchResponse, SharedListing};
use serde::{Deserialize, Serialize};

/// The state of the Soulseek session.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum Conn {
    /// Not connected and not trying.
    #[default]
    Offline,
    Connecting,
    Online {
        user: String,
    },
    /// Lost; trying again in `secs` seconds.
    Reconnecting {
        attempt: u32,
        secs: u64,
    },
    /// The last attempt failed.
    Failed {
        reason: String,
    },
}

impl Conn {
    #[must_use]
    pub fn is_online(&self) -> bool {
        matches!(self, Self::Online { .. })
    }

    #[must_use]
    pub fn user(&self) -> Option<&str> {
        match self {
            Self::Online { user } => Some(user),
            _ => None,
        }
    }
}

/// Which way a transfer goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Dir {
    Down,
    Up,
}

/// Which transfers that are over [`Command::ClearFinished`] takes off the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clear {
    /// The ones that arrived.
    Finished,
    /// The ones that failed, timed out or were cancelled.
    Failed,
}

/// How a transfer stands.
#[derive(Clone, Debug, PartialEq)]
pub enum XferState {
    /// Asked for; the peer has not answered.
    Requested,
    /// In the peer's queue (`place` 1 is next) or, for an upload, in ours.
    Queued {
        place: Option<u32>,
    },
    Running,
    /// Stopped by the user, with what arrived kept; it continues from there.
    Paused,
    Done,
    Failed {
        reason: String,
    },
    Cancelled,
    TimedOut,
}

/// The groups of the filter chips of the transfers screens.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum XferFilter {
    All,
    /// Moving bytes now.
    Active,
    /// Waiting: asked for, in a queue, or paused.
    Queued,
    Finished,
    /// Failed, timed out or cancelled.
    Failed,
}

impl XferFilter {
    pub const ALL: [Self; 5] = [
        Self::All,
        Self::Active,
        Self::Queued,
        Self::Finished,
        Self::Failed,
    ];

    #[must_use]
    pub fn admits(self, state: &XferState) -> bool {
        match self {
            Self::All => true,
            Self::Active => matches!(state, XferState::Running),
            Self::Queued => matches!(
                state,
                XferState::Requested | XferState::Queued { .. } | XferState::Paused
            ),
            Self::Finished => matches!(state, XferState::Done),
            Self::Failed => state.is_failed() || matches!(state, XferState::Cancelled),
        }
    }
}

impl XferState {
    #[must_use]
    pub fn is_finished(&self) -> bool {
        matches!(self, Self::Done)
    }

    /// Failed or timed out, which is what the failure banners count.
    #[must_use]
    pub fn is_failed(&self) -> bool {
        matches!(self, Self::Failed { .. } | Self::TimedOut)
    }

    #[must_use]
    pub fn is_paused(&self) -> bool {
        matches!(self, Self::Paused)
    }

    /// Running or waiting for the peer: something a cancel stops.
    #[must_use]
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Requested | Self::Queued { .. } | Self::Running)
    }

    /// Over, in whatever way.
    #[must_use]
    pub fn is_over(&self) -> bool {
        matches!(
            self,
            Self::Done | Self::Failed { .. } | Self::Cancelled | Self::TimedOut
        )
    }

    /// Over without the file: what a retry starts again.
    #[must_use]
    pub fn is_retryable(&self) -> bool {
        self.is_over() && !self.is_finished()
    }
}

/// One download or upload.
#[derive(Clone, Debug, PartialEq)]
pub struct Transfer {
    /// Stable for as long as the transfer is listed.
    pub key: String,
    pub dir: Dir,
    pub user: String,
    /// The peer-side path (backslash separators).
    pub path: String,
    pub size: u64,
    pub bytes: u64,
    /// Bytes per second.
    pub speed: u64,
    pub state: XferState,
    /// Where a finished download is.
    pub file: Option<String>,
}

impl Transfer {
    #[must_use]
    pub fn fraction(&self) -> f32 {
        if self.state == XferState::Done {
            1.0
        } else if self.size == 0 {
            0.0
        } else {
            (self.bytes as f64 / self.size as f64).clamp(0.0, 1.0) as f32
        }
    }
}

/// A buddy of ours.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Buddy {
    pub name: String,
    pub note: String,
    pub trusted: bool,
    pub notify: bool,
    pub prioritized: bool,
    pub country: Option<String>,
    pub last_seen: Option<i64>,
}

/// Whether a user is around.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Presence {
    #[default]
    Offline,
    Away,
    Online,
}

/// The banned and ignored users.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Lists {
    pub banned: Vec<String>,
    pub ignored: Vec<String>,
}

/// A line of the wishlist.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wish {
    pub query: String,
    pub enabled: bool,
    pub added_at: i64,
    pub last_searched: Option<i64>,
}

/// What a user shows in their profile.
#[derive(Clone, Debug, Default)]
pub struct Profile {
    pub user: String,
    pub description: String,
    pub picture: Option<Vec<u8>>,
    pub uploads_total: u32,
    pub queue_size: u32,
    pub free_slots: bool,
    pub upload_allowed: bool,
    pub average_speed: u32,
    pub files: u32,
    pub folders: u32,
    pub likes: Vec<String>,
    pub dislikes: Vec<String>,
    pub presence: Presence,
    pub privileged: bool,
}

/// Our likes and dislikes.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Interests {
    pub likes: Vec<String>,
    pub dislikes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scored {
    pub item: String,
    pub score: i32,
}

#[derive(Clone, Debug, Default)]
pub struct Recommendations {
    pub recommended: Vec<Scored>,
    pub unrecommended: Vec<Scored>,
    pub global: Vec<Scored>,
    /// (user, weight)
    pub similar_users: Vec<(String, u32)>,
}

/// What the server knows about one item: related items and the users who like it.
#[derive(Clone, Debug, Default)]
pub struct ItemInsight {
    pub recommendations: Vec<Scored>,
    pub users: Vec<String>,
}

/// A public room in the room list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoomEntry {
    pub name: String,
    pub users: u32,
}

/// What changed in the rooms.
#[derive(Clone, Debug)]
pub enum RoomChange {
    List(Vec<RoomEntry>),
    Joined {
        room: String,
        users: Vec<String>,
    },
    Left {
        room: String,
    },
    Message {
        room: String,
        user: String,
        text: String,
    },
    UserJoined {
        room: String,
        user: String,
    },
    UserLeft {
        room: String,
        user: String,
    },
}

#[derive(Clone, Debug)]
pub struct PrivateMessage {
    pub user: String,
    pub text: String,
    /// Unix seconds.
    pub at: i64,
    /// Sent by us.
    pub mine: bool,
}

/// A shared folder as set in the preferences.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShareRoot {
    pub path: String,
    pub name: String,
    /// `public`, `buddy` or `trusted`.
    pub level: String,
}

/// The preferences the desktop edits. Speeds are KiB/s; zero is no limit.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Settings {
    pub server: String,
    pub username: String,
    pub password: String,
    pub listen_port: u16,
    pub upnp: bool,
    pub nat_pmp: bool,
    pub download_dir: String,
    pub incomplete_dir: String,
    pub download_limit: u64,
    pub download_limit_alt: u64,
    pub download_filters: Vec<String>,
    pub upload_slots: u32,
    pub upload_limit: u64,
    pub upload_limit_alt: u64,
    pub buddies_no_limits: bool,
    pub prioritize_buddies: bool,
    pub shares: Vec<ShareRoot>,
    pub response_limit: u32,
    pub file_limit: u32,
    pub description: String,
    pub auto_join: Vec<String>,
    /// The size of the whole interface in percent; none follows the system.
    pub ui_scale: Option<u16>,
    /// The `[automation]` section of `orf.toml`.
    pub automation: AutomationPrefs,
    /// The `[helpers]` section of `orf.toml`.
    pub helpers: HelperPrefs,
    /// The `[now_playing]` section of `orf.toml`.
    pub now_playing: NowPlayingPrefs,
    /// The webhooks and scripts of `[daemon.integration]`. Header values the daemon hides come
    /// as `REDACTED`, and sending that back keeps the saved value.
    pub integrations: orf_api::v1::Integrations,
    /// Where the web UI and API listen and who may sign in, in `[daemon]` of `orf.toml`. Only
    /// the desktop's own engine reads and writes it; a daemon's are its own to set.
    pub web: DaemonWeb,
}

/// The `[daemon.web]` settings the desktop edits, for when it serves the web UI and the API.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DaemonWeb {
    /// The port, or none for the daemon's default (5030).
    pub port: Option<u16>,
    /// The name the web UI signs in with, or none for the default (`orf`).
    pub username: String,
    /// The password to save; empty keeps the saved one (it is never sent back to the form).
    pub password: String,
    /// Whether a password is saved.
    pub has_password: bool,
}

/// The `[helpers]` settings the desktop edits: field for field what `orf.toml` holds, so the
/// daemon's JSON and the local config both turn into it with serde.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HelperPrefs {
    pub anti_shout: AntiShoutPrefs,
    pub spam_filter: SpamFilterPrefs,
    pub multipaste: MultipastePrefs,
    pub leech_detector: LeechDetectorPrefs,
    pub auto_browse: AutoBrowsePrefs,
    pub now_playing_sender: NowPlayingSenderPrefs,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AntiShoutPrefs {
    pub enabled: bool,
    pub max_caps_percent: u32,
    pub min_length: u32,
}

impl Default for AntiShoutPrefs {
    fn default() -> Self {
        Self {
            enabled: false,
            max_caps_percent: 60,
            min_length: 10,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpamFilterPrefs {
    pub enabled: bool,
    pub min_length: u32,
    pub max_diff_characters: u32,
    pub max_length: u32,
    pub phrases: Vec<String>,
}

impl Default for SpamFilterPrefs {
    fn default() -> Self {
        Self {
            enabled: false,
            min_length: 200,
            max_diff_characters: 10,
            max_length: 400,
            phrases: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MultipastePrefs {
    pub enabled: bool,
    pub max_public_lines: u32,
    pub max_private_lines: u32,
}

impl Default for MultipastePrefs {
    fn default() -> Self {
        Self {
            enabled: false,
            max_public_lines: 4,
            max_private_lines: 8,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LeechDetectorPrefs {
    pub enabled: bool,
    pub min_files: u32,
    pub min_folders: u32,
    pub message: String,
}

impl Default for LeechDetectorPrefs {
    fn default() -> Self {
        Self {
            enabled: false,
            min_files: 1,
            min_folders: 1,
            message: "Please consider sharing more files if you would like to download from me \
                      again. Thanks :)"
                .to_owned(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoBrowsePrefs {
    pub enabled: bool,
    pub users: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NowPlayingSenderPrefs {
    pub enabled: bool,
    pub rooms: Vec<String>,
}

/// Where the track playing now is read from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NowPlayingSource {
    #[default]
    Mpris,
    Listenbrainz,
    Lastfm,
    Librefm,
    Command,
}

impl NowPlayingSource {
    pub const ALL: [Self; 5] = [
        Self::Mpris,
        Self::Listenbrainz,
        Self::Lastfm,
        Self::Librefm,
        Self::Command,
    ];
}

/// The `[now_playing]` settings the desktop edits, field for field what `orf.toml` holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NowPlayingPrefs {
    pub source: NowPlayingSource,
    pub player: String,
    pub username: String,
    pub lastfm_api_key: Option<String>,
    pub command: String,
    pub format: String,
}

impl Default for NowPlayingPrefs {
    fn default() -> Self {
        Self {
            source: NowPlayingSource::default(),
            player: String::new(),
            username: String::new(),
            lastfm_api_key: None,
            command: String::new(),
            format: "$n".to_owned(),
        }
    }
}

/// Where a chat line goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatTarget {
    Room(String),
    User(String),
}

/// What an import does when a file of the library is already there.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnConflict {
    /// Adds ` (1)`, ` (2)`, … to the new file's name.
    #[default]
    Rename,
    Overwrite,
    /// Leaves the file that is there and drops the new one.
    Skip,
}

impl OnConflict {
    pub const ALL: [Self; 3] = [Self::Rename, Self::Overwrite, Self::Skip];
}

/// An MPD or rmpd server told to update its database after an import.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MpdPrefs {
    /// `host:port`, or the path of a Unix socket.
    pub address: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// Where the server's music directory is on this machine.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub music_dir: Option<String>,
}

impl Default for MpdPrefs {
    fn default() -> Self {
        Self {
            address: "localhost:6600".to_owned(),
            password: None,
            music_dir: None,
        }
    }
}

/// An OpenSubsonic server told to scan after an import.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SubsonicPrefs {
    pub url: String,
    pub username: String,
    pub password: String,
}

/// The `[automation]` settings the desktop edits: field for field what `orf.toml` holds, so the
/// daemon's JSON and the local config both turn into it with serde.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutomationPrefs {
    pub enabled: bool,
    pub library_dir: Option<String>,
    pub staging_dir: Option<String>,
    pub naming: String,
    pub on_conflict: OnConflict,
    pub queries: Vec<String>,
    pub excluded_phrases: Vec<String>,
    pub search_interval_secs: u64,
    pub search_timeout_secs: u64,
    pub formats: Vec<String>,
    pub min_bitrate: u32,
    pub duration_tolerance_secs: u32,
    pub max_candidates: u32,
    pub stall_minutes: u64,
    pub retry_hours: u64,
    pub verify_decode: bool,
    pub verify_spectrum: bool,
    pub replaygain: bool,
    pub replaygain_overwrite: bool,
    pub acoustid_key: String,
    pub cover_art: bool,
    pub cover_min_px: u32,
    pub cover_max_px: u32,
    pub discogs_token: String,
    pub genres: bool,
    pub max_genres: u32,
    pub genre_separator: String,
    pub genre_min_usage: u32,
    pub identify_queries: bool,
    pub musicbrainz_url: String,
    pub artist_check_hours: u64,
    pub artist_release_types: Vec<String>,
    pub loved_check_hours: u64,
    pub loved_limit: u32,
    pub listenbrainz_url: String,
    pub lastfm_url: String,
    pub lastfm_api_key: String,
    pub mpd: Vec<MpdPrefs>,
    pub opensubsonic: Vec<SubsonicPrefs>,
}

impl Default for AutomationPrefs {
    /// What `orf.toml` gets without an `[automation]` section.
    fn default() -> Self {
        Self {
            enabled: false,
            library_dir: None,
            staging_dir: None,
            naming: orf_api::naming::DEFAULT_NAMING.to_owned(),
            on_conflict: OnConflict::default(),
            queries: vec!["%artist% %album%".to_owned(), "%album%".to_owned()],
            excluded_phrases: Vec::new(),
            search_interval_secs: 60,
            search_timeout_secs: 15,
            formats: ["flac", "mp3", "opus", "ogg", "m4a"]
                .map(str::to_owned)
                .to_vec(),
            min_bitrate: 192,
            duration_tolerance_secs: 3,
            max_candidates: 5,
            stall_minutes: 30,
            retry_hours: 24,
            verify_decode: true,
            verify_spectrum: true,
            replaygain: true,
            replaygain_overwrite: false,
            acoustid_key: String::new(),
            cover_art: true,
            cover_min_px: 500,
            cover_max_px: 1000,
            discogs_token: String::new(),
            genres: true,
            max_genres: 3,
            genre_separator: ", ".to_owned(),
            genre_min_usage: 90,
            identify_queries: true,
            musicbrainz_url: "https://musicbrainz.org".to_owned(),
            artist_check_hours: 24,
            artist_release_types: vec!["album".to_owned(), "ep".to_owned()],
            loved_check_hours: 24,
            loved_limit: 100,
            listenbrainz_url: "https://api.listenbrainz.org".to_owned(),
            lastfm_url: "https://ws.audioscrobbler.com/2.0/".to_owned(),
            lastfm_api_key: String::new(),
            mpd: Vec::new(),
            opensubsonic: Vec::new(),
        }
    }
}

impl Settings {
    /// Whether an account is set up: first-run when not.
    #[must_use]
    pub fn has_account(&self) -> bool {
        !self.username.is_empty()
    }
}

/// The outcome of a reachability check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortReport {
    pub ok: bool,
    pub via: String,
    pub external: Option<String>,
    pub advice: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Debug,
    Info,
    Warn,
    Error,
}

/// A line of the log.
#[derive(Clone, Debug)]
pub struct LogLine {
    /// Unix milliseconds.
    pub at: i64,
    pub level: Level,
    pub target: String,
    pub message: String,
}

/// Counters of this session and of what is shared.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Statistics {
    pub downloaded_bytes: u64,
    pub uploaded_bytes: u64,
    pub files_downloaded: u64,
    pub files_uploaded: u64,
    pub searches: u64,
    pub responses: u64,
    pub shared_files: u64,
    pub shared_folders: u64,
    pub uptime_secs: u64,
    pub messages_in: u64,
}

/// What a notice is about; the desktop shows it as a toast and, when the window is not in
/// front, as a notification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeKind {
    Info,
    Success,
    Error,
    Message,
    Download,
    /// The scan of the shares finished.
    Scan,
}

#[derive(Clone, Debug)]
pub struct Notice {
    pub kind: NoticeKind,
    pub title: String,
    pub body: String,
}

/// A file being streamed, and where a player can fetch it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamRow {
    pub info: StreamInfo,
    /// The full address of the stream.
    pub url: String,
}

/// Where a stream is handed to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Player {
    /// Whatever the desktop opens an audio address with.
    Default,
    Aulos,
    Rmpd,
}

/// What the backend tells the UI.
#[derive(Clone, Debug)]
pub enum Event {
    /// Every stream, whenever one changes.
    Streams(Vec<StreamRow>),
    Conn(Conn),
    SearchStarted {
        id: u32,
        query: String,
    },
    SearchResponse {
        id: u32,
        response: SearchResponse,
    },
    SearchFinished {
        id: u32,
        responses: usize,
    },
    /// New or changed transfers (matched by `key`).
    Transfers(Vec<Transfer>),
    /// Whether the upload queue is held.
    UploadsPaused(bool),
    TransfersRemoved(Vec<String>),
    Speeds {
        down: u64,
        up: u64,
    },
    Browse {
        user: String,
        result: Result<SharedListing, String>,
    },
    Profile {
        user: String,
        result: Result<Profile, String>,
    },
    PrivateMessage(PrivateMessage),
    Room(RoomChange),
    Presence {
        user: String,
        presence: Presence,
        privileged: bool,
    },
    UserStats {
        user: String,
        speed: u32,
        files: u32,
        folders: u32,
    },
    Buddies(Vec<Buddy>),
    Lists(Lists),
    Wishlist(Vec<Wish>),
    Interests(Interests),
    Recommendations(Result<Recommendations, String>),
    ItemInsight {
        item: String,
        result: Result<ItemInsight, String>,
    },
    Settings(Box<Settings>),
    SettingsSaved(Result<(), String>),
    Port(PortReport),
    Log(LogLine),
    Statistics(Statistics),
    Notice(Notice),
    /// Every want, whenever the list is read again.
    Wants(Vec<WantInfo>),
    /// A want was added or changed.
    Want(WantInfo),
    WantRemoved(i64),
    /// Every job, newest first, whenever the list is read again.
    Jobs(Vec<JobInfo>),
    /// A job was created or moved on.
    Job(JobInfo),
    /// A job was deleted from the history.
    JobRemoved(i64),
    /// One job with its candidates, as asked with [`Command::LoadJob`].
    JobDetail(Result<JobDetail, String>),
    /// A job's candidates were ranked again, or one of them changed.
    Candidates {
        job_id: i64,
        candidates: Vec<CandidateInfo>,
    },
    /// What MusicBrainz found for a search of [`Command::SearchMusicBrainz`].
    MusicBrainzHits {
        kind: WantKind,
        query: String,
        result: Result<Vec<MusicBrainzHit>, String>,
    },
    AutomationStatus(AutomationStatus),
    /// Automation could not be read (a daemon without it, or one that refused).
    AutomationError(String),
    /// The scripts of the scripts folder and how each stands, as asked with
    /// [`Command::RefreshScripts`], or why they could not be read.
    Scripts(Result<Vec<ScriptInfo>, String>),
    /// What [`Command::PreviewNowPlaying`] read: the line `/now` would say, none when nothing
    /// plays, or why the source failed.
    NowPlayingPreview(Result<Option<String>, String>),
    /// The last delivery of each webhook that made one.
    Deliveries(Vec<orf_api::v1::WebhookDelivery>),
    /// How the call of [`Command::TestWebhook`] went, or why it could not be made.
    WebhookTested(Result<orf_api::v1::WebhookDelivery, String>),
    /// The daemon no longer accepts the credentials (a remote backend only).
    SignedOut,
}

/// The clients whose settings can be imported.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportSource {
    Nicotine,
    Slskd,
}

/// What the UI asks of the backend. Answers arrive as [`Event`]s.
#[derive(Clone, Debug)]
pub enum Command {
    Connect,
    Disconnect,
    /// Ends the login on orfd (the daemon revokes the token and clears the cookies), then goes
    /// back to the sign-in.
    SignOut,
    Search {
        query: String,
    },
    /// Stops listening for results of a search.
    StopSearch {
        id: u32,
    },
    /// A file to download; `size` is known from the search.
    Download {
        user: String,
        path: String,
        size: u64,
    },
    /// Streams the files of a folder in order (the first plays, the second is fetched ahead) and
    /// opens the first in the default player; each is (user, path, size).
    Play {
        files: Vec<(String, String, u64)>,
    },
    /// Hands a stream to a player.
    StreamOpen {
        id: String,
        player: Player,
    },
    /// Stops a stream and forgets its cache.
    StreamCancel {
        id: String,
    },
    /// Copies a finished stream into the downloads.
    StreamKeep {
        id: String,
    },
    /// Starts failed or cancelled downloads over, from what their partial files kept.
    Retry {
        keys: Vec<String>,
    },
    /// Stops downloads and keeps what arrived.
    Pause {
        keys: Vec<String>,
    },
    /// Continues paused downloads from what arrived.
    Resume {
        keys: Vec<String>,
    },
    /// Stops transfers that are running, waiting or paused; a download's partial file goes.
    Cancel {
        keys: Vec<String>,
    },
    /// Stops transfers and takes them off the list.
    Remove {
        keys: Vec<String>,
    },
    /// Takes the transfers of `dir` that are over, and `which` names, off the list.
    ClearFinished {
        dir: Dir,
        which: Clear,
    },
    /// Holds the upload queue (waiting uploads keep their place and none starts) or releases it.
    PauseUploads {
        paused: bool,
    },
    Browse {
        user: String,
    },
    UserProfile {
        user: String,
    },
    SendPrivate {
        user: String,
        text: String,
    },
    JoinRoom {
        room: String,
    },
    LeaveRoom {
        room: String,
    },
    Say {
        room: String,
        text: String,
    },
    RefreshRooms,
    AddBuddy {
        user: String,
    },
    RemoveBuddy {
        user: String,
    },
    SetBuddyFlags {
        user: String,
        trusted: bool,
        notify: bool,
        prioritized: bool,
    },
    Ban {
        user: String,
    },
    Unban {
        user: String,
    },
    Ignore {
        user: String,
    },
    Unignore {
        user: String,
    },
    WatchUser {
        user: String,
    },
    AddInterest {
        item: String,
        like: bool,
    },
    RemoveInterest {
        item: String,
        like: bool,
    },
    RefreshRecommendations,
    ItemInsight {
        item: String,
    },
    AddWish {
        query: String,
    },
    RemoveWish {
        query: String,
    },
    SetWishEnabled {
        query: String,
        enabled: bool,
    },
    /// Saves the preferences; `connect` signs in afterwards even if the session was not up.
    SaveSettings {
        settings: Box<Settings>,
        connect: bool,
    },
    /// Saves the interface scale (percent; none follows the system) without touching the
    /// engine: no reconnecting, nothing to restart.
    SetScale {
        percent: Option<u16>,
    },
    CheckPort,
    /// Brings in the settings, buddies, lists and wishlist of another client.
    Import(ImportSource),
    Rescan,
    RefreshStatistics,
    /// Wants a release (an MBID), follows an artist (an MBID) or a ListenBrainz or Last.fm user
    /// (a user name) or searches a text, with no manual step after it.
    AddWant {
        kind: WantKind,
        target: String,
    },
    SetWantEnabled {
        id: i64,
        enabled: bool,
    },
    RemoveWant {
        id: i64,
    },
    /// Starts a new job for the want of a job that is over.
    RetryJob {
        id: i64,
    },
    CancelJob {
        id: i64,
    },
    /// Deletes a job that is over from the history.
    RemoveJob {
        id: i64,
    },
    /// Gives up on the candidate a job is downloading and goes on with the next.
    SkipCandidate {
        id: i64,
    },
    /// Asks for a job's candidates.
    LoadJob {
        id: i64,
    },
    /// Searches MusicBrainz for releases (`Release`) or artists (`Artist`) to want.
    SearchMusicBrainz {
        kind: WantKind,
        query: String,
    },
    /// Switches a script on or off; it takes effect at once and is kept in `orf.toml`.
    SetScriptEnabled {
        name: String,
        enabled: bool,
    },
    /// Reads the scripts folder again and restarts the scripts that are on.
    ReloadScripts,
    /// Asks for the scripts and how each stands.
    RefreshScripts,
    /// Says the track playing now (`[now_playing]`) in a room or to a user: chat's `/now`.
    /// Nothing playing, or a source that fails, is a notice.
    SayNowPlaying {
        target: ChatTarget,
    },
    /// Reads the track playing now with these settings, unsaved ones included; the answer is
    /// [`Event::NowPlayingPreview`].
    PreviewNowPlaying {
        settings: NowPlayingPrefs,
    },
    /// Asks for the last delivery of each webhook; the answer is [`Event::Deliveries`].
    RefreshDeliveries,
    /// Calls one webhook, as the form has it, with a test event; the answer is
    /// [`Event::WebhookTested`].
    TestWebhook {
        webhook: orf_api::v1::WebhookConfig,
    },
    /// Sends the current snapshot of everything again.
    Resync,
}
