// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The agent's side of a relay: it connects to a controller, proves it knows the secret, tells
//! the controller what it shares, and sends it the files it asks for.
//!
//! An agent shares what is at the `public` level of its shares: the controller serves those
//! files to the whole network, so what an agent holds back for buddies or the like stays here.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures_util::{SinkExt, StreamExt, stream};
use orf_core::relay::{RemoteFile, database};
use orf_core::shares::PermissionLevel;
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};
use tokio::task::{JoinHandle, JoinSet};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::Message;
use uuid::Uuid;

use super::signalr::{self, Frame};
use super::{below, crypto, file_stream, has_traversal, multipart};
use crate::daemon::Daemon;
use crate::settings::{RelayController, RelayMode};

/// How long to wait before each new attempt at reaching the controller, the last one being
/// the wait from then on: slskd's.
const RETRY_DELAYS: [u64; 5] = [1, 3, 10, 30, 60];
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const INVOKE_TIMEOUT: Duration = Duration::from_secs(30);
/// How long the controller may be silent: it pings every 15 seconds.
const SILENCE: Duration = Duration::from_secs(45);
/// How often to look whether the shares changed.
const SHARE_POLL: Duration = Duration::from_secs(30);

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Where the agent is with its controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClientState {
    #[default]
    Disconnected,
    Connecting,
    Connected,
    Reconnecting,
}

impl ClientState {
    /// slskd's name for it.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Disconnected => "Disconnected",
            Self::Connecting => "Connecting",
            Self::Connected => "Connected",
            Self::Reconnecting => "Reconnecting",
        }
    }
}

/// The agent's connection to its controller, kept up until it is stopped.
#[derive(Default)]
pub struct Agent {
    state: Arc<Mutex<ClientState>>,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl Agent {
    #[must_use]
    pub fn state(&self) -> ClientState {
        *locked(&self.state)
    }

    /// Connects, and stays connected: whatever ends the session, it is started again. Does
    /// nothing if it is running.
    pub fn start(&self, daemon: &Arc<Daemon>) {
        let mut task = locked(&self.task);
        if task.as_ref().is_some_and(|task| !task.is_finished()) {
            return;
        }
        *task = Some(tokio::spawn(run(daemon.clone(), self.state.clone())));
    }

    /// Disconnects and stays so.
    pub fn stop(&self) {
        if let Some(task) = locked(&self.task).take() {
            task.abort();
        }
        *locked(&self.state) = ClientState::Disconnected;
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        if let Some(task) = locked(&self.task).take() {
            task.abort();
        }
    }
}

/// What a session needs to know, whatever the controller says.
struct Context {
    daemon: Arc<Daemon>,
    controller: RelayController,
    /// The name the controller knows this agent by.
    name: String,
    http: reqwest::Client,
}

impl Context {
    fn url(&self, path: &str) -> String {
        format!("{}/{path}", self.controller.address.trim_end_matches('/'))
    }

    /// The headers every request to the controller carries; `token` is what the credential is for.
    fn headers(&self, token: &Uuid) -> [(&'static str, String); 3] {
        [
            ("x-api-key", self.controller.api_key.clone()),
            ("x-relay-agent", self.name.clone()),
            (
                "x-relay-credential",
                crypto::credential(&self.controller.secret, &self.name, &token.to_string()),
            ),
        ]
    }
}

async fn run(daemon: Arc<Daemon>, state: Arc<Mutex<ClientState>>) {
    let settings = &daemon.settings;
    let http = match reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .danger_accept_invalid_certs(settings.relay.controller.ignore_certificate_errors)
        .build()
    {
        Ok(http) => http,
        Err(error) => {
            tracing::error!(%error, "relay: cannot build the HTTP client");
            return;
        }
    };
    let context = Arc::new(Context {
        controller: settings.relay.controller.clone(),
        name: settings.instance_name.clone(),
        daemon: daemon.clone(),
        http,
    });
    // The shares are what the agent has to offer: know them before the first upload.
    if let Err(error) = daemon.engine.rescan_shares().await {
        tracing::warn!(%error, "relay: the shares could not be scanned");
    }
    let mut failures = 0_usize;
    *locked(&state) = ClientState::Connecting;
    loop {
        let reached = match session(&context, &state).await {
            Ok(reached) => reached,
            Err((reached, reason)) => {
                tracing::warn!(%reason, "relay: the connection to the controller ended");
                reached
            }
        };
        *locked(&state) = ClientState::Reconnecting;
        failures = if reached { 0 } else { failures + 1 };
        let wait = RETRY_DELAYS
            .get(failures.saturating_sub(1).min(RETRY_DELAYS.len() - 1))
            .copied()
            .unwrap_or(60);
        tokio::time::sleep(Duration::from_secs(wait)).await;
    }
}

/// What the controller answers a call with.
type Answer = Result<Option<Value>, String>;

/// A call to the controller that waits for its answer.
struct Link {
    frames: mpsc::UnboundedSender<String>,
    pending: Mutex<HashMap<String, oneshot::Sender<Answer>>>,
    next: AtomicU64,
}

impl Link {
    fn send(&self, target: &str, arguments: &[Value]) {
        let _ = self
            .frames
            .send(signalr::invocation(target, arguments, None));
    }

