// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Downloads and uploads the daemon tracks: a store row per file, a task per download that
//! follows the engine and keeps the row and the listeners up to date.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use orf_api::v1::ServerEvent;
use orf_api::{TransferState, TransferUpdate, UploadState, UploadUpdate};
use orf_core::DownloadRequest;
use orf_core::store::{Direction, NewTransfer, TransferRecord, TransferStates};
use serde_json::json;
use tokio::sync::Notify;

use crate::convert;
use crate::daemon::Daemon;
use crate::error::ApiError;
use crate::slskd::dto;
use crate::time;

/// How often progress of one transfer reaches the store and the listeners.
const PROGRESS_EVERY: Duration = Duration::from_millis(500);

#[derive(Default)]
pub struct Transfers {
    /// Downloads with a task running, and how to stop each.
    active: Mutex<HashMap<i64, Arc<Control>>>,
    /// The row an upload of (user, path) is tracked in while it is not over.
    uploads: Mutex<HashMap<(String, String), i64>>,
    /// Directories whose completion was reported, as `user\0batch\0dir`.
    reported: Mutex<HashSet<String>>,
    /// The batches made through the API, by id. They are not kept across a restart.
    batches: Mutex<HashMap<String, Batch>>,
}

/// How the task of a download is told to stop.
#[derive(Default)]
struct Control {
    cancel: Notify,
    pause: Notify,
}

/// Which finished transfers [`Daemon::clear_transfers`] removes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Clearing {
    /// Every transfer that is over, in whatever way.
    Completed,
    /// The ones that arrived whole.
    Succeeded,
    /// The ones that did not: failed, refused, timed out or cancelled.
    Failed,
}

impl Clearing {
    fn matches(self, state: TransferStates) -> bool {
        match self {
            Self::Completed => state.is_completed(),
            Self::Succeeded => state.is_succeeded(),
            Self::Failed => state.is_failed(),
        }
    }
}

/// A group of downloads that were asked for together.
#[derive(Debug, Clone)]
pub struct Batch {
    pub id: String,
    pub search_id: Option<String>,
    pub username: String,
    pub created_at_ms: i64,
    /// A folder below the download directory to put the files in, instead of one named after
    /// the remote folder.
    pub destination: Option<String>,
}

/// How many reported directories are remembered before the memory starts over.
const REPORTED_MAX: usize = 10_000;

/// The key a directory's completion is remembered under: `user\0batch\0dir`.
fn directory_key(record: &TransferRecord) -> String {
    format!(
        "{}\0{}\0{}",
        record.username,
        record.batch_id.as_deref().unwrap_or(""),
        remote_directory(&record.remote_path)
    )
}

fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The directory part of a remote path, with backslash separators.
#[must_use]
pub fn remote_directory(path: &str) -> &str {
    path.rsplit_once(['\\', '/']).map_or("", |(dir, _)| dir)
}

/// The last segment of a remote directory: where slskd puts the files.
#[must_use]
pub fn last_segment(dir: &str) -> &str {
    dir.rsplit(['\\', '/']).next().unwrap_or(dir)
}

/// Where a download lands: the download directory, then the last folder of the remote path.
pub(crate) fn local_directory(
    download_dir: &std::path::Path,
    remote_path: &str,
    destination: Option<&str>,
) -> PathBuf {
    if let Some(destination) = destination {
        return download_dir.join(destination);
    }
    let folder = last_segment(remote_directory(remote_path)).trim();
    if folder.is_empty() || folder == "." || folder == ".." {
        download_dir.to_path_buf()
    } else {
        download_dir.join(folder.replace([':', '*', '?', '"', '<', '>', '|'], "_"))
    }
}

/// Where the download of `record` is put: the folder its row says when it was placed already,
/// else the one the batch asks for, else one named after the remote folder.
fn directory_of(
    download_dir: &Path,
    record: &TransferRecord,
    destination: Option<&str>,
) -> PathBuf {
    record
        .local_path
        .as_deref()
        .and_then(|file| Path::new(file).parent())
        .filter(|dir| !dir.as_os_str().is_empty())
        .map_or_else(
            || local_directory(download_dir, &record.remote_path, destination),
            Path::to_path_buf,
        )
}

