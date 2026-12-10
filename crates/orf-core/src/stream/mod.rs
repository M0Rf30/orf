// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Streaming: a Soulseek file plays while it downloads.
//!
//! A [`Stream`] downloads one peer file through the protocol library's download sink into a
//! sparse cache file and remembers which byte ranges have arrived. Readers (the HTTP gateway of
//! `orf-server`) ask for bytes at an offset and wait until they are there. See
//! `docs/usage/streaming.md` for what a player sees.
//!
//! - A read inside the downloaded ranges returns at once.
//! - A read past the frontier waits for it: the peer sends the file in order, and restarting at an
//!   offset would give up the upload slot. The transfer restarts at the offset only when the gap
//!   is large and the peer advertised a free slot.
//! - A transfer that stops (a restart, a peer that went away) leaves holes; the next read in a
//!   hole starts a transfer again, and a transfer that ends with holes behind it fills them.
//! - An MP4 whose `moov` follows its `mdat` is held back until the download completes.

pub mod http;
mod loopback;
mod mp4;
mod ranges;

use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use orf_api::v1::{StreamInfo, StreamState};
use serde::{Deserialize, Serialize};
use soulseek_rs::{DownloadOptions, DownloadSink, DownloadStatus};
use tokio::runtime::Handle;
use tokio::sync::watch;

use crate::engine::Engine;
use crate::error::Error;
pub use loopback::Gateway;
pub use mp4::moov_after_mdat;
pub use ranges::RangeSet;

/// How much of a file's start decides whether it is an MP4 with its index at the end.
const HEAD_LEN: u64 = 64 * 1024;
/// How long a transfer that is restarted at an offset is left alone before another restart.
const RESTART_COOLDOWN: Duration = Duration::from_secs(3);
/// Between a transfer ending and the one that fills the holes behind it, so the library has
/// settled the first.
const REFILL_DELAY: Duration = Duration::from_millis(300);
/// How long to wait before trying again a transfer that ended without a byte, and how often.
const RETRY_DELAY: Duration = Duration::from_secs(1);
const MAX_SILENT_RETRIES: u8 = 2;
/// How many bytes arrive between two saves of the record of what is in the cache.
const SAVE_EVERY: u64 = 4 * 1024 * 1024;
/// How many files queued ahead of playback a manager keeps; more are dropped, oldest first.
const MAX_PREFETCH: usize = 4;

/// Why a read could not be served.
#[derive(Debug, Clone, thiserror::Error)]
pub enum StreamError {
    #[error("the transfer failed: {0}")]
    Failed(String),
    #[error("the stream was cancelled")]
    Cancelled,
    #[error("cannot read the cache: {0}")]
    Io(String),
}

