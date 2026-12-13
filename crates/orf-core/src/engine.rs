// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, PoisonError, RwLock, Weak};
use std::time::Duration;

use orf_api::SharedListing;
use soulseek_rs::{
    Client, ClientEvent, ClientSettings, ClientVersion, OwnProfile, PeerAddress, SessionLoss,
};
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::bridge::{Bridge, Shared};
use crate::chat_filter;
use crate::config::{Config, Credentials};
use crate::download::{self, Download, DownloadRequest, Partial};
use crate::error::{Error, Result};
use crate::event::EngineEvent;
use crate::nat::{PortMapper, PortStatus, check_port};
use crate::relay::RelayGate;
use crate::search::{self, SearchStream};
use crate::settings::HelperSettings;
use crate::shares::{ScanReport, Shares};
use crate::sharing::Sharing;
use crate::store::Store;

/// The version orf reports to the server when it logs in.
///
/// The major is soulseek-rs's own ([`ClientVersion::MAJOR`]), kept until orf has a major of its
/// own. soulseek-rs reserves minors 200-299 for orf
/// (<https://github.com/michel/soulseek-rs/issues/12>); orf starts at 200 and may use the rest of
/// the block for its own revisions. This is the only place the number appears.
pub const CLIENT_VERSION: ClientVersion = ClientVersion {
    major: ClientVersion::MAJOR,
    minor: 200,
};

/// How long a browse for a file's size may take.
const BROWSE_TIMEOUT: Duration = Duration::from_secs(20);

/// Waits between reconnect attempts: `initial`, doubling, up to `max`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReconnectPolicy {
    pub initial: Duration,
    pub max: Duration,
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self {
            initial: Duration::from_secs(1),
            max: Duration::from_secs(60),
        }
    }
}

impl ReconnectPolicy {
    /// The wait before attempt number `attempt`, counted from 1.
    #[must_use]
    pub fn delay(&self, attempt: u32) -> Duration {
        let doublings = attempt.saturating_sub(1).min(31);
        self.initial.saturating_mul(1 << doublings).min(self.max)
    }
}

/// The engine: one Soulseek session, plus searches, downloads, shares and uploads running on it.
///
/// Cheap to clone; every clone drives the same session.
#[derive(Clone)]
pub struct Engine {
    inner: Arc<Inner>,
}

/// A logged-in client with what lives and dies with it.
struct Session {
    client: Arc<Client>,
    /// Tells the sessions apart, so the news that an old one was lost is not taken for the news
    /// that the current one was.
    generation: u64,
    /// Keeps the listen port mapped on the router while the session lasts.
    _mapper: Mutex<PortMapper>,
}

struct Inner {
    config: Config,
    /// `[downloads] filters`, compiled once.
    download_filters: regex::RegexSet,
    /// Whether a session shares the settings' folders and serves uploads.
    serve_shares: bool,
    reconnect: ReconnectPolicy,
    shared: Arc<Shared>,
    session: RwLock<Option<Arc<Session>>>,
    store: Mutex<Option<Arc<Store>>>,
    sharing: Mutex<Option<Arc<Sharing>>>,
    closed: AtomicBool,
    /// Whether the retention sweep has been started.
    sweeping: AtomicBool,
    ids: AtomicU32,
    generations: AtomicU64,
    /// Whether the alternative speed limits are the ones in force.
    alt_speed: AtomicBool,
    /// Whether no waiting upload is offered a slot.
    uploads_paused: AtomicBool,
    lost: mpsc::UnboundedSender<(u64, SessionLoss)>,
    /// The news of lost sessions, while no supervisor is reading it: a running supervisor owns
    /// the receiver and hands it back when it gives up, so the next `connect` supervises again.
    lost_events: Mutex<Option<mpsc::UnboundedReceiver<(u64, SessionLoss)>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A limit in KiB/s as the library takes it: bytes per second, none for no limit.
fn bytes_per_second(kib: u64) -> Option<u64> {
    (kib > 0).then(|| kib.saturating_mul(1024))
}

impl Engine {
    #[must_use]
    pub fn new(config: Config) -> Self {
        Self::with_reconnect(config, ReconnectPolicy::default())
    }

    /// An engine for a command that logs in, asks something and leaves: it opens neither the
    /// share index nor the store's lists, scans nothing and serves no uploads, so the login is
    /// as quick as the server. (The server is told we share nothing.) Share-related calls such
    /// as [`Engine::rescan_shares`] still work when asked for.
    #[must_use]
    pub fn one_shot(config: Config) -> Self {
        Self::build(config, ReconnectPolicy::default(), false)
    }

