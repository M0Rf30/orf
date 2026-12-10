//! Who may download from us, and in which order.
//!
//! [`StandardUploadPolicy`] implements the protocol library's [`soulseek_rs::UploadPolicy`]. For
//! each queued file it refuses banned users and addresses and blocked countries, refuses a
//! user who already has more queued than the limits allow, and ranks an accepted file:
//! prioritized buddies first, leechers last. The library owns the queue itself: the slots, the
//! order among equals (see [`QueueStrategy`]) and the server-privileged users, who go before
//! other users of the same rank.
//!
//! orf's settings number priorities lower-first (`100` privileged, `500` default, `999`
//! leecher); the library serves higher numbers first, so the policy answers with the negated
//! number.

mod filter;
mod geo;
mod ledger;
mod settings;

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, RwLock};

use soulseek_rs::{RefuseReason, UploadDecision};

pub use filter::{BadIpRule, IpRule, NetworkFilter};
pub use geo::{CountryLookup, GeoBlock, GeoError, MmdbCountries};
pub use ledger::{QueueUsage, UploadClass, UploadLedger};
use settings::{DEFAULT_GROUP, LEECHERS_GROUP, library_group_name};

pub use settings::{
    DEFAULT_PRIORITY, GeoBlockSettings, GroupLimits, GroupSettings, LEECHER_PRIORITY,
    LeecherSettings, PRIVILEGED_PRIORITY, QueueStrategy, UploadSettings,
};

use crate::shares::BuddyAccess;

/// Opens the geo-block the settings ask for: none when it is off or has nothing to block.
pub fn geoblock_from_settings(settings: &GeoBlockSettings) -> Result<Option<GeoBlock>, GeoError> {
    match (
        &settings.database,
        settings.enabled && !settings.countries.is_empty(),
    ) {
        (Some(path), true) => GeoBlock::open(path, &settings.countries).map(Some),
        _ => Ok(None),
    }
}

/// How many users' statistics the policy keeps. Any peer that asks for a file is looked up, so
/// the table is bounded: when it is full it starts over, and the users still around are asked
/// about again the next time they ask for something.
const MAX_PEERS: usize = 4096;

#[derive(Debug, Clone, Copy)]
struct PeerShares {
    files: u32,
    directories: u32,
}

/// orf's upload policy: lists, geo-block, queue limits, groups and priorities.
pub struct StandardUploadPolicy {
    settings: UploadSettings,
    filter: Arc<NetworkFilter>,
    buddies: Arc<BuddyAccess>,
    ledger: Arc<UploadLedger>,
    geoblock: Option<GeoBlock>,
    peers: RwLock<HashMap<String, PeerShares>>,
    /// Users the leecher rules could not judge for lack of their stats.
    unknown: Mutex<HashSet<String>>,
}

impl std::fmt::Debug for StandardUploadPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StandardUploadPolicy")
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

fn custom(message: &str) -> RefuseReason {
    if message.trim().is_empty() {
        RefuseReason::Banned
    } else {
        RefuseReason::Other(message.to_owned())
    }
}

impl StandardUploadPolicy {
    #[must_use]
    pub fn new(
        settings: UploadSettings,
        filter: Arc<NetworkFilter>,
        buddies: Arc<BuddyAccess>,
        ledger: Arc<UploadLedger>,
    ) -> Self {
        Self {
            settings,
            filter,
            buddies,
            ledger,
            geoblock: None,
            peers: RwLock::default(),
            unknown: Mutex::default(),
        }
    }

    #[must_use]
    pub fn with_geoblock(mut self, geoblock: Option<GeoBlock>) -> Self {
        self.geoblock = geoblock;
        self
    }

    #[must_use]
    pub fn ledger(&self) -> &Arc<UploadLedger> {
        &self.ledger
    }

    /// Records how much a peer shares (from the server's user stats); leecher rules use it.
    pub fn set_peer_shares(&self, user: &str, files: u32, directories: u32) {
        let mut peers = self
            .peers
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if peers.len() >= MAX_PEERS && !peers.contains_key(user) {
            peers.clear();
        }
        peers.insert(user.to_owned(), PeerShares { files, directories });
    }

