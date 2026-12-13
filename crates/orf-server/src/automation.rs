// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! What automation uses of the daemon: its searches, its transfers, and its event bus.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Weak};
use std::time::Duration;

use orf_api::SearchResponse;
use orf_api::v1::{CandidateFile, JobStage, ServerEvent};
use orf_automation::{Event, Host, convert};
use orf_core::store::{JobRecord, WantRecord};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::daemon::Daemon;
use crate::searches::SearchParams;
use crate::time;
use crate::transfers::{Batch, FileRequest};

/// How long a wishlist search collects responses.
const WISHLIST_TIMEOUT: Duration = Duration::from_secs(60);
/// A want is announced as added when it is younger than this.
const FRESH_SECS: i64 = 60;

/// The daemon as automation's [`Host`]. It holds the daemon weakly: the daemon owns the
/// automation, and the automation's tasks own this.
pub struct DaemonHost {
    daemon: Weak<Daemon>,
    events: mpsc::UnboundedSender<Event>,
}

impl DaemonHost {
    /// Starts the task that hands automation's events to the daemon's listeners and bus, in the
    /// order they were reported.
    #[must_use]
    pub fn new(daemon: Weak<Daemon>) -> Self {
        let (events, mut inbox) = mpsc::unbounded_channel();
        let forwarding = daemon.clone();
        tokio::spawn(async move {
            let mut announced = Announced::default();
            while let Some(event) = inbox.recv().await {
                let Some(daemon) = forwarding.upgrade() else {
                    return;
                };
                announced.forward(&daemon, event).await;
            }
        });
        Self { daemon, events }
    }

    fn daemon(&self) -> Result<Arc<Daemon>, String> {
        self.daemon
            .upgrade()
            .ok_or_else(|| "the daemon is shutting down".to_owned())
    }
}

impl Host for DaemonHost {
    async fn search(&self, query: &str, timeout: Duration) -> Result<Vec<SearchResponse>, String> {
        let daemon = self.daemon()?;
        let mut stream = daemon
            .engine
            .search(query, timeout)
            .map_err(|error| error.to_string())?;
        drop(daemon);
        let mut responses = Vec::new();
        while let Some(item) = stream.next().await {
            responses.push(item.map_err(|error| error.to_string())?);
        }
        Ok(responses)
    }

    async fn download(
        &self,
        user: &str,
        files: &[CandidateFile],
        dir: &Path,
    ) -> Result<Vec<i64>, String> {
        let daemon = self.daemon()?;
        let destination = dir
            .to_str()
            .ok_or_else(|| format!("{} is not a valid UTF-8 path", dir.display()))?
            .to_owned();
        // An absolute destination replaces the download directory when the two are joined.
        let batch = Batch {
            id: crate::ids::random_guid(),
            search_id: None,
            username: user.to_owned(),
            created_at_ms: time::now_ms(),
            destination: Some(destination),
        };
        let batch_id = batch.id.clone();
        daemon.add_batch(batch);
        let requests = files
            .iter()
            .map(|file| FileRequest {
                path: file.path.clone(),
                size: Some(file.size),
            })
            .collect();
        let done = daemon
            .enqueue_downloads(user, requests, Some(batch_id))
            .await
            .map_err(|error| error.message)?;
        let ids: Vec<i64> = done.enqueued.iter().map(|row| row.id).collect();
        if let Some((path, reason)) = done.failed.first() {
            // Half a folder is no use: take back what was queued.
            self.cancel(&ids).await;
            return Err(format!("{path} was not queued: {reason}"));
        }
        Ok(ids)
    }

    async fn retry(&self, transfer_id: i64) -> Result<i64, String> {
        let daemon = self.daemon()?;
        // The row is started over in place, keeping its folder and its partial file.
        match daemon.retry_transfer(transfer_id).await {
            Ok(Some(record)) => Ok(record.id),
            Ok(None) => Err("the transfer is gone".to_owned()),
            Err(error) => Err(error.message),
        }
    }

    async fn cancel(&self, transfer_ids: &[i64]) {
        let Ok(daemon) = self.daemon() else {
            return;
        };
        for id in transfer_ids {
            if let Err(error) = daemon.remove_transfer(*id).await {
                tracing::warn!(%error, transfer = id, "an automation download could not be cancelled");
            }
        }
    }