/// How a failure reads as a state: the peer refusing is `Rejected`.
fn failure_states(reason: Option<&str>) -> TransferStates {
    let rejected = reason.is_some_and(|reason| {
        let lower = reason.to_ascii_lowercase();
        ["rejected", "banned", "denied", "forbidden", "not shared"]
            .iter()
            .any(|word| lower.contains(word))
    });
    if rejected {
        TransferStates::COMPLETED | TransferStates::REJECTED
    } else {
        TransferStates::COMPLETED | TransferStates::ERRORED
    }
}

/// A transfer file the caller asked for.
#[derive(Debug, Clone)]
pub struct FileRequest {
    pub path: String,
    pub size: Option<u64>,
}

/// The outcome of enqueuing several files.
#[derive(Debug, Default)]
pub struct Enqueued {
    pub enqueued: Vec<TransferRecord>,
    /// The path and why it was not enqueued.
    pub failed: Vec<(String, String)>,
}

impl Daemon {
    /// Adds downloads from `user` and starts them.
    pub async fn enqueue_downloads(
        self: &Arc<Self>,
        user: &str,
        files: Vec<FileRequest>,
        batch_id: Option<String>,
    ) -> Result<Enqueued, ApiError> {
        let existing = self
            .db(|store| store.transfers(Direction::Download, None))
            .await?;
        let destination = self.destination_of(batch_id.as_deref());
        let mut out = Enqueued::default();
        let mut seen = HashSet::new();
        for file in files {
            let path = file.path.trim().to_owned();
            if path.is_empty() {
                out.failed
                    .push((file.path, "the file name must not be blank".to_owned()));
                continue;
            }
            if !seen.insert(path.clone()) {
                out.failed
                    .push((path, "the file is listed more than once".to_owned()));
                continue;
            }
            let previous = existing
                .iter()
                .find(|row| row.username == user && row.remote_path == path);
            if let Some(previous) = previous {
                if !previous.state.is_completed() {
                    out.failed.push((
                        path,
                        "the file is already queued or being downloaded".to_owned(),
                    ));
                    continue;
                }
                let old = previous.id;
                self.db(move |store| store.remove_transfer(old)).await?;
            }
            let mut new =
                NewTransfer::new(Direction::Download, user, &path, file.size.unwrap_or(0));
            new.state = TransferStates::QUEUED | TransferStates::LOCALLY;
            new.batch_id.clone_from(&batch_id);
            // Where it goes outlives the batch, which a restart forgets: the row is how a
            // resumed download finds its folder again.
            let dir = local_directory(&self.config().download_dir, &path, destination.as_deref());
            new.local_path = Some(dir.join(last_segment(&path)).to_string_lossy().into_owned());
            let id = self.db(move |store| store.insert_transfer(&new)).await?;
            let Some(record) = self.db(move |store| store.transfer(id)).await? else {
                continue;
            };
            self.publish(ServerEvent::Transfer {
                transfer: convert::transfer_info(&record),
            });
            self.spawn_download(record.clone(), false);
            out.enqueued.push(record);
        }
        Ok(out)
    }

    /// What the engine is asked for to download `record`.
    fn request_of(&self, record: &TransferRecord) -> DownloadRequest {
        DownloadRequest {
            user: record.username.clone(),
            path: record.remote_path.clone(),
            size: (record.size > 0).then_some(record.size),
            dir: self.target_directory(record),
            timeout: None,
        }
    }

    /// The folder a batch puts its files in, instead of one named after the remote folder.
    fn destination_of(&self, batch_id: Option<&str>) -> Option<String> {
        let batches = locked(&self.transfers.batches);
        batch_id
            .and_then(|id| batches.get(id))
            .and_then(|batch| batch.destination.clone())
    }

    /// Where the download of `record` is put.
    fn target_directory(&self, record: &TransferRecord) -> PathBuf {
        let destination = self.destination_of(record.batch_id.as_deref());
        directory_of(&self.config().download_dir, record, destination.as_deref())
    }

    /// Records a batch, so its destination is used and it can be asked for.
    pub fn add_batch(&self, batch: Batch) -> bool {
        let mut batches = locked(&self.transfers.batches);
        if batches.contains_key(&batch.id) {
            return false;
        }
        batches.insert(batch.id.clone(), batch);
        true
    }

