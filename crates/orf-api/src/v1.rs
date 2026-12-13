// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The native REST + WebSocket API of the orf daemon (`/api/orf/v1`).
//!
//! `crates/orf-server/openapi.yaml` is the contract; these types are its schemas. Times are
//! seconds since the Unix epoch, sizes are bytes, speeds are bytes per second.

use serde::{Deserialize, Serialize};

use crate::{SearchResponse, SharedFile, SharedListing, TransferState};

/// Where the native API lives, below the server's URL base.
pub const API_PREFIX: &str = "/api/orf/v1";

/// The body of every error response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiErrorBody {
    pub error: String,
}

/// `GET /session`: what the daemon is doing on the Soulseek network.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    /// The daemon's version.
    pub version: String,
    pub connected: bool,
    /// The Soulseek account, once logged in.
    pub username: Option<String>,
    /// The Soulseek server the daemon uses.
    pub server: String,
    pub listen_port: u16,
    pub started_at: i64,
    /// Files and folders in the share index.
    pub shared_files: u32,
    pub shared_directories: u32,
}

/// `POST /session/login`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

/// A JWT for the `Authorization: Bearer` header (or the `token` query of the WebSocket).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenResponse {
    pub token: String,
    pub token_type: String,
    pub issued_at: i64,
    pub expires_at: i64,
    pub name: String,
    pub role: Role,
}

/// What a credential may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    ReadOnly,
    ReadWrite,
    Administrator,
}

/// `POST /searches`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchRequest {
    pub query: String,
    /// How long the search runs; the daemon's default when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u32>,
    /// Stop once this many responses came in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_limit: Option<u32>,
    /// Stop once this many files came in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_limit: Option<u32>,
    /// Drop the responses of peers slower than this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_upload_speed: Option<u32>,
    /// Drop the responses of peers whose upload queue is longer than this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_queue_length: Option<u32>,
    /// Drop the responses with fewer files than this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_file_count: Option<u32>,
}

/// How a search stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchStatus {
    Running,
    Completed,
    Cancelled,
    TimedOut,
    ResponseLimitReached,
    FileLimitReached,
    Failed,
    /// A status a newer daemon added.
    #[serde(other)]
    Unknown,
}

impl SearchStatus {
    /// Whether the search will gather no more responses.
    #[must_use]
    pub const fn is_finished(self) -> bool {
        !matches!(self, Self::Running)
    }
}

/// A search and what it found so far, without the responses themselves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchInfo {
    pub id: String,
    pub query: String,
    pub status: SearchStatus,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub response_count: u32,
    pub file_count: u32,
    pub locked_file_count: u32,
}

/// Which way a transfer goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Download,
    Upload,
    /// A direction a newer daemon added.
    #[serde(other)]
    Unknown,
}

/// A download or an upload, as the daemon tracks it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransferInfo {
    pub id: i64,
    pub direction: Direction,
    pub user: String,
    /// The path on the sharing side, with backslash separators.
    pub path: String,
    pub size: u64,
    #[serde(flatten)]
    pub state: TransferState,
    pub bytes_transferred: u64,
    pub average_speed: u64,
    pub queue_position: Option<u32>,
    pub local_path: Option<String>,
    pub requested_at: i64,
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
}

/// What a [`TransferBatch`] does to each transfer it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferAction {
    /// Stop a download and keep what arrived.
    Pause,
    /// Continue a paused download from what arrived.
    Resume,
    /// Stop a transfer; one that is over is left as it is.
    Cancel,
    /// Stop a transfer and take it off the list.
    Remove,
    /// Start a failed or cancelled download over.
    Retry,
}

/// `POST /transfers/batch`: one action for several transfers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferBatch {
    pub action: TransferAction,
    pub ids: Vec<i64>,
}

/// A transfer a [`TransferBatch`] could not act on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchFailure {
    pub id: i64,
    pub message: String,
}

/// The answer to a [`TransferBatch`]: how many transfers it acted on, and the ones it could
/// not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchResult {
    pub done: u32,
    pub failed: Vec<BatchFailure>,
}

/// Which finished transfers `DELETE /transfers/{direction}/{kind}` removes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cleared {
    /// Everything that is over.
    Finished,
    /// What arrived whole.
    Succeeded,
    /// What failed, was refused, timed out or was cancelled.
    Failed,
}

/// `GET /transfers/uploads/queue`: whether the upload queue is held.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadQueue {
    pub paused: bool,
}

/// One file to download.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnqueueFile {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

