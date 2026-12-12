// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the engine needs for slskd's relay mode, with none of the HTTP.
//!
//! In relay mode a *controller* (the instance that is logged in to Soulseek) shares the files of
//! *agents*, other instances that hold the disks. The network side lives in `orf-server`; this
//! module is what the engine has to know about it:
//!
//! - [`RemoteFile`]: a file an agent shares. [`Shares`](crate::shares::Shares) keeps the files
//!   of every connected agent beside its own, so searches, browses and folder listings answer for
//!   all of them.
//! - [`database`]: the share database slskd's agents upload to a controller (an SQLite file in
//!   slskd's schema), written from the shares of an agent and read back on the controller.
//! - [`RelayGate`]: the upload policy that makes an agent's file servable. The library opens a
//!   shared file from a path on this machine, so a file queued by a peer is first copied from its
//!   agent into a spool directory ([`RemoteSource`] does the copying), and the upload is held
//!   back until the copy is there.

pub mod database;
mod gate;

pub use gate::{GroupLookup, RelayGate};

use std::path::Path;

use crate::store::FileAttributes;

/// A file an agent shares: what peers see of it. Where it lives is the agent's business.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteFile {
    /// `Alias\folder\name.ext`, the way peers see it.
    pub virtual_path: String,
    pub size: u64,
    pub attributes: FileAttributes,
}

/// Called once with how a [`RemoteSource::fetch`] ended.
pub type FetchDone = Box<dyn FnOnce(Result<(), String>) + Send>;

/// Where an agent's files come from.
pub trait RemoteSource: Send + Sync {
    /// Starts copying the file of `host` that peers know as `virtual_path` to `destination`.
    /// Must return at once; `done` is called, from any thread, when the copy is complete or
    /// failed. A failed copy may leave a partial `destination` behind: the caller removes it.
    fn fetch(&self, host: &str, virtual_path: &str, destination: &Path, done: FetchDone);
}

/// Why a share database could not be read or written.
#[derive(Debug, thiserror::Error)]
pub enum RelayError {
    #[error("share database: {0}")]
    Database(#[from] rusqlite::Error),
    /// The file is not a share database of slskd's schema.
    #[error("not a share database: {0}")]
    Invalid(String),
}
