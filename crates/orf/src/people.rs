// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! `orf buddy`, `ban`, `unban`, `ignore`, `unignore` and `ip-block`: the social lists, edited in
//! the database without logging in. A running `orf serve` reads them again at SIGHUP.

use clap::{Args, Subcommand};
use orf_core::store::{ListKind, Store, UserEntry, now};
use orf_core::uploads::IpRule;

use crate::exit::{Exit, Failure};

#[derive(Debug, Clone, Subcommand)]
pub enum Buddy {
    /// Add a user to the buddy list, or change the flags of one that is on it.
    Add {
        user: String,
        /// A note about them.
        #[arg(long)]
        note: Option<String>,
        /// Let them see trusted folders.
        #[arg(long)]
        trusted: bool,
        /// Serve their uploads first.
        #[arg(long)]
        prioritized: bool,
        /// Tell me when they come online.
        #[arg(long)]
        notify: bool,
        /// Stop serving their uploads first.
        #[arg(long, conflicts_with = "prioritized")]
        no_prioritized: bool,
        /// Stop telling me when they come online.
        #[arg(long, conflicts_with = "notify")]
        no_notify: bool,
    },
    /// Take a user off the buddy list, flags and note included.
    Remove { user: String },
    /// List the buddies: name, flags (trusted, prioritized, notify; `-` for none) and note (tab
    /// separated).
    List,
    /// Set a buddy's note; an empty one clears it.
    Note { user: String, text: String },
    /// Let a buddy see trusted folders, or stop letting them.
    Trust {
        user: String,
        /// Withdraw the trust instead.
        #[arg(long)]
        revoke: bool,
    },
}

/// One of the two lists of users.
#[derive(Debug, Clone, Args)]
pub struct UserList {
    /// The user to add or remove.
    #[arg(required_unless_present = "list", conflicts_with = "list")]
    user: Option<String>,
    /// Print the list instead: user and reason (tab separated).
    #[arg(long)]
    list: bool,
    /// Why; shown to the user when a download is refused (bans) or kept for yourself (ignores).
    #[arg(long, default_value = "", conflicts_with = "list")]
    reason: String,
}

#[derive(Debug, Clone, Subcommand)]
pub enum IpBlock {
    /// Refuse connections from an address, a CIDR block (`10.0.0.0/8`) or an octet pattern
    /// (`192.168.*.*`).
    Add {
        address: String,
        #[arg(long, default_value = "")]
        reason: String,
    },
    /// Lift a block, given as it was added.
    Remove { address: String },
    /// List the blocks: address and reason (tab separated).
    List,
}

fn usage(message: impl Into<String>) -> Failure {
    Failure::new(Exit::Usage, message)
}

fn store_failure(error: orf_core::StoreError) -> Failure {
    Failure::from(orf_core::Error::from(error))
}

pub fn buddy(store: &Store, action: Buddy) -> Result<Vec<String>, Failure> {
    let existing = |user: &str| store.user(user).map_err(store_failure);
    match action {
        Buddy::Add {
            user,
            note,
            trusted,
            prioritized,
            notify,
            no_prioritized,
            no_notify,
        } => {
            let mut entry = existing(&user)?.unwrap_or_else(|| UserEntry::buddy(&user));
            entry.buddy = true;
            entry.trusted |= trusted;
            entry.prioritized = (entry.prioritized || prioritized) && !no_prioritized;
            entry.notify = (entry.notify || notify) && !no_notify;
            if let Some(note) = note {
                entry.note = note;
            }
            store.save_user(&entry).map_err(store_failure)?;
            Ok(vec![format!("{user} is a buddy")])
        }
        Buddy::Remove { user } => {
            let Some(mut entry) = existing(&user)?.filter(|entry| entry.buddy) else {
                return Err(usage(format!("{user} is not a buddy")));
            };
            entry.buddy = false;
            entry.trusted = false;
            entry.prioritized = false;
            entry.notify = false;
            entry.note.clear();
            store.save_user(&entry).map_err(store_failure)?;
            Ok(vec![format!("{user} is no longer a buddy")])
        }
        Buddy::List => Ok(store
            .users(true)
            .map_err(store_failure)?
            .into_iter()
            .map(|entry| {
                let flags: Vec<&str> = [
                    (entry.trusted, "trusted"),
                    (entry.prioritized, "prioritized"),
                    (entry.notify, "notify"),
                ]
                .into_iter()
                .filter_map(|(on, name)| on.then_some(name))
                .collect();
                let flags = if flags.is_empty() {
                    "-".to_owned()
                } else {
                    flags.join(",")
                };
                format!(
                    "{}\t{flags}\t{}",
                    entry.username,
                    crate::commands::flat(&entry.note)
                )
            })
            .collect()),
        Buddy::Note { user, text } => {
            let mut entry = buddy_entry(existing(&user)?, &user)?;
            entry.note = text;
            store.save_user(&entry).map_err(store_failure)?;
            Ok(vec![format!("noted {user}")])
        }
        Buddy::Trust { user, revoke } => {
            let mut entry = buddy_entry(existing(&user)?, &user)?;
            entry.trusted = !revoke;
            store.save_user(&entry).map_err(store_failure)?;
            Ok(vec![if revoke {
                format!("{user} is no longer trusted")
            } else {
                format!("{user} is trusted")
            }])
        }
    }
}

