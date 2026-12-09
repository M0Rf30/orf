// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The small sections of `orf.toml`: own profile, downloads, search limits, retention and rooms.
//! The larger ones live with the code they configure: [`crate::shares::ShareSettings`],
//! [`crate::uploads::UploadSettings`] and [`crate::nat::NatSettings`].

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// What other users see when they look at us (`[profile]`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProfileSettings {
    /// The text of our user info.
    pub description: String,
    /// An image file shown in our user info.
    pub picture: Option<PathBuf>,
}

/// How downloads are handled (`[downloads]`); the destination is the top-level `download_dir`.
/// Speeds are KiB/s; zero means no limit.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DownloadSettings {
    /// Where files are kept until they are complete; the download directory when absent.
    pub incomplete_dir: Option<PathBuf>,
    pub speed_limit: u64,
    /// The speed limit to switch to for a while ("alternative speed").
    pub speed_limit_alt: u64,
    /// Regular expressions; a file whose name matches one is not downloaded.
    pub filters: Vec<String>,
}

/// How streams are cached (`[streaming]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StreamSettings {
    /// Where streamed files are cached; `orf/stream-cache` in the XDG cache directory when absent.
    pub cache_dir: Option<PathBuf>,
    /// The cache's size cap in MiB; the least recently used files go first. Zero for no cap.
    pub cache_mib: u64,
    /// A seek this far (MiB) past the download's frontier restarts the transfer at the seek
    /// offset, when the peer advertised a free slot. A nearer seek waits for the frontier.
    pub restart_gap_mib: u64,
}

impl Default for StreamSettings {
    fn default() -> Self {
        Self {
            cache_dir: None,
            cache_mib: 4096,
            restart_gap_mib: 8,
        }
    }
}

/// Limits on searching, ours and other people's (`[search]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SearchSettings {
    /// A search of ours keeps this many responses (slskd's `ResponseLimit`); zero for no limit.
    pub response_limit: u32,
    /// A search of ours keeps this many files (slskd's `FileLimit`); zero for no limit.
    pub file_limit: u32,
    /// Files sent back for one incoming search.
    pub incoming_max_results: u32,
    /// Incoming searches answered at once; the rest are dropped.
    pub incoming_concurrency: u32,
    /// Incoming searches answered per second, the surplus dropped; zero answers every one.
    pub incoming_per_second: u32,
    /// Incoming searches waiting for a turn before new ones are dropped (slskd's
    /// `throttling.search.incoming.circuit_breaker`); zero for no limit.
    pub incoming_circuit_breaker: u32,
    /// Regular expressions; an incoming search whose text matches one is not answered
    /// (slskd's `filters.search.request`).
    pub incoming_filters: Vec<String>,
}

impl Default for SearchSettings {
    fn default() -> Self {
        Self {
            response_limit: 100,
            file_limit: 10_000,
            incoming_max_results: 150,
            incoming_concurrency: 10,
            incoming_per_second: 0,
            incoming_circuit_breaker: 500,
            incoming_filters: Vec::new(),
        }
    }
}

impl SearchSettings {
    /// What the protocol library is told: our own searches' caps, the size of a reply and the
    /// answering rate.
    #[must_use]
    pub fn limits(&self) -> soulseek_rs::SearchLimits {
        // Zero is "no limit", as everywhere in the settings.
        let count = |n: u32| match n {
            0 => usize::MAX,
            n => usize::try_from(n).unwrap_or(usize::MAX),
        };
        soulseek_rs::SearchLimits {
            max_responses: count(self.response_limit),
            max_files: count(self.file_limit),
            reply_files: count(self.incoming_max_results),
            incoming_per_second: (self.incoming_per_second > 0).then_some(self.incoming_per_second),
            incoming_backlog: (self.incoming_circuit_breaker > 0)
                .then(|| usize::try_from(self.incoming_circuit_breaker).unwrap_or(usize::MAX)),
        }
    }
}

/// How long history is kept, in days; zero keeps it for ever (`[retention]`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RetentionSettings {
    pub searches_days: u32,
    /// Finished transfers.
    pub transfers_days: u32,
    pub messages_days: u32,
    pub events_days: u32,
}

/// Chat rooms (`[rooms]`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RoomSettings {
    /// Rooms to join after logging in.
    pub auto_join: Vec<String>,
}

/// How the windows look (`[ui]`). The engine never reads it: the desktop window and the web
/// interface do, and the daemon only keeps it for them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UiSettings {
    /// The size of the whole interface, in percent (75 to 200 in the preferences, 50 to 300
    /// accepted); absent follows the system, whose own display scale and browser zoom already
    /// apply.
    pub scale: Option<u16>,
}

impl UiSettings {
    /// The smallest and largest scale in percent that `orf.toml` may hold.
    pub const SCALE_RANGE: std::ops::RangeInclusive<u16> = 50..=300;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_circuit_breaker_becomes_the_librarys_backlog_cap_and_zero_lifts_it() {
        let limits = SearchSettings::default().limits();
        assert_eq!(limits.incoming_backlog, Some(500));
        let none = SearchSettings {
            incoming_circuit_breaker: 0,
            ..SearchSettings::default()
        };
        assert_eq!(none.limits().incoming_backlog, None);
    }
}