    #[must_use]
    pub fn batch(&self, id: &str) -> Option<Batch> {
        locked(&self.transfers.batches).get(id).cloned()
    }

    /// Starts the downloads that were not over when the last run ended, from the partial files
    /// they left, and fails the uploads of that run: nobody is waiting for them any more.
    /// Downloads the user paused stay paused.
    pub async fn resume_downloads(self: &Arc<Self>) {
        let at = time::now_secs();
        let stale = self
            .db(move |store| {
                let rows = store.transfers(Direction::Upload, None)?;
                for row in rows.iter().filter(|row| !row.state.is_completed()) {
                    store.set_transfer_state(
                        row.id,
                        TransferStates::COMPLETED | TransferStates::ERRORED,
                        Some("the daemon stopped"),
                        at,
                    )?;
                }
                Ok(())
            })
            .await;
        if let Err(error) = stale {
            tracing::warn!(%error, "stale uploads were not closed");
        }
        let pending = self
            .db(|store| store.transfers(Direction::Download, None))
            .await
            .unwrap_or_default();
        for mut record in pending
            .into_iter()
            .filter(|row| !row.state.is_completed() && !row.state.is_paused())
        {
            // Whatever it was doing, it is waiting now.
            record.state = TransferStates::QUEUED | TransferStates::LOCALLY;
            let (id, state) = (record.id, record.state);
            let _ = self
                .db(move |store| store.set_transfer_state(id, state, None, time::now_secs()))
                .await;
            self.spawn_download(record, true);
        }
    }

    /// Runs a download in the background. With `after_login` it first waits for the session: the
    /// daemon starts the downloads of the last run before it has logged in.
    fn spawn_download(self: &Arc<Self>, record: TransferRecord, after_login: bool) {
        let control = Arc::new(Control::default());
        locked(&self.transfers.active).insert(record.id, control.clone());
        // A download that starts again makes its folder's completion news again.
        locked(&self.transfers.reported).remove(&directory_key(&record));
        let daemon = self.clone();
        tokio::spawn(async move {
            let id = record.id;
            if after_login && !daemon.wait_for_login(id, &control).await {
                daemon.release(id, &control);
                return;
            }
            daemon.run_download(record, &control).await;
            daemon.release(id, &control);
        });
    }

    /// Forgets the handle of a finished download task, unless a retry has already put its own
    /// under the same id.
    fn release(&self, id: i64, control: &Arc<Control>) {
        let mut active = locked(&self.transfers.active);
        if active
            .get(&id)
            .is_some_and(|current| Arc::ptr_eq(current, control))
        {
            active.remove(&id);
        }
    }

    /// Waits until the session is up. False when the download was cancelled or paused meanwhile
    /// (and its row says so).
    async fn wait_for_login(&self, id: i64, control: &Control) -> bool {
        while !self.engine.is_connected() {
            tokio::select! {
                biased;
                () = control.cancel.notified() => {
                    self.settle(id, TransferStates::COMPLETED | TransferStates::CANCELLED, None).await;
                    return false;
                }
                () = control.pause.notified() => {
                    let paused = TransferStates::from_api(&TransferState::Paused { bytes: 0, total: 0 });
                    let _ = self
                        .db(move |store| store.set_transfer_state(id, paused, None, time::now_secs()))
                        .await;
                    self.publish_transfer(id).await;
                    return false;
                }
                () = tokio::time::sleep(Duration::from_millis(250)) => {}
            }
        }
        true
    }

    async fn run_download(self: &Arc<Self>, record: TransferRecord, control: &Control) {
        let id = record.id;
        let request = self.request_of(&record);
        let mut download = match self.engine.download(request).await {
            Ok(download) => download,
            Err(error) => {
                let reason = error.to_string();
                self.settle(id, failure_states(Some(&reason)), Some(reason))
                    .await;
                return;
            }
        };
        let destination = download.destination().to_string_lossy().into_owned();
        let local = destination.clone();
        let _ = self
            .db(move |store| store.set_transfer_local_path(id, &local))
            .await;
        let mut last_write = Instant::now() - PROGRESS_EVERY;
        loop {
            tokio::select! {
                biased;
                () = control.cancel.notified() => {
                    download.cancel();
                    self.settle(id, TransferStates::COMPLETED | TransferStates::CANCELLED, None).await;
                    return;
                }
                // The pause is answered with a `Paused` update, which ends the loop below.
                () = control.pause.notified() => {
                    download.pause();
                }
                update = download.next_update() => {
                    let Some(update) = update else {
                        self.settle(
                            id,
                            TransferStates::COMPLETED | TransferStates::ERRORED,
                            Some("the transfer ended without a result".to_owned()),
                        ).await;
                        return;
                    };
                    if self.apply_download_update(id, &update, &mut last_write).await {
                        return;
                    }
                }
            }
        }
    }

