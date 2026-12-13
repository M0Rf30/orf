// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Searches and the responses they collected, with a retention sweep.

use orf_api::SharedFile;
use rusqlite::{Row, params};

use super::{Store, StoreError, StoreResult, from_db, to_db};

/// Where a search was sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchScope {
    Global,
    Buddies,
    Wishlist,
    Room(String),
    User(String),
}

impl SearchScope {
    fn encode(&self) -> String {
        match self {
            Self::Global => "global".to_owned(),
            Self::Buddies => "buddies".to_owned(),
            Self::Wishlist => "wishlist".to_owned(),
            Self::Room(room) => format!("room:{room}"),
            Self::User(user) => format!("user:{user}"),
        }
    }

    fn decode(text: &str) -> StoreResult<Self> {
        Ok(match text {
            "global" => Self::Global,
            "buddies" => Self::Buddies,
            "wishlist" => Self::Wishlist,
            other => match other.split_once(':') {
                Some(("room", room)) => Self::Room(room.to_owned()),
                Some(("user", user)) => Self::User(user.to_owned()),
                _ => return Err(StoreError::Invalid(format!("search scope '{other}'"))),
            },
        })
    }
}

/// A search to record.
#[derive(Debug, Clone)]
pub struct NewSearch {
    /// The token the protocol identifies it with.
    pub token: u32,
    pub query: String,
    pub scope: SearchScope,
    pub started_at: i64,
}

/// A stored search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchRecord {
    pub id: i64,
    pub token: u32,
    pub query: String,
    pub scope: SearchScope,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub response_count: u64,
    pub file_count: u64,
    pub locked_file_count: u64,
}

/// What one peer answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredResponse {
    pub user: String,
    pub free_slot: bool,
    pub upload_speed: u32,
    pub queue_length: u32,
    pub files: Vec<SharedFile>,
    /// Files the peer shares to buddies or trusted users only.
    pub locked_files: Vec<SharedFile>,
}

/// How long and how many searches to keep.
#[derive(Debug, Clone, Copy, Default)]
pub struct SearchRetention {
    /// Drop searches that started before this.
    pub started_before: Option<i64>,
    /// Keep at most this many of the newest.
    pub keep_latest: Option<u64>,
}

fn search(row: &Row<'_>) -> rusqlite::Result<SearchRecordRaw> {
    Ok(SearchRecordRaw {
        id: row.get(0)?,
        token: row.get::<_, i64>(1)?,
        query: row.get(2)?,
        scope: row.get(3)?,
        started_at: row.get(4)?,
        ended_at: row.get(5)?,
        response_count: from_db(row.get(6)?),
        file_count: from_db(row.get(7)?),
        locked_file_count: from_db(row.get(8)?),
    })
}

struct SearchRecordRaw {
    id: i64,
    token: i64,
    query: String,
    scope: String,
    started_at: i64,
    ended_at: Option<i64>,
    response_count: u64,
    file_count: u64,
    locked_file_count: u64,
}

impl SearchRecordRaw {
    fn into_record(self) -> StoreResult<SearchRecord> {
        Ok(SearchRecord {
            id: self.id,
            token: u32::try_from(self.token).unwrap_or(0),
            query: self.query,
            scope: SearchScope::decode(&self.scope)?,
            started_at: self.started_at,
            ended_at: self.ended_at,
            response_count: self.response_count,
            file_count: self.file_count,
            locked_file_count: self.locked_file_count,
        })
    }
}

const COLUMNS: &str = "id, token, query, scope, started_at, ended_at, response_count, file_count, \
    locked_file_count";