/// `POST /transfers/downloads`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnqueueRequest {
    pub user: String,
    pub files: Vec<EnqueueFile>,
}

/// A file the daemon refused to enqueue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnqueueFailure {
    pub path: String,
    pub message: String,
}

/// The answer to an [`EnqueueRequest`]: the files taken and the files refused.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnqueueResult {
    pub enqueued: Vec<TransferInfo>,
    pub failed: Vec<EnqueueFailure>,
}

/// What a stream does with the file: where it stands in the peer's queue and the cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamState {
    /// Waiting in the peer's upload queue: no byte has arrived yet.
    Queued,
    /// Bytes are arriving.
    Running,
    /// The whole file is in the cache.
    Complete,
    /// The transfer ended before the file was complete; the next read starts it again.
    Failed,
    Cancelled,
    /// A state a newer daemon added.
    #[serde(other)]
    Unknown,
}

/// One file to stream after the one asked for.
pub type StreamNext = EnqueueFile;

/// `POST /streams`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamRequest {
    pub user: String,
    /// The peer-side path, as a search or browse reports it.
    pub path: String,
    /// The file's size; without it the daemon browses the peer for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// Whether the peer advertised a free upload slot (a search response says so). Only then
    /// may the daemon restart the transfer at a seek offset.
    #[serde(default)]
    pub free_slot: bool,
    /// Files that follow this one (the rest of its folder, in play order); the first is queued
    /// with the same peer now, so it is ready when this one ends.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub next: Vec<StreamNext>,
}

/// A file being streamed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamInfo {
    /// An unguessable id: the address of the stream is `{base}/stream/{id}`.
    pub id: String,
    pub user: String,
    pub path: String,
    pub size: u64,
    pub state: StreamState,
    /// Why a failed stream failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Bytes in the cache.
    pub downloaded: u64,
    /// Bytes in the cache from the start of the file without a gap: what plays without waiting.
    pub buffered: u64,
    /// Bytes per second of the transfer in progress.
    pub speed: u64,
    /// The byte ranges in the cache as `[start, end)` pairs, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ranges: Vec<(u64, u64)>,
    /// False for an MP4 whose index follows its audio: it plays once the download completes.
    pub progressive: bool,
    /// Where the stream is served, below the daemon's URL base: `/stream/{id}`.
    pub url: String,
    /// Where `keep` put the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept: Option<String>,
}

/// A shared folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareRootInfo {
    /// The virtual folder peers see.
    pub name: String,
    pub path: String,
    /// Who may see it: `public`, `buddy` or `trusted`.
    pub level: String,
    pub directories: u32,
    pub files: u32,
}

/// `POST /shares/roots`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddShareRoot {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
}

/// `GET /shares`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareStatus {
    pub scanning: bool,
    pub directories: u32,
    pub files: u32,
    pub roots: Vec<ShareRootInfo>,
}

/// A peer's presence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Presence {
    Offline,
    Away,
    Online,
    /// A presence a newer daemon added.
    #[serde(other)]
    Unknown,
}

/// `GET /users/{user}/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserStatus {
    pub user: String,
    pub presence: Presence,
    pub privileged: bool,
    pub average_speed: Option<u32>,
    pub uploads: Option<u64>,
    pub files: Option<u32>,
    pub directories: Option<u32>,
}

/// `GET /users/{user}/endpoint`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserEndpoint {
    pub address: String,
    pub port: u16,
}

/// `GET /users/{user}/info`: what a peer says about itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserProfile {
    pub description: String,
    pub has_picture: bool,
    /// How many upload slots the peer has, when it says; peers usually only say whether one is
    /// free (`free_slot`).
    pub upload_slots: Option<u32>,
    pub queue_length: u32,
    pub free_slot: bool,
}

/// `POST /users/{user}/directory`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectoryRequest {
    pub directory: String,
}

/// One folder of a peer's shares.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteDirectory {
    /// The full path, with backslash separators.
    pub name: String,
    pub files: Vec<SharedFile>,
}

/// A private conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Conversation {
    pub user: String,
    pub unread: u32,
    pub last_message_at: Option<i64>,
}

/// One private message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrivateMessage {
    pub id: i64,
    pub user: String,
    pub text: String,
    /// Whether the peer wrote it.
    pub incoming: bool,
    pub at: i64,
    pub read: bool,
}

/// The body of every endpoint that sends text: a private message, a room line, a ticker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextBody {
    pub text: String,
}

