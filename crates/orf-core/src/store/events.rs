// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The event log: what happened, as JSON, for the API and the automation hooks.

use rusqlite::params;

use super::{Store, StoreResult, to_db};

#[derive(Debug, Clone, PartialEq)]
pub struct EventRecord {
    pub id: i64,
    pub at: i64,
    pub kind: String,
    pub data: serde_json::Value,
}

impl Store {
    pub fn append_event(&self, kind: &str, data: &serde_json::Value, at: i64) -> StoreResult<i64> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO events (at, kind, data) VALUES (?1, ?2, ?3)",
            params![at, kind, serde_json::to_string(data)?],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Events with an id above `after`, oldest first; `kind` narrows them.
    pub fn events(
        &self,
        after: i64,
        kind: Option<&str>,
        limit: usize,
    ) -> StoreResult<Vec<EventRecord>> {
        let conn = self.lock();
        let mut statement = conn.prepare_cached(
            "SELECT id, at, kind, data FROM events WHERE id > ?1 AND (?2 IS NULL OR kind = ?2) \
             ORDER BY id LIMIT ?3",
        )?;
        let rows = statement
            .query_map(params![after, kind, to_db(limit as u64)], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get::<_, String>(3)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        rows.into_iter()
            .map(|(id, at, kind, data)| {
                Ok(EventRecord {
                    id,
                    at,
                    kind,
                    data: serde_json::from_str(&data)?,
                })
            })
            .collect()
    }

    /// The newest events first: `limit` of them, after skipping the `offset` newest.
    pub fn events_newest(&self, offset: usize, limit: usize) -> StoreResult<Vec<EventRecord>> {
        let conn = self.lock();
        let mut statement = conn.prepare_cached(
            "SELECT id, at, kind, data FROM events ORDER BY id DESC LIMIT ?1 OFFSET ?2",
        )?;
        let rows = statement
            .query_map(params![to_db(limit as u64), to_db(offset as u64)], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get::<_, String>(3)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        rows.into_iter()
            .map(|(id, at, kind, data)| {
                Ok(EventRecord {
                    id,
                    at,
                    kind,
                    data: serde_json::from_str(&data)?,
                })
            })
            .collect()
    }

    /// How many events are recorded.
    pub fn count_events(&self) -> StoreResult<u64> {
        let conn = self.lock();
        Ok(super::from_db(conn.query_row(
            "SELECT COUNT(*) FROM events",
            [],
            |row| row.get(0),
        )?))
    }

    /// Drops events older than `before` and keeps at most `keep_latest` of the rest.
    pub fn prune_events(
        &self,
        before: Option<i64>,
        keep_latest: Option<u64>,
    ) -> StoreResult<usize> {
        let conn = self.lock();
        let mut removed = 0;
        if let Some(before) = before {
            removed += conn.execute("DELETE FROM events WHERE at < ?1", [before])?;
        }
        if let Some(keep) = keep_latest {
            removed += conn.execute(
                "DELETE FROM events WHERE id NOT IN (SELECT id FROM events ORDER BY id DESC LIMIT ?1)",
                [to_db(keep)],
            )?;
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn events_page_by_id_and_filter_by_kind() {
        let store = Store::open_in_memory().unwrap();
        let first = store
            .append_event("DownloadFileComplete", &json!({"user": "bob"}), 1)
            .unwrap();
        store
            .append_event("PrivateMessageReceived", &json!(null), 2)
            .unwrap();
        store
            .append_event(
                "DownloadFileComplete",
                &json!({"user": "eve", "n": [1, 2]}),
                3,
            )
            .unwrap();
        let all = store.events(0, None, 10).unwrap();
        assert_eq!(all.len(), 3);
        assert_eq!(all[2].data, json!({"user": "eve", "n": [1, 2]}));
        assert_eq!(
            store.events(first, None, 1).unwrap()[0].kind,
            "PrivateMessageReceived"
        );
        assert_eq!(
            store
                .events(0, Some("DownloadFileComplete"), 10)
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn pruning_by_age_and_count() {
        let store = Store::open_in_memory().unwrap();
        for at in 1..=6 {
            store.append_event("e", &json!(at), at).unwrap();
        }
        assert_eq!(store.prune_events(Some(3), Some(2)).unwrap(), 4);
        let left: Vec<_> = store
            .events(0, None, 10)
            .unwrap()
            .into_iter()
            .map(|e| e.at)
            .collect();
        assert_eq!(left, [5, 6]);
    }
}
