// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The controller's side of a relay: the SignalR hub agents connect to, the tokens that tie the
//! agents' uploads to the requests that asked for them, and the [`RemoteSource`] that copies an
//! agent's file into the spool when a peer asks for it.

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use axum::extract::ws::{Message, WebSocket};
use orf_core::relay::{FetchDone, RelayGate, RemoteFile, RemoteSource};
use orf_core::shares::HostUpdate;
use serde_json::{Value, json};
use tokio::runtime::Handle;
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use super::crypto;
use super::signalr::{self, Frame};
use crate::settings::RelaySettings;

/// How long an agent has to answer the challenge.
const CHALLENGE_TTL: Duration = Duration::from_secs(60);
/// How long a share upload token is good for.
const SHARE_TOKEN_TTL: Duration = Duration::from_secs(5 * 60);
/// How long a download token is good for; it may be used again until then.
const DOWNLOAD_TOKEN_TTL: Duration = Duration::from_secs(10 * 60);
/// How long an agent has to answer a question about a file.
const INFO_TIMEOUT: Duration = Duration::from_secs(10);
/// How long an agent has to start sending a file it was asked for.
const START_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a connection may be silent: agents ping every 15 seconds.
const SILENCE: Duration = Duration::from_secs(45);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An agent that logged in.
struct Connection {
    id: u64,
    address: IpAddr,
    frames: mpsc::UnboundedSender<String>,
}

/// A file an agent was asked for and has not started sending.
struct PendingFile {
    agent: String,
    virtual_path: String,
    destination: PathBuf,
    done: FetchDone,
}

#[derive(Default)]
struct State {
    next_connection: u64,
    /// By agent name.
    agents: HashMap<String, Connection>,
    /// The challenge of each connection that has not answered it, with its age.
    challenges: HashMap<u64, (String, Instant)>,
    /// The agent each share upload token was given to.
    shares: HashMap<Uuid, (String, Instant)>,
    /// The agent each (file, token) of a completed download was announced to.
    downloads: HashMap<(String, Uuid), (String, Instant)>,
    files: HashMap<Uuid, PendingFile>,
    infos: HashMap<Uuid, (String, oneshot::Sender<(bool, u64)>)>,
}

/// An agent's file that it is about to send: where it goes, and who waits for it.
pub struct Claimed {
    pub destination: PathBuf,
    done: Option<FetchDone>,
}

impl Claimed {
    /// Tells the peer's upload how the copy went.
    pub fn finish(mut self, result: Result<(), String>) {
        if let Some(done) = self.done.take() {
            done(result);
        }
    }
}

impl Drop for Claimed {
    /// A request that is dropped, because the agent hung up, ended the copy too.
    fn drop(&mut self) {
        if let Some(done) = self.done.take() {
            done(Err("the agent's upload was interrupted".to_owned()));
        }
    }
}

pub struct Hub {
    settings: RelaySettings,
    gate: Arc<RelayGate>,
    runtime: Handle,
    /// Where agents' share databases are received.
    incoming: PathBuf,
    spool: PathBuf,
    downloads: PathBuf,
    state: Mutex<State>,
}

/// The gate's handle on the hub; weak, so the two do not keep each other alive.
struct Source(Weak<Hub>);

impl RemoteSource for Source {
    fn fetch(&self, host: &str, virtual_path: &str, destination: &Path, done: FetchDone) {
        let Some(hub) = self.0.upgrade() else {
            done(Err("the relay has stopped".to_owned()));
            return;
        };
        hub.request_file(host, virtual_path, destination, done);
    }
}

impl Hub {
    /// Has `agent` send its file `virtual_path` to `destination`, and says how that went to
    /// `done`. It returns at once; this is what the gate does before a peer's upload starts.
    pub fn request_file(
        self: &Arc<Self>,
        agent: &str,
        virtual_path: &str,
        destination: &Path,
        done: FetchDone,
    ) {
        let hub = self.clone();
        let (agent, path, destination) = (
            agent.to_owned(),
            virtual_path.to_owned(),
            destination.to_owned(),
        );
        self.runtime
            .spawn(async move { hub.fetch(agent, path, destination, done).await });
    }