/// The body of `POST /now-playing/preview`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NowPlayingPreviewRequest {
    /// The `[now_playing]` settings to try, in `orf.toml`'s form; the saved ones when absent. A
    /// redacted `lastfm_api_key` stands for the saved key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub now_playing: Option<serde_json::Value>,
}

/// Where `POST /now-playing/say` says the line: a joined room or a user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NowPlayingTarget {
    Room(String),
    User(String),
}

/// What is playing, formatted by the settings; `None` when nothing is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NowPlayingText {
    pub text: Option<String>,
}

/// A chat room that exists on the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomSummary {
    pub name: String,
    pub users: u32,
    pub private: bool,
}

/// One line said in a room.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomMessage {
    pub room: String,
    pub user: String,
    pub text: String,
    pub at: i64,
    /// Whether we wrote it.
    pub own: bool,
}

/// A room the daemon has joined.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinedRoom {
    pub name: String,
    pub users: Vec<String>,
    pub tickers: Vec<RoomTickerInfo>,
}

/// One member's ticker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomTickerInfo {
    pub user: String,
    pub text: String,
}

/// An entry of the buddy, ban or ignore list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListEntryInfo {
    pub value: String,
    pub reason: String,
    pub added_at: i64,
    /// What the daemon keeps about a buddy; absent on the ban and ignore lists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buddy: Option<BuddyDetails>,
}

/// What a buddy is allowed and what the daemon does for them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuddyDetails {
    /// Trusted buddies see the trusted shares.
    pub trusted: bool,
    /// Tell when they come online.
    pub notify: bool,
    /// Their uploads are served first.
    pub prioritized: bool,
    /// Two-letter country code, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    /// Seconds since the epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<i64>,
}

/// `PATCH /buddies/{value}`: what is set changes, the rest stays.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuddyPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trusted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prioritized: Option<bool>,
}

/// A line of the wishlist: a search the daemon repeats.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WishInfo {
    pub query: String,
    pub enabled: bool,
    pub added_at: i64,
    pub last_searched: Option<i64>,
}

/// `POST /wishlist`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddWish {
    pub query: String,
}

/// `PATCH /wishlist/{query}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WishPatch {
    pub enabled: bool,
}

/// `GET /interests`: what the account likes and dislikes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InterestsInfo {
    pub likes: Vec<String>,
    pub dislikes: Vec<String>,
}

/// `POST /interests`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddInterest {
    pub item: String,
    /// A like when true, a dislike otherwise.
    pub like: bool,
}

/// An item the server recommends, with its score.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScoredItem {
    pub item: String,
    pub score: i32,
}

/// A user whose taste is close to ours.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimilarUser {
    pub user: String,
    pub weight: u32,
}

/// `GET /recommendations`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecommendationsInfo {
    pub recommended: Vec<ScoredItem>,
    /// Items the server would steer us away from, given our dislikes.
    #[serde(default)]
    pub unrecommended: Vec<ScoredItem>,
    pub global: Vec<ScoredItem>,
    pub similar_users: Vec<SimilarUser>,
}

/// `GET /recommendations/{item}`: items related to one item and the users who like it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemRelatedInfo {
    pub item: String,
    pub recommendations: Vec<ScoredItem>,
    pub users: Vec<String>,
}

/// `POST /session/port-check`: whether peers can reach the listening port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortCheck {
    pub ok: bool,
    /// `upnp`, `nat-pmp` or `none`.
    pub via: String,
    /// The address peers see, when mapping worked.
    pub external: Option<String>,
    /// What to do next, in words.
    pub advice: String,
}

/// `POST /bans`, `/ignores`, `/buddies`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddListEntry {
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// A recorded event (`GET /events`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventInfo {
    pub id: i64,
    pub at: i64,
    pub kind: String,
    pub data: serde_json::Value,
}