/// What to stream.
#[derive(Debug, Clone)]
pub struct StreamRequest {
    pub user: String,
    /// The peer-side path.
    pub path: String,
    /// The size; `None` browses the peer for it.
    pub size: Option<u64>,
    /// Whether the peer advertised a free upload slot.
    pub free_slot: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Phase {
    /// No byte of the current transfer has arrived.
    Queued,
    Running,
    Complete,
    Failed(String),
    Cancelled,
}

struct State {
    ranges: RangeSet,
    phase: Phase,
    /// Tells transfers apart: a sink of an older one is ignored.
    generation: u64,
    /// Whether a transfer is in flight (queued or running).
    active: bool,
    /// Where the transfer's next byte goes.
    cursor: u64,
    speed: u64,
    /// Whether the file is an MP4 that cannot play before it is complete; `None` until the
    /// first bytes are in.
    hold: Option<bool>,
    last_restart: Option<Instant>,
    /// Set when a transfer reached bytes that were already there and was stopped on purpose.
    stopping: bool,
    /// Whether the transfer in flight has delivered a byte.
    wrote: bool,
    /// Transfers in a row that ended without a byte; a restart can run into the end of the
    /// transfer it replaced, which the peer answers with a failure.
    silent: u8,
    reason: Option<String>,
    free_slot: bool,
    unsaved: u64,
    kept: Option<PathBuf>,
    last_used: SystemTime,
    prefetched: bool,
}

struct Shared {
    engine: Engine,
    handle: Handle,
    dir: PathBuf,
    cap: u64,
    restart_gap: u64,
    streams: Mutex<HashMap<String, Arc<Stream>>>,
}

/// One file being streamed. Cheap to share; see the module documentation.
pub struct Stream {
    id: String,
    key: String,
    user: String,
    path: String,
    size: u64,
    file: File,
    data: PathBuf,
    record: PathBuf,
    state: Mutex<State>,
    changed: watch::Sender<u64>,
    readers: AtomicUsize,
    shared: Arc<Shared>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(unix)]
fn write_all_at(file: &File, buf: &[u8], offset: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(file, buf, offset)
}

#[cfg(windows)]
fn write_all_at(file: &File, mut buf: &[u8], mut offset: u64) -> io::Result<()> {
    while !buf.is_empty() {
        let n = std::os::windows::fs::FileExt::seek_write(file, buf, offset)?;
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        buf = buf.get(n..).unwrap_or_default();
        offset += n as u64;
    }
    Ok(())
}

#[cfg(unix)]
fn read_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, buf, offset)
}

#[cfg(windows)]
fn read_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(file, buf, offset)
}

fn read_exact_at(file: &File, buf: &mut [u8], mut offset: u64) -> io::Result<()> {
    let mut done = 0;
    while done < buf.len() {
        let n = read_at(file, buf.get_mut(done..).unwrap_or_default(), offset)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        done += n;
        offset += n as u64;
    }
    Ok(())
}

/// The record next to a cache file: what it is and which bytes are in it.
#[derive(Serialize, Deserialize)]
struct Record {
    user: String,
    path: String,
    size: u64,
    ranges: RangeSet,
}

/// FNV-1a: the name of a cache file must not change between releases of the standard library.
fn cache_key(user: &str, path: &str, size: u64) -> String {
    let hash = user
        .bytes()
        .chain(std::iter::once(0))
        .chain(path.bytes())
        .chain(std::iter::once(0))
        .chain(size.to_le_bytes())
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        });
    format!("{hash:016x}")
}