    #[must_use]
    pub fn with_reconnect(config: Config, reconnect: ReconnectPolicy) -> Self {
        Self::build(config, reconnect, true)
    }

    fn build(config: Config, reconnect: ReconnectPolicy, serve_shares: bool) -> Self {
        let (events, _) = broadcast::channel(1024);
        let helpers = config.helpers.clone();
        let (lost, lost_events) = mpsc::unbounded_channel();
        Self {
            inner: Arc::new(Inner {
                // A pattern that does not compile was refused when the settings were loaded.
                download_filters: regex::RegexSet::new(&config.downloads.filters)
                    .unwrap_or_else(|_| regex::RegexSet::empty()),
                config,
                serve_shares,
                reconnect,
                shared: Arc::new(Shared {
                    events,
                    routes: crate::bridge::Routes::default(),
                    filter: std::sync::OnceLock::new(),
                    helpers: RwLock::new(helpers),
                }),
                session: RwLock::new(None),
                store: Mutex::new(None),
                sharing: Mutex::new(None),
                closed: AtomicBool::new(false),
                sweeping: AtomicBool::new(false),
                ids: AtomicU32::new(1),
                generations: AtomicU64::new(0),
                alt_speed: AtomicBool::new(false),
                uploads_paused: AtomicBool::new(false),
                lost,
                lost_events: Mutex::new(Some(lost_events)),
            }),
        }
    }

    #[must_use]
    pub fn config(&self) -> &Config {
        &self.inner.config
    }

    /// Receives every [`EngineEvent`] from now on.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<EngineEvent> {
        self.inner.shared.events.subscribe()
    }

    /// Connects and logs in. A refused login is [`Error::LoginRejected`]; after
    /// [`Engine::shutdown`] it is an error too.
    ///
    /// The session shares what the settings say to share and serves uploads under their limits
    /// (see the `[shares]`, `[uploads]` and `[search]` sections). After the first success the
    /// engine keeps the session alive: when the server drops it, it reconnects with a capped
    /// backoff (see [`ReconnectPolicy`]), and tells subscribers. When it has given up (the login
    /// was displaced or refused), a new `connect` puts the new session under watch again.
    pub async fn connect(&self) -> Result<()> {
        if self.inner.closed.load(Ordering::Acquire) {
            return Err(shut_down());
        }
        // A live session stays: a second login would displace it and strand what it carries.
        if self.is_connected() {
            return Ok(());
        }
        let username = self.inner.establish().await?;
        // `shutdown` may have run while the login was under way, and found no session to end.
        if self.inner.closed.load(Ordering::Acquire) {
            if let Some(session) = self.inner.take_session() {
                drop_session(session).await;
            }
            return Err(shut_down());
        }
        self.inner.shared.emit(EngineEvent::Connected { username });
        // The session is installed before this looks for a supervisor: one that is just giving
        // up sees the session and carries on, and one that has given up has put the receiver
        // back for this to take.
        let lost = lock(&self.inner.lost_events).take();
        if let Some(lost) = lost {
            tokio::spawn(supervise(Arc::downgrade(&self.inner), lost));
        }
        if !self.inner.sweeping.swap(true, Ordering::AcqRel) {
            tokio::spawn(sweep_retention(Arc::downgrade(&self.inner)));
        }
        Ok(())
    }

    /// Whether a session is up right now.
    #[must_use]
    pub fn is_connected(&self) -> bool {
        self.inner
            .client()
            .is_ok_and(|client| client.session_loss().is_none())
    }

    /// The logged-in protocol client, for the calls of [`crate::remote`].
    pub(crate) fn client(&self) -> Result<Arc<Client>> {
        self.inner.client()
    }

    /// Checks that automatic port mapping works for the port the session listens on (the
    /// configured one when there is no session). Reports the running mapping instead of probing
    /// over it. Blocks for several seconds.
    #[must_use]
    pub fn probe_port_mapping(&self) -> crate::nat::Probe {
        let session = self
            .inner
            .session
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let (port, live) = session.map_or((self.inner.config.listen_port, None), |session| {
            let port = session
                .client
                .listen_port()
                .unwrap_or(self.inner.config.listen_port);
            (port, Some(lock(&session._mapper).status()))
        });
        crate::nat::probe(port, live, &self.inner.config.network)
    }