/// What the WebSocket (`GET /ws`) pushes, one JSON text frame each.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerEvent {
    /// Sent first: the daemon's state as of the subscription.
    Hello {
        session: SessionInfo,
    },
    Connected {
        username: String,
    },
    Disconnected {
        reason: String,
    },
    SearchStarted {
        search: SearchInfo,
    },
    SearchResponse {
        id: String,
        response: SearchResponse,
    },
    SearchFinished {
        search: SearchInfo,
    },
    Transfer {
        transfer: TransferInfo,
    },
    TransferRemoved {
        id: i64,
    },
    /// The upload queue was held or released.
    UploadsPaused {
        paused: bool,
    },
    PrivateMessage {
        message: PrivateMessage,
    },
    RoomMessage {
        message: RoomMessage,
    },
    RoomJoined {
        room: JoinedRoom,
    },
    RoomLeft {
        name: String,
    },
    SharesScanned {
        directories: u32,
        files: u32,
    },
    /// The server reported where a watched user stands (buddies are watched).
    Presence {
        user: String,
        presence: Presence,
        privileged: bool,
    },
    /// The server reported a user's share statistics.
    UserStats {
        user: String,
        /// Bytes per second, as the server records it.
        average_speed: u32,
        files: u32,
        directories: u32,
    },
    /// Someone came into a room we are in.
    RoomUserJoined {
        room: String,
        user: String,
    },
    /// Someone left a room we are in.
    RoomUserLeft {
        room: String,
        user: String,
    },
    /// A want was added or changed.
    Want {
        want: WantInfo,
    },
    WantRemoved {
        id: i64,
    },
    /// An automation job was created or moved on.
    AutomationJob {
        job: JobInfo,
    },
    /// An automation job was deleted from the history.
    AutomationJobRemoved {
        id: i64,
    },
    /// A job's candidates were ranked again, or one of them changed state.
    AutomationCandidates {
        job_id: i64,
        candidates: Vec<CandidateInfo>,
    },
    /// An event a newer daemon added. Only this stream is forward compatible: a newer daemon's
    /// want kinds, job stages and candidate states fail to decode, so upgrade the client and
    /// the daemon together.
    #[serde(other)]
    Unknown,
}

/// What a want asks automation for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WantKind {
    /// A MusicBrainz release.
    Release,
    /// A followed MusicBrainz artist: each new release becomes a release want.
    Artist,
    /// Free text, searched as it is.
    Query,
    /// A followed ListenBrainz user: each loved track becomes a query want.
    #[serde(rename = "listenbrainz")]
    ListenBrainz,
    /// A followed Last.fm user: each loved track becomes a query want.
    #[serde(rename = "lastfm")]
    LastFm,
}

impl WantKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Release => "release",
            Self::Artist => "artist",
            Self::Query => "query",
            Self::ListenBrainz => "listenbrainz",
            Self::LastFm => "lastfm",
        }
    }

    /// Whether the want is followed, not fetched: it gets no job of its own, only checked now
    /// and then for new wants.
    #[must_use]
    pub fn is_feed(self) -> bool {
        matches!(self, Self::Artist | Self::ListenBrainz | Self::LastFm)
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "release" => Self::Release,
            "artist" => Self::Artist,
            "query" => Self::Query,
            "listenbrainz" => Self::ListenBrainz,
            "lastfm" => Self::LastFm,
            _ => return None,
        })
    }
}

/// `GET /automation/wants`: something automation is asked to get.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WantInfo {
    pub id: i64,
    pub kind: WantKind,
    /// The release or artist MBID; the text of a query want; the user name of a ListenBrainz
    /// or Last.fm feed.
    pub target: String,
    /// The release title or the artist's name, as MusicBrainz has it; the user name of a feed.
    pub title: String,
    pub artist: String,
    /// The release date (`YYYY`, `YYYY-MM` or `YYYY-MM-DD`); empty when unknown.
    pub date: String,
    pub enabled: bool,
    /// The artist or feed want that added this one.
    pub parent_id: Option<i64>,
    pub added_at: i64,
    /// When a followed artist or feed was last checked for new releases or loved tracks.
    pub checked_at: Option<i64>,
    /// When a job brought the release into the library.
    pub fulfilled_at: Option<i64>,
}

/// `POST /automation/wants`. The daemon fills in the title, artist and date from MusicBrainz
/// (a feed's target is the user name on ListenBrainz or Last.fm).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddWant {
    pub kind: WantKind,
    /// A release or artist MBID (or its musicbrainz.org URL); the text of a query want; the
    /// user name of a ListenBrainz or Last.fm feed.
    pub target: String,
}

/// `PATCH /automation/wants/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WantPatch {
    pub enabled: bool,
}

/// Where a job stands. The stages run in this order; the last three are final.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStage {
    Queued,
    Searching,
    Ranking,
    Downloading,
    Verifying,
    Tagging,
    Importing,
    /// Telling the library servers.
    Notifying,
    Done,
    Failed,
    Cancelled,
}