fn random_id() -> String {
    let mut bytes = [0u8; 16];
    if getrandom::fill(&mut bytes).is_err() {
        // Without a source of randomness the id is still unique, just guessable.
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        bytes = nanos.to_le_bytes();
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

impl Stream {
    fn new(
        shared: Arc<Shared>,
        request: &StreamRequest,
        size: u64,
        prefetched: bool,
    ) -> Result<Arc<Self>, Error> {
        let io_error = |context: &str, source: io::Error| Error::Io {
            context: format!("{context} in the stream cache"),
            source,
        };
        std::fs::create_dir_all(&shared.dir)
            .map_err(|e| io_error("cannot create the folder", e))?;
        let key = cache_key(&request.user, &request.path, size);
        let data = shared.dir.join(format!("{key}.part"));
        let record = shared.dir.join(format!("{key}.json"));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&data)
            .map_err(|e| io_error("cannot open the file", e))?;
        let on_disk = file
            .metadata()
            .map_err(|e| io_error("cannot read the file", e))?
            .len();
        let mut ranges = std::fs::read(&record)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Record>(&bytes).ok())
            .filter(|r| r.user == request.user && r.path == request.path && r.size == size)
            .map(|r| r.ranges)
            .unwrap_or_default();
        if on_disk != size {
            // A cache file of another length does not hold what its record says.
            ranges = RangeSet::default();
            file.set_len(0)
                .and_then(|()| file.set_len(size))
                .map_err(|e| io_error("cannot size the file", e))?;
        }
        ranges.clamp(size);
        let complete = ranges.covers(0, size);
        let state = State {
            phase: if complete {
                Phase::Complete
            } else {
                Phase::Queued
            },
            ranges,
            generation: 0,
            active: false,
            cursor: 0,
            speed: 0,
            hold: None,
            last_restart: None,
            stopping: false,
            wrote: false,
            silent: 0,
            reason: None,
            free_slot: request.free_slot,
            unsaved: 0,
            kept: None,
            last_used: SystemTime::now(),
            prefetched,
        };
        let stream = Arc::new(Self {
            id: random_id(),
            key,
            user: request.user.clone(),
            path: request.path.clone(),
            size,
            file,
            data,
            record,
            state: Mutex::new(state),
            changed: watch::channel(0).0,
            readers: AtomicUsize::new(0),
            shared,
        });
        {
            let mut state = lock(&stream.state);
            stream.check_head(&mut state);
        }
        Ok(stream)
    }

    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    #[must_use]
    pub fn user(&self) -> &str {
        &self.user
    }

    /// The peer-side path.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    #[must_use]
    pub fn size(&self) -> u64 {
        self.size
    }

    /// The last segment of the path: the file's name.
    #[must_use]
    pub fn file_name(&self) -> &str {
        file_name(&self.path)
    }

    /// Whether the whole file is in the cache.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        lock(&self.state).phase == Phase::Complete
    }

    /// Whether an MP4 can only play once the download completes (its `moov` follows its `mdat`).
    #[must_use]
    pub fn needs_whole_file(&self) -> bool {
        let state = lock(&self.state);
        state.hold == Some(true) && state.phase != Phase::Complete
    }

    /// Waits until the file's first bytes are in (or the stream has ended), so that
    /// [`Stream::needs_whole_file`] is settled.
    pub async fn settle_head(self: &Arc<Self>) {
        self.demand(0);
        let mut changes = self.changed.subscribe();
        loop {
            {
                let state = lock(&self.state);
                if state.hold.is_some() || !matches!(state.phase, Phase::Queued | Phase::Running) {
                    return;
                }
            }
            if changes.changed().await.is_err() {
                return;
            }
        }
    }

    /// The cache file, once it is complete.
    #[must_use]
    pub fn complete_path(&self) -> Option<&Path> {
        self.is_complete().then_some(self.data.as_path())
    }

    /// Where `keep` put the file, if it did.
    #[must_use]
    pub fn kept(&self) -> Option<PathBuf> {
        lock(&self.state).kept.clone()
    }

    pub fn set_kept(&self, path: PathBuf) {
        lock(&self.state).kept = Some(path);
    }

    /// Tells the stream the peer advertised (or no longer has) a free upload slot.
    pub fn set_free_slot(&self, free: bool) {
        lock(&self.state).free_slot = free;
    }

    /// Marks a reader: while one exists, the cache keeps the file.
    #[must_use]
    pub fn reader(self: &Arc<Self>) -> ReaderGuard {
        self.readers.fetch_add(1, Ordering::AcqRel);
        self.touch();
        ReaderGuard(self.clone())
    }

    fn touch(&self) {
        lock(&self.state).last_used = SystemTime::now();
    }

    /// How the stream stands.
    #[must_use]
    pub fn info(&self) -> StreamInfo {
        let state = lock(&self.state);
        let (kind, error) = match &state.phase {
            Phase::Queued => (StreamState::Queued, None),
            Phase::Running => (StreamState::Running, None),
            Phase::Complete => (StreamState::Complete, None),
            Phase::Failed(reason) => (StreamState::Failed, Some(reason.clone())),
            Phase::Cancelled => (StreamState::Cancelled, None),
        };
        StreamInfo {
            id: self.id.clone(),
            user: self.user.clone(),
            path: self.path.clone(),
            size: self.size,
            state: kind,
            error,
            downloaded: state.ranges.total(),
            buffered: state.ranges.run_end(0).unwrap_or(0),
            ranges: state.ranges.spans().to_vec(),
            speed: if state.phase == Phase::Running {
                state.speed
            } else {
                0
            },
            progressive: state.hold != Some(true) || state.phase == Phase::Complete,
            url: format!("/stream/{}", self.id),
            kept: state
                .kept
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned()),
        }
    }

    fn notify(&self) {
        self.changed.send_modify(|version| *version += 1);
    }

    /// Settles whether the file is an MP4 held back, once its first bytes are in.
    fn check_head(&self, state: &mut State) {
        if state.hold.is_some() {
            return;
        }
        let need = HEAD_LEN.min(self.size);
        if state.ranges.run_end(0).unwrap_or(0) < need {
            return;
        }
        let mut head = vec![0u8; usize::try_from(need).unwrap_or(0)];
        if read_exact_at(&self.file, &mut head, 0).is_err() {
            return;
        }
        state.hold = Some(moov_after_mdat(&head).unwrap_or(false));
    }

    fn save(&self, state: &mut State) {
        state.unsaved = 0;
        let record = Record {
            user: self.user.clone(),
            path: self.path.clone(),
            size: self.size,
            ranges: state.ranges.clone(),
        };
        if let Ok(bytes) = serde_json::to_vec(&record) {
            let _ = std::fs::write(&self.record, bytes);
        }
    }

    /// Bytes of the cache this stream holds.
    fn cached(&self) -> u64 {
        lock(&self.state).ranges.total()
    }

    /// Starts a transfer at `from`. With `replace` the library first forgets the download of
    /// this file that is still in its list.
    fn start_transfer(self: &Arc<Self>, from: u64, replace: bool, delay: Duration) {
        let generation = {
            let mut state = lock(&self.state);
            state.generation += 1;
            state.active = true;
            state.stopping = false;
            state.wrote = false;
            state.cursor = from;
            state.speed = 0;
            state.reason = None;
            if state.phase != Phase::Complete {
                state.phase = Phase::Queued;
            }
            state.generation
        };
        let stream = self.clone();
        self.shared.handle.spawn_blocking(move || {
            if !delay.is_zero() {
                std::thread::sleep(delay);
            }
            if lock(&stream.state).generation != generation {
                return;
            }
            let client = match stream.shared.engine.client() {
                Ok(client) => client,
                Err(error) => return stream.transfer_failed(generation, error.to_string()),
            };
            if replace {
                let _ = client.cancel_download(&stream.user, &stream.path);
                let _ = client.remove_download(&stream.user, &stream.path);
            }
            let sink = Sink {
                stream: stream.clone(),
                generation,
                done: false,
            };
            let mut options = DownloadOptions::to_sink(Box::new(sink));
            options.start_offset = Some(from);
            match client.download_with_options(
                stream.path.clone(),
                stream.user.clone(),
                stream.size,
                options,
            ) {
                Ok((_, status)) => {
                    let watcher = stream.clone();
                    let _ = std::thread::Builder::new()
                        .name("orf-stream-status".to_owned())
                        .spawn(move || watcher.watch(generation, &status));
                }
                Err(error) => stream.transfer_failed(generation, error.to_string()),
            }
        });
    }

    /// Follows the library's status of one transfer: its speed, and why it failed.
    fn watch(&self, generation: u64, status: &std::sync::mpsc::Receiver<DownloadStatus>) {
        while let Ok(status) = status.recv() {
            let mut state = lock(&self.state);
            if state.generation != generation {
                return;
            }
            match status {
                DownloadStatus::InProgress {
                    speed_bytes_per_sec,
                    ..
                } => state.speed = speed_bytes_per_sec.max(0.0) as u64,
                DownloadStatus::Failed(reason) => state.reason = reason,
                DownloadStatus::TimedOut => state.reason = Some("timed out".to_owned()),
                _ => {}
            }
        }
    }

    fn transfer_failed(&self, generation: u64, reason: String) {
        let mut state = lock(&self.state);
        if state.generation != generation {
            return;
        }
        state.active = false;
        if state.phase != Phase::Complete && state.phase != Phase::Cancelled {
            state.phase = Phase::Failed(reason);
        }
        self.save(&mut state);
        drop(state);
        self.notify();
    }

    /// A transfer ended: the file is complete, or the transfer fills the holes behind it, or
    /// the stream failed.
    fn transfer_ended(self: &Arc<Self>, generation: u64, finished: bool) {
        let mut state = lock(&self.state);
        if state.generation != generation {
            return;
        }
        state.active = false;
        state.speed = 0;
        let size = self.size;
        let gap = state.ranges.first_gap(size);
        let more = state.phase != Phase::Cancelled && gap.is_some();
        if gap.is_none() && state.phase != Phase::Cancelled {
            state.phase = Phase::Complete;
        }
        if more && (finished || state.stopping) {
            self.save(&mut state);
            drop(state);
            if let Some(gap) = gap {
                self.start_transfer(gap, true, REFILL_DELAY);
            }
            return;
        }
        if more && !state.wrote && state.silent < MAX_SILENT_RETRIES {
            state.silent += 1;
            let from = state.cursor;
            drop(state);
            self.start_transfer(from, true, RETRY_DELAY);
            return;
        }
        if more {
            let reason = state
                .reason
                .take()
                .unwrap_or_else(|| "the transfer ended before the file was complete".to_owned());
            state.phase = Phase::Failed(reason);
        }
        self.save(&mut state);
        drop(state);
        self.notify();
        if gap.is_none() {
            self.shared.trim("");
        }
    }

    /// What a read at `offset` needs the transfer to do: nothing, a transfer where none runs, or
    /// a restart at the offset when the gap to the frontier is large and the peer has a free slot.
    fn demand(self: &Arc<Self>, offset: u64) {
        let start = {
            let mut state = lock(&self.state);
            state.last_used = SystemTime::now();
            if matches!(state.phase, Phase::Complete | Phase::Cancelled)
                || state.ranges.covers(offset, offset + 1)
            {
                return;
            }
            if state.hold == Some(true) {
                // Only whole-file transfers: a seek would restart a transfer for nothing.
                if state.active {
                    return;
                }
                state.ranges.first_gap(self.size).map(|gap| (gap, true))
            } else if !state.active {
                Some((offset, true))
            } else if offset >= state.cursor
                && offset - state.cursor >= self.shared.restart_gap
                && state.free_slot
                && state
                    .last_restart
                    .is_none_or(|at| at.elapsed() >= RESTART_COOLDOWN)
            {
                state.last_restart = Some(Instant::now());
                Some((offset, true))
            } else {
                None
            }
        };
        if let Some((from, replace)) = start {
            self.start_transfer(from, replace, Duration::ZERO);
        }
    }

    /// Waits until the byte at `offset` is in the cache; returns where the run of bytes that
    /// holds it ends.
    async fn wait_readable(self: &Arc<Self>, offset: u64) -> Result<u64, StreamError> {
        self.demand(offset);
        let mut changes = self.changed.subscribe();
        loop {
            {
                let mut state = lock(&self.state);
                if state.phase == Phase::Cancelled {
                    return Err(StreamError::Cancelled);
                }
                let held = state.hold == Some(true) && state.phase != Phase::Complete;
                if !held && let Some(end) = state.ranges.run_end(offset) {
                    return Ok(end);
                }
                if let Phase::Failed(reason) = &state.phase {
                    return Err(StreamError::Failed(reason.clone()));
                }
                state.last_used = SystemTime::now();
            }
            if changes.changed().await.is_err() {
                return Err(StreamError::Cancelled);
            }
            // A transfer that ended with holes behind the read starts the one that fills them
            // by itself; a read in a hole nobody is filling asks for one. A failed stream is
            // left to fail: only a new read starts it again, so a peer that is gone ends the
            // reads that wait for it instead of holding them for ever.
            if !matches!(lock(&self.state).phase, Phase::Failed(_)) {
                self.demand(offset);
            }
        }
    }

    /// Up to `max` bytes at `offset`, waiting for them to arrive. Empty at the end of the file.
    pub async fn read_at(
        self: &Arc<Self>,
        offset: u64,
        max: usize,
    ) -> Result<Vec<u8>, StreamError> {
        if offset >= self.size || max == 0 {
            return Ok(Vec::new());
        }
        let end = self.wait_readable(offset).await?;
        let len = usize::try_from(end - offset).map_or(max, |available| available.min(max));
        let stream = self.clone();
        tokio::task::spawn_blocking(move || {
            let mut buf = vec![0u8; len];
            read_exact_at(&stream.file, &mut buf, offset).map(|()| buf)
        })
        .await
        .map_err(|e| StreamError::Io(e.to_string()))?
        .map_err(|e| StreamError::Io(e.to_string()))
    }

    /// Stops the transfer and removes the cache files.
    fn cancel(self: &Arc<Self>) {
        {
            let mut state = lock(&self.state);
            if state.phase == Phase::Cancelled {
                return;
            }
            let was_active = state.active;
            state.phase = Phase::Cancelled;
            state.generation += 1;
            state.active = false;
            if was_active {
                let stream = self.clone();
                self.shared.handle.spawn_blocking(move || {
                    if let Ok(client) = stream.shared.engine.client() {
                        let _ = client.cancel_download(&stream.user, &stream.path);
                        let _ = client.remove_download(&stream.user, &stream.path);
                    }
                });
            }
        }
        self.notify();
        let _ = std::fs::remove_file(&self.data);
        let _ = std::fs::remove_file(&self.record);
    }

    fn write_from_peer(&self, generation: u64, offset: u64, buf: &[u8]) -> io::Result<()> {
        let end = offset
            .checked_add(buf.len() as u64)
            .filter(|end| *end <= self.size)
            .ok_or_else(|| io::Error::other("the peer sent more than the file's size"))?;
        {
            let mut state = lock(&self.state);
            if state.generation != generation {
                return Err(io::Error::other("the transfer was superseded"));
            }
            if state.ranges.covers(offset, end) {
                state.stopping = true;
                return Err(io::Error::other("the transfer reached bytes already held"));
            }
        }
        write_all_at(&self.file, buf, offset)?;
        let mut state = lock(&self.state);
        if state.generation != generation {
            return Err(io::Error::other("the transfer was superseded"));
        }
        state.ranges.insert(offset, end);
        state.wrote = true;
        state.silent = 0;
        state.cursor = end;
        state.unsaved += buf.len() as u64;
        if state.phase == Phase::Queued {
            state.phase = Phase::Running;
        }
        self.check_head(&mut state);
        if state.ranges.covers(0, self.size) {
            state.phase = Phase::Complete;
        }
        if state.unsaved >= SAVE_EVERY || state.phase == Phase::Complete {
            self.save(&mut state);
        }
        drop(state);
        self.notify();
        Ok(())
    }
}