    /// Ends the session and stops reconnecting.
    pub async fn shutdown(&self) {
        self.inner.closed.store(true, Ordering::Release);
        if let Some(session) = self.inner.take_session() {
            drop_session(session).await;
        }
    }

    /// Starts a search. Responses arrive on the returned stream as peers answer, until
    /// `timeout` has passed.
    pub fn search(&self, query: &str, timeout: Duration) -> Result<SearchStream> {
        let client = self.inner.client()?;
        let id = self.inner.next_id();
        search::start(client, self.inner.shared.clone(), id, query, timeout, false)
    }

    /// Starts a wishlist search (server code 103): like [`Engine::search`], but the server
    /// answers one only every [`Engine::wishlist_interval`], and peers know it for a wish.
    pub fn wishlist_search(&self, query: &str, timeout: Duration) -> Result<SearchStream> {
        let client = self.inner.client()?;
        let id = self.inner.next_id();
        search::start(client, self.inner.shared.clone(), id, query, timeout, true)
    }

    /// How long to wait between two rounds of wishlist searches: what the server announced,
    /// or the library's default until it has (or while logged out).
    #[must_use]
    pub fn wishlist_interval(&self) -> Duration {
        self.inner
            .client()
            .map_or(soulseek_rs::client::DEFAULT_WISHLIST_INTERVAL, |client| {
                client.wishlist_interval()
            })
    }

    /// Asks `user` for the list of files they share, locked ones included.
    pub async fn browse(&self, user: &str, timeout: Duration) -> Result<SharedListing> {
        let client = self.inner.client()?;
        let (tx, answer) = oneshot::channel();
        self.inner.shared.routes.add_browse(user, tx);
        client.browse_user(user)?;
        match tokio::time::timeout(timeout, answer).await {
            Ok(Ok(listing)) => listing,
            Ok(Err(_)) => Err(Error::Protocol(
                "the file list was lost on its way".to_owned(),
            )),
            Err(_) => Err(Error::Timeout(format!(
                "{user} did not send a file list within {}s",
                timeout.as_secs()
            ))),
        }
    }

    /// Starts downloading a file into `request.dir`; a partial file left there by an earlier
    /// attempt is continued, not started over.
    ///
    /// Without a size in the request, the peer's share listing is browsed for it first, since
    /// the protocol library needs the size up front.
    pub async fn download(&self, request: DownloadRequest) -> Result<Download> {
        let client = self.inner.client()?;
        self.inner.check_download_filters(&request)?;
        let size = match request.size {
            Some(size) => size,
            None => self.lookup_size(&request.user, &request.path).await?,
        };
        let id = self.inner.next_id();
        download::start(
            client,
            self.inner.shared.clone(),
            id,
            request,
            size,
            self.inner.config.downloads.incomplete_dir.as_deref(),
        )
        .await
    }

    pub(crate) async fn lookup_size(&self, user: &str, path: &str) -> Result<u64> {
        let listing = self.browse(user, BROWSE_TIMEOUT).await?;
        listing
            .files
            .iter()
            .find(|file| file.path == path)
            .map(|file| file.size)
            .ok_or_else(|| Error::NotShared {
                user: user.to_owned(),
                path: path.to_owned(),
            })
    }

    /// Replaces the built-in chat helpers (`[helpers]`: anti-shout and the spam filter on what
    /// arrives, multipaste on what is sent), at once. [`Engine::config`] keeps the settings the
    /// engine started with.
    pub fn set_helpers(&self, helpers: HelperSettings) {
        *self
            .inner
            .shared
            .helpers
            .write()
            .unwrap_or_else(PoisonError::into_inner) = helpers;
    }

    /// Sends a private message; a reply arrives as [`EngineEvent::PrivateMessage`]. With
    /// multipaste on, each line of a longer text is a message of its own.
    pub fn send_private_message(&self, user: &str, text: &str) -> Result<()> {
        let client = self.inner.client()?;
        let helpers = self.inner.shared.helpers();
        let max = helpers.multipaste.max_private_lines;
        for line in chat_filter::outgoing(&helpers.multipaste, text, max) {
            client.send_private_message(user, line)?;
        }
        Ok(())
    }

    /// Joins a chat room, creating it when it does not exist; what happens there arrives as
    /// [`EngineEvent::Room`].
    pub fn join_room(&self, room: &str) -> Result<()> {
        Ok(self.inner.client()?.join_room(room)?)
    }

    pub fn leave_room(&self, room: &str) -> Result<()> {
        Ok(self.inner.client()?.leave_room(room)?)
    }

