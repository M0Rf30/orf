// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The `[retention]` sweep: history older than the settings keep goes.

use super::{Direction, SearchRetention, Store, StoreResult, TransferStates};
use crate::settings::RetentionSettings;

const DAY_SECS: i64 = 86_400;

/// The cutoff for a retention of `days`, or none when the setting is 0 (keep forever).
fn cutoff(now: i64, days: u32) -> Option<i64> {
    (days > 0).then(|| now.saturating_sub(i64::from(days).saturating_mul(DAY_SECS)))
}

impl Store {
    /// Deletes searches, finished transfers, messages, events and finished automation jobs older than `settings` keep, as
    /// of `now`. A setting of 0 keeps that kind forever. Returns how many rows went.
    pub fn sweep_retention(&self, settings: &RetentionSettings, now: i64) -> StoreResult<usize> {
        let mut removed = 0;
        if let Some(before) = cutoff(now, settings.searches_days) {
            removed += self.prune_searches(SearchRetention {
                started_before: Some(before),
                keep_latest: None,
            })?;
        }
        if let Some(before) = cutoff(now, settings.transfers_days) {
            for direction in [Direction::Download, Direction::Upload] {
                removed +=
                    self.clear_transfers(direction, TransferStates::COMPLETED, Some(before))?;
            }
        }
        if let Some(before) = cutoff(now, settings.messages_days) {
            removed += self.prune_messages(before)?;
        }
        if let Some(before) = cutoff(now, settings.events_days) {
            removed += self.prune_events(Some(before), None)?;
        }
        if let Some(before) = cutoff(now, settings.jobs_days) {
            removed += self.prune_jobs(before)?;
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_kinds_with_a_retention_are_swept() {
        let store = Store::open_in_memory().unwrap();
        let now = 100 * DAY_SECS;
        let value = serde_json::json!({});
        store
            .append_event("old", &value, now - 10 * DAY_SECS)
            .unwrap();
        store.append_event("new", &value, now - DAY_SECS).unwrap();
        let none = RetentionSettings {
            searches_days: 0,
            transfers_days: 0,
            messages_days: 0,
            events_days: 0,
            jobs_days: 0,
        };
        assert_eq!(store.sweep_retention(&none, now).unwrap(), 0);
        let events = RetentionSettings {
            events_days: 5,
            ..none
        };
        assert_eq!(store.sweep_retention(&events, now).unwrap(), 1);
        assert_eq!(store.events(0, None, 10).unwrap().len(), 1);
    }
}