/// While it lives, the cache does not evict the stream's file.
pub struct ReaderGuard(Arc<Stream>);

impl Drop for ReaderGuard {
    fn drop(&mut self) {
        self.0.readers.fetch_sub(1, Ordering::AcqRel);
        self.0.touch();
    }
}

/// The library's end of a stream: bytes go into the cache.
struct Sink {
    stream: Arc<Stream>,
    generation: u64,
    done: bool,
}

impl DownloadSink for Sink {
    fn write_at(&mut self, offset: u64, buf: &[u8]) -> io::Result<()> {
        self.stream.write_from_peer(self.generation, offset, buf)
    }

    fn finish(&mut self) -> io::Result<()> {
        self.done = true;
        self.stream.transfer_ended(self.generation, true);
        Ok(())
    }

    fn abort(&mut self) {
        if !self.done {
            self.done = true;
            self.stream.transfer_ended(self.generation, false);
        }
    }
}

/// Takes a stream out of the map and deletes its cache files. The caller holds the map's lock
/// throughout, so a new stream of the same file cannot open the files in between.
fn remove_from(streams: &mut HashMap<String, Arc<Stream>>, id: &str) -> bool {
    let Some(stream) = streams.remove(id) else {
        return false;
    };
    stream.cancel();
    true
}