    /// Says something in a room. With multipaste on, each line of a longer text is a message of
    /// its own.
    pub fn say_in_room(&self, room: &str, text: &str) -> Result<()> {
        let client = self.inner.client()?;
        let helpers = self.inner.shared.helpers();
        let max = helpers.multipaste.max_public_lines;
        for line in chat_filter::outgoing(&helpers.multipaste, text, max) {
            client.say_in_room(room, line)?;
        }
        Ok(())
    }

    /// Asks the server to keep us told about a user's status and statistics.
    pub fn watch_user(&self, user: &str) -> Result<()> {
        Ok(self.inner.client()?.watch_user(user)?)
    }

    /// Switches between the primary speed limits and the alternative ones (`speed_limit_alt` in
    /// `[downloads]` and `[uploads]`), at once and for transfers already running.
    pub fn set_alt_speed(&self, alternative: bool) {
        self.inner.alt_speed.store(alternative, Ordering::Release);
        if let Ok(client) = self.inner.client() {
            self.inner.apply_speed_limits(&client);
        }
    }

    /// Holds or releases the uploads. While they are held no waiting upload is offered a slot,
    /// so it keeps its place in the queue and peers see it as queued; transfers already running
    /// finish. Lasts until the engine is dropped.
    pub fn set_uploads_paused(&self, paused: bool) {
        self.inner.uploads_paused.store(paused, Ordering::Release);
        if self.inner.serve_shares
            && let Ok(client) = self.inner.client()
        {
            self.inner.apply_upload_groups(&client);
        }
    }

    /// Whether [`Self::set_uploads_paused`] is in force.
    #[must_use]
    pub fn uploads_paused(&self) -> bool {
        self.inner.uploads_paused.load(Ordering::Acquire)
    }

    /// Withdraws an upload, waiting or running: a waiting one is taken out of the queue and the
    /// peer is told it will not come; a running one stops at its next chunk. Returns whether
    /// there was one.
    pub fn cancel_upload(&self, user: &str, path: &str) -> Result<bool> {
        Ok(self.inner.client()?.cancel_upload(user, path))
    }

    /// The partial file a download of `request` would continue from.
    #[must_use]
    pub fn partial(&self, request: &DownloadRequest) -> Option<Partial> {
        let dir = download::work_dir(
            request,
            self.inner.config.downloads.incomplete_dir.as_deref(),
        );
        download::find_partial(&dir, &request.path)
    }

    /// Deletes the partial file of a download that will not be continued.
    pub fn discard_partial(&self, request: &DownloadRequest) {
        download::discard_partial(
            request,
            self.inner.config.downloads.incomplete_dir.as_deref(),
        );
    }

    /// The state database, opened on first use.
    pub async fn store(&self) -> Result<Arc<Store>> {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || inner.store())
            .await
            .map_err(join_error)?
    }

    /// The shares: the roots of the settings, the files scanned from them, and what peers see.
    pub async fn shares(&self) -> Result<Arc<Shares>> {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || Ok(inner.sharing()?.shares.clone()))
            .await
            .map_err(join_error)?
    }

    /// The relay's side of the engine: where agents' files are registered. Like [`Engine::shares`],
    /// it works without a session.
    pub async fn relay(&self) -> Result<Arc<RelayGate>> {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || Ok(inner.sharing()?.gate.clone()))
            .await
            .map_err(join_error)?
    }

    /// Scans the shared folders for changes and tells the server how many files there are now.
    pub async fn rescan_shares(&self) -> Result<ScanReport> {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || {
            let sharing = inner.sharing()?;
            let report = sharing.rescan();
            inner.announce_shares(&sharing);
            Ok(report)
        })
        .await
        .map_err(join_error)?
    }

    /// Reads the buddies and the bans from the store again: what a change made to them there
    /// does not take effect before.
    pub async fn refresh_lists(&self) -> Result<()> {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || inner.sharing()?.refresh_lists())
            .await
            .map_err(join_error)?
    }
}

impl Inner {
    fn next_id(&self) -> u32 {
        self.ids.fetch_add(1, Ordering::Relaxed)
    }