    /// Records an update of a download; true when it was the last.
    async fn apply_download_update(
        &self,
        id: i64,
        update: &TransferUpdate,
        last_write: &mut Instant,
    ) -> bool {
        match &update.state {
            TransferState::Running {
                bytes,
                total,
                speed,
            } => {
                if last_write.elapsed() >= PROGRESS_EVERY {
                    *last_write = Instant::now();
                    let (bytes, speed) = (*bytes, *speed);
                    let total = *total;
                    let _ = self
                        .db(move |store| {
                            store.set_transfer_state(
                                id,
                                TransferStates::IN_PROGRESS,
                                None,
                                time::now_secs(),
                            )?;
                            if total > 0 {
                                store.set_transfer_size(id, total)?;
                            }
                            store.set_transfer_progress(id, bytes, speed, None)
                        })
                        .await;
                    self.publish_transfer(id).await;
                }
                false
            }
            TransferState::Queued => {
                let _ = self
                    .db(move |store| {
                        store.set_transfer_state(
                            id,
                            TransferStates::QUEUED | TransferStates::REMOTELY,
                            None,
                            time::now_secs(),
                        )
                    })
                    .await;
                self.publish_transfer(id).await;
                false
            }
            TransferState::Paused { bytes, .. } => {
                let bytes = *bytes;
                let _ = self
                    .db(move |store| {
                        store.set_transfer_progress(id, bytes, 0, None)?;
                        store.set_transfer_state(
                            id,
                            TransferStates::from_api(&TransferState::Paused { bytes, total: 0 }),
                            None,
                            time::now_secs(),
                        )
                    })
                    .await;
                self.publish_transfer(id).await;
                true
            }
            TransferState::Completed { file } => {
                let file = file.clone();
                let _ = self
                    .db(move |store| {
                        store.set_transfer_local_path(id, &file)?;
                        if let Some(row) = store.transfer(id)? {
                            let bytes = row.size.max(row.bytes_transferred);
                            store.set_transfer_progress(id, bytes, row.average_speed, None)?;
                        }
                        Ok(())
                    })
                    .await;
                self.settle(
                    id,
                    TransferStates::COMPLETED | TransferStates::SUCCEEDED,
                    None,
                )
                .await;
                true
            }
            TransferState::Failed { reason } => {
                let reason = reason
                    .clone()
                    .unwrap_or_else(|| "the peer gave no reason".to_owned());
                self.settle(id, failure_states(Some(&reason)), Some(reason))
                    .await;
                true
            }
            TransferState::Cancelled => {
                self.settle(
                    id,
                    TransferStates::COMPLETED | TransferStates::CANCELLED,
                    None,
                )
                .await;
                true
            }
            TransferState::TimedOut => {
                self.settle(
                    id,
                    TransferStates::COMPLETED | TransferStates::TIMED_OUT,
                    Some("timed out".to_owned()),
                )
                .await;
                true
            }
            TransferState::Unknown => false,
        }
    }

    async fn publish_transfer(&self, id: i64) {
        if let Ok(Some(record)) = self.db(move |store| store.transfer(id)).await {
            self.publish(ServerEvent::Transfer {
                transfer: convert::transfer_info(&record),
            });
        }
    }

    /// Moves a transfer to a final state, and reports what that means.
    pub(crate) async fn settle(&self, id: i64, states: TransferStates, exception: Option<String>) {
        let at = time::now_secs();
        let _ = self
            .db(move |store| store.set_transfer_state(id, states, exception.as_deref(), at))
            .await;
        let Ok(Some(record)) = self.db(move |store| store.transfer(id)).await else {
            return;
        };
        self.publish(ServerEvent::Transfer {
            transfer: convert::transfer_info(&record),
        });
        if record.state.is_succeeded() {
            self.report_complete(&record).await;
        }
    }

