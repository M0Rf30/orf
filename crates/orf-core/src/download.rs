// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use orf_api::{TransferState, TransferUpdate};
use soulseek_rs::{Client, DownloadOptions, DownloadStatus};
use tokio::sync::mpsc;

use crate::bridge::{DownloadKey, DownloadRoute, Shared};
use crate::engine::join_error;
use crate::error::{Error, Result};

/// What to download, and where to put it.
#[derive(Debug, Clone)]
pub struct DownloadRequest {
    pub user: String,
    /// The peer-side path, as a search or browse reports it.
    pub path: String,
    /// The file's size. `None` looks it up in the peer's share listing.
    pub size: Option<u64>,
    /// The directory the file lands in, under its own name. Created if missing.
    pub dir: PathBuf,
    /// Give up after this long, queue time included. `None` waits as long as the peer's queue
    /// does.
    pub timeout: Option<Duration>,
}

/// The part of a file that arrived before its transfer was paused, interrupted or lost: what a
/// new transfer of the same file continues from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Partial {
    pub path: PathBuf,
    /// How many bytes of the file it holds.
    pub bytes: u64,
}

/// A download in progress.
pub struct Download {
    id: u32,
    destination: PathBuf,
    updates: mpsc::UnboundedReceiver<TransferUpdate>,
    client: Arc<Client>,
    shared: Arc<Shared>,
    user: String,
    path: String,
    size: u64,
    /// The incomplete directory this download uses, if any.
    staging: Option<PathBuf>,
}

impl Download {
    #[must_use]
    pub fn id(&self) -> u32 {
        self.id
    }

    /// Where the file will be, once the download completes.
    #[must_use]
    pub fn destination(&self) -> &Path {
        &self.destination
    }

    /// The next state change; `None` after the final one. Nothing is dropped, unlike the
    /// engine's broadcast.
    pub async fn next_update(&mut self) -> Option<TransferUpdate> {
        self.updates.recv().await
    }

    /// The partial file of this download, if some of it has arrived.
    #[must_use]
    pub fn partial(&self) -> Option<Partial> {
        let dir = self
            .staging
            .as_deref()
            .or_else(|| self.destination.parent());
        dir.and_then(|dir| find_partial(dir, &self.path))
    }

    /// Stops the transfer and keeps what has arrived: the last update is
    /// [`TransferState::Paused`] with the bytes kept and the stream ends. Starting the same file
    /// again with [`Engine::download`](crate::Engine::download) continues from that offset.
    /// Returns whether the download was running.
    pub fn pause(&self) -> bool {
        let bytes = self.partial().map_or(0, |partial| partial.bytes);
        let key = (self.user.clone(), self.path.clone());
        if !self
            .shared
            .routes
            .pause_download(&self.shared.events, &key, bytes, self.size)
        {
            return false;
        }
        // The route is gone first, so nothing the library still says about the file is
        // reported; the transfer thread ends at its next read.
        let _ = self.client.remove_download(&self.user, &self.path);
        true
    }

    /// Stops the transfer and removes its partial file. Returns whether it was running.
    pub fn cancel(&self) -> bool {
        let cancelled = self.client.cancel_download(&self.user, &self.path);
        if let Some(staging) = &self.staging {
            // Empty now that the library removed the partial file; otherwise it stays.
            let _ = std::fs::remove_dir(staging);
        }
        cancelled
    }

    /// Waits for the end and returns where the file is.
    pub async fn wait(mut self) -> Result<PathBuf> {
        while let Some(update) = self.next_update().await {
            match update.state {
                TransferState::Completed { .. } => return Ok(self.destination),
                TransferState::Failed { reason } => {
                    return Err(Error::Transfer(
                        reason.unwrap_or_else(|| "the peer gave no reason".to_owned()),
                    ));
                }
                TransferState::Cancelled => return Err(Error::Cancelled),
                TransferState::TimedOut => {
                    return Err(Error::Timeout(format!(
                        "{} did not finish in time",
                        self.path
                    )));
                }
                TransferState::Queued
                | TransferState::Running { .. }
                | TransferState::Paused { .. }
                | TransferState::Unknown => {}
            }
        }
        Err(Error::Transfer(
            "the transfer ended without a result".to_owned(),
        ))
    }
}

