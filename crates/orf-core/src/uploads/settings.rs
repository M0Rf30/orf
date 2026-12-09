// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The `[uploads]` settings.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Who is served next among users of the same priority.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueStrategy {
    /// The user who has waited longest since their last upload goes first.
    #[default]
    RoundRobin,
    /// The file queued first goes first.
    Fifo,
}

impl QueueStrategy {
    /// The order the protocol library calls it by.
    #[must_use]
    pub const fn order(self) -> soulseek_rs::QueueOrder {
        match self {
            Self::Fifo => soulseek_rs::QueueOrder::Fifo,
            Self::RoundRobin => soulseek_rs::QueueOrder::RoundRobin,
        }
    }
}

/// The name the protocol library knows the leecher group by.
pub(super) const LEECHERS_GROUP: &str = "leechers";

/// The name the protocol library knows the group of everyone else by: every upload is in a
/// group, so that pausing the uploads can hold them all by setting the slots of the groups.
pub(super) const DEFAULT_GROUP: &str = "default";

/// The name the protocol library knows a configured group by. The prefix keeps a group named
/// `leechers` apart from the leecher group.
pub(super) fn library_group_name(name: &str) -> String {
    format!("group:{name}")
}

/// Settings of the uploads (`[uploads]` in `orf.toml`).
///
/// Sizes: `speed_limit*` are KiB/s, `queue_megabytes` is MiB. Zero means no limit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UploadSettings {
    /// Uploads running at once; zero means no cap.
    pub slots: u32,
    /// Total upload speed.
    pub speed_limit: u64,
    /// The speed limit to switch to for a while ("alternative speed").
    pub speed_limit_alt: u64,
    pub strategy: QueueStrategy,
    /// Files one user may have queued.
    pub queue_files: u32,
    /// Megabytes one user may have queued.
    pub queue_megabytes: u64,
    /// Buddies are not held to the queue limits.
    pub buddies_no_limits: bool,
    /// Serve buddies before everybody else (those marked "prioritized" always are).
    pub prioritize_buddies: bool,
    /// What a banned user is told; empty for the standard refusal.
    pub ban_message: String,
    pub geoblock: GeoBlockSettings,
    pub leechers: LeecherSettings,
    /// Named groups of users with their own priority and limits.
    pub groups: BTreeMap<String, GroupSettings>,
}

impl UploadSettings {
    /// The groups whose slots, speed limit and queue order the protocol library enforces, by the
    /// name the policy answers with: the configured groups, and the leechers when they are on.
    #[must_use]
    pub fn enforced_groups(&self) -> Vec<(String, soulseek_rs::UploadGroup)> {
        let group = |limits: GroupLimits| soulseek_rs::UploadGroup {
            // Zero is "no limit", as everywhere in the settings.
            slots: limits
                .slots
                .filter(|slots| *slots > 0)
                .map(|slots| usize::try_from(slots).unwrap_or(usize::MAX)),
            speed_limit: limits
                .speed_limit
                .filter(|kib| *kib > 0)
                .map(|kib| kib.saturating_mul(1024)),
            order: limits.strategy.map(QueueStrategy::order),
        };
        let mut groups: Vec<_> = self
            .groups
            .iter()
            .map(|(name, settings)| (library_group_name(name), group(settings.limits())))
            .collect();
        if self.leechers.enabled {
            groups.push((LEECHERS_GROUP.to_owned(), group(self.leechers.limits())));
        }
        groups.push((DEFAULT_GROUP.to_owned(), group(GroupLimits::default())));
        groups
    }

    /// [`Self::enforced_groups`] with no slot to run in: nothing waiting is offered, and what
    /// waits keeps its place until the groups are set back.
    #[must_use]
    pub fn held_groups(&self) -> Vec<(String, soulseek_rs::UploadGroup)> {
        self.enforced_groups()
            .into_iter()
            .map(|(name, group)| {
                (
                    name,
                    soulseek_rs::UploadGroup {
                        slots: Some(0),
                        ..group
                    },
                )
            })
            .collect()
    }
}

impl Default for UploadSettings {
    fn default() -> Self {
        Self {
            slots: 2,
            speed_limit: 0,
            speed_limit_alt: 0,
            strategy: QueueStrategy::default(),
            queue_files: 0,
            queue_megabytes: 0,
            buddies_no_limits: false,
            prioritize_buddies: false,
            ban_message: String::new(),
            geoblock: GeoBlockSettings::default(),
            leechers: LeecherSettings::default(),
            groups: BTreeMap::new(),
        }
    }
}

/// Refuse users from some countries (not buddies).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GeoBlockSettings {
    pub enabled: bool,
    /// A DB-IP Lite country database (`dbip-country-lite-*.mmdb`).
    pub database: Option<PathBuf>,
    /// Two-letter country codes to refuse.
    pub countries: Vec<String>,
    /// What a blocked user is told; empty for the standard refusal.
    pub message: String,
}

/// Users who share little are served last and with tighter limits. The limits are those of a
/// group (see [`GroupSettings`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LeecherSettings {
    pub enabled: bool,
    /// Fewer shared files than this makes a leecher.
    pub min_files: u32,
    /// Fewer shared folders than this makes a leecher.
    pub min_directories: u32,
    pub priority: Option<i32>,
    pub strategy: Option<QueueStrategy>,
    pub slots: Option<u32>,
    pub speed_limit: Option<u64>,
    pub queue_files: Option<u32>,
    pub queue_megabytes: Option<u64>,
}

impl Default for LeecherSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            min_files: 1,
            min_directories: 1,
            priority: Some(LEECHER_PRIORITY),
            strategy: None,
            slots: Some(1),
            speed_limit: Some(100),
            queue_files: None,
            queue_megabytes: None,
        }
    }
}

impl LeecherSettings {
    #[must_use]
    pub const fn limits(&self) -> GroupLimits {
        GroupLimits {
            priority: self.priority,
            strategy: self.strategy,
            slots: self.slots,
            speed_limit: self.speed_limit,
            queue_files: self.queue_files,
            queue_megabytes: self.queue_megabytes,
        }
    }
}

/// A named group of users with their own rules; a field left out keeps the default group's
/// value. The group's uploads also count against the `[uploads]` slots and speed limit.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GroupSettings {
    pub members: Vec<String>,
    /// Lower is served first.
    pub priority: Option<i32>,
    pub strategy: Option<QueueStrategy>,
    /// Uploads to the group at once.
    pub slots: Option<u32>,
    /// KiB/s for the whole group.
    pub speed_limit: Option<u64>,
    pub queue_files: Option<u32>,
    pub queue_megabytes: Option<u64>,
}

impl GroupSettings {
    #[must_use]
    pub const fn limits(&self) -> GroupLimits {
        GroupLimits {
            priority: self.priority,
            strategy: self.strategy,
            slots: self.slots,
            speed_limit: self.speed_limit,
            queue_files: self.queue_files,
            queue_megabytes: self.queue_megabytes,
        }
    }
}

/// What a group changes about the default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GroupLimits {
    pub priority: Option<i32>,
    pub strategy: Option<QueueStrategy>,
    pub slots: Option<u32>,
    pub speed_limit: Option<u64>,
    pub queue_files: Option<u32>,
    pub queue_megabytes: Option<u64>,
}

/// Priority of the users nobody ranked.
pub const DEFAULT_PRIORITY: i32 = 500;
/// Priority of prioritized buddies. (Server-privileged users are served before others of the
/// same priority by the library.)
pub const PRIVILEGED_PRIORITY: i32 = 100;
/// Priority of leechers, unless the settings say otherwise.
pub const LEECHER_PRIORITY: i32 = 999;