    fn session(&self) -> Option<Arc<Session>> {
        self.session
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn client(&self) -> Result<Arc<Client>> {
        self.session()
            .map(|session| session.client.clone())
            .ok_or(Error::NotConnected)
    }

    /// Gives the news of lost sessions back, for the next `connect` to supervise anew; or
    /// returns it when a session is up that nobody watches.
    fn hand_back(
        &self,
        lost: mpsc::UnboundedReceiver<(u64, SessionLoss)>,
    ) -> std::result::Result<(), mpsc::UnboundedReceiver<(u64, SessionLoss)>> {
        let mut slot = lock(&self.lost_events);
        if self.session().is_some() {
            return Err(lost);
        }
        *slot = Some(lost);
        Ok(())
    }

    fn take_session(&self) -> Option<Arc<Session>> {
        self.session
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    /// The state database: the `database` setting or the default place, and a throwaway one in
    /// memory when the platform has no data directory.
    fn store(&self) -> Result<Arc<Store>> {
        let mut slot = lock(&self.store);
        if let Some(store) = slot.as_ref() {
            return Ok(store.clone());
        }
        let store = Arc::new(match self.config.database_path() {
            Some(path) => Store::open(&path)?,
            None => Store::open_in_memory()?,
        });
        *slot = Some(store.clone());
        Ok(store)
    }

    /// The shares and the upload policy, built once from the store and the settings.
    fn sharing(self: &Arc<Self>) -> Result<Arc<Sharing>> {
        let mut slot = lock(&self.sharing);
        if let Some(sharing) = slot.as_ref() {
            return Ok(sharing.clone());
        }
        let username = self
            .config
            .credentials()
            .ok()
            .map(|credentials| credentials.username);
        let sharing = Arc::new(Sharing::open(
            &self.config,
            self.store()?,
            username.as_deref(),
        )?);
        if self.config.shares.watch {
            // The server's count of our files is stale once the watcher has rescanned.
            let engine = Arc::downgrade(self);
            sharing.watch(
                Duration::from_secs(self.config.shares.watch_debounce_secs),
                move || {
                    if let Some(engine) = engine.upgrade() {
                        engine.announce_current_shares();
                    }
                },
            )?;
        }
        // The server's count of our files changes with the agents' too.
        let engine = Arc::downgrade(self);
        sharing.gate.on_change(move || {
            if let Some(engine) = engine.upgrade() {
                engine.announce_current_shares();
            }
        });
        *slot = Some(sharing.clone());
        Ok(sharing)
    }

    /// Refuses a file the `[downloads]` filters rule out.
    fn check_download_filters(&self, request: &DownloadRequest) -> Result<()> {
        let name = request
            .path
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or(&request.path);
        if self.download_filters.is_match(name) {
            return Err(Error::Filtered {
                user: request.user.clone(),
                path: request.path.clone(),
            });
        }
        Ok(())
    }

    /// [`Self::announce_shares`] for the sharing that exists, if any.
    fn announce_current_shares(&self) {
        let sharing = lock(&self.sharing).clone();
        if let Some(sharing) = sharing {
            self.announce_shares(&sharing);
        }
    }

    /// Tells the server how many files and folders we share now.
    fn announce_shares(&self, sharing: &Sharing) {
        if let Ok(client) = self.client()
            && let Err(error) = client.set_share_index(sharing.shares.clone())
        {
            tracing::warn!(%error, "cannot tell the server what we share");
        }
    }

    /// Puts the slots, speed limits and order of the upload groups into `client`: none of them
    /// has a slot while the uploads are paused.
    fn apply_upload_groups(&self, client: &Client) {
        let uploads = &self.config.uploads;
        let groups = if self.uploads_paused.load(Ordering::Acquire) {
            uploads.held_groups()
        } else {
            uploads.enforced_groups()
        };
        for (name, group) in groups {
            client.set_upload_group(&name, group);
        }
        if let Some(sharing) = lock(&self.sharing).clone() {
            sharing.gate.refresh_groups(client);
        }
    }

    /// The group the upload policy answers with under this name, as it should be enforced now.
    fn upload_group(&self, name: &str) -> soulseek_rs::UploadGroup {
        let uploads = &self.config.uploads;
        let groups = if self.uploads_paused.load(Ordering::Acquire) {
            uploads.held_groups()
        } else {
            uploads.enforced_groups()
        };
        groups
            .into_iter()
            .find(|(known, _)| known == name)
            .map(|(_, group)| group)
            .unwrap_or_default()
    }

    fn apply_speed_limits(&self, client: &Client) {
        let alternative = self.alt_speed.load(Ordering::Acquire);
        client.use_alt_upload_speed_limit(alternative);
        client.use_alt_download_speed_limit(alternative);
    }

    fn own_profile(&self) -> OwnProfile {
        let profile = &self.config.profile;
        let picture = profile.picture.as_ref().and_then(|path| {
            std::fs::read(path)
                .inspect_err(|error| {
                    tracing::warn!(
                        "cannot read the profile picture {}: {error}",
                        path.display()
                    );
                })
                .ok()
        });
        OwnProfile {
            description: profile.description.clone(),
            picture,
        }
    }

    /// A new, logged-in session, installed. Credentials are read afresh, so a rotated password
    /// file works. Returns the name we are logged in as.
    async fn establish(self: &Arc<Self>) -> Result<String> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.establish_blocking())
            .await
            .map_err(join_error)?
    }