/// Starts the transfer. Its updates arrive as library events (see the `bridge` module) on a
/// route registered here, before the library hears of the download.
pub(crate) async fn start(
    client: Arc<Client>,
    shared: Arc<Shared>,
    id: u32,
    request: DownloadRequest,
    size: u64,
    incomplete_dir: Option<&Path>,
) -> Result<Download> {
    // The path is the peer's to choose: a name that is not one file in a directory is refused
    // before anything is created.
    let name = checked_file_name(&request.path)?;
    tokio::fs::create_dir_all(&request.dir)
        .await
        .map_err(|source| Error::Io {
            context: format!("cannot create {}", request.dir.display()),
            source,
        })?;
    let destination = request.dir.join(name);
    let key: DownloadKey = (request.user.clone(), request.path.clone());
    // A transfer that was just paused may still be writing its last chunk.
    if let Some(wait) = shared.routes.settle_delay(&key) {
        tokio::time::sleep(wait).await;
    }
    // With an incomplete directory the library works there, in a folder of this download's own
    // so two files with one name cannot meet, and the finished file is moved to `destination`.
    let staging = incomplete_dir.map(|dir| dir.join(staging_name(&request.user, &request.path)));
    if let Some(staging) = &staging {
        tokio::fs::create_dir_all(staging)
            .await
            .map_err(|source| Error::Io {
                context: format!("cannot create {}", staging.display()),
                source,
            })?;
    }

    let (tx, updates) = mpsc::unbounded_channel();
    let mut route = DownloadRoute::new(id, destination.clone(), tx);
    if let Some(staging) = &staging {
        route = route.staged_at(staging.join(name));
    }
    if !shared.routes.add_download(key.clone(), route) {
        return Err(Error::Transfer(format!(
            "{} from {} is already being downloaded",
            request.path, request.user
        )));
    }
    // A download that was paused or interrupted, even by the process ending, continues from the
    // bytes of its partial file, which the library finds in the directory.
    let dir = staging.clone().unwrap_or_else(|| request.dir.clone());
    let offset = find_partial(&dir, &request.path)
        .map(|partial| partial.bytes)
        .filter(|bytes| *bytes < size);
    let started = {
        let client = client.clone();
        let (user, path) = (request.user.clone(), request.path.clone());
        tokio::task::spawn_blocking(move || {
            let options = DownloadOptions {
                start_offset: offset,
                ..DownloadOptions::to_dir(dir)
            };
            client.download_with_options(path, user, size, options)
        })
        .await
    };
    // The status receiver is not needed: the events carry the same.
    if let Err(error) = started
        .map_err(join_error)
        .and_then(|started| started.map(drop).map_err(Error::from))
    {
        shared.routes.forget_download(&key);
        return Err(error);
    }
    if let Some(timeout) = request.timeout {
        let timer = {
            let (shared, client, key) = (shared.clone(), client.clone(), key.clone());
            tokio::spawn(async move {
                tokio::time::sleep(timeout).await;
                if shared.routes.expire_download(&shared.events, &key) {
                    let _ =
                        tokio::task::spawn_blocking(move || client.remove_download(&key.0, &key.1))
                            .await;
                }
            })
        };
        shared.routes.set_download_timer(&key, timer.abort_handle());
    }

    Ok(Download {
        id,
        destination,
        updates,
        client,
        shared,
        user: request.user,
        path: request.path,
        size,
        staging,
    })
}

/// The directory the library keeps the bytes of the download of `request` in while they arrive.
pub(crate) fn work_dir(request: &DownloadRequest, incomplete_dir: Option<&Path>) -> PathBuf {
    incomplete_dir.map_or_else(
        || request.dir.clone(),
        |dir| dir.join(staging_name(&request.user, &request.path)),
    )
}

/// The partial file the library names `<file>.<8 hex digits>.part` in `dir`; the digits tell
/// files of one name and different sizes or owners apart.
pub(crate) fn find_partial(dir: &Path, remote_path: &str) -> Option<Partial> {
    let name = file_name(remote_path);
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(std::result::Result::ok)
        .filter_map(|entry| {
            let file = entry.file_name().into_string().ok()?;
            let middle = file
                .strip_prefix(name)?
                .strip_prefix('.')?
                .strip_suffix(".part")?;
            if middle.len() != 8 || !middle.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            let meta = entry.metadata().ok().filter(std::fs::Metadata::is_file)?;
            Some(Partial {
                path: entry.path(),
                bytes: meta.len(),
            })
        })
        .max_by_key(|partial| partial.bytes)
}