    async fn invoke(&self, target: &str, arguments: &[Value]) -> Result<Option<Value>, String> {
        let id = (self.next.fetch_add(1, Ordering::Relaxed) + 1).to_string();
        let (answer, wait) = oneshot::channel();
        locked(&self.pending).insert(id.clone(), answer);
        let sent = self
            .frames
            .send(signalr::invocation(target, arguments, Some(&id)));
        let reply = if sent.is_ok() {
            tokio::time::timeout(INVOKE_TIMEOUT, wait).await.ok()
        } else {
            None
        };
        locked(&self.pending).remove(&id);
        match reply {
            Some(Ok(result)) => result,
            Some(Err(_)) | None => Err(format!("{target}: no answer")),
        }
    }

    fn complete(&self, id: &str, result: Option<Value>, error: Option<String>) {
        if let Some(answer) = locked(&self.pending).remove(id) {
            let _ = answer.send(error.map_or(Ok(result), Err));
        }
    }
}

/// The URL of the hub: the controller's address, as WebSocket.
fn hub_url(controller: &RelayController) -> Result<reqwest::Url, String> {
    let mut url = reqwest::Url::parse(&format!(
        "{}/hub/relay",
        controller.address.trim_end_matches('/')
    ))
    .map_err(|error| error.to_string())?;
    let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
    url.set_scheme(scheme)
        .map_err(|()| "the controller's address has no WebSocket form".to_owned())?;
    // SignalR's clients send the key this way: a WebSocket cannot set headers everywhere.
    url.query_pairs_mut()
        .append_pair("access_token", &controller.api_key);
    Ok(url)
}

/// A TLS configuration that trusts any certificate (`ignore_certificate_errors`).
fn insecure_tls() -> Arc<rustls::ClientConfig> {
    use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
    use rustls::{DigitallySignedStruct, SignatureScheme};

    #[derive(Debug)]
    struct Anything(Arc<rustls::crypto::CryptoProvider>);

    impl ServerCertVerifier for Anything {
        fn verify_server_cert(
            &self,
            _: &CertificateDer<'_>,
            _: &[CertificateDer<'_>],
            _: &ServerName<'_>,
            _: &[u8],
            _: UnixTime,
        ) -> Result<ServerCertVerified, rustls::Error> {
            Ok(ServerCertVerified::assertion())
        }

        fn verify_tls12_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            signature: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            rustls::crypto::verify_tls12_signature(
                message,
                cert,
                signature,
                &self.0.signature_verification_algorithms,
            )
        }

        fn verify_tls13_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            signature: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            rustls::crypto::verify_tls13_signature(
                message,
                cert,
                signature,
                &self.0.signature_verification_algorithms,
            )
        }

        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            self.0.signature_verification_algorithms.supported_schemes()
        }
    }

    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map(|builder| {
            builder
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(Anything(provider)))
                .with_no_client_auth()
        });
    // The default protocol versions are always there.
    Arc::new(config.unwrap_or_else(|_| {
        rustls::ClientConfig::builder()
            .with_root_certificates(rustls::RootCertStore::empty())
            .with_no_client_auth()
    }))
}