/// Whether `name` is a cache data file this module wrote: sixteen hex digits and `.part`.
fn is_cache_file(name: &str) -> bool {
    name.strip_suffix(".part")
        .is_some_and(|key| key.len() == 16 && key.bytes().all(|b| b.is_ascii_hexdigit()))
}

impl Shared {
    fn remove(&self, id: &str) -> bool {
        remove_from(&mut lock(&self.streams), id)
    }

    /// Removes the least recently used cache files until the cache is under its cap: streams
    /// nobody reads and no transfer feeds, and files left by an earlier run. `keep` is spared.
    pub(crate) fn trim(&self, keep: &str) {
        let cap = self.cap;
        if cap == 0 {
            return;
        }
        // Held to the end: a stream opened meanwhile must not find its files taken as orphans.
        let mut map = lock(&self.streams);
        let streams: Vec<Arc<Stream>> = map.values().cloned().collect();
        let mut total: u64 = streams.iter().map(|s| s.cached()).sum();
        // What an earlier run left: (last write, bytes, the two files).
        let known: std::collections::HashSet<String> =
            streams.iter().map(|s| format!("{}.part", s.key)).collect();
        let mut orphans = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&self.dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !is_cache_file(&name) || known.contains(&name) {
                    continue;
                }
                let Ok(meta) = entry.metadata() else { continue };
                let record = entry.path().with_extension("json");
                let held = std::fs::read(&record)
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<Record>(&bytes).ok())
                    .map_or(meta.len(), |r| r.ranges.total());
                total += held;
                orphans.push((
                    meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                    held,
                    entry.path(),
                    record,
                ));
            }
        }
        if total <= cap {
            return;
        }
        enum Victim {
            Orphan(PathBuf, PathBuf),
            Stream(String),
        }
        let mut victims: Vec<(SystemTime, u64, Victim)> = orphans
            .into_iter()
            .map(|(at, bytes, data, record)| (at, bytes, Victim::Orphan(data, record)))
            .collect();
        for stream in &streams {
            let state = lock(&stream.state);
            if stream.id == keep || stream.readers.load(Ordering::Acquire) > 0 || state.active {
                continue;
            }
            victims.push((
                state.last_used,
                state.ranges.total(),
                Victim::Stream(stream.id.clone()),
            ));
        }
        victims.sort_by_key(|(at, ..)| *at);
        for (_, bytes, victim) in victims {
            if total <= cap {
                break;
            }
            match victim {
                Victim::Orphan(data, record) => {
                    let _ = std::fs::remove_file(data);
                    let _ = std::fs::remove_file(record);
                }
                Victim::Stream(id) => {
                    remove_from(&mut map, &id);
                }
            }
            total = total.saturating_sub(bytes);
        }
    }
}