/// Deletes the partial file of a download that will not continue, and the folder it was in.
pub(crate) fn discard_partial(request: &DownloadRequest, incomplete_dir: Option<&Path>) {
    let dir = work_dir(request, incomplete_dir);
    while let Some(partial) = find_partial(&dir, &request.path) {
        if std::fs::remove_file(&partial.path).is_err() {
            break;
        }
    }
    if incomplete_dir.is_some() {
        let _ = std::fs::remove_dir(&dir);
    }
}

/// The folder in the incomplete directory a download works in: stable, so a download that
/// is started again finds its partial file, and different for every file of every user.
fn staging_name(user: &str, path: &str) -> String {
    // FNV-1a, because the name must not change between releases of the standard library.
    let hash = user
        .bytes()
        .chain(std::iter::once(0))
        .chain(path.bytes())
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        });
    let user: String = user
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{user}-{hash:016x}")
}

/// Moves a finished download out of the incomplete directory, replacing what is at `to`, and
/// removes the folder it was in.
pub(crate) fn move_into_place(from: &Path, to: &Path) -> std::io::Result<()> {
    if let Err(error) = std::fs::rename(from, to) {
        if error.kind() != std::io::ErrorKind::CrossesDevices {
            return Err(error);
        }
        // Another file system: copy beside the target first, so a half-copied file is never
        // taken for the finished one.
        let mut copy = to.as_os_str().to_owned();
        copy.push(".orf-moving");
        let copy = PathBuf::from(copy);
        std::fs::copy(from, &copy)
            .and_then(|_| std::fs::rename(&copy, to))
            .inspect_err(|_| {
                let _ = std::fs::remove_file(&copy);
            })?;
        std::fs::remove_file(from)?;
    }
    if let Some(folder) = from.parent() {
        let _ = std::fs::remove_dir(folder);
    }
    Ok(())
}

/// The part of a peer-side path the library names the file by.
fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// [`file_name`], refused when it cannot name a file inside a directory: empty (a path ending in
/// a separator), `.` or `..`, which would resolve to the directory itself or its parent, or a
/// name with a NUL.
fn checked_file_name(path: &str) -> Result<&str> {
    let name = file_name(path);
    if matches!(name, "" | "." | "..") || name.contains('\0') {
        return Err(Error::Transfer(format!(
            "'{path}' does not name a file, so it cannot be downloaded"
        )));
    }
    Ok(name)
}