    /// Raises the events a finished transfer is owed.
    async fn report_complete(&self, record: &TransferRecord) {
        let local = record.local_path.clone().unwrap_or_default();
        let kind = match record.direction {
            Direction::Download => "DownloadFileComplete",
            Direction::Upload => "UploadFileComplete",
        };
        self.bus
            .raise(
                kind,
                json!({
                    "localFilename": local,
                    "remoteFilename": record.remote_path,
                    "transfer": dto::transfer(record),
                }),
            )
            .await;
        if record.direction == Direction::Download {
            self.report_directory(record).await;
        }
    }

    /// Raises `DownloadDirectoryComplete` once every file of a directory is in.
    async fn report_directory(&self, record: &TransferRecord) {
        let remote_dir = remote_directory(&record.remote_path).to_owned();
        let user = record.username.clone();
        let batch = record.batch_id.clone();
        let rows = self
            .db(|store| store.transfers(Direction::Download, None))
            .await
            .unwrap_or_default();
        let siblings: Vec<&TransferRecord> = rows
            .iter()
            .filter(|row| {
                row.username == user
                    && remote_directory(&row.remote_path) == remote_dir
                    && row.batch_id == batch
            })
            .collect();
        if siblings.is_empty() || !siblings.iter().all(|row| row.state.is_succeeded()) {
            return;
        }
        let key = directory_key(record);
        {
            let mut reported = locked(&self.transfers.reported);
            if reported.len() >= REPORTED_MAX {
                reported.clear();
            }
            if !reported.insert(key) {
                return;
            }
        }
        let local = self.target_directory(record);
        self.bus
            .raise(
                "DownloadDirectoryComplete",
                json!({
                    "localDirectoryName": local.to_string_lossy(),
                    "remoteDirectoryName": remote_dir,
                    "username": user,
                }),
            )
            .await;
    }

    /// Cancels a transfer: stops its task, withdraws an upload, or marks a transfer that has
    /// none as cancelled, which also deletes the partial file of a paused download. Returns
    /// false when there is no such transfer.
    pub async fn cancel_transfer(&self, id: i64) -> Result<bool, ApiError> {
        let Some(record) = self.db(move |store| store.transfer(id)).await? else {
            return Ok(false);
        };
        if record.state.is_completed() {
            return Ok(true);
        }
        let handle = locked(&self.transfers.active).get(&id).cloned();
        if let Some(handle) = handle {
            handle.cancel.notify_one();
            return Ok(true);
        }
        match record.direction {
            Direction::Download => {
                if record.state.is_paused() {
                    self.engine.discard_partial(&self.request_of(&record));
                }
            }
            Direction::Upload => {
                // The engine reports the withdrawal, which settles the row.
                if self
                    .engine
                    .cancel_upload(&record.username, &record.remote_path)
                    .unwrap_or(false)
                {
                    return Ok(true);
                }
                locked(&self.transfers.uploads)
                    .remove(&(record.username.clone(), record.remote_path.clone()));
            }
        }
        self.settle(
            id,
            TransferStates::COMPLETED | TransferStates::CANCELLED,
            None,
        )
        .await;
        Ok(true)
    }

    /// Cancels a transfer if it is running and deletes its row.
    pub async fn remove_transfer(&self, id: i64) -> Result<bool, ApiError> {
        if !self.cancel_transfer(id).await? {
            return Ok(false);
        }
        self.db(move |store| store.remove_transfer(id)).await?;
        self.publish(ServerEvent::TransferRemoved { id });
        Ok(true)
    }

