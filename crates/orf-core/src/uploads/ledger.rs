// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! What each user has waiting in the upload queue, for the queue limits.
//!
//! The protocol library owns the queue itself (slots, order, repeated requests). The limits
//! need a number the library does not expose to a policy, how much one user has queued, so the
//! policy keeps this ledger: it records a file when it accepts it, and the engine reconciles
//! the ledger with the library's own list whenever an upload changes state.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MIB: u64 = 1024 * 1024;

/// How long a freshly accepted file counts before the library's list must show it waiting:
/// the library queues it right after the policy answers.
const GRACE: Duration = Duration::from_secs(2);

/// What the policy decided for a user: the group they fell in, how they rank, their queue limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadClass {
    /// The group the user fell in: `default`, `leechers` or a configured name.
    pub group: Arc<str>,
    /// The group as the protocol library knows it, for its slots, speed limit and queue order;
    /// none for the default group.
    pub library_group: Option<String>,
    /// Lower is served first. (The protocol library serves higher first; the policy flips the
    /// sign when it answers.)
    pub priority: i32,
    /// Files this user may have queued; zero for no limit.
    pub queue_files: u32,
    /// MiB this user may have queued; zero for no limit.
    pub queue_megabytes: u64,
}

impl UploadClass {
    /// The queued size at which a user is refused, in bytes.
    #[must_use]
    pub const fn queue_bytes(&self) -> u64 {
        self.queue_megabytes.saturating_mul(MIB)
    }
}

/// What a user has waiting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct QueueUsage {
    pub files: u32,
    pub bytes: u64,
}

#[derive(Debug)]
struct Entry {
    user: String,
    virtual_path: String,
    size: u64,
    since: Instant,
}

/// The files users have waiting for an upload slot.
#[derive(Debug, Default)]
pub struct UploadLedger {
    waiting: Mutex<Vec<Entry>>,
}

impl UploadLedger {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Entry>> {
        self.waiting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Notes that a file is queued for a user. Asking again for a file already noted changes
    /// nothing, as the library does not queue it twice either.
    pub fn record(&self, user: &str, virtual_path: &str, size: u64) {
        let mut waiting = self.lock();
        if waiting
            .iter()
            .any(|entry| entry.user == user && entry.virtual_path == virtual_path)
        {
            return;
        }
        waiting.push(Entry {
            user: user.to_owned(),
            virtual_path: virtual_path.to_owned(),
            size,
            since: Instant::now(),
        });
    }

    /// The file is queued for the user.
    #[must_use]
    pub fn contains(&self, user: &str, virtual_path: &str) -> bool {
        self.lock()
            .iter()
            .any(|entry| entry.user == user && entry.virtual_path == virtual_path)
    }

    /// What the user has queued.
    #[must_use]
    pub fn usage(&self, user: &str) -> QueueUsage {
        let mut usage = QueueUsage::default();
        for entry in self.lock().iter().filter(|entry| entry.user == user) {
            usage.files = usage.files.saturating_add(1);
            usage.bytes = usage.bytes.saturating_add(entry.size);
        }
        usage
    }

    /// How many files are waiting, for all users.
    #[must_use]
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }

    /// Forgets the files that are no longer waiting: started, finished, cancelled. `waiting`
    /// is the library's list of `(user, virtual path)` pairs still queued; files accepted a
    /// moment ago stay either way.
    pub fn reconcile<'a>(&self, waiting: impl IntoIterator<Item = (&'a str, &'a str)>) {
        let mut entries = self.lock();
        if entries.is_empty() {
            return;
        }
        let waiting: HashSet<(&str, &str)> = waiting.into_iter().collect();
        let now = Instant::now();
        entries.retain(|entry| {
            now.duration_since(entry.since) < GRACE
                || waiting.contains(&(entry.user.as_str(), entry.virtual_path.as_str()))
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_counts_files_and_bytes_per_user_and_ignores_repeats() {
        let ledger = UploadLedger::new();
        ledger.record("a", "x", 10);
        ledger.record("a", "y", 20);
        ledger.record("a", "x", 10);
        ledger.record("b", "x", 5);
        assert_eq!(
            ledger.usage("a"),
            QueueUsage {
                files: 2,
                bytes: 30
            }
        );
        assert_eq!(ledger.usage("b").files, 1);
        assert!(ledger.contains("b", "x") && !ledger.contains("b", "y"));
    }

    #[test]
    fn reconciling_drops_what_the_library_no_longer_has_waiting_once_the_grace_is_over() {
        let ledger = UploadLedger::new();
        ledger.record("a", "x", 10);
        ledger.reconcile([]);
        assert_eq!(ledger.len(), 1, "a file accepted just now stays");
        for entry in ledger.lock().iter_mut() {
            entry.since -= GRACE;
        }
        ledger.record("a", "y", 10);
        ledger.reconcile([("a", "x")]);
        assert!(ledger.contains("a", "x") && ledger.contains("a", "y"));
        ledger.reconcile([]);
        assert!(!ledger.contains("a", "x") && ledger.contains("a", "y"));
    }
}
