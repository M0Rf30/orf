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
    pub global: Vec<ScoredItem>,
    pub similar_users: Vec<SimilarUser>,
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
}

/// A browse result: everything a peer shares.
pub type Browse = SharedListing;