    /// The users the leecher rules have met without knowing how much they share, once each:
    /// ask the server about them and report back with [`StandardUploadPolicy::set_peer_shares`].
    pub fn take_unknown_peers(&self) -> Vec<String> {
        std::mem::take(
            &mut *self
                .unknown
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
        .into_iter()
        .collect()
    }

    /// The user shares less than the leecher thresholds ask. A user whose stats are unknown
    /// is not a leecher, and neither is a buddy.
    #[must_use]
    pub fn is_leecher(&self, user: &str) -> bool {
        let leechers = &self.settings.leechers;
        if !leechers.enabled || self.buddies.is_buddy(user) {
            return false;
        }
        self.peers
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(user)
            .is_some_and(|peer| {
                peer.files < leechers.min_files || peer.directories < leechers.min_directories
            })
    }

    /// The group, priority and limits that apply to `user`.
    #[must_use]
    pub fn class_of(&self, user: &str) -> UploadClass {
        let settings = &self.settings;
        let (name, library_group, limits) = if let Some((name, group)) = settings
            .groups
            .iter()
            .find(|(_, group)| group.members.iter().any(|member| member == user))
        {
            (
                name.as_str(),
                Some(library_group_name(name)),
                group.limits(),
            )
        } else if self.is_leecher(user) {
            (
                LEECHERS_GROUP,
                Some(LEECHERS_GROUP.to_owned()),
                settings.leechers.limits(),
            )
        } else {
            (
                "default",
                Some(DEFAULT_GROUP.to_owned()),
                GroupLimits::default(),
            )
        };
        let mut priority = limits.priority.unwrap_or(DEFAULT_PRIORITY);
        if self.buddies.is_prioritized(user)
            || (settings.prioritize_buddies && self.buddies.is_buddy(user))
        {
            priority = priority.min(PRIVILEGED_PRIORITY);
        }
        UploadClass {
            group: name.into(),
            library_group,
            priority,
            queue_files: limits.queue_files.unwrap_or(settings.queue_files),
            queue_megabytes: limits.queue_megabytes.unwrap_or(settings.queue_megabytes),
        }
    }
}

impl StandardUploadPolicy {
    fn judge(
        &self,
        user: &str,
        ip: Option<IpAddr>,
        virtual_path: &str,
        size: u64,
    ) -> UploadDecision {
        use UploadDecision::{Accept, Refuse};
        let buddy = self.buddies.is_buddy(user);
        if self.filter.is_banned(user, ip) {
            return Refuse(custom(&self.settings.ban_message));
        }
        if !buddy
            && let (Some(geoblock), Some(ip)) = (&self.geoblock, ip)
            && geoblock.blocks(ip)
        {
            return Refuse(custom(&self.settings.geoblock.message));
        }
        if self.settings.leechers.enabled
            && !buddy
            && !self
                .peers
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains_key(user)
        {
            self.unknown
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(user.to_owned());
        }
        let class = self.class_of(user);
        // The library queues a file asked for twice only once; the ledger must not count it
        // twice either, nor refuse it for the room it already takes.
        if !self.ledger.contains(user, virtual_path) && !(buddy && self.settings.buddies_no_limits)
        {
            let usage = self.ledger.usage(user);
            if class.queue_files > 0 && usage.files >= class.queue_files {
                return Refuse(RefuseReason::TooManyFiles);
            }
            if class.queue_megabytes > 0 && usage.bytes >= class.queue_bytes() {
                return Refuse(RefuseReason::TooManyMegabytes);
            }
        }
        self.ledger.record(user, virtual_path, size);
        Accept {
            priority: class.priority.saturating_neg(),
            group: class.library_group,
        }
    }
}

impl soulseek_rs::UploadPolicy for StandardUploadPolicy {
    /// Runs on the library's dispatch thread, so it must not panic: the code in this module
    /// cannot (the crate denies indexing, `unwrap` and `expect`), but the geo-block database
    /// and the address rules are parsed by other crates. A panic anywhere inside refuses the
    /// request instead of ending the dispatch loop.
    fn decide(
        &self,
        user: &str,
        ip: Option<IpAddr>,
        virtual_path: &str,
        size: u64,
    ) -> UploadDecision {
        catch_unwind(AssertUnwindSafe(|| {
            self.judge(user, ip, virtual_path, size)
        }))
        .unwrap_or_else(|_| {
            tracing::error!(user, "the upload policy panicked; refusing the request");
            UploadDecision::Refuse(RefuseReason::Other("Internal error".to_owned()))
        })
    }
}

#[cfg(test)]
mod tests;