impl Store {
    pub fn insert_search(&self, search: &NewSearch) -> StoreResult<i64> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO searches (token, query, scope, started_at) VALUES (?1, ?2, ?3, ?4)",
            params![
                search.token,
                search.query,
                search.scope.encode(),
                search.started_at
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn finish_search(&self, id: i64, ended_at: i64) -> StoreResult<bool> {
        let changed = self.lock().execute(
            "UPDATE searches SET ended_at = ?2 WHERE id = ?1",
            params![id, ended_at],
        )?;
        Ok(changed > 0)
    }

    pub fn search(&self, id: i64) -> StoreResult<Option<SearchRecord>> {
        let conn = self.lock();
        let mut statement =
            conn.prepare_cached(&format!("SELECT {COLUMNS} FROM searches WHERE id = ?1"))?;
        let raw = statement.query_map([id], search)?.next().transpose()?;
        raw.map(SearchRecordRaw::into_record).transpose()
    }

    /// The searches, newest first.
    pub fn searches(&self, limit: usize) -> StoreResult<Vec<SearchRecord>> {
        let conn = self.lock();
        let mut statement = conn.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM searches ORDER BY id DESC LIMIT ?1"
        ))?;
        let raw = statement
            .query_map([to_db(limit as u64)], search)?
            .collect::<Result<Vec<_>, _>>()?;
        // A row whose scope cannot be read is left out, not allowed to hide the others.
        Ok(raw
            .into_iter()
            .filter_map(|row| match row.into_record() {
                Ok(record) => Some(record),
                Err(error) => {
                    tracing::warn!(%error, "skipping a stored search");
                    None
                }
            })
            .collect())
    }

    /// Adds a response to a search and updates the search's counters. Returns the response id.
    pub fn add_search_response(
        &self,
        search_id: i64,
        response: &StoredResponse,
    ) -> StoreResult<i64> {
        let mut conn = self.lock();
        let transaction = conn.transaction()?;
        transaction.execute(
            "INSERT INTO search_responses (search_id, username, free_slot, upload_speed, \
             queue_length, files, locked_files) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                search_id,
                response.user,
                response.free_slot,
                response.upload_speed,
                response.queue_length,
                serde_json::to_string(&response.files)?,
                serde_json::to_string(&response.locked_files)?,
            ],
        )?;
        let id = transaction.last_insert_rowid();
        transaction.execute(
            "UPDATE searches SET response_count = response_count + 1, \
             file_count = file_count + ?2, locked_file_count = locked_file_count + ?3 \
             WHERE id = ?1",
            params![
                search_id,
                to_db(response.files.len() as u64),
                to_db(response.locked_files.len() as u64)
            ],
        )?;
        transaction.commit()?;
        Ok(id)
    }

    /// The responses of a search in arrival order.
    pub fn search_responses(&self, search_id: i64) -> StoreResult<Vec<StoredResponse>> {
        let conn = self.lock();
        let mut statement = conn.prepare_cached(
            "SELECT username, free_slot, upload_speed, queue_length, files, locked_files \
             FROM search_responses WHERE search_id = ?1 ORDER BY id",
        )?;
        let rows = statement
            .query_map([search_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, bool>(1)?,
                    row.get::<_, u32>(2)?,
                    row.get::<_, u32>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        rows.into_iter()
            .map(
                |(user, free_slot, upload_speed, queue_length, files, locked)| {
                    Ok(StoredResponse {
                        user,
                        free_slot,
                        upload_speed,
                        queue_length,
                        files: serde_json::from_str(&files)?,
                        locked_files: serde_json::from_str(&locked)?,
                    })
                },
            )
            .collect()
    }

    pub fn delete_search(&self, id: i64) -> StoreResult<bool> {
        Ok(self
            .lock()
            .execute("DELETE FROM searches WHERE id = ?1", [id])?
            > 0)
    }

    /// Drops old searches (and their responses). Returns how many went.
    pub fn prune_searches(&self, retention: SearchRetention) -> StoreResult<usize> {
        let conn = self.lock();
        let mut removed = 0;
        if let Some(before) = retention.started_before {
            removed += conn.execute("DELETE FROM searches WHERE started_at < ?1", [before])?;
        }
        if let Some(keep) = retention.keep_latest {
            removed += conn.execute(
                "DELETE FROM searches WHERE id NOT IN \
                 (SELECT id FROM searches ORDER BY id DESC LIMIT ?1)",
                [to_db(keep)],
            )?;
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new(store: &Store, query: &str, at: i64) -> i64 {
        store
            .insert_search(&NewSearch {
                token: 42,
                query: query.into(),
                scope: SearchScope::Global,
                started_at: at,
            })
            .unwrap()
    }

    fn file(path: &str) -> SharedFile {
        SharedFile {
            path: path.into(),
            size: 10,
            bitrate: Some(320),
            duration: None,
            sample_rate: None,
            bit_depth: None,
        }
    }

    #[test]
    fn responses_are_kept_with_their_files_and_counted() {
        let store = Store::open_in_memory().unwrap();
        let id = new(&store, "enya", 1);
        let response = StoredResponse {
            user: "bob".into(),
            free_slot: true,
            upload_speed: 900,
            queue_length: 4,
            files: vec![file("a\\1.mp3"), file("a\\2.mp3")],
            locked_files: vec![file("b\\3.flac")],
        };
        store.add_search_response(id, &response).unwrap();
        store
            .add_search_response(
                id,
                &StoredResponse {
                    files: vec![file("c")],
                    locked_files: vec![],
                    ..response.clone()
                },
            )
            .unwrap();
        let got = store.search_responses(id).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0], response);
        let search = store.search(id).unwrap().unwrap();
        assert_eq!(
            (
                search.response_count,
                search.file_count,
                search.locked_file_count
            ),
            (2, 3, 1)
        );
        assert_eq!(search.token, 42);
        store.finish_search(id, 9).unwrap();
        assert_eq!(store.search(id).unwrap().unwrap().ended_at, Some(9));
    }

    #[test]
    fn scopes_survive_storage() {
        let store = Store::open_in_memory().unwrap();
        for scope in [
            SearchScope::Global,
            SearchScope::Buddies,
            SearchScope::Wishlist,
            SearchScope::Room("my:room".into()),
            SearchScope::User("alice".into()),
        ] {
            let id = store
                .insert_search(&NewSearch {
                    token: 1,
                    query: "q".into(),
                    scope: scope.clone(),
                    started_at: 0,
                })
                .unwrap();
            assert_eq!(store.search(id).unwrap().unwrap().scope, scope);
        }
    }

    #[test]
    fn retention_by_age_and_count_removes_the_responses_too() {
        let store = Store::open_in_memory().unwrap();
        let ids: Vec<_> = (1..=5).map(|at| new(&store, "q", at * 100)).collect();
        for id in &ids {
            store
                .add_search_response(
                    *id,
                    &StoredResponse {
                        user: "u".into(),
                        free_slot: false,
                        upload_speed: 0,
                        queue_length: 0,
                        files: vec![],
                        locked_files: vec![],
                    },
                )
                .unwrap();
        }
        let removed = store
            .prune_searches(SearchRetention {
                started_before: Some(250),
                keep_latest: Some(2),
            })
            .unwrap();
        // Two by age, then one more by count.
        assert_eq!(removed, 3);
        let left: Vec<_> = store.searches(10).unwrap().iter().map(|s| s.id).collect();
        assert_eq!(left, [ids[4], ids[3]]);
        assert!(store.search_responses(ids[0]).unwrap().is_empty());
        let orphans: i64 = store
            .lock()
            .query_row("SELECT COUNT(*) FROM search_responses", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(orphans, 2);
        assert!(store.delete_search(ids[4]).unwrap());
    }
}