/// One connection to the controller, until it ends. `Ok(reached)` or `Err((reached, why))`
/// say whether the agent got as far as logging in.
async fn session(
    context: &Arc<Context>,
    state: &Arc<Mutex<ClientState>>,
) -> Result<bool, (bool, String)> {
    let logged_in = Arc::new(AtomicBool::new(false));
    let outcome = connected(context, state, &logged_in).await;
    let reached = logged_in.load(Ordering::Relaxed);
    outcome
        .map(|()| reached)
        .map_err(|reason| (reached, reason))
}

async fn connected(
    context: &Arc<Context>,
    state: &Arc<Mutex<ClientState>>,
    logged_in: &Arc<AtomicBool>,
) -> Result<(), String> {
    let url = hub_url(&context.controller)?;
    let mut request = url
        .as_str()
        .into_client_request()
        .map_err(|error| error.to_string())?;
    if let Ok(key) = context.controller.api_key.parse() {
        request.headers_mut().insert("x-api-key", key);
    }
    let connector = context
        .controller
        .ignore_certificate_errors
        .then(|| tokio_tungstenite::Connector::Rustls(insecure_tls()));
    let (socket, _) = tokio::time::timeout(
        CONNECT_TIMEOUT,
        tokio_tungstenite::connect_async_tls_with_config(request, None, false, connector),
    )
    .await
    .map_err(|_| "the controller did not answer in time".to_owned())?
    .map_err(|error| error.to_string())?;
    let (mut sink, mut incoming) = socket.split();

    sink.send(Message::text(signalr::handshake_request()))
        .await
        .map_err(|error| error.to_string())?;
    let first = loop {
        let message = tokio::time::timeout(CONNECT_TIMEOUT, incoming.next())
            .await
            .map_err(|_| "the controller did not answer the handshake".to_owned())?;
        match message {
            Some(Ok(Message::Text(text))) => break text,
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
            Some(Ok(_)) | None => {
                return Err("the controller closed during the handshake".to_owned());
            }
            Some(Err(error)) => return Err(error.to_string()),
        }
    };
    signalr::read_handshake_response(&first)?;
    tracing::info!(address = %context.controller.address, "relay: connected to the controller");

    let (frames, mut outgoing) = mpsc::unbounded_channel::<String>();
    let link = Arc::new(Link {
        frames,
        pending: Mutex::new(HashMap::new()),
        next: AtomicU64::new(0),
    });
    // Whatever this session starts ends with it.
    let mut tasks: JoinSet<()> = JoinSet::new();
    let (failed, mut failure) = mpsc::unbounded_channel::<String>();
    let mut backlog = first
        .split_once(signalr::SEPARATOR)
        .map(|(_, rest)| signalr::parse(rest))
        .unwrap_or_default();
    let mut ping = tokio::time::interval(Duration::from_secs(15));
    let mut heard = Instant::now();
    loop {
        // Finished tasks are collected as they go, not when the session ends.
        while tasks.try_join_next().is_some() {}
        for frame in backlog.drain(..) {
            match frame {
                Frame::Ping => {}
                Frame::Close(reason) => {
                    return Err(
                        reason.unwrap_or_else(|| "the controller closed the connection".to_owned())
                    );
                }
                Frame::Completion {
                    invocation_id,
                    result,
                    error,
                } => link.complete(&invocation_id, result, error),
                Frame::Invocation {
                    target, arguments, ..
                } => dispatch(
                    context, state, logged_in, &link, &failed, &mut tasks, &target, &arguments,
                ),
            }
        }
        tokio::select! {
            message = incoming.next() => match message {
                Some(Ok(Message::Text(text))) => {
                    heard = Instant::now();
                    backlog = signalr::parse(&text);
                }
                Some(Ok(Message::Close(_))) | None => {
                    return Err("the controller closed the connection".to_owned());
                }
                Some(Ok(_)) => heard = Instant::now(),
                Some(Err(error)) => return Err(error.to_string()),
            },
            Some(frame) = outgoing.recv() => {
                sink.send(Message::text(frame)).await.map_err(|error| error.to_string())?;
            }
            Some(reason) = failure.recv() => return Err(reason),
            _ = ping.tick() => {
                if heard.elapsed() > SILENCE {
                    return Err("the controller went quiet".to_owned());
                }
                sink.send(Message::text(signalr::ping()))
                    .await
                    .map_err(|error| error.to_string())?;
            }
        }
    }
}

