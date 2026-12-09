// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The byte ranges of a file that have arrived.

use serde::{Deserialize, Serialize};

/// Sorted, disjoint, non-adjacent half-open ranges `[start, end)`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RangeSet(Vec<(u64, u64)>);

impl RangeSet {
    /// Adds `[start, end)`, merging what it touches.
    pub fn insert(&mut self, start: u64, end: u64) {
        if start >= end {
            return;
        }
        // The first range that ends at or after `start` can touch the new one.
        let first = self.0.partition_point(|&(_, e)| e < start);
        let mut merged = (start, end);
        let mut last = first;
        while let Some(&(s, e)) = self.0.get(last) {
            if s > end {
                break;
            }
            merged = (merged.0.min(s), merged.1.max(e));
            last += 1;
        }
        self.0.splice(first..last, [merged]);
    }

    /// The ranges, in order.
    #[must_use]
    pub fn spans(&self) -> &[(u64, u64)] {
        &self.0
    }

    /// Where the run of bytes that holds `offset` ends; `None` when `offset` has not arrived.
    #[must_use]
    pub fn run_end(&self, offset: u64) -> Option<u64> {
        let at = self.0.partition_point(|&(_, e)| e <= offset);
        self.0
            .get(at)
            .filter(|&&(s, _)| s <= offset)
            .map(|&(_, e)| e)
    }

    /// Whether every byte of `[start, end)` has arrived.
    #[must_use]
    pub fn covers(&self, start: u64, end: u64) -> bool {
        start >= end || self.run_end(start).is_some_and(|run| run >= end)
    }

    /// The first byte below `size` that has not arrived.
    #[must_use]
    pub fn first_gap(&self, size: u64) -> Option<u64> {
        let first = self.run_end(0).unwrap_or(0);
        (first < size).then_some(first)
    }

    /// The first byte at or after `from`, below `size`, that has not arrived.
    #[must_use]
    pub fn first_gap_from(&self, from: u64, size: u64) -> Option<u64> {
        let gap = self.run_end(from).unwrap_or(from);
        (gap < size).then_some(gap)
    }

    /// Bytes that have arrived.
    #[must_use]
    pub fn total(&self) -> u64 {
        self.0.iter().map(|&(s, e)| e - s).sum()
    }

    /// Drops everything at or after `size`.
    pub fn clamp(&mut self, size: u64) {
        self.0.retain(|&(s, _)| s < size);
        if let Some(last) = self.0.last_mut() {
            last.1 = last.1.min(size);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inserts_merge_overlapping_and_adjacent_ranges() {
        let mut set = RangeSet::default();
        set.insert(10, 20);
        set.insert(30, 40);
        set.insert(20, 30);
        assert_eq!(set.0, [(10, 40)]);
        set.insert(0, 5);
        set.insert(3, 12);
        assert_eq!(set.0, [(0, 40)]);
        set.insert(100, 110);
        set.insert(5, 105);
        assert_eq!(set.0, [(0, 110)]);
        assert_eq!(set.total(), 110);
    }

    #[test]
    fn a_run_ends_where_the_next_gap_starts() {
        let mut set = RangeSet::default();
        set.insert(0, 100);
        set.insert(200, 300);
        assert_eq!(set.run_end(0), Some(100));
        assert_eq!(set.run_end(99), Some(100));
        assert_eq!(set.run_end(100), None);
        assert_eq!(set.run_end(250), Some(300));
        assert_eq!(set.first_gap(300), Some(100));
        assert_eq!(set.first_gap_from(150, 300), Some(150));
        assert_eq!(set.first_gap_from(200, 300), None);
        assert!(set.covers(210, 290));
        assert!(!set.covers(90, 110));
    }

    #[test]
    fn a_file_with_a_hole_at_the_start_has_the_gap_at_zero() {
        let mut set = RangeSet::default();
        set.insert(50, 100);
        assert_eq!(set.first_gap(100), Some(0));
        set.insert(0, 50);
        assert_eq!(set.first_gap(100), None);
    }
}
