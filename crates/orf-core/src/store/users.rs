// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The user list: buddies with their notes and flags, and when anyone was last seen.

use rusqlite::{Row, params};

use super::{Store, StoreResult};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserEntry {
    pub username: String,
    /// Whether the user is on the buddy list (as opposed to merely remembered).
    pub buddy: bool,
    pub note: String,
    /// Trusted users can see trusted shares.
    pub trusted: bool,
    /// Tell me when they come online.
    pub notify: bool,
    /// Their uploads are served first.
    pub prioritized: bool,
    pub last_seen: Option<i64>,
    /// Two-letter country code.
    pub country: Option<String>,
}

impl UserEntry {
    #[must_use]
    pub fn buddy(username: &str) -> Self {
        Self {
            username: username.to_owned(),
            buddy: true,
            ..Self::default()
        }
    }
}

const COLUMNS: &str = "username, buddy, note, trusted, notify, prioritized, last_seen, country";

fn entry(row: &Row<'_>) -> rusqlite::Result<UserEntry> {
    Ok(UserEntry {
        username: row.get(0)?,
        buddy: row.get(1)?,
        note: row.get(2)?,
        trusted: row.get(3)?,
        notify: row.get(4)?,
        prioritized: row.get(5)?,
        last_seen: row.get(6)?,
        country: row.get(7)?,
    })
}

impl Store {
    /// Inserts or replaces a user.
    pub fn save_user(&self, user: &UserEntry) -> StoreResult<()> {
        self.lock().execute(
            "INSERT INTO users (username, buddy, note, trusted, notify, prioritized, last_seen, country) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) \
             ON CONFLICT (username) DO UPDATE SET buddy = ?2, note = ?3, trusted = ?4, notify = ?5, \
             prioritized = ?6, last_seen = ?7, country = ?8",
            params![
                user.username,
                user.buddy,
                user.note,
                user.trusted,
                user.notify,
                user.prioritized,
                user.last_seen,
                user.country
            ],
        )?;
        Ok(())
    }

    pub fn user(&self, username: &str) -> StoreResult<Option<UserEntry>> {
        let conn = self.lock();
        let mut statement =
            conn.prepare_cached(&format!("SELECT {COLUMNS} FROM users WHERE username = ?1"))?;
        Ok(statement.query_map([username], entry)?.next().transpose()?)
    }

    /// Every remembered user, or only the buddies, by name.
    pub fn users(&self, buddies_only: bool) -> StoreResult<Vec<UserEntry>> {
        let conn = self.lock();
        let mut statement = conn.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM users WHERE (?1 = 0 OR buddy = 1) ORDER BY username COLLATE NOCASE"
        ))?;
        let rows = statement.query_map([buddies_only], entry)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Removes a user from the list entirely.
    pub fn delete_user(&self, username: &str) -> StoreResult<bool> {
        Ok(self
            .lock()
            .execute("DELETE FROM users WHERE username = ?1", [username])?
            > 0)
    }

    /// Notes when a user was seen (and where from), remembering them if they were unknown.
    pub fn touch_user(
        &self,
        username: &str,
        seen_at: i64,
        country: Option<&str>,
    ) -> StoreResult<()> {
        self.lock().execute(
            "INSERT INTO users (username, last_seen, country) VALUES (?1, ?2, ?3) \
             ON CONFLICT (username) DO UPDATE SET last_seen = ?2, country = COALESCE(?3, country)",
            params![username, seen_at, country],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_buddy_keeps_every_flag() {
        let store = Store::open_in_memory().unwrap();
        let alice = UserEntry {
            note: "friend from IRC".into(),
            trusted: true,
            notify: true,
            prioritized: true,
            last_seen: Some(1234),
            country: Some("IT".into()),
            ..UserEntry::buddy("Alice")
        };
        store.save_user(&alice).unwrap();
        assert_eq!(store.user("Alice").unwrap().unwrap(), alice);
        // Saving again replaces rather than duplicating.
        store
            .save_user(&UserEntry {
                trusted: false,
                ..alice.clone()
            })
            .unwrap();
        assert!(!store.user("Alice").unwrap().unwrap().trusted);
        assert_eq!(store.users(false).unwrap().len(), 1);
    }

    #[test]
    fn touching_remembers_strangers_without_making_them_buddies() {
        let store = Store::open_in_memory().unwrap();
        store.save_user(&UserEntry::buddy("bob")).unwrap();
        store.touch_user("bob", 50, Some("DE")).unwrap();
        store.touch_user("bob", 60, None).unwrap();
        store.touch_user("zed", 70, None).unwrap();
        let bob = store.user("bob").unwrap().unwrap();
        assert!(bob.buddy);
        assert_eq!(
            (bob.last_seen, bob.country.as_deref()),
            (Some(60), Some("DE"))
        );
        assert!(!store.user("zed").unwrap().unwrap().buddy);
        let buddies: Vec<_> = store
            .users(true)
            .unwrap()
            .into_iter()
            .map(|u| u.username)
            .collect();
        assert_eq!(buddies, ["bob"]);
        assert_eq!(store.users(false).unwrap().len(), 2);
        assert!(store.delete_user("zed").unwrap());
        assert!(store.user("zed").unwrap().is_none());
    }

    #[test]
    fn the_list_is_sorted_without_regard_to_case() {
        let store = Store::open_in_memory().unwrap();
        for name in ["bob", "Alice", "carol"] {
            store.save_user(&UserEntry::buddy(name)).unwrap();
        }
        let names: Vec<_> = store
            .users(true)
            .unwrap()
            .into_iter()
            .map(|u| u.username)
            .collect();
        assert_eq!(names, ["Alice", "bob", "carol"]);
    }
}