/// What a library status means for a download that lands at `destination`.
pub(crate) fn state_of(status: DownloadStatus, destination: &Path) -> TransferState {
    match status {
        DownloadStatus::Queued => TransferState::Queued,
        DownloadStatus::InProgress {
            bytes_downloaded,
            total_bytes,
            speed_bytes_per_sec,
        } => TransferState::Running {
            bytes: bytes_downloaded,
            total: total_bytes,
            // A negative or NaN speed saturates to zero.
            speed: speed_bytes_per_sec as u64,
        },
        DownloadStatus::Paused {
            bytes_downloaded,
            total_bytes,
        } => TransferState::Paused {
            bytes: bytes_downloaded,
            total: total_bytes,
        },
        DownloadStatus::Completed => TransferState::Completed {
            file: destination.to_string_lossy().into_owned(),
        },
        DownloadStatus::Cancelled => TransferState::Cancelled,
        DownloadStatus::Failed(reason) => TransferState::Failed { reason },
        DownloadStatus::TimedOut => TransferState::TimedOut,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_negative_speed_saturates_to_zero_and_completion_names_the_file() {
        let running = DownloadStatus::InProgress {
            bytes_downloaded: 5,
            total_bytes: 10,
            speed_bytes_per_sec: -3.0,
        };
        assert_eq!(
            state_of(running, Path::new("/d/a.mp3")),
            TransferState::Running {
                bytes: 5,
                total: 10,
                speed: 0
            }
        );
        assert_eq!(
            state_of(DownloadStatus::Completed, Path::new("/d/a.mp3")),
            TransferState::Completed {
                file: "/d/a.mp3".into()
            }
        );
    }

    #[test]
    fn the_partial_file_is_the_one_the_library_names_for_the_file() {
        let dir = tempfile::tempdir().unwrap();
        for (name, bytes) in [
            ("a.mp3.0123abcd.part", 7),
            ("a.mp3.ffffffff.part", 3),
            ("other.mp3.0123abcd.part", 99),
            ("a.mp3", 50),
            ("a.mp3.xyz.part", 40),
        ] {
            std::fs::write(dir.path().join(name), vec![0; bytes]).unwrap();
        }
        let partial = find_partial(dir.path(), "@@x\\Album\\a.mp3").unwrap();
        assert_eq!(partial.bytes, 7);
        assert!(partial.path.ends_with("a.mp3.0123abcd.part"));
        assert!(find_partial(dir.path(), "b.mp3").is_none());
        assert!(find_partial(&dir.path().join("missing"), "a.mp3").is_none());
    }

    #[test]
    fn discarding_a_partial_removes_it_and_its_staging_folder_only() {
        let dir = tempfile::tempdir().unwrap();
        let request = DownloadRequest {
            user: "bob".into(),
            path: "m\\a.mp3".into(),
            size: Some(10),
            dir: dir.path().join("done"),
            timeout: None,
        };
        let incomplete = dir.path().join("incomplete");
        let staging = work_dir(&request, Some(&incomplete));
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(staging.join("a.mp3.0123abcd.part"), b"abc").unwrap();
        discard_partial(&request, Some(&incomplete));
        assert!(!staging.exists());
        assert!(incomplete.exists());

        // Without an incomplete directory the partial sits beside the finished files.
        std::fs::create_dir_all(&request.dir).unwrap();
        std::fs::write(request.dir.join("a.mp3.0123abcd.part"), b"abc").unwrap();
        std::fs::write(request.dir.join("keep.mp3"), b"abc").unwrap();
        discard_partial(&request, None);
        assert!(!request.dir.join("a.mp3.0123abcd.part").exists());
        assert!(request.dir.join("keep.mp3").exists());
    }

    #[test]
    fn a_download_keeps_one_staging_folder_and_no_two_share_one() {
        let first = staging_name("bob", "@@a\\Disc 1\\01.mp3");
        assert_eq!(first, staging_name("bob", "@@a\\Disc 1\\01.mp3"));
        assert_ne!(first, staging_name("bob", "@@a\\Disc 2\\01.mp3"));
        assert_ne!(first, staging_name("amy", "@@a\\Disc 1\\01.mp3"));
        assert!(first.starts_with("bob-"));
        assert!(!staging_name("../x/y", "p").contains('/'));
    }

    #[test]
    fn a_peer_path_that_names_no_file_is_refused() {
        for path in ["", "@@a\\Album\\", "x/..", "@@a\\.", "..", "a/b\\nul\0"] {
            assert!(checked_file_name(path).is_err(), "{path:?}");
        }
        assert_eq!(
            checked_file_name("@@a\\Album/01 - a..mp3").unwrap(),
            "01 - a..mp3"
        );
    }

    #[test]
    fn a_finished_file_replaces_the_one_in_place_and_its_staging_folder_goes() {
        let dir = tempfile::tempdir().unwrap();
        let staging = dir.path().join("incomplete").join("bob-1");
        std::fs::create_dir_all(&staging).unwrap();
        let from = staging.join("a.mp3");
        let to = dir.path().join("a.mp3");
        std::fs::write(&from, b"new").unwrap();
        std::fs::write(&to, b"old").unwrap();

        move_into_place(&from, &to).unwrap();

        assert_eq!(std::fs::read(&to).unwrap(), b"new");
        assert!(!staging.exists());
        assert!(dir.path().join("incomplete").exists());
    }

    #[test]
    fn the_file_name_is_what_follows_the_last_separator() {
        assert_eq!(
            file_name("@@abc\\Music\\Album\\01 - Song.flac"),
            "01 - Song.flac"
        );
        assert_eq!(file_name("dir/file.mp3"), "file.mp3");
        assert_eq!(file_name("bare.ogg"), "bare.ogg");
    }
}