    fn establish_blocking(self: &Arc<Self>) -> Result<String> {
        let credentials = self.config.credentials()?;
        let (host, port) = self.config.server_address()?;
        let sharing = if self.serve_shares {
            Some(self.sharing()?)
        } else {
            None
        };
        let settings = self.client_settings(credentials, host, port);
        let mut client = Client::with_settings(settings);
        // Subscribed before the login, so nothing the server says right after it is missed.
        let events = client.subscribe();
        open_session(&mut client)?;
        self.install(client, events, sharing.as_ref())
    }

    fn client_settings(&self, credentials: Credentials, host: String, port: u16) -> ClientSettings {
        ClientSettings {
            username: credentials.username,
            password: credentials.password,
            server_address: PeerAddress::new(host, port),
            enable_listen: true,
            listen_port: self.config.listen_port,
            // The share index replaces this list once the session is up.
            shared_directories: Vec::new(),
            accept_children: self.config.network.accept_children,
            version: CLIENT_VERSION,
            search_limits: self.config.search.limits(),
            own_profile: self.own_profile(),
        }
    }

    /// Puts the settings into a logged-in client and makes it the session.
    fn install(
        self: &Arc<Self>,
        client: Client,
        events: Receiver<ClientEvent>,
        sharing: Option<&Arc<Sharing>>,
    ) -> Result<String> {
        let uploads = &self.config.uploads;
        client.set_upload_speed_limit(bytes_per_second(uploads.speed_limit));
        client.set_alt_upload_speed_limit(bytes_per_second(uploads.speed_limit_alt));
        let downloads = &self.config.downloads;
        client.set_download_speed_limit(bytes_per_second(downloads.speed_limit).unwrap_or(0));
        client
            .set_alt_download_speed_limit(bytes_per_second(downloads.speed_limit_alt).unwrap_or(0));
        self.apply_speed_limits(&client);
        if let Some(sharing) = sharing {
            client.set_upload_slots(match uploads.slots {
                0 => usize::MAX,
                slots => usize::try_from(slots).unwrap_or(usize::MAX),
            });
            client.set_upload_queue_order(uploads.strategy.order());
            self.apply_upload_groups(&client);
            client.set_upload_policy(sharing.gate.clone());
            // Announces how much we share, so it needs the session to be up.
            client.set_share_index(sharing.shares.clone())?;
        }
        for room in &self.config.rooms.auto_join {
            if let Err(error) = client.join_room(room) {
                tracing::warn!(room, %error, "cannot join the room");
            }
        }

        let username = client.username().to_owned();
        let port = client.listen_port().unwrap_or(self.config.listen_port);
        let client = Arc::new(client);
        let generation = self.generations.fetch_add(1, Ordering::Relaxed) + 1;
        if let Some(sharing) = sharing {
            let _ = self.shared.filter.set(sharing.filter.clone());
        }
        let mut bridge = Bridge::new(
            self.shared.clone(),
            Arc::downgrade(&client),
            sharing.map(|sharing| sharing.policy.clone()),
            generation,
            self.lost.clone(),
        );
        if let Some(sharing) = sharing {
            let this = Arc::downgrade(self);
            sharing.gate.attach(
                &client,
                Arc::new(move |name| {
                    this.upgrade()
                        .map(|inner| inner.upload_group(name))
                        .unwrap_or_default()
                }),
            );
            bridge = bridge.with_gate(sharing.gate.clone());
        }
        // The session is in place before its first event can be handled, because the loss of it
        // is looked up here.
        *self.session.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(Session {
            client,
            generation,
            _mapper: Mutex::new(PortMapper::spawn(port, &self.config.network)),
        }));
        if let Err(source) = bridge.spawn(events) {
            self.take_session();
            return Err(Error::Io {
                context: "cannot start the event thread".into(),
                source,
            });
        }
        self.start_background_work(sharing, port);
        Ok(username)
    }

    /// The scan the settings ask for at startup, and the check that the port is open.
    fn start_background_work(self: &Arc<Self>, sharing: Option<&Arc<Sharing>>, port: u16) {
        if let Some(sharing) = sharing
            && sharing.take_startup_scan()
        {
            let (inner, sharing) = (self.clone(), sharing.clone());
            let spawned = std::thread::Builder::new()
                .name("orf-scan".to_owned())
                .spawn(move || {
                    let report = sharing.rescan();
                    tracing::info!(
                        added = report.added,
                        removed = report.removed,
                        "scanned the shared folders"
                    );
                    inner.announce_shares(&sharing);
                });
            if let Err(error) = spawned {
                tracing::warn!(%error, "cannot start the scan of the shared folders");
            }
        }
        let network = &self.config.network;
        if network.port_check {
            let url = network.port_check_url.clone();
            let _ = std::thread::Builder::new()
                .name("orf-port-check".to_owned())
                .spawn(
                    move || match check_port(&url, port, Duration::from_secs(10)) {
                        Ok(PortStatus::Open) => tracing::info!(port, "the listen port is open"),
                        Ok(PortStatus::Closed) => {
                            tracing::warn!(
                                port,
                                "the listen port is closed: peers cannot connect to us"
                            );
                        }
                        Err(error) => tracing::warn!(port, %error, "cannot check the listen port"),
                    },
                );
        }
    }
}

