// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! One-time migration from Nicotine+ and slskd: their settings become `orf.toml` keys, and
//! their buddies, ban lists, wishlist and transfer history become rows of the store.
//!
//! An importer reads files and returns an [`Imported`]; nothing is written until the caller
//! saves its [`Config`](crate::Config) with [`write_config`] and calls [`Imported::apply`].

pub mod nicotine;
mod pyliteral;
pub mod slskd;

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::config::Config;
use crate::error::ConfigError;
use crate::store::{Direction, ListKind, NewTransfer, Store, StoreError, UserEntry};

/// Why an import failed.
#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    #[error("cannot read {}: {source}", path.display())]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("cannot write {}: {source}", path.display())]
    Write {
        path: PathBuf,
        source: std::io::Error,
    },
    /// The file is not in the format the source program writes.
    #[error("{what}: {reason}")]
    Format { what: String, reason: String },
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// One entry of a ban or ignore list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListItem {
    pub kind: ListKind,
    pub value: String,
    pub reason: String,
}

/// What an importer found.
#[derive(Debug, Clone, Default)]
pub struct Imported {
    /// The settings, the base the importer was given with its changes.
    pub config: Config,
    pub users: Vec<UserEntry>,
    pub list_entries: Vec<ListItem>,
    pub wishlist: Vec<String>,
    pub transfers: Vec<NewTransfer>,
    /// What could not be carried over, in words for the user.
    pub notes: Vec<String>,
}

/// How many rows [`Imported::apply`] added; what the store already had is not counted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImportCounts {
    pub users: usize,
    pub list_entries: usize,
    pub wishlist: usize,
    pub transfers: usize,
}

impl Imported {
    /// Writes the rows into `store`. Running it twice adds nothing the second time, and a
    /// buddy the store already knows keeps the flags it has.
    pub fn apply(&self, store: &Store, at: i64) -> Result<ImportCounts, StoreError> {
        let mut counts = ImportCounts::default();
        for user in &self.users {
            // A user merely remembered (seen, not a buddy) takes the imported buddy entry.
            let mut entry = user.clone();
            match store.user(&user.username)? {
                Some(known) if known.buddy || !user.buddy => continue,
                Some(known) => {
                    entry.last_seen = entry.last_seen.or(known.last_seen);
                    entry.country = entry.country.or(known.country);
                }
                None => {}
            }
            store.save_user(&entry)?;
            counts.users += 1;
        }
        for entry in &self.list_entries {
            let known = store
                .list_entries(entry.kind)?
                .iter()
                .any(|known| known.value == entry.value);
            store.add_list_entry(entry.kind, &entry.value, &entry.reason, at)?;
            counts.list_entries += usize::from(!known);
        }
        for query in &self.wishlist {
            counts.wishlist += usize::from(store.add_wish_at(query, at)?);
        }
        let mut known: HashSet<(bool, String, String, u64)> = HashSet::new();
        for direction in [Direction::Download, Direction::Upload] {
            for record in store.transfers(direction, None)? {
                known.insert((
                    direction == Direction::Download,
                    record.username,
                    record.remote_path,
                    record.size,
                ));
            }
        }
        for transfer in &self.transfers {
            let key = (
                transfer.direction == Direction::Download,
                transfer.username.clone(),
                transfer.remote_path.clone(),
                transfer.size,
            );
            if known.insert(key) {
                store.insert_transfer(transfer)?;
                counts.transfers += 1;
            }
        }
        Ok(counts)
    }
}

/// The settings an import starts from: the file's own, without the environment, so that
/// writing the result back does not bake variables into the file; the defaults when the file
/// does not exist.
pub fn load_base(path: &Path) -> Result<Config, ImportError> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Config::from_sources(Some(&text), &|_| None)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(source) => Err(ImportError::Read {
            path: path.to_owned(),
            source,
        }),
    }
}