/// Acts on a call from the controller.
#[allow(clippy::too_many_arguments)]
fn dispatch(
    context: &Arc<Context>,
    state: &Arc<Mutex<ClientState>>,
    logged_in: &Arc<AtomicBool>,
    link: &Arc<Link>,
    failed: &mpsc::UnboundedSender<String>,
    tasks: &mut JoinSet<()>,
    target: &str,
    arguments: &[Value],
) {
    let text = |at: usize| {
        arguments
            .get(at)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let (context, link) = (context.clone(), link.clone());
    match target {
        "Challenge" => {
            let (state, logged_in, failed) = (state.clone(), logged_in.clone(), failed.clone());
            let token = text(0);
            tasks.spawn(async move {
                if let Err(reason) =
                    log_in_and_share(&context, &link, &state, &logged_in, &token).await
                {
                    let _ = failed.send(reason);
                }
            });
        }
        "RequestFileInfo" => {
            let (path, id) = (text(0), text(1));
            tasks.spawn(async move { answer_file_info(&context, &link, &path, &id).await });
        }
        "RequestFileUpload" => {
            let (path, id) = (text(0), text(2));
            let start = arguments.get(1).and_then(Value::as_u64).unwrap_or(0);
            tasks.spawn(async move { send_file(&context, &link, &path, start, &id).await });
        }
        "NotifyFileDownloadCompleted" => {
            let (path, id) = (text(0), text(1));
            tasks.spawn(async move { take_download(&context, &path, &id).await });
        }
        other => tracing::debug!(
            method = other,
            "relay: the controller called a method this agent does not have"
        ),
    }
}

async fn log_in_and_share(
    context: &Arc<Context>,
    link: &Arc<Link>,
    state: &Arc<Mutex<ClientState>>,
    logged_in: &Arc<AtomicBool>,
    challenge: &str,
) -> Result<(), String> {
    tracing::info!("relay: the controller sent a challenge; logging in");
    let credential = crypto::credential(&context.controller.secret, &context.name, challenge);
    link.invoke("Login", &[json!(context.name), json!(credential)])
        .await
        .map_err(|error| format!("the controller refused the login: {error}"))?;
    logged_in.store(true, Ordering::Relaxed);
    *locked(state) = ClientState::Connected;
    tracing::info!("relay: logged in");
    loop {
        let shares = context
            .daemon
            .engine
            .shares()
            .await
            .map_err(|error| error.to_string())?;
        // The revision is read first: a change while uploading is uploaded next time round.
        let revision = shares.revision();
        upload_shares(context, link).await?;
        while shares.revision() == revision {
            tokio::time::sleep(SHARE_POLL).await;
        }
    }
}

/// `{id, alias, isExcluded, localPath, raw, remotePath, directories, files}` for each shared
/// folder, as slskd's agents tell their controller.
fn shares_json(roots: &[orf_core::store::ShareRootRow], files: &[RemoteFile]) -> Value {
    let listed: Vec<Value> = roots
        .iter()
        .filter(|root| root.level == PermissionLevel::Public)
        .map(|root| {
            let prefix = format!("{}\\", root.name);
            let mut directories = BTreeSet::new();
            let mut count = 0_usize;
            for file in files
                .iter()
                .filter(|file| file.virtual_path.starts_with(&prefix))
            {
                count += 1;
                if let Some((directory, _)) = file.virtual_path.rsplit_once('\\') {
                    directories.insert(directory);
                }
            }
            let digest = Sha1::digest(root.name.as_bytes());
            let id: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
            json!({
                "id": id,
                "alias": root.name,
                "isExcluded": false,
                "localPath": root.path,
                "raw": format!("[{}]{}", root.name, root.path),
                "remotePath": root.name,
                "directories": directories.len(),
                "files": count,
            })
        })
        .collect();
    Value::Array(listed)
}

/// Removes the file when dropped.
struct Temporary(std::path::PathBuf);

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn io_text(error: &std::io::Error) -> String {
    error.to_string()
}

async fn upload_shares(context: &Arc<Context>, link: &Arc<Link>) -> Result<(), String> {
    let shares = context
        .daemon
        .engine
        .shares()
        .await
        .map_err(|error| error.to_string())?;
    let temporary =
        Temporary(std::env::temp_dir().join(format!("orf-relay-{}.db", Uuid::new_v4())));
    let path = temporary.0.clone();
    let listed = tokio::task::spawn_blocking(move || {
        let files = shares.export_public();
        database::write(&path, &files, crate::time::now_ms()).map_err(|error| error.to_string())?;
        Ok::<_, String>(shares_json(&shares.roots(), &files))
    })
    .await
    .map_err(|error| error.to_string())??;

    // The token can fail to come if the login has not been recorded yet: try a few times.
    let mut token = None;
    for attempt in 1..=3_u64 {
        match link.invoke("BeginShareUpload", &[]).await {
            Ok(Some(Value::String(text))) => {
                token = Uuid::parse_str(&text).ok();
                break;
            }
            Ok(_) => break,
            Err(error) => {
                tracing::warn!(attempt, %error, "relay: no token for the share upload");
                tokio::time::sleep(Duration::from_secs(attempt)).await;
            }
        }
    }
    let token =
        token.ok_or_else(|| "the controller gave no token for the share upload".to_owned())?;

    let file = tokio::fs::File::open(&temporary.0)
        .await
        .map_err(|error| io_text(&error))?;
    let size = file
        .metadata()
        .await
        .map_err(|error| io_text(&error))?
        .len();
    let boundary = multipart::new_boundary();
    let mut head = multipart::part_head(&boundary, "shares", None, false);
    head.extend_from_slice(listed.to_string().as_bytes());
    head.extend_from_slice(b"\r\n");
    head.extend(multipart::part_head(
        &boundary,
        "database",
        Some("shares"),
        true,
    ));
    let tail = multipart::tail(&boundary);
    let body = reqwest::Body::wrap_stream(
        stream::once(async move { Ok::<_, std::io::Error>(axum::body::Bytes::from(head)) })
            .chain(file_stream(file))
            .chain(stream::once(
                async move { Ok(axum::body::Bytes::from(tail)) },
            )),
    );
    let mut request = context
        .http
        .post(context.url(&format!("api/v0/relay/controller/shares/{token}")))
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body);
    for (name, value) in context.headers(&token) {
        request = request.header(name, value);
    }
    tracing::info!(bytes = size, "relay: uploading the shares");
    let response = request.send().await.map_err(|error| error.to_string())?;
    if !response.status().is_success() {
        return Err(format!(
            "the controller refused the shares: {}",
            response.status()
        ));
    }
    tracing::info!("relay: the shares are uploaded; ready to send files");
    Ok(())
}

