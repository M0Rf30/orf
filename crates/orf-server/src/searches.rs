// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Searches the daemon runs: live while they collect responses, kept in the store after.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use orf_api::v1::{SearchInfo, SearchStatus, ServerEvent};
use orf_core::store::{NewSearch, SearchScope, StoredResponse};

use crate::daemon::Daemon;
use crate::error::ApiError;
use orf_hooks::ids;
use orf_hooks::time;

/// The longest a search may collect responses.
const MAX_TIMEOUT: Duration = Duration::from_secs(600);
/// Server-side caps for the limits a caller may ask for (zero asks for the cap).
const MAX_RESPONSE_LIMIT: u32 = 10_000;
const MAX_FILE_LIMIT: u32 = 100_000;
/// Searches that may run at once.
const MAX_RUNNING: usize = 32;
/// Finished searches kept in memory; older ones stay in the store only.
const MAX_FINISHED: usize = 500;

/// How a search stands. The flags are slskd's `SearchStates`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    InProgress,
    /// Finished with no word on how (a search read back from the store).
    Completed,
    TimedOut,
    Cancelled,
    Errored,
    ResponseLimitReached,
    FileLimitReached,
}

impl Outcome {
    #[must_use]
    pub const fn is_complete(self) -> bool {
        !matches!(self, Self::InProgress)
    }

    /// slskd writes the flags as `Completed, TimedOut`.
    #[must_use]
    pub const fn slskd(self) -> &'static str {
        match self {
            Self::InProgress => "InProgress",
            Self::Completed => "Completed",
            Self::TimedOut => "Completed, TimedOut",
            Self::Cancelled => "Completed, Cancelled",
            Self::Errored => "Completed, Errored",
            Self::ResponseLimitReached => "Completed, ResponseLimitReached",
            Self::FileLimitReached => "Completed, FileLimitReached",
        }
    }

    #[must_use]
    pub const fn native(self) -> SearchStatus {
        match self {
            Self::InProgress => SearchStatus::Running,
            Self::Completed => SearchStatus::Completed,
            Self::TimedOut => SearchStatus::TimedOut,
            Self::Cancelled => SearchStatus::Cancelled,
            Self::Errored => SearchStatus::Failed,
            Self::ResponseLimitReached => SearchStatus::ResponseLimitReached,
            Self::FileLimitReached => SearchStatus::FileLimitReached,
        }
    }
}

pub struct SearchState {
    pub outcome: Outcome,
    pub ended_at_ms: Option<i64>,
    pub responses: Vec<StoredResponse>,
    pub response_count: u32,
    pub file_count: u32,
    pub locked_file_count: u32,
    /// Whether `responses` holds them (a search read back from the store loads them on demand).
    pub loaded: bool,
    pub store_id: Option<i64>,
}

pub struct SearchEntry {
    pub id: String,
    pub query: String,
    pub token: u32,
    pub started_at_ms: i64,
    pub state: Mutex<SearchState>,
    cancel: tokio::sync::Notify,
}

impl SearchEntry {
    pub fn lock(&self) -> std::sync::MutexGuard<'_, SearchState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[must_use]
    pub fn info(&self) -> SearchInfo {
        let state = self.lock();
        SearchInfo {
            id: self.id.clone(),
            query: self.query.clone(),
            status: state.outcome.native(),
            started_at: self.started_at_ms / 1000,
            ended_at: state.ended_at_ms.map(|ms| ms / 1000),
            response_count: state.response_count,
            file_count: state.file_count,
            locked_file_count: state.locked_file_count,
        }
    }
}

/// What to search for, and which responses to keep.
#[derive(Debug, Clone)]
pub struct SearchParams {
    pub id: Option<String>,
    pub query: String,
    pub timeout: Duration,
    /// Zero asks for the server's cap.
    pub response_limit: u32,
    /// Zero asks for the server's cap.
    pub file_limit: u32,
    pub filter_responses: bool,
    pub min_file_count: u32,
    pub max_queue_length: u32,
    pub min_upload_speed: u32,
}

#[derive(Default)]
pub struct Searches {
    entries: Mutex<HashMap<String, Arc<SearchEntry>>>,
}

impl Searches {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<SearchEntry>>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[must_use]
    pub fn get(&self, id: &str) -> Option<Arc<SearchEntry>> {
        self.map().get(&id.to_ascii_lowercase()).cloned()
    }

    /// Every search, the oldest first.
    #[must_use]
    pub fn all(&self) -> Vec<Arc<SearchEntry>> {
        let mut all: Vec<_> = self.map().values().cloned().collect();
        all.sort_by_key(|entry| entry.started_at_ms);
        all
    }