impl JobStage {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Searching => "searching",
            Self::Ranking => "ranking",
            Self::Downloading => "downloading",
            Self::Verifying => "verifying",
            Self::Tagging => "tagging",
            Self::Importing => "importing",
            Self::Notifying => "notifying",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "queued" => Self::Queued,
            "searching" => Self::Searching,
            "ranking" => Self::Ranking,
            "downloading" => Self::Downloading,
            "verifying" => Self::Verifying,
            "tagging" => Self::Tagging,
            "importing" => Self::Importing,
            "notifying" => Self::Notifying,
            "done" => Self::Done,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            _ => return None,
        })
    }

    /// Done, failed or cancelled.
    #[must_use]
    pub fn is_final(self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Cancelled)
    }
}

/// `GET /automation/jobs`: one run of the pipeline for a want.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobInfo {
    pub id: i64,
    pub want_id: i64,
    pub kind: WantKind,
    pub title: String,
    pub artist: String,
    pub date: String,
    pub stage: JobStage,
    /// The rank of the candidate being tried.
    pub candidate: Option<u32>,
    /// Bytes of that candidate downloaded so far, and its size.
    pub bytes: u64,
    pub total: u64,
    /// Why the job failed, or what the last failed candidate ran into.
    pub error: Option<String>,
    /// Where the release was imported to.
    pub library_dir: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub finished_at: Option<i64>,
}

/// An audio file of a candidate folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateFile {
    /// The full remote path, backslash separated.
    pub path: String,
    pub size: u64,
    /// Kbit/s.
    pub bitrate: Option<u32>,
    /// Seconds.
    pub duration: Option<u32>,
    pub sample_rate: Option<u32>,
    pub bit_depth: Option<u32>,
}

/// One criterion of a candidate's score.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScorePoint {
    /// `format`, `bitrate`, `tracks`, `durations`, `slot`, `speed` or `history`.
    pub criterion: String,
    pub points: i32,
    /// What was seen, e.g. `FLAC 16/44.1`, `9 of 9 tracks`, `2 delivered, 0 failed`.
    pub detail: String,
}

/// Where a candidate stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateState {
    /// Not tried yet.
    Pending,
    Downloading,
    /// Tried; see `failure`.
    Failed,
    /// Downloaded and verified: the job goes on with it.
    Chosen,
}

impl CandidateState {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Downloading => "downloading",
            Self::Failed => "failed",
            Self::Chosen => "chosen",
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "pending" => Self::Pending,
            "downloading" => Self::Downloading,
            "failed" => Self::Failed,
            "chosen" => Self::Chosen,
            _ => return None,
        })
    }
}

/// A folder a job's search found, with its score.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateInfo {
    /// 1 is the best.
    pub rank: u32,
    pub user: String,
    /// The remote folder, backslash separated.
    pub directory: String,
    pub files: Vec<CandidateFile>,
    pub score: i32,
    pub reasons: Vec<ScorePoint>,
    /// Why the candidate cannot be used (`22 ≠ 9 tracks`); rejected candidates are never tried.
    pub rejected: Option<String>,
    pub state: CandidateState,
    /// Why a tried candidate failed.
    pub failure: Option<String>,
}

/// `GET /automation/jobs/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobDetail {
    pub job: JobInfo,
    pub candidates: Vec<CandidateInfo>,
}

/// `GET /automation/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationStatus {
    /// Whether `[automation] enabled` is on.
    pub enabled: bool,
    /// When the global search limit lets the next automation search go out.
    pub next_search_at: Option<i64>,
    /// Jobs neither done, failed nor cancelled.
    pub active_jobs: u32,
}

/// `GET /automation/musicbrainz/releases` and `/artists`: a MusicBrainz search hit to add as a
/// want.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MusicBrainzHit {
    pub mbid: String,
    /// The release title, or the artist's name.
    pub title: String,
    /// The release's artist credit; the artist's disambiguation for an artist.
    pub artist: String,
    pub date: String,
    pub country: String,
    /// `CD`, `Digital Media`, …; empty for an artist.
    pub format: String,
    /// Tracks on the release; zero for an artist.
    pub tracks: u32,
    /// MusicBrainz's relevance, 0 to 100.
    pub score: u8,
}

/// A browse result: everything a peer shares.
pub type Browse = SharedListing;

/// How a script of the script runtime stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScriptState {
    /// Found in the scripts folder, but switched off.
    Disabled,
    /// Loaded; its handlers run on the events it subscribed to.
    Running,
    /// Switched on, but it could not be loaded; `error` says why.
    Failed,
    /// A state a newer daemon added.
    #[serde(other)]
    Unknown,
}