async fn answer_file_info(context: &Arc<Context>, link: &Arc<Link>, path: &str, id: &str) {
    let found = if has_traversal(path) {
        tracing::warn!(%path, "relay: a file info request names a path with '.' or '..' in it");
        None
    } else {
        match context.daemon.engine.shares().await {
            Ok(shares) => match shares.resolve_public(path) {
                Some(resolved) => tokio::fs::metadata(&resolved.real_path)
                    .await
                    .ok()
                    .filter(std::fs::Metadata::is_file)
                    .map(|meta| meta.len()),
                None => None,
            },
            Err(_) => None,
        }
    };
    link.send(
        "ReturnFileInfo",
        &[json!(id), json!(found.is_some()), json!(found.unwrap_or(0))],
    );
}

async fn send_file(context: &Arc<Context>, link: &Arc<Link>, path: &str, start: u64, id: &str) {
    if let Err(reason) = try_send_file(context, path, start, id).await {
        tracing::error!(%path, %reason, "relay: the file could not be sent");
        // The controller waits for the upload: say it will not come.
        link.send("NotifyFileUploadFailed", &[json!(id), json!(reason)]);
    }
}

async fn try_send_file(
    context: &Arc<Context>,
    path: &str,
    start: u64,
    id: &str,
) -> Result<(), String> {
    if has_traversal(path) {
        return Err("Requested filename contains unsafe path segments".to_owned());
    }
    let token = Uuid::parse_str(id).map_err(|_| "the request has no valid id".to_owned())?;
    let shares = context
        .daemon
        .engine
        .shares()
        .await
        .map_err(|error| error.to_string())?;
    let resolved = shares
        .resolve_public(path)
        .ok_or_else(|| format!("'{path}' is not shared"))?;
    let mut file = match tokio::fs::File::open(&resolved.real_path).await {
        Ok(file) => file,
        Err(error) => {
            // The share is stale: look again, and the next upload of the shares says so.
            let daemon = context.daemon.clone();
            tokio::spawn(async move {
                let _ = daemon.engine.rescan_shares().await;
            });
            return Err(format!(
                "the file '{}' could not be opened ({error}); a share scan was started",
                resolved.real_path.display()
            ));
        }
    };
    if start > 0 {
        file.seek(std::io::SeekFrom::Start(start))
            .await
            .map_err(|error| io_text(&error))?;
    }
    let boundary = multipart::new_boundary();
    let head = multipart::part_head(&boundary, "file", Some(path), true);
    let tail = multipart::tail(&boundary);
    let body = reqwest::Body::wrap_stream(
        stream::once(async move { Ok::<_, std::io::Error>(axum::body::Bytes::from(head)) })
            .chain(file_stream(file))
            .chain(stream::once(
                async move { Ok(axum::body::Bytes::from(tail)) },
            )),
    );
    let mut request = context
        .http
        .post(context.url(&format!("api/v0/relay/controller/files/{token}")))
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body);
    for (name, value) in context.headers(&token) {
        request = request.header(name, value);
    }
    tracing::info!(%path, %token, "relay: sending the file");
    let response = request.send().await.map_err(|error| error.to_string())?;
    if response.status().is_success() {
        tracing::info!(%path, "relay: the file was sent");
        Ok(())
    } else {
        Err(format!(
            "the controller refused the file: {}",
            response.status()
        ))
    }
}