    /// Forgets the oldest finished searches beyond the cap (the store keeps them).
    fn evict(&self) {
        let mut map = self.map();
        let mut finished: Vec<(i64, String)> = map
            .values()
            .filter(|entry| {
                let state = entry.lock();
                state.outcome.is_complete() && state.store_id.is_some()
            })
            .map(|entry| (entry.started_at_ms, entry.id.clone()))
            .collect();
        if finished.len() <= MAX_FINISHED {
            return;
        }
        finished.sort_unstable();
        let excess = finished.len() - MAX_FINISHED;
        for (_, id) in finished.iter().take(excess) {
            map.remove(id);
        }
    }

    fn running(&self) -> usize {
        self.map()
            .values()
            .filter(|entry| !entry.lock().outcome.is_complete())
            .count()
    }

    fn remove(&self, id: &str) -> Option<Arc<SearchEntry>> {
        self.map().remove(&id.to_ascii_lowercase())
    }
}

impl Daemon {
    /// Brings the searches of earlier runs back.
    pub async fn load_searches(&self) {
        let Ok(records) = self.db(|store| store.searches(100)).await else {
            return;
        };
        let mut map = self.searches.map();
        for record in records {
            let id = ids::guid(record.id);
            map.insert(
                id.clone(),
                Arc::new(SearchEntry {
                    id,
                    query: record.query,
                    token: record.token,
                    started_at_ms: record.started_at * 1000,
                    state: Mutex::new(SearchState {
                        outcome: Outcome::Completed,
                        ended_at_ms: record.ended_at.map(|at| at * 1000),
                        responses: Vec::new(),
                        response_count: u32::try_from(record.response_count).unwrap_or(u32::MAX),
                        file_count: u32::try_from(record.file_count).unwrap_or(u32::MAX),
                        locked_file_count: u32::try_from(record.locked_file_count)
                            .unwrap_or(u32::MAX),
                        loaded: false,
                        store_id: Some(record.id),
                    }),
                    cancel: tokio::sync::Notify::new(),
                }),
            );
        }
    }

    /// Starts a search and returns at once; it collects responses in the background.
    pub fn start_search(
        self: &Arc<Self>,
        params: SearchParams,
    ) -> Result<Arc<SearchEntry>, ApiError> {
        self.start_search_in(params, SearchScope::Global)
    }

    /// Starts a wishlist search (server code 103) like [`Self::start_search`] starts a global
    /// one: it is listed with the other searches and kept in the store with the scope
    /// `wishlist`.
    pub fn start_wishlist_search(
        self: &Arc<Self>,
        params: SearchParams,
    ) -> Result<Arc<SearchEntry>, ApiError> {
        self.start_search_in(params, SearchScope::Wishlist)
    }

    fn start_search_in(
        self: &Arc<Self>,
        mut params: SearchParams,
        scope: SearchScope,
    ) -> Result<Arc<SearchEntry>, ApiError> {
        params.timeout = params.timeout.min(MAX_TIMEOUT);
        if params.response_limit == 0 || params.response_limit > MAX_RESPONSE_LIMIT {
            params.response_limit = MAX_RESPONSE_LIMIT;
        }
        if params.file_limit == 0 || params.file_limit > MAX_FILE_LIMIT {
            params.file_limit = MAX_FILE_LIMIT;
        }
        if self.searches.running() >= MAX_RUNNING {
            return Err(ApiError::too_many(
                "Too many searches are running; wait for one to finish",
                Some(5),
            ));
        }
        let query = params.query.trim().to_owned();
        if query.is_empty() {
            return Err(ApiError::bad_request("Search text must not be blank"));
        }
        let id = match &params.id {
            Some(id) => uuid::Uuid::parse_str(id)
                .map_err(|_| ApiError::bad_request("The search id must be a GUID"))?
                .to_string(),
            None => ids::random_guid(),
        };
        if self.searches.get(&id).is_some() {
            return Err(ApiError::bad_request(format!(
                "A search with id {id} is already in progress or has completed"
            )));
        }
        let mut stream = if scope == SearchScope::Wishlist {
            self.engine.wishlist_search(&query, params.timeout)?
        } else {
            self.engine.search(&query, params.timeout)?
        };
        let entry = Arc::new(SearchEntry {
            id: id.clone(),
            query: query.clone(),
            token: stream.id(),
            started_at_ms: time::now_ms(),
            state: Mutex::new(SearchState {
                outcome: Outcome::InProgress,
                ended_at_ms: None,
                responses: Vec::new(),
                response_count: 0,
                file_count: 0,
                locked_file_count: 0,
                loaded: true,
                store_id: None,
            }),
            cancel: tokio::sync::Notify::new(),
        });
        self.searches.map().insert(id, entry.clone());
        self.publish(ServerEvent::SearchStarted {
            search: entry.info(),
        });
        let daemon = self.clone();
        let task = entry.clone();
        tokio::spawn(async move {
            let outcome = loop {
                tokio::select! {
                    biased;
                    () = task.cancel.notified() => break Outcome::Cancelled,
                    item = stream.next() => match item {
                        None => break Outcome::TimedOut,
                        Some(Err(error)) => {
                            tracing::warn!(%error, query = %task.query, "a search failed");
                            break Outcome::Errored;
                        }
                        Some(Ok(response)) => {
                            if let Some(outcome) = daemon.accept_response(&task, &params, response) {
                                break outcome;
                            }
                        }
                    },
                }
            };
            drop(stream);
            daemon.finish_search(&task, outcome, scope).await;
        });
        Ok(entry)
    }