fn buddy_entry(entry: Option<UserEntry>, user: &str) -> Result<UserEntry, Failure> {
    entry
        .filter(|entry| entry.buddy)
        .ok_or_else(|| usage(format!("{user} is not a buddy; add them first")))
}

/// `ban` and `ignore`: adds a user to the list `kind`, or prints the list.
pub fn user_list(store: &Store, kind: ListKind, args: UserList) -> Result<Vec<String>, Failure> {
    if args.list {
        return list(store, kind);
    }
    let user = args.user.unwrap_or_default();
    store
        .add_list_entry(kind, &user, &args.reason, now())
        .map_err(store_failure)?;
    Ok(vec![format!("added {user}")])
}

/// `unban` and `unignore`.
pub fn unlist(store: &Store, kind: ListKind, user: &str) -> Result<Vec<String>, Failure> {
    if store.remove_list_entry(kind, user).map_err(store_failure)? {
        Ok(vec![format!("removed {user}")])
    } else {
        Err(usage(format!("{user} is not on the list")))
    }
}

pub fn ip_block(store: &Store, action: IpBlock) -> Result<Vec<String>, Failure> {
    let kind = ListKind::BannedIps;
    match action {
        IpBlock::Add { address, reason } => {
            address
                .parse::<IpRule>()
                .map_err(|error| usage(error.to_string()))?;
            store
                .add_list_entry(kind, &address, &reason, now())
                .map_err(store_failure)?;
            Ok(vec![format!("blocked {address}")])
        }
        IpBlock::Remove { address } => {
            if store
                .remove_list_entry(kind, &address)
                .map_err(store_failure)?
            {
                Ok(vec![format!("unblocked {address}")])
            } else {
                Err(usage(format!("{address} is not blocked")))
            }
        }
        IpBlock::List => list(store, kind),
    }
}