/// The streams of one engine, and the cache they share. Clones are handles to the same one.
#[derive(Clone)]
pub struct StreamManager {
    shared: Arc<Shared>,
}

impl StreamManager {
    /// A manager for `engine`'s streams, caching under its settings.
    ///
    /// Must be called inside a tokio runtime: transfers are started on it.
    #[must_use]
    pub fn new(engine: Engine) -> Self {
        let settings = &engine.config().streaming;
        let shared = Shared {
            dir: engine.config().stream_cache_dir(),
            cap: settings.cache_mib.saturating_mul(1024 * 1024),
            restart_gap: settings.restart_gap_mib.saturating_mul(1024 * 1024),
            handle: Handle::current(),
            streams: Mutex::new(HashMap::new()),
            engine,
        };
        Self {
            shared: Arc::new(shared),
        }
    }

    /// The stream of the file, started if it is not running: a second request for the same
    /// file gets the same stream.
    pub async fn open(&self, request: StreamRequest) -> Result<Arc<Stream>, Error> {
        self.open_inner(request, false).await
    }

    /// Queues the file with its peer ahead of playback. The stream is the same as
    /// [`StreamManager::open`]'s; only the oldest of a few such files is dropped to make room.
    pub async fn prefetch(&self, request: StreamRequest) -> Result<Arc<Stream>, Error> {
        let stream = self.open_inner(request, true).await?;
        let mut ahead: Vec<Arc<Stream>> = lock(&self.shared.streams)
            .values()
            .filter(|s| {
                let state = lock(&s.state);
                state.prefetched
                    && state.phase != Phase::Complete
                    && s.readers.load(Ordering::Acquire) == 0
            })
            .cloned()
            .collect();
        if ahead.len() > MAX_PREFETCH {
            ahead.sort_by_key(|s| lock(&s.state).last_used);
            for old in ahead.iter().take(ahead.len() - MAX_PREFETCH) {
                if old.id != stream.id {
                    self.remove(&old.id);
                }
            }
        }
        Ok(stream)
    }

