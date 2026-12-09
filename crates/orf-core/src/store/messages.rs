// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Private and room messages.

use rusqlite::{Row, params};

use super::{Store, StoreResult, to_db};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageKind {
    Private,
    Room,
}

impl MessageKind {
    const fn code(self) -> i64 {
        match self {
            Self::Private => 0,
            Self::Room => 1,
        }
    }
}

/// A message to record.
#[derive(Debug, Clone)]
pub struct NewMessage {
    pub kind: MessageKind,
    /// The other party of a private message; the author of a room message.
    pub peer: String,
    pub room: Option<String>,
    pub text: String,
    /// Whether it came to us (as opposed to us sending it).
    pub incoming: bool,
    pub sent_at: i64,
    /// The id the server gave a private message, for acknowledging and dedup.
    pub server_id: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageRecord {
    pub id: i64,
    pub kind: MessageKind,
    pub peer: String,
    pub room: Option<String>,
    pub text: String,
    pub incoming: bool,
    pub sent_at: i64,
    pub server_id: Option<u32>,
    pub read: bool,
}

const COLUMNS: &str = "id, kind, peer, room, text, incoming, sent_at, server_id, is_read";

fn record(row: &Row<'_>) -> rusqlite::Result<MessageRecord> {
    Ok(MessageRecord {
        id: row.get(0)?,
        kind: if row.get::<_, i64>(1)? == 0 {
            MessageKind::Private
        } else {
            MessageKind::Room
        },
        peer: row.get(2)?,
        room: row.get(3)?,
        text: row.get(4)?,
        incoming: row.get(5)?,
        sent_at: row.get(6)?,
        server_id: row
            .get::<_, Option<i64>>(7)?
            .and_then(|id| u32::try_from(id).ok()),
        read: row.get(8)?,
    })
}

impl Store {
    /// Records a message. Our own messages and room messages count as read.
    pub fn insert_message(&self, message: &NewMessage) -> StoreResult<i64> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO messages (kind, peer, room, text, incoming, sent_at, server_id, is_read) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                message.kind.code(),
                message.peer,
                message.room,
                message.text,
                message.incoming,
                message.sent_at,
                message.server_id,
                !(message.incoming && message.kind == MessageKind::Private),
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Whether a private message with this server id is already stored (the server resends
    /// unacknowledged ones after a reconnect).
    pub fn has_server_message(&self, peer: &str, server_id: u32) -> StoreResult<bool> {
        Ok(self.lock().query_row(
            "SELECT EXISTS (SELECT 1 FROM messages WHERE kind = 0 AND peer = ?1 AND server_id = ?2)",
            params![peer, server_id],
            |row| row.get(0),
        )?)
    }

    /// The latest `limit` messages of a private conversation, oldest first.
    pub fn private_messages(&self, peer: &str, limit: usize) -> StoreResult<Vec<MessageRecord>> {
        self.latest("kind = 0 AND peer = ?1", peer, limit)
    }

    /// The latest `limit` messages of a room, oldest first.
    pub fn room_messages(&self, room: &str, limit: usize) -> StoreResult<Vec<MessageRecord>> {
        self.latest("kind = 1 AND room = ?1", room, limit)
    }

    fn latest(&self, filter: &str, key: &str, limit: usize) -> StoreResult<Vec<MessageRecord>> {
        let conn = self.lock();
        let mut statement = conn.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM (SELECT {COLUMNS} FROM messages WHERE {filter} \
             ORDER BY id DESC LIMIT ?2) ORDER BY id"
        ))?;
        let rows = statement.query_map(params![key, to_db(limit as u64)], record)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Marks the conversation with `peer` read; returns how many messages changed.
    pub fn mark_private_read(&self, peer: &str) -> StoreResult<usize> {
        Ok(self.lock().execute(
            "UPDATE messages SET is_read = 1 WHERE kind = 0 AND peer = ?1 AND is_read = 0",
            [peer],
        )?)
    }

    /// Marks one private message read; returns whether it exists.
    pub fn mark_message_read(&self, id: i64) -> StoreResult<bool> {
        Ok(self.lock().execute(
            "UPDATE messages SET is_read = 1 WHERE kind = 0 AND id = ?1",
            [id],
        )? > 0)
    }