    async fn wishlist_search(&self, query: &str) -> Result<(), String> {
        let daemon = self.daemon()?;
        let limits = &daemon.config().search;
        let params = SearchParams {
            id: None,
            query: query.to_owned(),
            timeout: WISHLIST_TIMEOUT,
            response_limit: limits.response_limit,
            file_limit: limits.file_limit,
            filter_responses: true,
            min_file_count: 1,
            max_queue_length: u32::MAX,
            min_upload_speed: 0,
        };
        daemon
            .start_wishlist_search(params)
            .map(|_| ())
            .map_err(|error| error.message)
    }

    fn wishlist_interval(&self) -> Duration {
        self.daemon().map_or(Duration::from_secs(720), |daemon| {
            daemon.engine.wishlist_interval()
        })
    }

    fn is_connected(&self) -> bool {
        self.daemon()
            .is_ok_and(|daemon| daemon.engine.is_connected())
    }

    fn emit(&self, event: Event) {
        // The forwarder only ends with the daemon.
        let _ = self.events.send(event);
    }
}

/// Which wants were announced and where each job stood, so a repeated report is not raised
/// as an event again.
#[derive(Default)]
struct Announced {
    wants: HashSet<i64>,
    stages: HashMap<i64, JobStage>,
}

impl Announced {
    async fn forward(&mut self, daemon: &Daemon, event: Event) {
        match event {
            Event::Want(want) => {
                daemon.publish(ServerEvent::Want {
                    want: convert::want_info(&want),
                });
                let fresh = time::now_secs() - want.added_at <= FRESH_SECS;
                if fresh && self.wants.insert(want.id) {
                    daemon.bus.raise("WantAdded", want_fields(&want)).await;
                }
            }
            Event::WantRemoved(id) => {
                self.wants.remove(&id);
                daemon.publish(ServerEvent::WantRemoved { id });
            }
            Event::Job { job, bytes, total } => {
                daemon.publish(ServerEvent::AutomationJob {
                    job: convert::job_info(&job, bytes, total),
                });
                let moved = self.stages.insert(job.id, job.stage) != Some(job.stage);
                if !moved {
                    return;
                }
                if job.stage.is_final() {
                    self.stages.remove(&job.id);
                }
                let fields = job_fields(&job);
                daemon
                    .bus
                    .raise("AutomationJobUpdated", fields.clone())
                    .await;
                match job.stage {
                    JobStage::Done => {
                        daemon.scripts.dispatch(orf_script::Event::new(
                            orf_script::EventKind::AutomationJobCompleted,
                            fields.clone(),
                        ));
                        daemon.bus.raise("AutomationJobCompleted", fields).await;
                    }
                    JobStage::Failed => {
                        daemon.scripts.dispatch(orf_script::Event::new(
                            orf_script::EventKind::AutomationJobFailed,
                            fields.clone(),
                        ));
                        daemon.bus.raise("AutomationJobFailed", fields).await;
                    }
                    JobStage::Cancelled => {
                        daemon.bus.raise("AutomationJobCancelled", fields).await;
                    }
                    _ => {}
                }
            }
            Event::JobRemoved(id) => {
                self.stages.remove(&id);
                daemon.publish(ServerEvent::AutomationJobRemoved { id });
            }
            Event::Candidates { job_id, candidates } => {
                daemon.publish(ServerEvent::AutomationCandidates {
                    job_id,
                    candidates: candidates.iter().map(convert::candidate_info).collect(),
                });
            }
        }
    }
}

fn want_fields(want: &WantRecord) -> Value {
    json!({
        "wantId": want.id,
        "kind": want.kind.as_str(),
        "target": want.target,
        "title": want.title,
        "artist": want.artist,
        "date": want.date,
        "enabled": want.enabled,
        "parentId": want.parent_id,
    })
}

fn job_fields(job: &JobRecord) -> Value {
    json!({
        "jobId": job.id,
        "wantId": job.want_id,
        "kind": job.kind.as_str(),
        "title": job.title,
        "artist": job.artist,
        "date": job.date,
        "stage": job.stage.as_str(),
        "candidate": job.candidate,
        "error": job.error,
        "libraryDir": job.library_dir.as_ref().map(|dir| dir.to_string_lossy().into_owned()),
    })
}
