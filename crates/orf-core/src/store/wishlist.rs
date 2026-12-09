// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The wishlist: searches the server is asked to repeat.

use super::{Store, StoreResult, now};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WishlistEntry {
    pub query: String,
    pub added_at: i64,
    pub last_searched: Option<i64>,
    pub enabled: bool,
}

impl Store {
    /// Adds a wish; returns false if it was there already.
    pub fn add_wish(&self, query: &str) -> StoreResult<bool> {
        self.add_wish_at(query, now())
    }

    pub fn add_wish_at(&self, query: &str, at: i64) -> StoreResult<bool> {
        Ok(self.lock().execute(
            "INSERT OR IGNORE INTO wishlist (query, added_at) VALUES (?1, ?2)",
            rusqlite::params![query, at],
        )? > 0)
    }

    pub fn remove_wish(&self, query: &str) -> StoreResult<bool> {
        Ok(self
            .lock()
            .execute("DELETE FROM wishlist WHERE query = ?1", [query])?
            > 0)
    }

    pub fn set_wish_enabled(&self, query: &str, enabled: bool) -> StoreResult<bool> {
        Ok(self.lock().execute(
            "UPDATE wishlist SET enabled = ?2 WHERE query = ?1",
            rusqlite::params![query, enabled],
        )? > 0)
    }

    pub fn set_wish_searched(&self, query: &str, at: i64) -> StoreResult<bool> {
        Ok(self.lock().execute(
            "UPDATE wishlist SET last_searched = ?2 WHERE query = ?1",
            rusqlite::params![query, at],
        )? > 0)
    }

    /// Every wish in the order it was added.
    pub fn wishlist(&self) -> StoreResult<Vec<WishlistEntry>> {
        let conn = self.lock();
        let mut statement = conn.prepare_cached(
            "SELECT query, added_at, last_searched, enabled FROM wishlist ORDER BY added_at, rowid",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(WishlistEntry {
                query: row.get(0)?,
                added_at: row.get(1)?,
                last_searched: row.get(2)?,
                enabled: row.get(3)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wishes_are_unique_and_keep_their_state() {
        let store = Store::open_in_memory().unwrap();
        assert!(store.add_wish_at("a", 1).unwrap());
        assert!(store.add_wish_at("b", 2).unwrap());
        assert!(!store.add_wish_at("a", 3).unwrap());
        store.set_wish_enabled("a", false).unwrap();
        store.set_wish_searched("b", 99).unwrap();
        let wishes = store.wishlist().unwrap();
        assert_eq!(
            wishes[0],
            WishlistEntry {
                query: "a".into(),
                added_at: 1,
                last_searched: None,
                enabled: false
            }
        );
        assert_eq!(wishes[1].last_searched, Some(99));
        assert!(wishes[1].enabled);
        assert!(store.remove_wish("a").unwrap());
        assert!(!store.set_wish_enabled("a", true).unwrap());
        assert_eq!(store.wishlist().unwrap().len(), 1);
    }
}