    /// Keeps a response if it passes the filters; returns an outcome when a limit is reached.
    fn accept_response(
        &self,
        entry: &SearchEntry,
        params: &SearchParams,
        response: orf_api::SearchResponse,
    ) -> Option<Outcome> {
        let kept = StoredResponse {
            user: response.user.clone(),
            free_slot: response.free_slot,
            upload_speed: response.upload_speed,
            // The protocol library does not report the peer's queue length.
            queue_length: 0,
            files: response.files.clone(),
            locked_files: response.locked_files.clone(),
        };
        let file_total = u32::try_from(kept.files.len()).unwrap_or(u32::MAX);
        if params.filter_responses
            && (file_total < params.min_file_count
                || kept.upload_speed < params.min_upload_speed
                || kept.queue_length > params.max_queue_length)
        {
            return None;
        }
        let mut state = entry.lock();
        state.response_count = state.response_count.saturating_add(1);
        state.file_count = state.file_count.saturating_add(file_total);
        state.locked_file_count = state
            .locked_file_count
            .saturating_add(u32::try_from(kept.locked_files.len()).unwrap_or(u32::MAX));
        state.responses.push(kept);
        let outcome = if params.response_limit > 0 && state.response_count >= params.response_limit
        {
            Some(Outcome::ResponseLimitReached)
        } else if params.file_limit > 0 && state.file_count >= params.file_limit {
            Some(Outcome::FileLimitReached)
        } else {
            None
        };
        drop(state);
        self.publish(ServerEvent::SearchResponse {
            id: entry.id.clone(),
            response,
        });
        outcome
    }

    async fn finish_search(&self, entry: &Arc<SearchEntry>, outcome: Outcome, scope: SearchScope) {
        let ended = time::now_ms();
        let (responses, started) = {
            let mut state = entry.lock();
            state.outcome = outcome;
            state.ended_at_ms = Some(ended);
            (state.responses.clone(), entry.started_at_ms)
        };
        if !self.is_registered(entry) {
            // Deleted while it ran: nothing to keep.
            return;
        }
        let new = NewSearch {
            token: entry.token,
            query: entry.query.clone(),
            scope,
            started_at: started / 1000,
        };
        let saved = self
            .db(move |store| {
                let id = store.insert_search(&new)?;
                for response in &responses {
                    store.add_search_response(id, response)?;
                }
                store.finish_search(id, ended / 1000)?;
                Ok(id)
            })
            .await;
        match saved {
            Ok(id) if self.is_registered(entry) => {
                let mut state = entry.lock();
                state.store_id = Some(id);
                // The store has them; they load on demand.
                state.responses = Vec::new();
                state.loaded = false;
            }
            Ok(id) => {
                // Deleted while it was being saved.
                if let Err(error) = self.db(move |store| store.delete_search(id)).await {
                    tracing::warn!(%error, "a deleted search could not be removed");
                }
                return;
            }
            Err(error) => tracing::warn!(%error, "a search could not be recorded"),
        }
        self.searches.evict();
        self.publish(ServerEvent::SearchFinished {
            search: entry.info(),
        });
    }

    fn is_registered(&self, entry: &Arc<SearchEntry>) -> bool {
        self.searches
            .get(&entry.id)
            .is_some_and(|found| Arc::ptr_eq(&found, entry))
    }

    /// Cancels a running search; false when it is not running.
    #[must_use]
    pub fn cancel_search(&self, id: &str) -> Option<bool> {
        let entry = self.searches.get(id)?;
        if entry.lock().outcome.is_complete() {
            return Some(false);
        }
        entry.cancel.notify_one();
        Some(true)
    }

    /// Stops a search if it runs, forgets it, and deletes what the store kept.
    pub async fn delete_search(&self, id: &str) -> Result<bool, ApiError> {
        let Some(entry) = self.searches.remove(id) else {
            return Ok(false);
        };
        entry.cancel.notify_one();
        let store_id = entry.lock().store_id;
        if let Some(store_id) = store_id {
            self.db(move |store| store.delete_search(store_id)).await?;
        }
        Ok(true)
    }

    /// The responses of a search, from the store when they are not in memory.
    pub async fn search_responses(
        &self,
        entry: &SearchEntry,
    ) -> Result<Vec<StoredResponse>, ApiError> {
        let store_id = {
            let state = entry.lock();
            if state.loaded {
                return Ok(state.responses.clone());
            }
            state.store_id
        };
        let Some(store_id) = store_id else {
            return Ok(Vec::new());
        };
        let responses = self
            .db(move |store| store.search_responses(store_id))
            .await?;
        Ok(responses)
    }
}
