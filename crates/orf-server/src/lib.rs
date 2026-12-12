// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The orf daemon's HTTP API: the native `/api/orf/v1` and slskd's `/api/v0`.

pub mod auth;
pub mod automation;
pub mod bootstrap;
pub mod chat;
pub mod convert;
pub mod daemon;
pub mod error;
pub mod events;
pub mod hooks;
pub mod ids;
pub mod logs;
pub mod metrics;
pub mod native;
pub mod relay;
pub mod routes;
pub mod scripts;
pub mod searches;
pub mod server;
pub mod settings;
pub mod settings_file;
pub mod share_state;
pub mod slskd;
pub mod stream;
pub mod subsonic;
pub mod time;
pub mod transfers;
pub mod web;

/// The daemon's own version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The slskd version `/api/v0/application/version` reports. Tools check it against the
/// release they need (Soularr wants more than 0.22.2), so it is the slskd release whose API
/// this one follows, not orf's own number.
pub const SLSKD_VERSION: &str = "0.24.5";
