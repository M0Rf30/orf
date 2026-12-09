// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Which share level a user gets.

use std::collections::HashMap;
use std::sync::RwLock;

use super::PermissionLevel;
use crate::store::{Store, StoreResult};

/// Maps a username to the share level they may see.
pub trait AccessLevels: Send + Sync {
    fn level(&self, user: &str) -> PermissionLevel;
}

/// Levels from the buddy list: a trusted buddy sees trusted shares, any other buddy sees buddy
/// shares, everyone else public ones.
///
/// Usernames can be spoofed on Soulseek, so the user's own name always gets the public level,
/// however often it is on the list.
#[derive(Debug, Default)]
pub struct BuddyAccess {
    own_username: Option<String>,
    levels: RwLock<HashMap<String, Buddy>>,
}

#[derive(Debug, Clone, Copy)]
struct Buddy {
    level: PermissionLevel,
    prioritized: bool,
}

impl BuddyAccess {
    #[must_use]
    pub fn new(own_username: Option<&str>) -> Self {
        Self {
            own_username: own_username.map(str::to_owned),
            levels: RwLock::default(),
        }
    }

    /// Replaces the buddy list with what the store has.
    pub fn refresh(&self, store: &Store) -> StoreResult<()> {
        let levels = store
            .users(true)?
            .into_iter()
            .map(|user| {
                let level = if user.trusted {
                    PermissionLevel::Trusted
                } else {
                    PermissionLevel::Buddy
                };
                let buddy = Buddy {
                    level,
                    prioritized: user.prioritized,
                };
                (user.username, buddy)
            })
            .collect();
        *self
            .levels
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = levels;
        Ok(())
    }

    /// Whether the user is on the buddy list (their own name never is).
    #[must_use]
    pub fn is_buddy(&self, user: &str) -> bool {
        self.own_username.as_deref() != Some(user) && self.entry(user).is_some()
    }

    /// Whether the user is a buddy whose uploads are served first.
    #[must_use]
    pub fn is_prioritized(&self, user: &str) -> bool {
        self.own_username.as_deref() != Some(user)
            && self.entry(user).is_some_and(|buddy| buddy.prioritized)
    }

    fn entry(&self, user: &str) -> Option<Buddy> {
        self.levels
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(user)
            .copied()
    }

    /// Sets one user's level; `Public` removes them from the list.
    pub fn set(&self, user: &str, level: PermissionLevel) {
        let mut levels = self
            .levels
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if level == PermissionLevel::Public {
            levels.remove(user);
        } else {
            let prioritized = levels.get(user).is_some_and(|buddy| buddy.prioritized);
            levels.insert(user.to_owned(), Buddy { level, prioritized });
        }
    }
}

impl AccessLevels for BuddyAccess {
    fn level(&self, user: &str) -> PermissionLevel {
        if self.own_username.as_deref() == Some(user) {
            return PermissionLevel::Public;
        }
        self.entry(user)
            .map_or(PermissionLevel::Public, |buddy| buddy.level)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::UserEntry;

    #[test]
    fn levels_follow_the_buddy_list_and_the_own_name_stays_public() {
        let store = Store::open_in_memory().unwrap();
        store.save_user(&UserEntry::buddy("pal")).unwrap();
        store
            .save_user(&UserEntry {
                trusted: true,
                ..UserEntry::buddy("best")
            })
            .unwrap();
        store
            .save_user(&UserEntry {
                buddy: false,
                ..UserEntry::buddy("stranger")
            })
            .unwrap();
        store.save_user(&UserEntry::buddy("me")).unwrap();
        let access = BuddyAccess::new(Some("me"));
        access.refresh(&store).unwrap();
        assert_eq!(access.level("pal"), PermissionLevel::Buddy);
        assert_eq!(access.level("best"), PermissionLevel::Trusted);
        assert_eq!(access.level("stranger"), PermissionLevel::Public);
        assert_eq!(access.level("me"), PermissionLevel::Public);
        access.set("stranger", PermissionLevel::Buddy);
        assert_eq!(access.level("stranger"), PermissionLevel::Buddy);
        access.set("pal", PermissionLevel::Public);
        assert_eq!(access.level("pal"), PermissionLevel::Public);
    }
}
