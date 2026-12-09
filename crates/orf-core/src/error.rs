// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::PathBuf;

use soulseek_rs::SoulseekRs;

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Why the settings could not be used.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read {}: {source}", path.display())]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("invalid configuration file: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("cannot write the settings: {0}")]
    Serialize(#[from] toml::ser::Error),
    #[error("invalid {key}: {reason}")]
    Invalid { key: &'static str, reason: String },
    #[error("{0} is not set (orf.toml or the matching ORF_* variable)")]
    Missing(&'static str),
}

/// Everything the engine can fail with.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Store(#[from] crate::store::StoreError),
    #[error(transparent)]
    Share(#[from] crate::shares::ShareError),
    #[error(transparent)]
    Import(#[from] crate::import::ImportError),
    /// The server could not be reached, or the connection broke.
    #[error("cannot reach the server: {0}")]
    Connection(String),
    /// The server refused the credentials. Retrying cannot help.
    #[error("login refused: {0}")]
    LoginRejected(String),
    #[error("not connected to the server")]
    NotConnected,
    /// The session ended while the operation was running.
    #[error("session lost: {0}")]
    SessionLost(String),
    #[error("timed out: {0}")]
    Timeout(String),
    /// The peer's listing does not contain the file.
    #[error("{user} does not share '{path}'; pass the size to download it anyway")]
    NotShared { user: String, path: String },
    #[error("transfer failed: {0}")]
    Transfer(String),
    /// A download filter of the settings rules the file out.
    #[error("'{path}' from {user} matches a download filter")]
    Filtered { user: String, path: String },
    #[error("transfer cancelled")]
    Cancelled,
    #[error("{0}")]
    Protocol(String),
    #[error("{context}: {source}")]
    Io {
        context: String,
        source: std::io::Error,
    },
}

impl From<SoulseekRs> for Error {
    fn from(error: SoulseekRs) -> Self {
        match error {
            SoulseekRs::AuthenticationFailed | SoulseekRs::LoginRejected { .. } => {
                Self::LoginRejected(error.to_string())
            }
            SoulseekRs::Timeout => Self::Timeout(error.to_string()),
            SoulseekRs::NotConnected => Self::NotConnected,
            SoulseekRs::NetworkError(_) | SoulseekRs::ConnectionClosed => {
                Self::Connection(error.to_string())
            }
            other => Self::Protocol(other.to_string()),
        }
    }
}