/// Saves `config` as the settings file at `path`, readable by its owner only because it may
/// hold the password. A file that is there is kept as `<name>.bak`.
pub fn write_config(path: &Path, config: &Config) -> Result<(), ImportError> {
    use std::io::Write as _;

    let write_error = |source| ImportError::Write {
        path: path.to_owned(),
        source,
    };
    let text = config.to_toml()?;
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent).map_err(write_error)?;
    }
    if path.exists() {
        let mut backup = path.as_os_str().to_owned();
        backup.push(".bak");
        std::fs::copy(path, backup).map_err(write_error)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(write_error)?;
    #[cfg(unix)]
    {
        // The mode above only applies to a file this call creates.
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(write_error)?;
    }
    file.write_all(text.as_bytes()).map_err(write_error)
}

const fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Seconds since the epoch of a civil date and time, taken as UTC; none when it is not a
/// real date.
pub(crate) fn epoch_seconds(
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
) -> Option<i64> {
    if !(1..=12).contains(&month)
        || !(1..=days_in_month(year, month)).contains(&day)
        || !(0..24).contains(&hour)
        || !(0..60).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }
    // Days from civil, after Howard Hinnant.
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let shifted_month = (month + 9) % 12;
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    Some(days * 86_400 + hour * 3600 + minute * 60 + second)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_dates_become_epoch_seconds() {
        assert_eq!(epoch_seconds(1970, 1, 1, 0, 0, 0), Some(0));
        assert_eq!(epoch_seconds(2000, 3, 1, 0, 0, 0), Some(951_868_800));
        assert_eq!(epoch_seconds(2024, 2, 29, 12, 30, 15), Some(1_709_209_815));
        assert_eq!(epoch_seconds(2026, 13, 1, 0, 0, 0), None);
        assert_eq!(epoch_seconds(2024, 2, 31, 0, 0, 0), None);
        assert_eq!(epoch_seconds(2023, 2, 29, 0, 0, 0), None);
        assert_eq!(epoch_seconds(2024, 4, 31, 0, 0, 0), None);
    }

    #[test]
    fn apply_is_idempotent_and_keeps_known_buddies() {
        let store = Store::open_in_memory().unwrap();
        let mut known = UserEntry::buddy("alice");
        known.note = "mine".into();
        store.save_user(&known).unwrap();
        let mut imported = Imported::default();
        let mut alice = UserEntry::buddy("alice");
        alice.note = "theirs".into();
        imported.users = vec![alice, UserEntry::buddy("bob")];
        imported.list_entries = vec![ListItem {
            kind: ListKind::BannedUsers,
            value: "mallory".into(),
            reason: String::new(),
        }];
        imported.wishlist = vec!["aphex twin".into()];
        imported.transfers = vec![NewTransfer::new(
            Direction::Download,
            "bob",
            "a\\b.flac",
            10,
        )];
        let first = imported.apply(&store, 100).unwrap();
        assert_eq!(
            first,
            ImportCounts {
                users: 1,
                list_entries: 1,
                wishlist: 1,
                transfers: 1
            }
        );
        assert_eq!(
            imported.apply(&store, 200).unwrap(),
            ImportCounts::default()
        );
        assert_eq!(store.user("alice").unwrap().unwrap().note, "mine");
        assert_eq!(store.transfers(Direction::Download, None).unwrap().len(), 1);
    }

    #[test]
    fn the_written_file_is_private_and_the_old_one_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("orf.toml");
        let mut config = Config::default();
        config.profile.description = "one".into();
        write_config(&path, &config).unwrap();
        config.profile.description = "two".into();
        write_config(&path, &config).unwrap();
        assert!(std::fs::read_to_string(&path).unwrap().contains("two"));
        let backup = dir.path().join("sub").join("orf.toml.bak");
        assert!(std::fs::read_to_string(backup).unwrap().contains("one"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "{mode:o}");
        }
        assert_eq!(load_base(&path).unwrap().profile.description, "two");
        assert_eq!(
            load_base(&dir.path().join("missing.toml")).unwrap(),
            Config::default()
        );
    }
}
