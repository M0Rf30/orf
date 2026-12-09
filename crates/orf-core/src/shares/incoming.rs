// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Which incoming searches are answered: the text filters and the cap on searches in flight.

use std::sync::atomic::{AtomicU32, Ordering};

use regex::RegexSet;

use crate::settings::SearchSettings;

/// `[search]`'s `incoming_filters` and `incoming_concurrency`.
#[derive(Debug)]
pub(super) struct IncomingSearches {
    filters: RegexSet,
    /// Zero for no cap.
    concurrency: u32,
    in_flight: AtomicU32,
}

/// A search being answered; frees its place when dropped.
pub(super) struct Admission<'a>(Option<&'a AtomicU32>);

impl Drop for Admission<'_> {
    fn drop(&mut self) {
        if let Some(in_flight) = self.0 {
            in_flight.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

impl Default for IncomingSearches {
    fn default() -> Self {
        Self {
            filters: RegexSet::empty(),
            concurrency: 0,
            in_flight: AtomicU32::new(0),
        }
    }
}

impl IncomingSearches {
    pub(super) fn new(settings: &SearchSettings) -> Result<Self, regex::Error> {
        Ok(Self {
            filters: RegexSet::new(&settings.incoming_filters)?,
            concurrency: settings.incoming_concurrency,
            in_flight: AtomicU32::new(0),
        })
    }

    /// A place to answer `query` in, or `None` when a filter matches it or too many searches
    /// are being answered already.
    pub(super) fn admit(&self, query: &str) -> Option<Admission<'_>> {
        if self.filters.is_match(query) {
            return None;
        }
        if self.concurrency == 0 {
            return Some(Admission(None));
        }
        if self.in_flight.fetch_add(1, Ordering::AcqRel) >= self.concurrency {
            self.in_flight.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        Some(Admission(Some(&self.in_flight)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(filters: &[&str], concurrency: u32) -> SearchSettings {
        SearchSettings {
            incoming_filters: filters.iter().map(|f| (*f).to_owned()).collect(),
            incoming_concurrency: concurrency,
            ..SearchSettings::default()
        }
    }

    #[test]
    fn a_search_matching_a_filter_is_not_answered() {
        let incoming = IncomingSearches::new(&settings(&["(?i)^xxx"], 0)).unwrap();
        assert!(incoming.admit("XXX stuff").is_none());
        assert!(incoming.admit("enya").is_some());
        assert!(IncomingSearches::new(&settings(&["("], 0)).is_err());
    }

    #[test]
    fn searches_beyond_the_concurrency_cap_are_dropped_until_one_ends() {
        let incoming = IncomingSearches::new(&settings(&[], 2)).unwrap();
        let first = incoming.admit("a");
        let _second = incoming.admit("b");
        assert!(first.is_some());
        assert!(incoming.admit("c").is_none());
        drop(first);
        assert!(incoming.admit("c").is_some());
    }
}