    /// Everyone we have a private conversation with, the latest first: the peer, the time of
    /// the last message and how many incoming messages are unread.
    pub fn conversations(&self) -> StoreResult<Vec<(String, i64, u64)>> {
        let conn = self.lock();
        let mut statement = conn.prepare_cached(
            "SELECT peer, MAX(sent_at), SUM(CASE WHEN incoming = 1 AND is_read = 0 THEN 1 ELSE 0 END) \
             FROM messages WHERE kind = 0 GROUP BY peer ORDER BY MAX(id) DESC",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                super::from_db(row.get(2)?),
            ))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Unread incoming private messages per peer.
    pub fn unread_private(&self) -> StoreResult<Vec<(String, u64)>> {
        let conn = self.lock();
        let mut statement = conn.prepare_cached(
            "SELECT peer, COUNT(*) FROM messages WHERE kind = 0 AND is_read = 0 \
             GROUP BY peer ORDER BY MIN(id)",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, super::from_db(row.get(1)?)))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Deletes a private conversation.
    pub fn delete_private_conversation(&self, peer: &str) -> StoreResult<usize> {
        Ok(self
            .lock()
            .execute("DELETE FROM messages WHERE kind = 0 AND peer = ?1", [peer])?)
    }

    /// Deletes messages sent before `before`.
    pub fn prune_messages(&self, before: i64) -> StoreResult<usize> {
        Ok(self
            .lock()
            .execute("DELETE FROM messages WHERE sent_at < ?1", [before])?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn private(
        peer: &str,
        text: &str,
        incoming: bool,
        at: i64,
        server_id: Option<u32>,
    ) -> NewMessage {
        NewMessage {
            kind: MessageKind::Private,
            peer: peer.into(),
            room: None,
            text: text.into(),
            incoming,
            sent_at: at,
            server_id,
        }
    }

    #[test]
    fn a_conversation_comes_back_oldest_first_and_limited_to_the_latest() {
        let store = Store::open_in_memory().unwrap();
        for (i, text) in ["one", "two", "three"].into_iter().enumerate() {
            store
                .insert_message(&private("bob", text, i % 2 == 0, i as i64, None))
                .unwrap();
        }
        store
            .insert_message(&private("carol", "other", true, 9, None))
            .unwrap();
        let texts: Vec<_> = store
            .private_messages("bob", 2)
            .unwrap()
            .into_iter()
            .map(|m| m.text)
            .collect();
        assert_eq!(texts, ["two", "three"]);
    }

    #[test]
    fn unread_counts_cover_incoming_private_messages_until_marked() {
        let store = Store::open_in_memory().unwrap();
        store
            .insert_message(&private("bob", "hi", true, 1, Some(7)))
            .unwrap();
        store
            .insert_message(&private("bob", "again", true, 2, Some(8)))
            .unwrap();
        store
            .insert_message(&private("bob", "mine", false, 3, None))
            .unwrap();
        store
            .insert_message(&NewMessage {
                kind: MessageKind::Room,
                peer: "dan".into(),
                room: Some("nicotine".into()),
                text: "room".into(),
                incoming: true,
                sent_at: 4,
                server_id: None,
            })
            .unwrap();
        assert_eq!(store.unread_private().unwrap(), [("bob".to_owned(), 2)]);
        assert_eq!(store.mark_private_read("bob").unwrap(), 2);
        assert!(store.unread_private().unwrap().is_empty());
        assert!(store.has_server_message("bob", 7).unwrap());
        assert!(!store.has_server_message("bob", 9).unwrap());
        assert!(!store.has_server_message("carol", 7).unwrap());
    }

    #[test]
    fn room_messages_are_per_room_and_pruning_and_deleting_work() {
        let store = Store::open_in_memory().unwrap();
        for (room, at) in [("a", 1), ("a", 2), ("b", 3)] {
            store
                .insert_message(&NewMessage {
                    kind: MessageKind::Room,
                    peer: "x".into(),
                    room: Some(room.into()),
                    text: "t".into(),
                    incoming: true,
                    sent_at: at,
                    server_id: None,
                })
                .unwrap();
        }
        assert_eq!(store.room_messages("a", 10).unwrap().len(), 2);
        assert_eq!(store.prune_messages(3).unwrap(), 2);
        assert_eq!(store.room_messages("b", 10).unwrap().len(), 1);
        store
            .insert_message(&private("bob", "hi", true, 5, None))
            .unwrap();
        assert_eq!(store.delete_private_conversation("bob").unwrap(), 1);
    }
}