/// Takes a file the controller finished downloading, if the settings ask for them.
async fn take_download(context: &Arc<Context>, filename: &str, id: &str) {
    if !context.controller.downloads {
        return;
    }
    let Ok(token) = Uuid::parse_str(id) else {
        return;
    };
    let download_dir = &context.daemon.config().download_dir;
    let Some(mut destination) = below(download_dir, filename) else {
        tracing::warn!(%filename, "relay: a download notice names a path with '.' or '..' in it");
        return;
    };
    if context.daemon.settings.relay.mode == RelayMode::Debug {
        // The controller and the agent are one: the same file cannot be both ends.
        let mut name = destination.into_os_string();
        name.push(".relayed");
        destination = name.into();
    }
    let mut last = String::new();
    for attempt in 1..=3_u32 {
        match download_once(context, &token, filename, &destination).await {
            Ok(()) => {
                tracing::info!(%filename, destination = %destination.display(), "relay: the download was taken");
                return;
            }
            Err(error) => {
                tracing::warn!(%filename, attempt, %error, "relay: the download failed");
                last = error;
            }
        }
        tokio::time::sleep(Duration::from_secs(u64::from(attempt))).await;
    }
    tracing::error!(%filename, error = %last, "relay: the download was given up");
}

async fn download_once(
    context: &Arc<Context>,
    token: &Uuid,
    filename: &str,
    destination: &std::path::Path,
) -> Result<(), String> {
    let mut request = context
        .http
        .get(context.url(&format!("api/v0/relay/controller/downloads/{token}")))
        .header("x-relay-filename-base64", STANDARD.encode(filename));
    for (name, value) in context.headers(token) {
        request = request.header(name, value);
    }
    let response = request.send().await.map_err(|error| error.to_string())?;
    if !response.status().is_success() {
        return Err(format!("the controller answered {}", response.status()));
    }
    if let Some(parent) = destination.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|error| io_text(&error))?;
    }
    let mut partial = destination.as_os_str().to_owned();
    partial.push(".relay-part");
    let partial = std::path::PathBuf::from(partial);
    let copied = async {
        let mut file = tokio::fs::File::create(&partial)
            .await
            .map_err(|error| io_text(&error))?;
        let mut body = response.bytes_stream();
        while let Some(chunk) = body.next().await {
            let chunk = chunk.map_err(|error| error.to_string())?;
            file.write_all(&chunk)
                .await
                .map_err(|error| io_text(&error))?;
        }
        file.flush().await.map_err(|error| io_text(&error))?;
        tokio::fs::rename(&partial, destination)
            .await
            .map_err(|error| io_text(&error))
    }
    .await;
    if copied.is_err() {
        let _ = tokio::fs::remove_file(&partial).await;
    }
    copied
}
