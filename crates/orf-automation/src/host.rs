// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! What automation needs from the process that runs the engine.

use std::path::Path;
use std::time::Duration;

use orf_api::SearchResponse;
use orf_api::v1::CandidateFile;
use orf_core::store::{CandidateRecord, JobRecord, WantRecord};

/// The engine side of automation: the daemon implements it over its searches and transfers,
/// the desktop app over its local engine.
///
/// Downloads are the host's own transfers (they show in its transfer list and resume with
/// it); automation follows them through their rows in the shared [`Store`](orf_core::Store).
pub trait Host: Send + Sync + 'static {
    /// Runs one search and returns every response once `timeout` has passed. The host shows it
    /// like any other search, or not at all.
    fn search(
        &self,
        query: &str,
        timeout: Duration,
    ) -> impl Future<Output = Result<Vec<SearchResponse>, String>> + Send;

    /// Queues the download of `files` from `user` into `dir` (every file directly in it, under
    /// its own file name) and returns the ids of the transfer rows it created, in the order of
    /// `files`.
    fn download(
        &self,
        user: &str,
        files: &[CandidateFile],
        dir: &Path,
    ) -> impl Future<Output = Result<Vec<i64>, String>> + Send;

    /// Starts the failed transfer `transfer_id` again, from the partial file it left (what
    /// arrived is not downloaded again), into the same folder, and returns the id of the row
    /// that now follows it: the same row for a host that restarts it in place. An error says
    /// why it could not (the transfer is gone, it is not over).
    ///
    /// Automation calls it for a transfer that failed in a way that may pass (the connection
    /// dropped, the peer went offline), a few times per file with a pause between, before it
    /// gives the candidate up. It does not call it for a peer's refusal.
    fn retry(&self, transfer_id: i64) -> impl Future<Output = Result<i64, String>> + Send;

    /// Cancels and forgets those transfers; ids that are gone already are skipped.
    fn cancel(&self, transfer_ids: &[i64]) -> impl Future<Output = ()> + Send;

    /// Sends one wish of the wishlist as a wishlist search (server code 103) and handles its
    /// responses like the host handles a wish's results. Returns at once.
    fn wishlist_search(&self, query: &str) -> impl Future<Output = Result<(), String>> + Send;

    /// How long the server wants between two rounds of wishlist searches.
    fn wishlist_interval(&self) -> Duration;

    /// Whether the engine is logged in; nothing is searched or downloaded while it is not.
    fn is_connected(&self) -> bool;

    /// Tells the host something changed, for its listeners, webhooks and notifications.
    /// Called from async tasks; must not block.
    fn emit(&self, event: Event);
}

/// A change automation reports through [`Host::emit`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A want was added or changed.
    Want(WantRecord),
    WantRemoved(i64),
    /// A job was created or moved on. `bytes` and `total` are its current download's.
    Job {
        job: JobRecord,
        bytes: u64,
        total: u64,
    },
    /// A job was deleted from the history.
    JobRemoved(i64),
    /// A job's candidates were ranked, or one of them changed state.
    Candidates {
        job_id: i64,
        candidates: Vec<CandidateRecord>,
    },
}
