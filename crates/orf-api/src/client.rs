// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A typed async client of the native API (`/api/orf/v1`). It runs on a native tokio runtime
//! and in the browser (wasm32), where it speaks `fetch` and the browser's `WebSocket`.

use std::fmt::Write as _;
use std::pin::Pin;
use std::time::Duration;

use futures_util::{Stream, StreamExt};
use reqwest::Method;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::v1::{
    API_PREFIX, AddInterest, AddListEntry, AddShareRoot, AddWant, AddWish, ApiErrorBody,
    AutomationStatus, BuddyPatch, Conversation, DirectoryRequest, EnqueueRequest, EnqueueResult,
    EventInfo, Integrations, InterestsInfo, ItemRelatedInfo, JobDetail, JobInfo, JoinedRoom,
    ListEntryInfo, LoginRequest, MusicBrainzHit, NowPlayingPreviewRequest, NowPlayingTarget,
    NowPlayingText, PortCheck, PrivateMessage, RecommendationsInfo, RemoteDirectory,
    RestartRequired, RoomMessage, RoomSummary, ScriptInfo, ScriptPatch, SearchInfo, SearchRequest,
    ServerEvent, SessionInfo, ShareRootInfo, ShareStatus, StreamInfo, StreamRequest, TextBody,
    TokenResponse, TransferInfo, UserEndpoint, UserProfile, UserStatus, WantInfo, WantKind,
    WantPatch, WebhookConfig, WebhookDelivery, WishInfo, WishPatch,
};
use crate::{SearchResponse, SharedListing};

/// What can go wrong talking to the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The request never got an answer.
    Transport(String),
    /// The daemon answered with an error status.
    Status { status: u16, message: String },
    /// The answer was not what the API promises.
    Decode(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transport(message) => write!(f, "cannot reach the daemon: {message}"),
            Self::Status { status, message } => {
                write!(f, "the daemon answered {status}: {message}")
            }
            Self::Decode(message) => write!(f, "unexpected answer from the daemon: {message}"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// How the client proves who it is.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Auth {
    /// The daemon runs without authentication.
    #[default]
    None,
    /// An API key (`X-API-Key`).
    ApiKey(String),
    /// A JWT from [`Client::login`] (`Authorization: Bearer`).
    Bearer(String),
    /// The session cookie [`Client::login`] set in the browser, sent with every request and
    /// backed by the CSRF token the login left in a cookie (`X-CSRF-Token`). Only a page served
    /// by the daemon itself keeps the cookie; elsewhere (and outside a browser) this sends
    /// nothing.
    Cookie,
}

/// The WebSocket event stream.
#[cfg(not(target_arch = "wasm32"))]
pub type EventStream = Pin<Box<dyn Stream<Item = Result<ServerEvent>> + Send>>;
/// The WebSocket event stream.
#[cfg(target_arch = "wasm32")]
pub type EventStream = Pin<Box<dyn Stream<Item = Result<ServerEvent>>>>;

/// A connection to one daemon.
#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
    /// The daemon's URL up to the URL base, without a trailing slash.
    base: String,
    auth: Auth,
}

impl Client {
    /// `base` is the daemon's URL, e.g. `http://127.0.0.1:5030` or `https://host/orf`.
    #[must_use]
    pub fn new(base: &str, auth: Auth) -> Self {
        Self {
            http: http_client(),
            base: base.trim_end_matches('/').to_owned(),
            auth,
        }
    }

    /// The same client with other credentials.
    #[must_use]
    pub fn with_auth(mut self, auth: Auth) -> Self {
        self.auth = auth;
        self
    }

    fn url(&self, path: &str) -> String {
        format!("{}{API_PREFIX}{path}", self.base)
    }

    fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        let changes = !matches!(method, Method::GET | Method::HEAD | Method::OPTIONS);
        let builder = self
            .http
            .request(method, self.url(path))
            .timeout(REQUEST_TIMEOUT);
        match &self.auth {
            Auth::None => builder,
            Auth::ApiKey(key) => builder.header("X-API-Key", key),
            Auth::Bearer(token) => builder.bearer_auth(token),
            Auth::Cookie => cookie_auth(builder, changes),
        }
    }

    async fn finish(request: reqwest::RequestBuilder) -> Result<reqwest::Response> {
        let response = request
            .send()
            .await
            .map_err(|e| Error::Transport(e.to_string()))?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let text = response.text().await.unwrap_or_default();
        let message = serde_json::from_str::<ApiErrorBody>(&text)
            .map(|body| body.error)
            .unwrap_or(text);
        Err(Error::Status {
            status: status.as_u16(),
            message,
        })
    }

    async fn json<T: DeserializeOwned>(request: reqwest::RequestBuilder) -> Result<T> {
        let response = Self::finish(request).await?;
        let bytes = response
            .bytes()
            .await
            .map_err(|e| Error::Transport(e.to_string()))?;
        serde_json::from_slice(&bytes).map_err(|e| Error::Decode(e.to_string()))
    }

    async fn empty(request: reqwest::RequestBuilder) -> Result<()> {
        Self::finish(request).await.map(drop)
    }

    async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        Self::json(self.request(Method::GET, path)).await
    }

    async fn post<B: Serialize + Sync, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T> {
        Self::json(self.request(Method::POST, path).json(body)).await
    }

    async fn post_empty<B: Serialize + Sync>(&self, path: &str, body: &B) -> Result<()> {
        Self::empty(self.request(Method::POST, path).json(body)).await
    }

    async fn delete(&self, path: &str) -> Result<()> {
        Self::empty(self.request(Method::DELETE, path)).await
    }

    // Session

    /// Exchange the account's credentials for a token; use it with [`Client::with_auth`].
    ///
    /// In a browser the daemon's answer also sets the session cookie, when the page and the
    /// daemon share an origin.
    pub async fn login(&self, username: &str, password: &str) -> Result<TokenResponse> {
        let body = LoginRequest {
            username: username.into(),
            password: password.into(),
        };
        Self::json(with_credentials(
            self.http
                .request(Method::POST, self.url("/session/login"))
                .json(&body),
        ))
        .await
    }

    pub async fn session(&self) -> Result<SessionInfo> {
        self.get("/session").await
    }

    /// Log in to the Soulseek network.
    pub async fn connect(&self) -> Result<SessionInfo> {
        self.post("/session/connect", &serde_json::Value::Null)
            .await
    }

    /// Leave the Soulseek network.
    pub async fn disconnect(&self) -> Result<()> {
        self.post_empty("/session/disconnect", &serde_json::Value::Null)
            .await
    }

    /// End the login: the token stops being the way in for this client, and the cookies clear.
    pub async fn logout(&self) -> Result<()> {
        self.post_empty("/session/logout", &serde_json::Value::Null)
            .await
    }

    // Searches

    pub async fn start_search(&self, request: &SearchRequest) -> Result<SearchInfo> {
        self.post("/searches", request).await
    }

    pub async fn searches(&self) -> Result<Vec<SearchInfo>> {
        self.get("/searches").await
    }

    pub async fn search(&self, id: &str) -> Result<SearchInfo> {
        self.get(&format!("/searches/{}", enc(id))).await
    }

    pub async fn search_responses(&self, id: &str) -> Result<Vec<SearchResponse>> {
        self.get(&format!("/searches/{}/responses", enc(id))).await
    }

    /// Stop a running search; what it found stays.
    pub async fn cancel_search(&self, id: &str) -> Result<SearchInfo> {
        self.post(
            &format!("/searches/{}/cancel", enc(id)),
            &serde_json::Value::Null,
        )
        .await
    }

    pub async fn delete_search(&self, id: &str) -> Result<()> {
        self.delete(&format!("/searches/{}", enc(id))).await
    }

    // Transfers

    pub async fn downloads(&self) -> Result<Vec<TransferInfo>> {
        self.get("/transfers/downloads").await
    }

    pub async fn uploads(&self) -> Result<Vec<TransferInfo>> {
        self.get("/transfers/uploads").await
    }

    pub async fn enqueue(&self, request: &EnqueueRequest) -> Result<EnqueueResult> {
        self.post("/transfers/downloads", request).await
    }

    pub async fn transfer(&self, id: i64) -> Result<TransferInfo> {
        self.get(&format!("/transfers/{id}")).await
    }

    /// Cancel a transfer; with `remove` it also leaves the list.
    pub async fn cancel_transfer(&self, id: i64, remove: bool) -> Result<()> {
        self.delete(&format!("/transfers/{id}?remove={remove}"))
            .await
    }

    /// Download a failed or cancelled file again.
    pub async fn retry_transfer(&self, id: i64) -> Result<TransferInfo> {
        self.post(&format!("/transfers/{id}/retry"), &serde_json::Value::Null)
            .await
    }

    /// Stop a download and keep what arrived.
    pub async fn pause_transfer(&self, id: i64) -> Result<TransferInfo> {
        self.post(&format!("/transfers/{id}/pause"), &serde_json::Value::Null)
            .await
    }

    /// Continue a paused download from what arrived.
    pub async fn resume_transfer(&self, id: i64) -> Result<TransferInfo> {
        self.post(&format!("/transfers/{id}/resume"), &serde_json::Value::Null)
            .await
    }

    /// Do one thing to several transfers.
    pub async fn transfer_batch(
        &self,
        batch: &crate::v1::TransferBatch,
    ) -> Result<crate::v1::BatchResult> {
        self.post("/transfers/batch", batch).await
    }

    /// Drop the transfers of a direction that are over, as `which` says, from the list.
    pub async fn clear_transfers(
        &self,
        direction: crate::v1::Direction,
        which: crate::v1::Cleared,
    ) -> Result<()> {
        let word = match direction {
            crate::v1::Direction::Download => "downloads",
            crate::v1::Direction::Upload => "uploads",
            crate::v1::Direction::Unknown => {
                return Err(Error::Status {
                    status: 400,
                    message: "unknown transfer direction".into(),
                });
            }
        };
        let kind = match which {
            crate::v1::Cleared::Finished => "finished",
            crate::v1::Cleared::Succeeded => "succeeded",
            crate::v1::Cleared::Failed => "failed",
        };
        self.delete(&format!("/transfers/{word}/{kind}")).await
    }

    /// Whether the upload queue is held.
    pub async fn upload_queue(&self) -> Result<crate::v1::UploadQueue> {
        self.get("/transfers/uploads/queue").await
    }

    /// Hold the upload queue, or let it run again.
    pub async fn set_uploads_paused(&self, paused: bool) -> Result<crate::v1::UploadQueue> {
        let action = if paused { "pause" } else { "resume" };
        self.post(
            &format!("/transfers/uploads/queue/{action}"),
            &serde_json::Value::Null,
        )
        .await
    }

    // Streams

    /// Start streaming a file; play it from [`Client::stream_url`].
    pub async fn start_stream(&self, request: &StreamRequest) -> Result<StreamInfo> {
        self.post("/streams", request).await
    }

    pub async fn streams(&self) -> Result<Vec<StreamInfo>> {
        self.get("/streams").await
    }

    pub async fn stream(&self, id: &str) -> Result<StreamInfo> {
        self.get(&format!("/streams/{}", enc(id))).await
    }

    /// Stop a stream and drop its cache.
    pub async fn cancel_stream(&self, id: &str) -> Result<()> {
        self.delete(&format!("/streams/{}", enc(id))).await
    }

    /// Move a finished stream into the download directory.
    pub async fn keep_stream(&self, id: &str) -> Result<TransferInfo> {
        self.post(
            &format!("/streams/{}/keep", enc(id)),
            &serde_json::Value::Null,
        )
        .await
    }

    /// The address a player opens for `stream`.
    #[must_use]
    pub fn stream_url(&self, stream: &StreamInfo) -> String {
        format!("{}{}", self.base, stream.url)
    }

    // Shares

    pub async fn shares(&self) -> Result<ShareStatus> {
        self.get("/shares").await
    }

    pub async fn rescan_shares(&self) -> Result<()> {
        self.post_empty("/shares/rescan", &serde_json::Value::Null)
            .await
    }

    pub async fn add_share_root(&self, root: &AddShareRoot) -> Result<ShareRootInfo> {
        self.post("/shares/roots", root).await
    }

    pub async fn remove_share_root(&self, name: &str) -> Result<()> {
        self.delete(&format!("/shares/roots/{}", enc(name))).await
    }

    // Users

    pub async fn user_status(&self, user: &str) -> Result<UserStatus> {
        self.get(&format!("/users/{}/status", enc(user))).await
    }

    pub async fn user_endpoint(&self, user: &str) -> Result<UserEndpoint> {
        self.get(&format!("/users/{}/endpoint", enc(user))).await
    }

    pub async fn user_profile(&self, user: &str) -> Result<UserProfile> {
        self.get(&format!("/users/{}/info", enc(user))).await
    }

    /// Everything a peer shares.
    pub async fn browse(&self, user: &str) -> Result<SharedListing> {
        self.get(&format!("/users/{}/browse", enc(user))).await
    }

    /// One folder of a peer's shares.
    pub async fn directory(&self, user: &str, directory: &str) -> Result<Vec<RemoteDirectory>> {
        self.post(
            &format!("/users/{}/directory", enc(user)),
            &DirectoryRequest {
                directory: directory.into(),
            },
        )
        .await
    }

    // Messages

    pub async fn conversations(&self) -> Result<Vec<Conversation>> {
        self.get("/messages").await
    }

    pub async fn messages(&self, user: &str) -> Result<Vec<PrivateMessage>> {
        self.get(&format!("/messages/{}", enc(user))).await
    }

    pub async fn send_message(&self, user: &str, text: &str) -> Result<PrivateMessage> {
        self.post(
            &format!("/messages/{}", enc(user)),
            &TextBody { text: text.into() },
        )
        .await
    }

    /// Mark a conversation as read.
    pub async fn acknowledge_messages(&self, user: &str) -> Result<()> {
        Self::empty(self.request(Method::PUT, &format!("/messages/{}/read", enc(user)))).await
    }

    pub async fn delete_conversation(&self, user: &str) -> Result<()> {
        self.delete(&format!("/messages/{}", enc(user))).await
    }

    // Rooms

    pub async fn available_rooms(&self) -> Result<Vec<RoomSummary>> {
        self.get("/rooms").await
    }

    pub async fn joined_rooms(&self) -> Result<Vec<JoinedRoom>> {
        self.get("/rooms/joined").await
    }

    pub async fn join_room(&self, room: &str) -> Result<JoinedRoom> {
        self.post(
            &format!("/rooms/joined/{}", enc(room)),
            &serde_json::Value::Null,
        )
        .await
    }

    pub async fn leave_room(&self, room: &str) -> Result<()> {
        self.delete(&format!("/rooms/joined/{}", enc(room))).await
    }

    pub async fn room_messages(&self, room: &str) -> Result<Vec<RoomMessage>> {
        self.get(&format!("/rooms/joined/{}/messages", enc(room)))
            .await
    }

    pub async fn say_in_room(&self, room: &str, text: &str) -> Result<()> {
        self.post_empty(
            &format!("/rooms/joined/{}/messages", enc(room)),
            &TextBody { text: text.into() },
        )
        .await
    }

    // Lists

    pub async fn list(&self, list: ListKind) -> Result<Vec<ListEntryInfo>> {
        self.get(list.path()).await
    }

    pub async fn add_to_list(&self, list: ListKind, entry: &AddListEntry) -> Result<ListEntryInfo> {
        self.post(list.path(), entry).await
    }

    pub async fn remove_from_list(&self, list: ListKind, value: &str) -> Result<()> {
        self.delete(&format!("{}/{}", list.path(), enc(value)))
            .await
    }

    /// Change what the daemon keeps about a buddy.
    pub async fn patch_buddy(&self, value: &str, patch: &BuddyPatch) -> Result<ListEntryInfo> {
        Self::json(
            self.request(Method::PATCH, &format!("/buddies/{}", enc(value)))
                .json(patch),
        )
        .await
    }

    // Wishlist

    pub async fn wishlist(&self) -> Result<Vec<WishInfo>> {
        self.get("/wishlist").await
    }

    pub async fn add_wish(&self, query: &str) -> Result<WishInfo> {
        self.post(
            "/wishlist",
            &AddWish {
                query: query.into(),
            },
        )
        .await
    }

    pub async fn set_wish_enabled(&self, query: &str, enabled: bool) -> Result<WishInfo> {
        Self::json(
            self.request(Method::PATCH, &format!("/wishlist/{}", enc(query)))
                .json(&WishPatch { enabled }),
        )
        .await
    }

    pub async fn remove_wish(&self, query: &str) -> Result<()> {
        self.delete(&format!("/wishlist/{}", enc(query))).await
    }

    // Automation

    pub async fn automation_status(&self) -> Result<AutomationStatus> {
        self.get("/automation/status").await
    }

    pub async fn wants(&self) -> Result<Vec<WantInfo>> {
        self.get("/automation/wants").await
    }

    /// Adds a want; the daemon looks the release or artist up on MusicBrainz first.
    pub async fn add_want(&self, kind: WantKind, target: &str) -> Result<WantInfo> {
        self.post(
            "/automation/wants",
            &AddWant {
                kind,
                target: target.into(),
            },
        )
        .await
    }

    pub async fn set_want_enabled(&self, id: i64, enabled: bool) -> Result<WantInfo> {
        Self::json(
            self.request(Method::PATCH, &format!("/automation/wants/{id}"))
                .json(&WantPatch { enabled }),
        )
        .await
    }

    /// Removes a want and its jobs; a job in flight is cancelled.
    pub async fn remove_want(&self, id: i64) -> Result<()> {
        self.delete(&format!("/automation/wants/{id}")).await
    }

    /// The most recent jobs first.
    pub async fn jobs(&self) -> Result<Vec<JobInfo>> {
        self.get("/automation/jobs").await
    }

    pub async fn job(&self, id: i64) -> Result<JobDetail> {
        self.get(&format!("/automation/jobs/{id}")).await
    }

    /// Starts a new job for the want of a finished one.
    pub async fn retry_job(&self, id: i64) -> Result<JobInfo> {
        Self::json(self.request(Method::POST, &format!("/automation/jobs/{id}/retry"))).await
    }

    /// Deletes a finished job from the history.
    pub async fn remove_job(&self, id: i64) -> Result<()> {
        self.delete(&format!("/automation/jobs/{id}")).await
    }

    pub async fn cancel_job(&self, id: i64) -> Result<JobInfo> {
        Self::json(self.request(Method::POST, &format!("/automation/jobs/{id}/cancel"))).await
    }

    /// Gives up on the candidate being downloaded and goes on with the next one.
    pub async fn skip_candidate(&self, id: i64) -> Result<JobInfo> {
        Self::json(self.request(Method::POST, &format!("/automation/jobs/{id}/skip"))).await
    }

    /// Searches MusicBrainz for releases to want.
    pub async fn musicbrainz_releases(&self, query: &str) -> Result<Vec<MusicBrainzHit>> {
        self.get(&format!(
            "/automation/musicbrainz/releases?q={}",
            enc(query)
        ))
        .await
    }

    /// Searches MusicBrainz for artists to follow.
    pub async fn musicbrainz_artists(&self, query: &str) -> Result<Vec<MusicBrainzHit>> {
        self.get(&format!("/automation/musicbrainz/artists?q={}", enc(query)))
            .await
    }

    // Scripts

    pub async fn scripts(&self) -> Result<Vec<ScriptInfo>> {
        self.get("/scripts").await
    }

    /// Switches a script on or off, and returns how it stands.
    pub async fn set_script_enabled(&self, name: &str, enabled: bool) -> Result<ScriptInfo> {
        Self::json(
            self.request(Method::PATCH, &format!("/scripts/{}", enc(name)))
                .json(&ScriptPatch { enabled }),
        )
        .await
    }

    /// Reads the scripts folder again and restarts the scripts that are on.
    pub async fn reload_scripts(&self) -> Result<Vec<ScriptInfo>> {
        Self::json(self.request(Method::POST, "/scripts/reload")).await
    }

    // Interests

    pub async fn interests(&self) -> Result<InterestsInfo> {
        self.get("/interests").await
    }

    pub async fn add_interest(&self, item: &str, like: bool) -> Result<InterestsInfo> {
        self.post(
            "/interests",
            &AddInterest {
                item: item.into(),
                like,
            },
        )
        .await
    }

    pub async fn remove_interest(&self, item: &str, like: bool) -> Result<InterestsInfo> {
        let kind = if like { "likes" } else { "dislikes" };
        Self::json(self.request(Method::DELETE, &format!("/interests/{kind}/{}", enc(item)))).await
    }

    /// What the server recommends for our taste; it takes a few seconds.
    pub async fn recommendations(&self) -> Result<RecommendationsInfo> {
        self.get("/recommendations").await
    }

    /// Items related to `item` and the users who like it; it takes a few seconds.
    pub async fn item_related(&self, item: &str) -> Result<ItemRelatedInfo> {
        self.get(&format!("/recommendations/{}", enc(item))).await
    }

    /// Whether peers can reach the listening port.
    pub async fn check_port(&self) -> Result<PortCheck> {
        self.post("/session/port-check", &serde_json::Value::Null)
            .await
    }

    // Integrations

    /// The webhooks and scripts the daemon runs (header values redacted).
    pub async fn integrations(&self) -> Result<Integrations> {
        self.get("/integrations").await
    }

    /// Replaces the webhooks and scripts; they apply after a restart. A header value sent back as
    /// `REDACTED` keeps the saved one.
    pub async fn set_integrations(&self, integrations: &Integrations) -> Result<RestartRequired> {
        Self::json(
            self.request(Method::PUT, "/integrations")
                .json(integrations),
        )
        .await
    }

    /// The last delivery of each webhook that has made one.
    pub async fn webhook_deliveries(&self) -> Result<Vec<WebhookDelivery>> {
        self.get("/integrations/deliveries").await
    }

    /// Sends a `Noop` event to a webhook once and reports what came of it.
    pub async fn test_webhook(&self, webhook: &WebhookConfig) -> Result<WebhookDelivery> {
        self.post("/integrations/webhooks/test", webhook).await
    }

    // Now playing

    /// What the settings (the saved ones when `now_playing` is `None`) make of what is playing;
    /// `text` is `None` when nothing plays. A source that fails is an error.
    pub async fn preview_now_playing(
        &self,
        now_playing: Option<&serde_json::Value>,
    ) -> Result<NowPlayingText> {
        let body = NowPlayingPreviewRequest {
            now_playing: now_playing.cloned(),
        };
        self.post("/now-playing/preview", &body).await
    }

    /// Says what is playing in a joined room or to a user; `text` is `None`, and nothing is
    /// sent, when nothing plays.
    pub async fn say_now_playing(&self, target: &NowPlayingTarget) -> Result<NowPlayingText> {
        self.post("/now-playing/say", target).await
    }

    // Settings and events

    /// The settings as JSON (secrets redacted).
    pub async fn settings(&self) -> Result<serde_json::Value> {
        self.get("/settings").await
    }

    /// Merge `patch` into the settings (JSON merge patch); returns the result.
    pub async fn patch_settings(&self, patch: &serde_json::Value) -> Result<serde_json::Value> {
        Self::json(self.request(Method::PATCH, "/settings").json(patch)).await
    }

    /// Recorded events with an id above `after`, oldest first.
    pub async fn events(&self, after: i64, limit: u32) -> Result<Vec<EventInfo>> {
        Self::json(
            self.request(Method::GET, "/events")
                .query(&[("after", after.to_string()), ("limit", limit.to_string())]),
        )
        .await
    }

    /// The live event stream. The daemon sends a `hello` first.
    pub async fn subscribe(&self) -> Result<EventStream> {
        let mut url = self.url("/ws");
        if let Some(rest) = url.strip_prefix("https://") {
            url = format!("wss://{rest}");
        } else if let Some(rest) = url.strip_prefix("http://") {
            url = format!("ws://{rest}");
        }
        // Browsers cannot set headers on a WebSocket, so there the credential rides in the query;
        // natively it goes in the handshake's headers, out of the URL that proxies log.
        #[cfg(target_arch = "wasm32")]
        {
            match &self.auth {
                Auth::ApiKey(key) => {
                    let _ = write!(url, "?api_key={}", enc(key));
                }
                Auth::Bearer(token) => {
                    let _ = write!(url, "?token={}", enc(token));
                }
                // The browser sends the cookie with the handshake.
                Auth::None | Auth::Cookie => {}
            }
            connect_ws(&url).await
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            connect_ws(&url, &self.auth).await
        }
    }
}

