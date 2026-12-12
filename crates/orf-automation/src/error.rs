// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

use orf_core::StoreError;

/// What an [`Automation`](crate::Automation) call can run into.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// No want or job with that id.
    #[error("{0}")]
    NotFound(String),
    /// The request does not make sense (an MBID that is not one, a job that is over, …).
    #[error("{0}")]
    Invalid(String),
    /// MusicBrainz could not be asked, or did not know the release or artist.
    #[error("MusicBrainz: {0}")]
    MusicBrainz(String),
    /// ListenBrainz or Last.fm could not be asked, or did not know the user.
    #[error("{0}")]
    Service(String),
    #[error(transparent)]
    Store(#[from] StoreError),
    /// A blocking task died.
    #[error("automation task failed: {0}")]
    Task(String),
}

impl From<tokio::task::JoinError> for Error {
    fn from(error: tokio::task::JoinError) -> Self {
        Self::Task(error.to_string())
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
