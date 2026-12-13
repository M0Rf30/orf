// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Bans, ignores and IP lists.

use rusqlite::params;

use super::{Store, StoreResult};

/// Which list an entry belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ListKind {
    /// Users who may not download from us.
    BannedUsers,
    /// Users whose messages and search results we hide.
    IgnoredUsers,
    /// Addresses that may not connect to us. A value is an address, a `*` pattern like
    /// `192.168.*.*`, or a CIDR block.
    BannedIps,
    /// Addresses whose messages we hide.
    IgnoredIps,
    /// Users the leech detector has messaged; they are not messaged again.
    MessagedLeechers,
}

impl ListKind {
    const fn code(self) -> i64 {
        match self {
            Self::BannedUsers => 0,
            Self::IgnoredUsers => 1,
            Self::BannedIps => 2,
            Self::IgnoredIps => 3,
            Self::MessagedLeechers => 4,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListEntry {
    pub value: String,
    pub reason: String,
    pub added_at: i64,
}

impl Store {
    /// Adds a value to a list, replacing its reason if it is already there.
    pub fn add_list_entry(
        &self,
        kind: ListKind,
        value: &str,
        reason: &str,
        at: i64,
    ) -> StoreResult<()> {
        self.lock().execute(
            "INSERT INTO blocklist (kind, value, reason, added_at) VALUES (?1, ?2, ?3, ?4) \
             ON CONFLICT (kind, value) DO UPDATE SET reason = ?3",
            params![kind.code(), value, reason, at],
        )?;
        Ok(())
    }

    pub fn remove_list_entry(&self, kind: ListKind, value: &str) -> StoreResult<bool> {
        Ok(self.lock().execute(
            "DELETE FROM blocklist WHERE kind = ?1 AND value = ?2",
            params![kind.code(), value],
        )? > 0)
    }

    /// The entries of a list in the order they were added.
    pub fn list_entries(&self, kind: ListKind) -> StoreResult<Vec<ListEntry>> {
        let conn = self.lock();
        let mut statement = conn.prepare_cached(
            "SELECT value, reason, added_at FROM blocklist WHERE kind = ?1 ORDER BY added_at, rowid",
        )?;
        let rows = statement.query_map([kind.code()], |row| {
            Ok(ListEntry {
                value: row.get(0)?,
                reason: row.get(1)?,
                added_at: row.get(2)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_four_lists_are_independent() {
        let store = Store::open_in_memory().unwrap();
        store
            .add_list_entry(ListKind::BannedUsers, "leech", "no uploads", 1)
            .unwrap();
        store
            .add_list_entry(ListKind::IgnoredUsers, "leech", "", 2)
            .unwrap();
        store
            .add_list_entry(ListKind::BannedIps, "10.0.*.*", "lan", 3)
            .unwrap();
        assert_eq!(store.list_entries(ListKind::BannedUsers).unwrap().len(), 1);
        assert!(store.list_entries(ListKind::IgnoredIps).unwrap().is_empty());
        assert!(
            store
                .remove_list_entry(ListKind::IgnoredUsers, "leech")
                .unwrap()
        );
        assert_eq!(
            store.list_entries(ListKind::BannedUsers).unwrap()[0].reason,
            "no uploads"
        );
        assert!(
            !store
                .remove_list_entry(ListKind::IgnoredUsers, "leech")
                .unwrap()
        );
    }

    #[test]
    fn adding_twice_updates_the_reason_and_keeps_the_position() {
        let store = Store::open_in_memory().unwrap();
        store
            .add_list_entry(ListKind::BannedIps, "1.1.1.1", "a", 1)
            .unwrap();
        store
            .add_list_entry(ListKind::BannedIps, "2.2.2.2", "b", 2)
            .unwrap();
        store
            .add_list_entry(ListKind::BannedIps, "1.1.1.1", "c", 3)
            .unwrap();
        let entries = store.list_entries(ListKind::BannedIps).unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|e| (e.value.as_str(), e.reason.as_str()))
                .collect::<Vec<_>>(),
            [("1.1.1.1", "c"), ("2.2.2.2", "b")]
        );
    }
}