/// `GET /scripts`: one `*.rhai` file of the scripts folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptInfo {
    /// The file name, which also identifies the script (`auto-reply.rhai`).
    pub name: String,
    /// Whether it is switched on in `[scripts] enabled`.
    pub enabled: bool,
    pub state: ScriptState,
    /// Why it could not be loaded, or what its latest handler failed with.
    pub error: Option<String>,
    /// The events its handlers subscribed to (`private_message`, …).
    pub events: Vec<String>,
    /// How many events its handlers ran for since it was loaded.
    pub handled: u64,
    /// How many handler runs threw, ran out of time or were dropped since it was loaded.
    pub errors: u64,
    /// The latest lines it logged, oldest first.
    pub log: Vec<String>,
}

/// `PATCH /scripts/{name}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptPatch {
    pub enabled: bool,
}

/// Every event type a webhook or script can subscribe to in `on`: slskd's, then orf's own.
/// `Any` takes them all. Matching is case-insensitive.
pub const EVENT_TYPES: &[&str] = &[
    "Any",
    "DownloadFileComplete",
    "DownloadDirectoryComplete",
    "UploadFileComplete",
    "PrivateMessageReceived",
    "RoomMessageReceived",
    "SoulseekClientConnected",
    "SoulseekClientDisconnected",
    "WantAdded",
    "AutomationJobUpdated",
    "AutomationJobCompleted",
    "AutomationJobFailed",
    "AutomationJobCancelled",
];

fn default_timeout_ms() -> u64 {
    5000
}

fn default_attempts() -> u32 {
    1
}

/// One header a webhook sends. `GET /integrations` shows the value as `REDACTED`; sending that
/// back keeps the saved value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeaderPair {
    pub name: String,
    pub value: String,
}

/// A webhook: an HTTP POST of the event's JSON to `url` when an event in `on` happens
/// (slskd's `integration.webhooks`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebhookConfig {
    /// The webhook's name; it is the key it is stored under.
    pub name: String,
    /// The event types it listens to, like `DownloadFileComplete`, or `Any`.
    pub on: Vec<String>,
    /// Where to POST; it starts with `http://` or `https://`.
    pub url: String,
    #[serde(default)]
    pub headers: Vec<HeaderPair>,
    /// Accept a server certificate that does not verify.
    #[serde(default)]
    pub ignore_certificate_errors: bool,
    /// How long one call may take, in milliseconds; at least 500.
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    /// How many times a failing call is made before giving up.
    #[serde(default = "default_attempts")]
    pub attempts: u32,
}

/// What a script runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HookRun {
    /// A command line, run by the system shell.
    Command { command: String },
    /// A program, with its arguments.
    Executable {
        executable: String,
        #[serde(default)]
        args: Vec<String>,
    },
}

/// A script: a program run with the event's JSON in `SLSKD_SCRIPT_DATA` when an event in `on`
/// happens (slskd's `integration.scripts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookScript {
    pub name: String,
    pub on: Vec<String>,
    pub run: HookRun,
}

/// What `PUT /integrations` answers: the saved integrations take effect when the daemon restarts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestartRequired {
    pub restart_required: bool,
}

/// `GET /integrations` and `PUT /integrations`: the webhooks and scripts the daemon runs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Integrations {
    #[serde(default)]
    pub webhooks: Vec<WebhookConfig>,
    #[serde(default)]
    pub scripts: Vec<HookScript>,
}

/// `GET /integrations/deliveries` and `POST /integrations/webhooks/test`: the last call a
/// webhook made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebhookDelivery {
    pub name: String,
    /// When the delivery ended, in milliseconds since the Unix epoch.
    pub at_ms: i64,
    /// The event type delivered.
    pub event: String,
    pub ok: bool,
    /// The HTTP status the endpoint answered with, if it answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// Why the delivery failed, if it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// How many calls were made.
    pub attempts: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The name of a kind on the wire is the one the database and the CLI use.
    #[test]
    fn a_want_kind_is_named_the_same_in_json_and_in_text() {
        for kind in [
            WantKind::Release,
            WantKind::Artist,
            WantKind::Query,
            WantKind::ListenBrainz,
            WantKind::LastFm,
        ] {
            let json = serde_json::to_string(&kind).unwrap();
            assert_eq!(json, format!("\"{}\"", kind.as_str()));
            assert_eq!(serde_json::from_str::<WantKind>(&json).unwrap(), kind);
            assert_eq!(WantKind::parse(kind.as_str()), Some(kind));
        }
    }
}
