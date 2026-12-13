// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The orf engine.
//!
//! [`Engine`] wraps `soulseek-rs-lib`'s blocking `Client` (which runs on its own threads) behind
//! an async API: connect and log in, search with results streamed as they arrive, download to a
//! directory with progress. Everything that happens is also published on a
//! [`tokio::sync::broadcast`] channel of [`EngineEvent`]s, and a lost session is re-established
//! with a capped backoff.
//!
//! This crate never depends on a UI crate; CI checks `cargo tree -p orf-core` for gpui and wgpu.

mod bridge;
mod chat_filter;
pub mod config;
mod download;
mod engine;
pub mod error;
mod event;
pub mod import;
pub mod nat;
pub mod relay;
mod remote;
mod search;
pub mod settings;
pub mod shares;
mod sharing;
mod social;
pub mod store;
pub mod stream;
pub mod uploads;

pub use config::{Config, Credentials};
pub use download::{Download, DownloadRequest, Partial};
pub use engine::{CLIENT_VERSION, Engine, ReconnectPolicy};
pub use error::{ConfigError, Error, Result};
pub use event::EngineEvent;
pub use orf_api as api;
pub use search::SearchStream;
pub use social::{ItemInsight, Recommendations, UserProfile};
pub use soulseek_rs::{
    Recommendation, RoomEvent, RoomInfo, SimilarUser, UserInterests, UserPresence, UserStatus,
};
pub use store::{Store, StoreError};
pub use stream::{Gateway, ReaderGuard, Stream, StreamError, StreamManager, StreamRequest};