fn list(store: &Store, kind: ListKind) -> Result<Vec<String>, Failure> {
    Ok(store
        .list_entries(kind)
        .map_err(store_failure)?
        .into_iter()
        .map(|entry| format!("{}\t{}", entry.value, entry.reason))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Store {
        Store::open_in_memory().unwrap()
    }

    fn add(user: &str, note: Option<&str>, trusted: bool) -> Buddy {
        Buddy::Add {
            user: user.into(),
            note: note.map(Into::into),
            trusted,
            prioritized: false,
            notify: false,
            no_prioritized: false,
            no_notify: false,
        }
    }

    #[test]
    fn a_buddy_is_added_noted_trusted_listed_and_removed() {
        let store = store();
        buddy(&store, add("amy", Some("from IRC"), false)).unwrap();
        buddy(&store, add("bob", None, true)).unwrap();
        buddy(
            &store,
            Buddy::Trust {
                user: "amy".into(),
                revoke: false,
            },
        )
        .unwrap();
        buddy(
            &store,
            Buddy::Note {
                user: "bob".into(),
                text: "ripper".into(),
            },
        )
        .unwrap();
        assert_eq!(
            buddy(&store, Buddy::List).unwrap(),
            ["amy\ttrusted\tfrom IRC", "bob\ttrusted\tripper"]
        );

        buddy(
            &store,
            Buddy::Trust {
                user: "amy".into(),
                revoke: true,
            },
        )
        .unwrap();
        buddy(&store, Buddy::Remove { user: "bob".into() }).unwrap();
        assert_eq!(buddy(&store, Buddy::List).unwrap(), ["amy\t-\tfrom IRC"]);
    }

    #[test]
    fn a_buddy_flag_can_be_switched_off_again() {
        let store = store();
        let mut flagged = add("amy", None, false);
        if let Buddy::Add {
            prioritized,
            notify,
            ..
        } = &mut flagged
        {
            *prioritized = true;
            *notify = true;
        }
        buddy(&store, flagged).unwrap();
        let mut off = add("amy", None, false);
        if let Buddy::Add { no_notify, .. } = &mut off {
            *no_notify = true;
        }
        buddy(&store, off).unwrap();
        let amy = store.user("amy").unwrap().unwrap();
        assert!(amy.prioritized && !amy.notify);
    }

    #[test]
    fn adding_a_buddy_again_keeps_what_was_set_unless_it_is_overridden() {
        let store = store();
        buddy(&store, add("amy", Some("n"), true)).unwrap();
        buddy(&store, add("amy", None, false)).unwrap();
        let amy = store.user("amy").unwrap().unwrap();
        assert!(amy.trusted && amy.note == "n");
    }

    #[test]
    fn only_buddies_can_be_noted_trusted_or_removed() {
        let store = store();
        store.touch_user("zed", 1, None).unwrap();
        for action in [
            Buddy::Remove { user: "zed".into() },
            Buddy::Note {
                user: "zed".into(),
                text: "x".into(),
            },
            Buddy::Trust {
                user: "nobody".into(),
                revoke: false,
            },
        ] {
            assert_eq!(buddy(&store, action).unwrap_err().exit, Exit::Usage);
        }
    }

    fn users(user: &str, reason: &str) -> UserList {
        UserList {
            user: Some(user.into()),
            list: false,
            reason: reason.into(),
        }
    }

    #[test]
    fn bans_and_ignores_are_separate_lists() {
        let store = store();
        user_list(&store, ListKind::BannedUsers, users("leech", "no shares")).unwrap();
        user_list(&store, ListKind::IgnoredUsers, users("spam", "")).unwrap();
        let all = |kind| {
            let args = UserList {
                user: None,
                list: true,
                reason: String::new(),
            };
            user_list(&store, kind, args).unwrap()
        };
        assert_eq!(all(ListKind::BannedUsers), ["leech\tno shares"]);
        assert_eq!(all(ListKind::IgnoredUsers), ["spam\t"]);

        unlist(&store, ListKind::BannedUsers, "leech").unwrap();
        assert!(all(ListKind::BannedUsers).is_empty());
        let again = unlist(&store, ListKind::BannedUsers, "leech");
        assert_eq!(again.unwrap_err().exit, Exit::Usage);
    }

    #[test]
    fn ip_blocks_take_addresses_blocks_and_patterns_and_refuse_nonsense() {
        let store = store();
        for address in ["203.0.113.7", "10.0.0.0/8", "192.168.*.*"] {
            ip_block(
                &store,
                IpBlock::Add {
                    address: address.into(),
                    reason: "x".into(),
                },
            )
            .unwrap();
        }
        let bad = ip_block(
            &store,
            IpBlock::Add {
                address: "not-an-ip".into(),
                reason: String::new(),
            },
        );
        assert_eq!(bad.unwrap_err().exit, Exit::Usage);
        assert_eq!(ip_block(&store, IpBlock::List).unwrap().len(), 3);

        ip_block(
            &store,
            IpBlock::Remove {
                address: "10.0.0.0/8".into(),
            },
        )
        .unwrap();
        assert_eq!(ip_block(&store, IpBlock::List).unwrap().len(), 2);
        let gone = ip_block(
            &store,
            IpBlock::Remove {
                address: "10.0.0.0/8".into(),
            },
        );
        assert_eq!(gone.unwrap_err().exit, Exit::Usage);
        // The server-side filter reads exactly these entries.
        let blocked = store.list_entries(ListKind::BannedIps).unwrap();
        assert!(
            blocked
                .iter()
                .all(|entry| entry.value.parse::<IpRule>().is_ok())
        );
    }
}