    /// `work` is where the controller keeps what agents send; `downloads` is the directory of
    /// completed downloads, which agents may be given copies of.
    pub fn new(
        settings: RelaySettings,
        gate: Arc<RelayGate>,
        runtime: Handle,
        work: &Path,
        downloads: PathBuf,
    ) -> Arc<Self> {
        Arc::new(Self {
            settings,
            gate,
            runtime,
            incoming: work.join("incoming"),
            spool: work.join("spool"),
            downloads,
            state: Mutex::new(State::default()),
        })
    }

    /// Makes agents' files the gate's to serve: empties the work directories and hands the
    /// gate the means to fetch.
    pub fn install(self: &Arc<Self>) -> std::io::Result<()> {
        let _ = std::fs::remove_dir_all(&self.incoming);
        std::fs::create_dir_all(&self.incoming)?;
        self.gate.set_spool_dir(self.spool.clone())?;
        self.gate
            .set_source(Some(Arc::new(Source(Arc::downgrade(self)))));
        Ok(())
    }

    #[must_use]
    pub fn incoming_dir(&self) -> &Path {
        &self.incoming
    }

    #[must_use]
    pub fn download_dir(&self) -> &Path {
        &self.downloads
    }

    /// The agents that are logged in, with where they connected from.
    #[must_use]
    pub fn agents(&self) -> Vec<(String, IpAddr)> {
        let mut agents: Vec<_> = locked(&self.state)
            .agents
            .iter()
            .map(|(name, connection)| (name.clone(), connection.address))
            .collect();
        agents.sort();
        agents
    }

    #[must_use]
    pub fn is_connected(&self, agent: &str) -> bool {
        locked(&self.state).agents.contains_key(agent)
    }

    fn secret(&self, agent: &str) -> Option<&str> {
        self.settings
            .agent(agent)
            .map(|agent| agent.secret.as_str())
    }

    /// Whether `credential` is `agent`'s answer for `token`.
    fn credential_is_right(&self, agent: &str, token: &str, credential: &str) -> bool {
        self.secret(agent)
            .is_some_and(|secret| crypto::verify(secret, agent, token, credential))
    }

    /// A new connection and the challenge it has to answer.
    fn connect(&self) -> (u64, String) {
        let mut state = locked(&self.state);
        state.next_connection += 1;
        let id = state.next_connection;
        let token = crypto::challenge();
        state
            .challenges
            .retain(|_, (_, at)| at.elapsed() < CHALLENGE_TTL);
        state.challenges.insert(id, (token.clone(), Instant::now()));
        (id, token)
    }