    /// Stops a download and keeps what arrived, so that [`Self::resume_transfer`] continues
    /// from it. Returns false when there is no such transfer.
    pub async fn pause_transfer(&self, id: i64) -> Result<Option<TransferRecord>, ApiError> {
        let Some(record) = self.db(move |store| store.transfer(id)).await? else {
            return Ok(None);
        };
        if record.direction != Direction::Download {
            return Err(ApiError::bad_request(
                "only downloads can be paused; pause the upload queue instead",
            ));
        }
        if record.state.is_completed() {
            return Err(ApiError::conflict("the transfer is over"));
        }
        if record.state.is_paused() {
            return Ok(Some(record));
        }
        let handle = locked(&self.transfers.active).get(&id).cloned();
        if let Some(handle) = handle {
            // The task writes the paused row; it is a moment away.
            handle.pause.notify_one();
            let mut waited = Duration::ZERO;
            while waited < Duration::from_secs(3) {
                tokio::time::sleep(Duration::from_millis(25)).await;
                waited += Duration::from_millis(25);
                if locked(&self.transfers.active).get(&id).is_none() {
                    break;
                }
            }
        } else {
            self.db(move |store| {
                store.set_transfer_state(
                    id,
                    TransferStates::from_api(&TransferState::Paused { bytes: 0, total: 0 }),
                    None,
                    time::now_secs(),
                )
            })
            .await?;
            self.publish_transfer(id).await;
        }
        self.db(move |store| store.transfer(id)).await
    }

    /// Continues a paused download from its partial file.
    pub async fn resume_transfer(
        self: &Arc<Self>,
        id: i64,
    ) -> Result<Option<TransferRecord>, ApiError> {
        let Some(record) = self.db(move |store| store.transfer(id)).await? else {
            return Ok(None);
        };
        if !record.state.is_paused() {
            return Err(ApiError::conflict("only a paused download can be resumed"));
        }
        self.db(move |store| {
            store.set_transfer_state(
                id,
                TransferStates::QUEUED | TransferStates::LOCALLY,
                None,
                time::now_secs(),
            )
        })
        .await?;
        let Some(record) = self.db(move |store| store.transfer(id)).await? else {
            return Ok(None);
        };
        self.publish(ServerEvent::Transfer {
            transfer: convert::transfer_info(&record),
        });
        self.spawn_download(record.clone(), false);
        Ok(Some(record))
    }

    /// Starts a finished, unsuccessful download over; what its partial file kept is not
    /// downloaded again.
    pub async fn retry_transfer(
        self: &Arc<Self>,
        id: i64,
    ) -> Result<Option<TransferRecord>, ApiError> {
        let Some(record) = self.db(move |store| store.transfer(id)).await? else {
            return Ok(None);
        };
        if record.direction != Direction::Download {
            return Err(ApiError::bad_request("only downloads can be retried"));
        }
        if !record.state.is_failed() {
            return Err(ApiError::conflict(
                "only a download that failed or was cancelled can be retried",
            ));
        }
        self.db(move |store| {
            store.set_transfer_progress(id, 0, 0, None)?;
            store.set_transfer_state(
                id,
                TransferStates::QUEUED | TransferStates::LOCALLY,
                None,
                time::now_secs(),
            )
        })
        .await?;
        let Some(record) = self.db(move |store| store.transfer(id)).await? else {
            return Ok(None);
        };
        self.publish(ServerEvent::Transfer {
            transfer: convert::transfer_info(&record),
        });
        self.spawn_download(record.clone(), false);
        Ok(Some(record))
    }

    /// Removes the finished transfers of a direction that `which` names. Returns how many.
    pub async fn clear_transfers(
        &self,
        direction: Direction,
        which: Clearing,
    ) -> Result<usize, ApiError> {
        let removed = self
            .db(move |store| {
                let mut removed = Vec::new();
                for row in store.transfers(direction, None)? {
                    if which.matches(row.state) {
                        store.remove_transfer(row.id)?;
                        removed.push(row.id);
                    }
                }
                Ok(removed)
            })
            .await?;
        for id in &removed {
            self.publish(ServerEvent::TransferRemoved { id: *id });
        }
        Ok(removed.len())
    }

    /// Holds the upload queue or lets it run again; see
    /// [`orf_core::Engine::set_uploads_paused`].
    pub fn set_uploads_paused(&self, paused: bool) {
        self.engine.set_uploads_paused(paused);
        self.publish(ServerEvent::UploadsPaused { paused });
    }

    #[must_use]
    pub fn uploads_paused(&self) -> bool {
        self.engine.uploads_paused()
    }

