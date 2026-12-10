// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the share scanner found: roots and their files with size, mtime and attributes.

use rusqlite::params;

use super::{
    FileAttributes, Store, StoreError, StoreResult, from_db, from_db_opt, to_db, to_db_opt,
};

/// Who may see a share.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    serde::Serialize,
    serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum PermissionLevel {
    #[default]
    Public,
    Buddy,
    Trusted,
}

impl PermissionLevel {
    #[must_use]
    pub const fn code(self) -> i64 {
        match self {
            Self::Public => 0,
            Self::Buddy => 1,
            Self::Trusted => 2,
        }
    }

    fn from_code(code: i64) -> StoreResult<Self> {
        match code {
            0 => Ok(Self::Public),
            1 => Ok(Self::Buddy),
            2 => Ok(Self::Trusted),
            other => Err(StoreError::Invalid(format!("permission level {other}"))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareRootRow {
    pub id: i64,
    /// The virtual folder name peers see.
    pub name: String,
    pub path: String,
    pub level: PermissionLevel,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareFileRow {
    /// Below the root, `/` separated.
    pub rel_path: String,
    pub size: u64,
    /// Seconds since the epoch.
    pub mtime: i64,
    pub attributes: FileAttributes,
}

impl Store {
    /// Adds a share root or, when the path is already one, renames it and changes its level.
    /// Returns its id.
    pub fn upsert_share_root(
        &self,
        name: &str,
        path: &str,
        level: PermissionLevel,
    ) -> StoreResult<i64> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO share_roots (name, path, level) VALUES (?1, ?2, ?3) \
             ON CONFLICT (path) DO UPDATE SET name = ?1, level = ?3",
            params![name, path, level.code()],
        )?;
        Ok(conn.query_row(
            "SELECT id FROM share_roots WHERE path = ?1",
            [path],
            |row| row.get(0),
        )?)
    }

    /// Makes the roots exactly `wanted` (name, path, level) in one transaction: roots whose path is
    /// not listed go with their files, known paths are renamed and re-levelled, new ones added.
    /// Names may be swapped or reused between old and new roots.
    pub fn replace_share_roots(
        &self,
        wanted: &[(String, String, PermissionLevel)],
    ) -> StoreResult<()> {
        let mut conn = self.lock();
        let transaction = conn.transaction()?;
        {
            let mut existing = transaction.prepare("SELECT id, path FROM share_roots")?;
            let rows = existing
                .query_map([], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            for (id, path) in rows {
                if wanted
                    .iter()
                    .any(|(_, wanted_path, _)| *wanted_path == path)
                {
                    // Park the name so no wanted name can collide with a stale one.
                    transaction.execute(
                        "UPDATE share_roots SET name = ?1 WHERE id = ?2",
                        params![format!("\u{1}{id}"), id],
                    )?;
                } else {
                    transaction.execute("DELETE FROM share_roots WHERE id = ?1", [id])?;
                }
            }
        }
        for (name, path, level) in wanted {
            transaction.execute(
                "INSERT INTO share_roots (name, path, level) VALUES (?1, ?2, ?3) \
                 ON CONFLICT (path) DO UPDATE SET name = ?1, level = ?3",
                params![name, path, level.code()],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    pub fn share_roots(&self) -> StoreResult<Vec<ShareRootRow>> {
        let conn = self.lock();
        let mut statement =
            conn.prepare_cached("SELECT id, name, path, level FROM share_roots ORDER BY id")?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get::<_, i64>(3)?))
            })?
            .collect::<Result<Vec<(i64, String, String, i64)>, _>>()?;
        rows.into_iter()
            .map(|(id, name, path, level)| {
                Ok(ShareRootRow {
                    id,
                    name,
                    path,
                    level: PermissionLevel::from_code(level)?,
                })
            })
            .collect()
    }

    /// Removes a root and, with it, every file recorded under it.
    pub fn remove_share_root(&self, id: i64) -> StoreResult<bool> {
        Ok(self
            .lock()
            .execute("DELETE FROM share_roots WHERE id = ?1", [id])?
            > 0)
    }

    pub fn share_files(&self, root_id: i64) -> StoreResult<Vec<ShareFileRow>> {
        let conn = self.lock();
        let mut statement = conn.prepare_cached(
            "SELECT rel_path, size, mtime, bitrate, duration, sample_rate, bit_depth, vbr \
             FROM shared_files WHERE root_id = ?1 ORDER BY rel_path",
        )?;
        let rows = statement.query_map([root_id], |row| {
            Ok(ShareFileRow {
                rel_path: row.get(0)?,
                size: from_db(row.get(1)?),
                mtime: row.get(2)?,
                attributes: FileAttributes {
                    bitrate: from_db_opt(row.get(3)?),
                    duration: from_db_opt(row.get(4)?),
                    sample_rate: from_db_opt(row.get(5)?),
                    bit_depth: from_db_opt(row.get(6)?),
                    vbr: row.get::<_, i64>(7)? != 0,
                },
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Applies a scan's result to a root in one transaction: `upserts` replace or add rows by
    /// path and `removed` paths go.
    pub fn apply_share_changes(
        &self,
        root_id: i64,
        upserts: &[ShareFileRow],
        removed: &[String],
    ) -> StoreResult<()> {
        let mut conn = self.lock();
        let transaction = conn.transaction()?;
        {
            let mut upsert = transaction.prepare_cached(
                "INSERT OR REPLACE INTO shared_files \
                 (root_id, rel_path, size, mtime, bitrate, duration, sample_rate, bit_depth, vbr) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            )?;
            for file in upserts {
                upsert.execute(params![
                    root_id,
                    file.rel_path,
                    to_db(file.size),
                    file.mtime,
                    to_db_opt(file.attributes.bitrate),
                    to_db_opt(file.attributes.duration),
                    to_db_opt(file.attributes.sample_rate),
                    to_db_opt(file.attributes.bit_depth),
                    file.attributes.vbr,
                ])?;
            }
            let mut delete = transaction
                .prepare_cached("DELETE FROM shared_files WHERE root_id = ?1 AND rel_path = ?2")?;
            for path in removed {
                delete.execute(params![root_id, path])?;
            }
        }
        transaction.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, size: u64) -> ShareFileRow {
        ShareFileRow {
            rel_path: path.into(),
            size,
            mtime: 1_700_000_000,
            attributes: FileAttributes {
                bitrate: Some(320),
                duration: Some(180),
                ..FileAttributes::default()
            },
        }
    }

    #[test]
    fn a_root_is_identified_by_its_path() {
        let store = Store::open_in_memory().unwrap();
        let id = store
            .upsert_share_root("Music", "/srv/music", PermissionLevel::Public)
            .unwrap();
        let again = store
            .upsert_share_root("Tunes", "/srv/music", PermissionLevel::Buddy)
            .unwrap();
        assert_eq!(id, again);
        let roots = store.share_roots().unwrap();
        assert_eq!(roots.len(), 1);
        assert_eq!(
            (roots[0].name.as_str(), roots[0].level),
            ("Tunes", PermissionLevel::Buddy)
        );
        assert!(PermissionLevel::Trusted > PermissionLevel::Buddy);
    }

    #[test]
    fn scan_changes_add_replace_and_remove_files() {
        let store = Store::open_in_memory().unwrap();
        let root = store
            .upsert_share_root("M", "/m", PermissionLevel::Public)
            .unwrap();
        store
            .apply_share_changes(
                root,
                &[file("a/1.mp3", 10), file("a/2.mp3", 20), file("b.flac", 30)],
                &[],
            )
            .unwrap();
        store
            .apply_share_changes(root, &[file("a/1.mp3", 11)], &["b.flac".to_owned()])
            .unwrap();
        let files = store.share_files(root).unwrap();
        assert_eq!(
            files
                .iter()
                .map(|f| (f.rel_path.as_str(), f.size))
                .collect::<Vec<_>>(),
            [("a/1.mp3", 11), ("a/2.mp3", 20)]
        );
        assert_eq!(files[0].attributes.bitrate, Some(320));
    }

    #[test]
    fn removing_a_root_removes_its_files() {
        let store = Store::open_in_memory().unwrap();
        let a = store
            .upsert_share_root("A", "/a", PermissionLevel::Public)
            .unwrap();
        let b = store
            .upsert_share_root("B", "/b", PermissionLevel::Trusted)
            .unwrap();
        store.apply_share_changes(a, &[file("x", 1)], &[]).unwrap();
        store.apply_share_changes(b, &[file("y", 1)], &[]).unwrap();
        assert!(store.remove_share_root(a).unwrap());
        assert!(store.share_files(a).unwrap().is_empty());
        assert_eq!(store.share_files(b).unwrap().len(), 1);
    }
}