    /// Logs a connection in as `agent`. The challenge is good for one try, right or wrong.
    fn login(
        &self,
        connection: u64,
        address: IpAddr,
        frames: &mpsc::UnboundedSender<String>,
        agent: &str,
        response: &str,
    ) -> Result<(), &'static str> {
        let challenge = locked(&self.state).challenges.remove(&connection);
        let Some((token, _)) = challenge.filter(|(_, at)| at.elapsed() < CHALLENGE_TTL) else {
            return Err("there is no challenge to answer");
        };
        let Some(settings) = self.settings.agent(agent) else {
            tracing::warn!(agent, %address, "relay: a login from an agent that is not configured");
            return Err("unauthorized");
        };
        if !settings.cidrs.iter().any(|net| net.contains(&address)) {
            tracing::warn!(agent, %address, "relay: the agent connected from outside its cidr");
            return Err("unauthorized");
        }
        if !crypto::verify(&settings.secret, agent, &token, response) {
            tracing::warn!(agent, %address, "relay: the agent's answer to the challenge is wrong");
            return Err("unauthorized");
        }
        let replaced = locked(&self.state).agents.insert(
            agent.to_owned(),
            Connection {
                id: connection,
                address,
                frames: frames.clone(),
            },
        );
        if let Some(old) = replaced {
            // A newer session of the same agent: the old one is told to go.
            let _ = old
                .frames
                .send(signalr::close(Some("replaced by a newer connection")));
        }
        tracing::info!(agent, %address, "relay: the agent logged in");
        Ok(())
    }

    /// The agent a connection logged in as.
    fn agent_of(&self, connection: u64) -> Option<String> {
        locked(&self.state)
            .agents
            .iter()
            .find(|(_, known)| known.id == connection)
            .map(|(name, _)| name.clone())
    }

    fn begin_share_upload(&self, connection: u64) -> Option<Uuid> {
        let agent = self.agent_of(connection)?;
        let token = Uuid::new_v4();
        let mut state = locked(&self.state);
        state
            .shares
            .retain(|_, (_, at)| at.elapsed() < SHARE_TOKEN_TTL);
        state.shares.insert(token, (agent, Instant::now()));
        Some(token)
    }

    /// Spends a share upload token: it is good for one try, right or wrong.
    pub fn claim_share_token(&self, token: Uuid, agent: &str, credential: &str) -> bool {
        let entry = locked(&self.state).shares.remove(&token);
        entry.is_some_and(|(owner, at)| {
            owner == agent
                && at.elapsed() < SHARE_TOKEN_TTL
                && self.credential_is_right(agent, &token.to_string(), credential)
        })
    }

    /// Takes what an agent sent as its shares.
    pub fn accept_shares(&self, agent: &str, files: &[RemoteFile]) -> HostUpdate {
        let update = self.gate.replace_host(agent, files);
        tracing::info!(
            agent,
            shared = update.shared,
            skipped = update.skipped,
            "relay: the agent's shares were taken"
        );
        update
    }

    /// Spends the token of a file the agent was asked for, if it is the agent's, and checks
    /// the agent's proof. A token whose owner proves wrong fails the copy it was for.
    pub fn claim_file(
        &self,
        token: Uuid,
        agent: &str,
        filename: &str,
        credential: &str,
    ) -> Option<Claimed> {
        let pending = {
            let mut state = locked(&self.state);
            if state
                .files
                .get(&token)
                .is_none_or(|pending| pending.agent != agent)
            {
                return None;
            }
            state.files.remove(&token)?
        };
        let PendingFile {
            virtual_path,
            destination,
            done,
            ..
        } = pending;
        if virtual_path != filename
            || !self.credential_is_right(agent, &token.to_string(), credential)
        {
            done(Err("the agent's upload was refused".to_owned()));
            return None;
        }
        Some(Claimed {
            destination,
            done: Some(done),
        })
    }

    /// Whether a download of `filename` was announced to `agent` under `token`, and `agent`
    /// proves it is the one. The token stays good for a retry.
    pub fn verify_download(
        &self,
        token: Uuid,
        agent: &str,
        filename: &str,
        credential: &str,
    ) -> bool {
        let known = locked(&self.state)
            .downloads
            .get(&(filename.to_owned(), token))
            .is_some_and(|(owner, at)| owner == agent && at.elapsed() < DOWNLOAD_TOKEN_TTL);
        known && self.credential_is_right(agent, &token.to_string(), credential)
    }

    /// Tells every agent that a download finished: `filename`, below the downloads directory.
    pub fn announce_download(&self, filename: &str) {
        let mut state = locked(&self.state);
        state
            .downloads
            .retain(|_, (_, at)| at.elapsed() < DOWNLOAD_TOKEN_TTL);
        let agents: Vec<(String, mpsc::UnboundedSender<String>)> = state
            .agents
            .iter()
            .map(|(name, connection)| (name.clone(), connection.frames.clone()))
            .collect();
        for (agent, frames) in agents {
            let token = Uuid::new_v4();
            state
                .downloads
                .insert((filename.to_owned(), token), (agent, Instant::now()));
            let _ = frames.send(signalr::invocation(
                "NotifyFileDownloadCompleted",
                &[json!(filename), json!(token.to_string())],
                None,
            ));
        }
    }

    /// Forgets a connection; if it was the agent's current one, the agent's files go with it.
    fn disconnect(&self, connection: u64) {
        let (agent, abandoned) = {
            let mut state = locked(&self.state);
            state.challenges.remove(&connection);
            let agent = state
                .agents
                .iter()
                .find(|(_, known)| known.id == connection)
                .map(|(name, _)| name.clone());
            let Some(agent) = agent else {
                return;
            };
            state.agents.remove(&agent);
            state.infos.retain(|_, (owner, _)| *owner != agent);
            let ids: Vec<Uuid> = state
                .files
                .iter()
                .filter(|(_, pending)| pending.agent == agent)
                .map(|(id, _)| *id)
                .collect();
            let abandoned: Vec<PendingFile> =
                ids.iter().filter_map(|id| state.files.remove(id)).collect();
            (agent, abandoned)
        };
        for pending in abandoned {
            (pending.done)(Err(format!("the agent {agent} disconnected")));
        }
        self.gate.remove_host(&agent);
        tracing::warn!(agent, "relay: the agent disconnected");
    }

    fn frames_of(&self, agent: &str) -> Option<mpsc::UnboundedSender<String>> {
        locked(&self.state)
            .agents
            .get(agent)
            .map(|connection| connection.frames.clone())
    }

    /// Asks `agent` whether it still has the file, and how long it is.
    async fn file_info(&self, agent: &str, path: &str) -> Result<(bool, u64), String> {
        let frames = self
            .frames_of(agent)
            .ok_or_else(|| format!("the agent {agent} is not connected"))?;
        let id = Uuid::new_v4();
        let (answer, wait) = oneshot::channel();
        locked(&self.state)
            .infos
            .insert(id, (agent.to_owned(), answer));
        let asked = frames.send(signalr::invocation(
            "RequestFileInfo",
            &[json!(path), json!(id.to_string())],
            None,
        ));
        let reply = if asked.is_ok() {
            tokio::time::timeout(INFO_TIMEOUT, wait).await.ok()
        } else {
            None
        };
        locked(&self.state).infos.remove(&id);
        reply
            .and_then(Result::ok)
            .ok_or_else(|| format!("the agent {agent} did not answer"))
    }

    fn file_info_returned(&self, connection: u64, id: Uuid, exists: bool, length: u64) {
        let Some(agent) = self.agent_of(connection) else {
            return;
        };
        let entry = {
            let mut state = locked(&self.state);
            if state
                .infos
                .get(&id)
                .is_none_or(|(owner, _)| *owner != agent)
            {
                return;
            }
            state.infos.remove(&id)
        };
        if let Some((_, answer)) = entry {
            let _ = answer.send((exists, length));
        }
    }

    fn upload_failed(&self, connection: u64, id: Uuid, message: &str) {
        let Some(agent) = self.agent_of(connection) else {
            return;
        };
        let pending = {
            let mut state = locked(&self.state);
            if state
                .files
                .get(&id)
                .is_none_or(|pending| pending.agent != agent)
            {
                return;
            }
            state.files.remove(&id)
        };
        if let Some(pending) = pending {
            tracing::warn!(agent, file = %pending.virtual_path, message, "relay: the agent could not send the file");
            (pending.done)(Err(format!("the agent could not send the file: {message}")));
        }
    }

    /// Fetches an agent's file into `destination`: asks the agent, which then posts it to
    /// `controller/files/{token}` (see [`Hub::claim_file`]), and the copy is made there.
    async fn fetch(
        self: Arc<Self>,
        agent: String,
        path: String,
        destination: PathBuf,
        done: FetchDone,
    ) {
        match self.file_info(&agent, &path).await {
            Ok((true, _)) => {}
            Ok((false, _)) => {
                done(Err("the agent no longer has the file".to_owned()));
                return;
            }
            Err(reason) => {
                done(Err(reason));
                return;
            }
        }
        let Some(frames) = self.frames_of(&agent) else {
            done(Err(format!("the agent {agent} is not connected")));
            return;
        };
        let id = Uuid::new_v4();
        locked(&self.state).files.insert(
            id,
            PendingFile {
                agent: agent.clone(),
                virtual_path: path.clone(),
                destination,
                done,
            },
        );
        let asked = frames.send(signalr::invocation(
            "RequestFileUpload",
            &[json!(path), json!(0), json!(id.to_string())],
            None,
        ));
        if asked.is_err() {
            let pending = locked(&self.state).files.remove(&id);
            if let Some(pending) = pending {
                (pending.done)(Err(format!("the agent {agent} is not connected")));
            }
            return;
        }
        tokio::time::sleep(START_TIMEOUT).await;
        // If the agent has begun, the upload took the entry and the copy is its own to end.
        let pending = locked(&self.state).files.remove(&id);
        if let Some(pending) = pending {
            (pending.done)(Err(format!(
                "the agent {agent} did not send the file in time"
            )));
        }
    }

    /// Answers one message of a connection.
    fn handle(
        &self,
        connection: u64,
        address: IpAddr,
        frames: &mpsc::UnboundedSender<String>,
        frame: Frame,
    ) -> Handled {
        match frame {
            Frame::Ping => Handled::Nothing,
            Frame::Close(_) => Handled::End,
            Frame::Completion { .. } => Handled::Nothing,
            Frame::Invocation {
                target,
                arguments,
                invocation_id,
            } => {
                let text = |at: usize| {
                    arguments
                        .get(at)
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                };
                let outcome: Result<Option<Value>, &'static str> = match target.as_str() {
                    "Login" => self
                        .login(connection, address, frames, text(0), text(1))
                        .map(|()| None),
                    "BeginShareUpload" => self
                        .begin_share_upload(connection)
                        .map(|token| Some(json!(token.to_string())))
                        .ok_or("unauthorized"),
                    "ReturnFileInfo" => match Uuid::parse_str(text(0)) {
                        Ok(id) => {
                            let exists = arguments.get(1).and_then(Value::as_bool).unwrap_or(false);
                            let length = arguments.get(2).and_then(Value::as_u64).unwrap_or(0);
                            self.file_info_returned(connection, id, exists, length);
                            Ok(None)
                        }
                        Err(_) => Err("the id is not a guid"),
                    },
                    "NotifyFileUploadFailed" => match Uuid::parse_str(text(0)) {
                        Ok(id) => {
                            self.upload_failed(connection, id, text(1));
                            Ok(None)
                        }
                        Err(_) => Err("the id is not a guid"),
                    },
                    _ => Err("unknown method"),
                };
                match invocation_id {
                    Some(id) => Handled::Reply(match outcome {
                        Ok(result) => signalr::completion(&id, result, None),
                        Err(error) => signalr::completion(&id, None, Some(error)),
                    }),
                    None => Handled::Nothing,
                }
            }
        }
    }
}