/// The three lists of people the daemon keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListKind {
    Buddies,
    Bans,
    Ignores,
}

impl ListKind {
    const fn path(self) -> &'static str {
        match self {
            Self::Buddies => "/buddies",
            Self::Bans => "/bans",
            Self::Ignores => "/ignores",
        }
    }
}

/// Percent-encode a path segment or query value.
fn enc(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// A request that reads and stores cookies: only the browser has any.
#[cfg(target_arch = "wasm32")]
fn with_credentials(builder: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    builder.fetch_credentials_include()
}

#[cfg(not(target_arch = "wasm32"))]
fn with_credentials(builder: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    builder
}

/// The session cookie rides with the request; one that changes something also names the CSRF
/// token the login left in a cookie the page may read.
#[cfg(target_arch = "wasm32")]
fn cookie_auth(builder: reqwest::RequestBuilder, changes: bool) -> reqwest::RequestBuilder {
    let builder = builder.fetch_credentials_include();
    match changes.then(|| page_cookie("orf_csrf")).flatten() {
        Some(token) => builder.header("X-CSRF-Token", token),
        None => builder,
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn cookie_auth(builder: reqwest::RequestBuilder, _changes: bool) -> reqwest::RequestBuilder {
    builder
}

/// The value of a cookie the page can read.
#[cfg(target_arch = "wasm32")]
fn page_cookie(name: &str) -> Option<String> {
    use web_sys::wasm_bindgen::JsCast as _;
    let document = web_sys::window()?.document()?;
    let cookies = document
        .dyn_into::<web_sys::HtmlDocument>()
        .ok()?
        .cookie()
        .ok()?;
    cookies.split(';').find_map(|pair| {
        let (key, value) = pair.trim().split_once('=')?;
        (key == name).then(|| value.to_owned())
    })
}

/// How long a connection may take to open.
#[cfg(not(target_arch = "wasm32"))]
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// The longest a request may take, the daemon's slowest answer (a browse) included.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
/// How long the event stream may be quiet before the client pings the daemon, and again
/// before it gives the connection up as dead.
#[cfg(not(target_arch = "wasm32"))]
const QUIET: Duration = Duration::from_secs(20);

/// Without timeouts a daemon that hangs, or a connection that died without a word, would hold
/// every caller forever. (A browser's `fetch` has no connect timeout of its own to set.)
fn http_client() -> reqwest::Client {
    #[cfg(not(target_arch = "wasm32"))]
    {
        reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .unwrap_or_default()
    }
    #[cfg(target_arch = "wasm32")]
    reqwest::Client::new()
}

fn parse_event(text: &str) -> Result<ServerEvent> {
    serde_json::from_str(text).map_err(|e| Error::Decode(e.to_string()))
}

#[cfg(not(target_arch = "wasm32"))]
async fn connect_ws(url: &str, auth: &Auth) -> Result<EventStream> {
    use futures_util::SinkExt as _;
    use tokio::time::timeout;
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;

    let mut request = url
        .into_client_request()
        .map_err(|e| Error::Transport(e.to_string()))?;
    let credential = match auth {
        Auth::ApiKey(key) => Some(("x-api-key", key.clone())),
        Auth::Bearer(token) => Some(("authorization", format!("Bearer {token}"))),
        Auth::None | Auth::Cookie => None,
    };
    if let Some((name, value)) = credential {
        let value = value.parse().map_err(|_| {
            Error::Transport("the credential is not a valid header value".to_owned())
        })?;
        request.headers_mut().insert(name, value);
    }
    let (socket, _) = timeout(CONNECT_TIMEOUT, tokio_tungstenite::connect_async(request))
        .await
        .map_err(|_| Error::Transport("the connection timed out".to_owned()))?
        .map_err(|e| Error::Transport(e.to_string()))?;
    let (sink, source) = socket.split();
    // A connection that dies without closing (a sleeping laptop, a dropped NAT entry) stays
    // silent: ping it when it is quiet and give it up when even that goes unanswered.
    let stream = futures_util::stream::unfold(
        (sink, source, false),
        |(mut sink, mut source, mut pinged)| async move {
            loop {
                match timeout(QUIET, source.next()).await {
                    Ok(Some(Ok(Message::Text(text)))) => {
                        return Some((parse_event(text.as_str()), (sink, source, false)));
                    }
                    Ok(Some(Ok(Message::Close(_))) | None) => return None,
                    Ok(Some(Ok(_))) => pinged = false,
                    Ok(Some(Err(e))) => {
                        return Some((
                            Err(Error::Transport(e.to_string())),
                            (sink, source, pinged),
                        ));
                    }
                    Err(_) if pinged => {
                        let error = Error::Transport("the daemon stopped answering".to_owned());
                        return Some((Err(error), (sink, source, pinged)));
                    }
                    Err(_) => {
                        let sent =
                            timeout(QUIET, sink.send(Message::Ping(Vec::new().into()))).await;
                        if !matches!(sent, Ok(Ok(()))) {
                            let error = Error::Transport("the daemon stopped answering".to_owned());
                            return Some((Err(error), (sink, source, pinged)));
                        }
                        pinged = true;
                    }
                }
            }
        },
    );
    Ok(Box::pin(stream))
}

#[cfg(target_arch = "wasm32")]
async fn connect_ws(url: &str) -> Result<EventStream> {
    use gloo_net::websocket::{Message, futures::WebSocket};

    let socket = WebSocket::open(url).map_err(|e| Error::Transport(e.to_string()))?;
    let stream = socket.filter_map(|frame| async move {
        match frame {
            Ok(Message::Text(text)) => Some(parse_event(&text)),
            Ok(Message::Bytes(_)) => None,
            Err(e) => Some(Err(Error::Transport(e.to_string()))),
        }
    });
    Ok(Box::pin(stream))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_segments_are_percent_encoded() {
        assert_eq!(enc("a b/c\\d"), "a%20b%2Fc%5Cd");
        assert_eq!(enc("Alice_1-x.y~"), "Alice_1-x.y~");
    }

    #[test]
    fn an_error_status_reads_the_daemons_message() {
        let err = Error::Status {
            status: 404,
            message: "no such search".into(),
        };
        assert_eq!(err.to_string(), "the daemon answered 404: no such search");
    }
}