    async fn open_inner(
        &self,
        request: StreamRequest,
        prefetched: bool,
    ) -> Result<Arc<Stream>, Error> {
        let size = match request.size {
            Some(size) => size,
            None => {
                self.shared
                    .engine
                    .lookup_size(&request.user, &request.path)
                    .await?
            }
        };
        let key = cache_key(&request.user, &request.path, size);
        let (stream, created) = {
            // Lookup, construction and insertion under one lock: two requests for the same
            // file cannot each build a stream on the same cache file.
            let mut streams = lock(&self.shared.streams);
            if let Some(stream) = streams.values().find(|s| s.key == key) {
                if stream.user != request.user || stream.path != request.path {
                    return Err(Error::Transfer(
                        "the stream cache key of another file is the same".to_owned(),
                    ));
                }
                let mut state = lock(&stream.state);
                state.free_slot |= request.free_slot;
                state.last_used = SystemTime::now();
                if !prefetched {
                    state.prefetched = false;
                }
                drop(state);
                (stream.clone(), false)
            } else {
                // The engine must be logged in: a stream of a file that cannot be asked for is
                // no stream.
                self.shared.engine.client()?;
                let stream = Stream::new(self.shared.clone(), &request, size, prefetched)?;
                streams.insert(stream.id.clone(), stream.clone());
                (stream, true)
            }
        };
        if !created {
            return Ok(stream);
        }
        let from = {
            let state = lock(&stream.state);
            state.ranges.first_gap(size)
        };
        if let Some(from) = from {
            stream.start_transfer(from, false, Duration::ZERO);
        }
        self.shared.trim(&stream.id);
        Ok(stream)
    }

    #[must_use]
    pub fn get(&self, id: &str) -> Option<Arc<Stream>> {
        lock(&self.shared.streams).get(id).cloned()
    }

    /// Every stream, the most recently used first.
    #[must_use]
    pub fn list(&self) -> Vec<Arc<Stream>> {
        let mut all: Vec<_> = lock(&self.shared.streams).values().cloned().collect();
        all.sort_by_key(|s| std::cmp::Reverse(lock(&s.state).last_used));
        all
    }

    /// Stops a stream and deletes its cache. False when there is no such stream.
    pub fn cancel(&self, id: &str) -> bool {
        self.remove(id)
    }

    fn remove(&self, id: &str) -> bool {
        self.shared.remove(id)
    }

    /// Evicts what is over the cap.
    pub fn trim(&self) {
        self.shared.trim("");
    }
}