enum Handled {
    Nothing,
    Reply(String),
    End,
}

/// Serves one agent's WebSocket until it closes.
pub async fn serve_socket(hub: Arc<Hub>, mut socket: WebSocket, address: IpAddr) {
    let Ok(Some(Ok(Message::Text(first)))) =
        tokio::time::timeout(HANDSHAKE_TIMEOUT, socket.recv()).await
    else {
        return;
    };
    if !signalr::accepts_handshake(&first) {
        let _ = socket
            .send(Message::Text(
                signalr::handshake_error("only the json protocol, version 1, is supported").into(),
            ))
            .await;
        return;
    }
    if socket
        .send(Message::Text(signalr::handshake_response().into()))
        .await
        .is_err()
    {
        return;
    }
    let (frames, mut outgoing) = mpsc::unbounded_channel::<String>();
    let (connection, challenge) = hub.connect();
    tracing::info!(%address, "relay: an agent connected; sending the challenge");
    let sent = socket
        .send(Message::Text(
            signalr::invocation("Challenge", &[json!(challenge)], None).into(),
        ))
        .await;
    if sent.is_ok() {
        // Anything the client sent after the handshake in the same frame.
        let mut pending = first
            .split_once(signalr::SEPARATOR)
            .map(|(_, rest)| signalr::parse(rest))
            .unwrap_or_default();
        let mut ping = tokio::time::interval(Duration::from_secs(15));
        let mut heard = Instant::now();
        'session: loop {
            for frame in pending.drain(..) {
                match hub.handle(connection, address, &frames, frame) {
                    Handled::Nothing => {}
                    Handled::Reply(reply) => {
                        if socket.send(Message::Text(reply.into())).await.is_err() {
                            break 'session;
                        }
                    }
                    Handled::End => break 'session,
                }
            }
            tokio::select! {
                incoming = socket.recv() => match incoming {
                    Some(Ok(Message::Text(text))) => {
                        heard = Instant::now();
                        pending = signalr::parse(&text);
                    }
                    Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                    Some(Ok(_)) => heard = Instant::now(),
                },
                Some(frame) = outgoing.recv() => {
                    let closing = signalr::parse(&frame).contains(&Frame::Close(Some(
                        "replaced by a newer connection".to_owned(),
                    )));
                    if socket.send(Message::Text(frame.into())).await.is_err() || closing {
                        break;
                    }
                }
                _ = ping.tick() => {
                    if heard.elapsed() > SILENCE
                        || socket.send(Message::Text(signalr::ping().into())).await.is_err()
                    {
                        break;
                    }
                }
            }
        }
    }
    hub.disconnect(connection);
}
