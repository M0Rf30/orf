// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Wire types of orf.
//!
//! Plain serde data: what a search returns and how a transfer is going. The engine
//! (`orf-core`) produces these, the CLI prints them as JSON lines, and the daemon (`orfd`)
//! and its clients exchange them over `/api/orf/v1`. Nothing here depends on the Soulseek
//! protocol library or on a runtime. The `client` feature adds a typed async client of that
//! API, for native targets (tokio) and wasm32 (browser fetch and WebSocket).

use serde::{Deserialize, Serialize};

pub mod naming;
pub mod v1;

#[cfg(feature = "client")]
pub mod client;

/// One file offered by a peer, as a search or a browse reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedFile {
    /// The peer-side path, with backslash separators (the form `orf get` takes back).
    pub path: String,
    pub size: u64,
    /// Kbit/s.
    pub bitrate: Option<u32>,
    /// Seconds.
    pub duration: Option<u32>,
    /// Hz.
    pub sample_rate: Option<u32>,
    pub bit_depth: Option<u32>,
}

/// What a peer shares with us, as a browse reports it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedListing {
    pub files: Vec<SharedFile>,
    /// Files the peer shows but keeps locked to us: visible, not downloadable.
    #[serde(default)]
    pub locked_files: Vec<SharedFile>,
}

/// What one peer answered to a search.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchResponse {
    pub user: String,
    /// Whether the peer can start an upload at once.
    pub free_slot: bool,
    /// The peer's average upload speed, bytes per second.
    pub upload_speed: u32,
    pub files: Vec<SharedFile>,
    /// Matches the peer shows but keeps locked to us: visible, not downloadable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub locked_files: Vec<SharedFile>,
}

impl SearchResponse {
    /// One [`SearchHit`] per file the peer lets us download; locked files are not hits.
    pub fn hits(&self) -> impl Iterator<Item = SearchHit> + '_ {
        self.files.iter().map(|file| SearchHit {
            user: self.user.clone(),
            path: file.path.clone(),
            size: file.size,
            bitrate: file.bitrate,
            duration: file.duration,
            sample_rate: file.sample_rate,
            bit_depth: file.bit_depth,
            free_slot: self.free_slot,
            upload_speed: self.upload_speed,
        })
    }
}

/// A single file of a search response, with its peer's details: the record `orf search --json`
/// prints, one per line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchHit {
    pub user: String,
    pub path: String,
    pub size: u64,
    pub bitrate: Option<u32>,
    pub duration: Option<u32>,
    pub sample_rate: Option<u32>,
    pub bit_depth: Option<u32>,
    pub free_slot: bool,
    pub upload_speed: u32,
}

/// How a transfer stands.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum TransferState {
    /// Waiting in the peer's upload queue.
    Queued,
    Running {
        bytes: u64,
        total: u64,
        /// Bytes per second.
        speed: u64,
    },
    Paused {
        bytes: u64,
        total: u64,
    },
    /// The file is complete at `file`.
    Completed {
        file: String,
    },
    Failed {
        reason: Option<String>,
    },
    Cancelled,
    TimedOut,
    /// A state a newer daemon added.
    #[serde(other)]
    Unknown,
}

impl TransferState {
    /// Whether no further update follows from the transfer that reported it. A paused download
    /// is continued by a new transfer of the file.
    #[must_use]
    pub const fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Completed { .. }
                | Self::Failed { .. }
                | Self::Cancelled
                | Self::TimedOut
                | Self::Paused { .. }
        )
    }
}

/// A download changed state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransferUpdate {
    /// Identifies the transfer for as long as the engine runs.
    pub id: u32,
    pub user: String,
    pub path: String,
    #[serde(flatten)]
    pub state: TransferState,
}

/// How an upload to a peer stands.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum UploadState {
    /// Waiting for a slot; `place` 1 is next.
    Queued {
        place: u32,
    },
    Running {
        bytes: u64,
        total: u64,
        /// Bytes per second.
        speed: u64,
    },
    Completed,
    Cancelled,
    Failed {
        reason: String,
    },
}

/// An upload to a peer changed state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UploadUpdate {
    pub user: String,
    /// The path the peer asked for, as we share it.
    pub path: String,
    pub size: u64,
    #[serde(flatten)]
    pub state: UploadState,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_newer_daemons_additions_still_decode() {
        let state: TransferState = serde_json::from_str(r#"{"state":"stalled"}"#).unwrap();
        assert_eq!(state, TransferState::Unknown);
        let status: v1::SearchStatus = serde_json::from_str(r#""paused""#).unwrap();
        assert_eq!(status, v1::SearchStatus::Unknown);
        let listing: SharedListing = serde_json::from_str(r#"{"files":[]}"#).unwrap();
        assert!(listing.locked_files.is_empty());
    }

    fn response() -> SearchResponse {
        SearchResponse {
            user: "bob".into(),
            free_slot: true,
            upload_speed: 1000,
            files: vec![
                SharedFile {
                    path: "a\\one.mp3".into(),
                    size: 10,
                    bitrate: Some(320),
                    duration: Some(200),
                    sample_rate: None,
                    bit_depth: None,
                },
                SharedFile {
                    path: "a\\two.flac".into(),
                    size: 20,
                    bitrate: None,
                    duration: None,
                    sample_rate: Some(44100),
                    bit_depth: Some(16),
                },
            ],
            locked_files: Vec::new(),
        }
    }

    #[test]
    fn a_response_flattens_to_one_hit_per_file_carrying_the_peers_details() {
        let hits: Vec<_> = response().hits().collect();
        assert_eq!(hits.len(), 2);
        assert!(hits.iter().all(|hit| hit.user == "bob" && hit.free_slot));
        assert_eq!(hits[1].path, "a\\two.flac");
        assert_eq!(hits[1].bit_depth, Some(16));
    }

    #[test]
    fn a_transfer_update_is_one_flat_json_object() {
        let update = TransferUpdate {
            id: 7,
            user: "bob".into(),
            path: "a\\one.mp3".into(),
            state: TransferState::Running {
                bytes: 5,
                total: 10,
                speed: 2,
            },
        };
        let json = serde_json::to_value(&update).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "id": 7, "user": "bob", "path": "a\\one.mp3",
                "state": "running", "bytes": 5, "total": 10, "speed": 2
            })
        );
        let back: TransferUpdate = serde_json::from_value(json).unwrap();
        assert_eq!(back, update);
    }

    #[test]
    fn only_the_last_states_are_terminal() {
        assert!(!TransferState::Queued.is_terminal());
        assert!(
            !TransferState::Running {
                bytes: 0,
                total: 1,
                speed: 0
            }
            .is_terminal()
        );
        assert!(
            TransferState::Completed {
                file: String::new()
            }
            .is_terminal()
        );
        assert!(TransferState::Failed { reason: None }.is_terminal());
        assert!(TransferState::Cancelled.is_terminal());
        assert!(TransferState::TimedOut.is_terminal());
        assert!(TransferState::Paused { bytes: 1, total: 2 }.is_terminal());
    }
}