fn open_session(client: &mut Client) -> Result<()> {
    client.connect()?;
    match client.login() {
        Ok(true) => Ok(()),
        Ok(false) => Err(Error::LoginRejected(
            "the server did not accept the login".to_owned(),
        )),
        // A login that gets no answer means the server was never really there.
        Err(error @ (soulseek_rs::SoulseekRs::NotConnected | soulseek_rs::SoulseekRs::Timeout)) => {
            Err(Error::Connection(format!(
                "the login got no answer ({error})"
            )))
        }
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn join_error(error: tokio::task::JoinError) -> Error {
    Error::Protocol(format!("engine thread failed: {error}"))
}

/// Dropping a client closes its sockets and waits for its listener, so it is not done on a
/// runtime thread.
async fn drop_session(session: Arc<Session>) {
    let _ = tokio::task::spawn_blocking(move || drop(session)).await;
}

/// How often history older than the `[retention]` settings keep is deleted.
const RETENTION_SWEEP_EVERY: Duration = Duration::from_secs(3600);

/// Applies the `[retention]` settings once now and then every hour, until the engine is gone.
async fn sweep_retention(weak: Weak<Inner>) {
    loop {
        let Some(inner) = weak.upgrade() else { return };
        if inner.closed.load(Ordering::Acquire) {
            return;
        }
        let retention = &inner.config.retention;
        if retention != &crate::settings::RetentionSettings::default() {
            let swept = tokio::task::spawn_blocking(move || {
                let store = inner.store()?;
                Ok::<_, Error>(store.sweep_retention(&inner.config.retention, crate::store::now())?)
            })
            .await;
            match swept {
                Ok(Ok(removed)) if removed > 0 => {
                    tracing::info!(removed, "deleted history past its retention");
                }
                Ok(Ok(_)) => {}
                Ok(Err(error)) => tracing::warn!(%error, "cannot apply the retention settings"),
                Err(error) => tracing::warn!(%error, "the retention sweep stopped"),
            }
        }
        tokio::time::sleep(RETENTION_SWEEP_EVERY).await;
    }
}

fn shut_down() -> Error {
    Error::Protocol("the engine has been shut down".to_owned())
}

/// Replaces the session when the server loses it. Told by the event bridge, not by looking: it
/// holds the engine weakly, so dropping every [`Engine`] handle ends it.
///
/// When it gives up it returns the receiver to the engine, so a later `connect` can start a new
/// supervisor.
async fn supervise(weak: Weak<Inner>, mut lost: mpsc::UnboundedReceiver<(u64, SessionLoss)>) {
    loop {
        if !watch(&weak, &mut lost).await {
            return;
        }
        let Some(inner) = weak.upgrade() else { return };
        match inner.hand_back(lost) {
            Ok(()) => return,
            // A `connect` that landed while this was giving up has a session nobody watches yet.
            Err(back) => lost = back,
        }
    }
}

/// Recovers from each loss until supervision gives up. Returns true when it did and the engine
/// is still there to be handed the receiver back; false when the engine is closed or gone.
async fn watch(weak: &Weak<Inner>, lost: &mut mpsc::UnboundedReceiver<(u64, SessionLoss)>) -> bool {
    while let Some((generation, loss)) = lost.recv().await {
        let Some(inner) = weak.upgrade() else {
            return false;
        };
        if inner.closed.load(Ordering::Acquire) {
            return false;
        }
        // News of a session that was replaced since is not news.
        if inner.session().map(|session| session.generation) != Some(generation) {
            continue;
        }
        drop(inner);
        if !recover(weak, loss).await {
            return true;
        }
    }
    false
}

/// Returns whether supervision goes on.
async fn recover(weak: &Weak<Inner>, loss: SessionLoss) -> bool {
    let Some(inner) = weak.upgrade() else {
        return false;
    };
    inner.shared.emit(EngineEvent::Disconnected {
        reason: loss.to_string(),
    });
    if let Some(dead) = inner.take_session() {
        drop_session(dead).await;
    }
    // Another login owns the name now; taking it back would only start a fight.
    if loss == SessionLoss::Displaced {
        return false;
    }
    let policy = inner.reconnect;
    drop(inner);

    for attempt in 1.. {
        let delay = policy.delay(attempt);
        let Some(inner) = weak.upgrade() else {
            return false;
        };
        inner
            .shared
            .emit(EngineEvent::Reconnecting { attempt, delay });
        drop(inner);
        tokio::time::sleep(delay).await;

        let Some(inner) = weak.upgrade() else {
            return false;
        };
        if inner.closed.load(Ordering::Acquire) {
            return false;
        }
        match inner.establish().await {
            Ok(username) => {
                if inner.closed.load(Ordering::Acquire) {
                    if let Some(session) = inner.take_session() {
                        drop_session(session).await;
                    }
                    return false;
                }
                inner.shared.emit(EngineEvent::Connected { username });
                return true;
            }
            // Asking again with credentials the server refused gets the address banned.
            Err(error @ (Error::LoginRejected(_) | Error::Config(_))) => {
                inner.shared.emit(EngineEvent::Disconnected {
                    reason: error.to_string(),
                });
                return false;
            }
            Err(error) => tracing::warn!(attempt, %error, "reconnect failed"),
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_client_takes_distributed_children_unless_the_config_says_no() {
        let credentials = || Credentials {
            username: "me".into(),
            password: "pw".into(),
        };
        let settings = |config: Config| {
            Engine::new(config)
                .inner
                .client_settings(credentials(), "localhost".into(), 2242)
        };
        assert!(settings(Config::default()).accept_children);
        let mut config = Config::default();
        config.network.accept_children = false;
        assert!(!settings(config).accept_children);
    }

    #[test]
    fn a_file_whose_name_matches_a_download_filter_is_refused_before_anything_is_asked() {
        let mut config = Config::default();
        config.downloads.filters = vec![r"(?i)\.(jpe?g|nfo)$".into(), "^thumbs\\.db$".into()];
        let engine = Engine::new(config);
        let request = |path: &str| DownloadRequest {
            user: "bob".into(),
            path: path.into(),
            size: Some(1),
            dir: "/tmp".into(),
            timeout: None,
        };
        let filter = |path: &str| engine.inner.check_download_filters(&request(path));
        assert!(matches!(
            filter("@@a\\Album\\COVER.JPG"),
            Err(Error::Filtered { .. })
        ));
        assert!(matches!(
            filter("@@a\\thumbs.db"),
            Err(Error::Filtered { .. })
        ));
        assert!(filter("@@a\\jpg\\01 - Song.flac").is_ok());
    }

    #[test]
    fn the_reconnect_delay_doubles_and_stops_at_the_cap() {
        let policy = ReconnectPolicy::default();
        let seconds: Vec<u64> = (1..=9).map(|n| policy.delay(n).as_secs()).collect();
        assert_eq!(seconds, [1, 2, 4, 8, 16, 32, 60, 60, 60]);
    }

    #[test]
    fn a_huge_attempt_count_does_not_overflow() {
        let policy = ReconnectPolicy::default();
        assert_eq!(policy.delay(u32::MAX), policy.max);
    }

    #[test]
    fn orf_keeps_the_soulseek_rs_major_and_has_its_own_minor() {
        assert_eq!(CLIENT_VERSION.major, ClientVersion::MAJOR);
        assert_ne!(CLIENT_VERSION, ClientVersion::default());
        assert_ne!(CLIENT_VERSION, ClientVersion::REFERENCE_CLIENT);
        assert!((200..=299).contains(&CLIENT_VERSION.minor));
    }
}