    /// Follows an upload the engine reports, keeping a row for it.
    pub async fn track_upload(&self, update: UploadUpdate) {
        let key = (update.user.clone(), update.path.clone());
        let known = locked(&self.transfers.uploads).get(&key).copied();
        let (states, exception) = match &update.state {
            UploadState::Queued { .. } => (TransferStates::QUEUED | TransferStates::LOCALLY, None),
            UploadState::Running { .. } => (TransferStates::IN_PROGRESS, None),
            UploadState::Completed => (TransferStates::COMPLETED | TransferStates::SUCCEEDED, None),
            UploadState::Cancelled => (TransferStates::COMPLETED | TransferStates::CANCELLED, None),
            UploadState::Failed { reason } => (failure_states(Some(reason)), Some(reason.clone())),
        };
        let id = match known {
            Some(id) => id,
            None => {
                let mut new =
                    NewTransfer::new(Direction::Upload, &update.user, &update.path, update.size);
                new.state = states;
                match self.db(move |store| store.insert_transfer(&new)).await {
                    Ok(id) => {
                        locked(&self.transfers.uploads).insert(key.clone(), id);
                        id
                    }
                    Err(error) => {
                        tracing::warn!(%error, "an upload could not be recorded");
                        return;
                    }
                }
            }
        };
        let (bytes, speed, place) = match &update.state {
            UploadState::Running { bytes, speed, .. } => (*bytes, *speed, None),
            UploadState::Queued { place } => (0, 0, Some(*place)),
            UploadState::Completed => (update.size, 0, None),
            _ => (0, 0, None),
        };
        let at = time::now_secs();
        let _ = self
            .db(move |store| {
                store.set_transfer_state(id, states, exception.as_deref(), at)?;
                store.set_transfer_progress(id, bytes, speed, place)
            })
            .await;
        if states.is_completed() {
            locked(&self.transfers.uploads).remove(&key);
        }
        let Ok(Some(record)) = self.db(move |store| store.transfer(id)).await else {
            return;
        };
        self.publish(ServerEvent::Transfer {
            transfer: convert::transfer_info(&record),
        });
        if record.state.is_succeeded() {
            self.report_complete(&record).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use orf_core::store::FileAttributes;

    fn record(remote_path: &str, local_path: Option<&str>) -> TransferRecord {
        TransferRecord {
            id: 1,
            direction: Direction::Download,
            username: "bob".to_owned(),
            remote_path: remote_path.to_owned(),
            local_path: local_path.map(str::to_owned),
            size: 0,
            start_offset: 0,
            bytes_transferred: 0,
            state: TransferStates::QUEUED | TransferStates::LOCALLY,
            queue_position: None,
            average_speed: 0,
            exception: None,
            batch_id: None,
            attributes: FileAttributes::default(),
            requested_at: 0,
            enqueued_at: None,
            started_at: None,
            ended_at: None,
        }
    }

    #[test]
    fn a_placed_download_is_resumed_in_its_own_folder_when_its_batch_is_forgotten() {
        let downloads = Path::new("/srv/downloads");
        let placed = record("Music\\Album\\01.flac", Some("/tmp/staging/job/1/01.flac"));
        // A restart forgets the batch that chose the folder; the row still says where it is.
        assert_eq!(
            directory_of(downloads, &placed, None),
            Path::new("/tmp/staging/job/1")
        );
        // A row that was never placed follows its batch, or the folder of the remote one.
        let unplaced = record("Music\\Album\\01.flac", None);
        assert_eq!(
            directory_of(downloads, &unplaced, Some("mine")),
            Path::new("/srv/downloads/mine")
        );
        assert_eq!(
            directory_of(downloads, &unplaced, None),
            Path::new("/srv/downloads/Album")
        );
    }

    #[test]
    fn a_destination_is_below_the_download_directory_unless_it_is_absolute() {
        let downloads = Path::new("/srv/downloads");
        assert_eq!(
            local_directory(downloads, "Music\\Album\\01.flac", Some("mine")),
            Path::new("/srv/downloads/mine")
        );
        assert_eq!(
            local_directory(downloads, "Music\\Album\\01.flac", Some("/tmp/staging/job")),
            Path::new("/tmp/staging/job")
        );
        assert_eq!(
            local_directory(downloads, "Music\\Album\\01.flac", None),
            Path::new("/srv/downloads/Album")
        );
    }
}
