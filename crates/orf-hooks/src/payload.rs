// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The fields each event carries, in slskd's JSON (written by hand from its C# types, slskd
//! f373cd3): camelCase, enums as names, flag enums as comma separated names, and absent values
//! left out.

use std::collections::HashSet;
use std::sync::{Mutex, PoisonError};

use orf_core::store::{
    Direction, JobRecord, MessageRecord, TransferRecord, TransferStates, WantRecord,
};
use serde_json::{Map, Value, json};

use crate::ids;
use crate::time;

/// Sets `key` unless the value is absent.
pub fn put<T: Into<Value>>(map: &mut Map<String, Value>, key: &str, value: Option<T>) {
    if let Some(value) = value {
        map.insert(key.to_owned(), value.into());
    }
}

/// The names of `Soulseek.TransferStates`, by ascending value.
const STATE_NAMES: &[(u32, &str)] = &[
    (TransferStates::REQUESTED.0, "Requested"),
    (TransferStates::QUEUED.0, "Queued"),
    (TransferStates::INITIALIZING.0, "Initializing"),
    (TransferStates::IN_PROGRESS.0, "InProgress"),
    (TransferStates::COMPLETED.0, "Completed"),
    (TransferStates::SUCCEEDED.0, "Succeeded"),
    (TransferStates::CANCELLED.0, "Cancelled"),
    (TransferStates::TIMED_OUT.0, "TimedOut"),
    (TransferStates::ERRORED.0, "Errored"),
    (TransferStates::REJECTED.0, "Rejected"),
    (TransferStates::ABORTED.0, "Aborted"),
    (TransferStates::LOCALLY.0, "Locally"),
    (TransferStates::REMOTELY.0, "Remotely"),
];

/// `Completed, Succeeded`: how .NET writes a flags enum.
#[must_use]
pub fn states_string(states: TransferStates) -> String {
    let names: Vec<&str> = STATE_NAMES
        .iter()
        .filter(|(bit, _)| states.0 & bit != 0)
        .map(|(_, name)| *name)
        .collect();
    if names.is_empty() {
        "None".to_owned()
    } else {
        names.join(", ")
    }
}

/// An instant in seconds, as slskd writes it.
#[must_use]
pub fn instant(seconds: i64) -> String {
    time::iso(seconds.saturating_mul(1000))
}

/// `slskd.Transfers.Transfer`.
#[must_use]
pub fn transfer(record: &TransferRecord) -> Value {
    let mut out = Map::new();
    put(&mut out, "batchId", record.batch_id.clone());
    out.insert("id".to_owned(), json!(ids::guid(record.id)));
    out.insert("username".to_owned(), json!(record.username));
    out.insert(
        "direction".to_owned(),
        json!(match record.direction {
            Direction::Download => "Download",
            Direction::Upload => "Upload",
        }),
    );
    out.insert("filename".to_owned(), json!(record.remote_path));
    out.insert("size".to_owned(), json!(record.size));
    out.insert("state".to_owned(), json!(states_string(record.state)));
    out.insert(
        "requestedAt".to_owned(),
        json!(instant(record.requested_at)),
    );
    put(&mut out, "enqueuedAt", record.enqueued_at.map(instant));
    put(&mut out, "startedAt", record.started_at.map(instant));
    put(&mut out, "endedAt", record.ended_at.map(instant));
    out.insert(
        "bytesTransferred".to_owned(),
        json!(record.bytes_transferred),
    );
    #[allow(clippy::cast_precision_loss)]
    let speed = record.average_speed as f64;
    out.insert("averageSpeed".to_owned(), json!(speed));
    put(&mut out, "placeInQueue", record.queue_position);
    put(&mut out, "exception", record.exception.clone());
    out.insert("attempts".to_owned(), json!(1));
    out.insert("removed".to_owned(), json!(false));
    let remaining = record.size.saturating_sub(record.bytes_transferred);
    out.insert("bytesRemaining".to_owned(), json!(remaining));
    if let Some(started) = record.started_at {
        let end = record.ended_at.unwrap_or_else(time::now_secs);
        #[allow(clippy::cast_precision_loss)]
        let elapsed = (end - started).max(0) as f64;
        out.insert("elapsedTime".to_owned(), json!(time::timespan(elapsed)));
    }
    #[allow(clippy::cast_precision_loss)]
    let percent = if record.size == 0 {
        0.0
    } else {
        record.bytes_transferred as f64 / record.size as f64 * 100.0
    };
    out.insert("percentComplete".to_owned(), json!(percent));
    if record.state.contains(TransferStates::IN_PROGRESS) && record.average_speed > 0 {
        #[allow(clippy::cast_precision_loss)]
        let left = remaining as f64 / record.average_speed as f64;
        out.insert("remainingTime".to_owned(), json!(time::timespan(left)));
    }
    Value::Object(out)
}

/// `slskd.Messaging.PrivateMessage`.
#[must_use]
pub fn private_message(record: &MessageRecord, _own: &str) -> Value {
    json!({
        "timestamp": instant(record.sent_at),
        "id": record.id,
        "username": record.peer,
        "direction": if record.incoming { "In" } else { "Out" },
        "message": record.text,
        "isAcknowledged": record.read,
        "wasReplayed": false,
    })
}

/// `slskd.Messaging.RoomMessage`.
#[must_use]
pub fn room_message(record: &MessageRecord, own: &str) -> Value {
    json!({
        "timestamp": instant(record.sent_at),
        "username": record.peer,
        "message": record.text,
        "roomName": record.room.clone().unwrap_or_default(),
        "direction": if record.peer == own { "Out" } else { "In" },
    })
}

/// The directory part of a remote path, with backslash separators.
#[must_use]
pub fn remote_directory(path: &str) -> &str {
    path.rsplit_once(['\\', '/']).map_or("", |(dir, _)| dir)
}

/// The event type and fields of a finished transfer: `DownloadFileComplete` or
/// `UploadFileComplete`.
#[must_use]
pub fn file_complete(record: &TransferRecord) -> (&'static str, Value) {
    let kind = match record.direction {
        Direction::Download => "DownloadFileComplete",
        Direction::Upload => "UploadFileComplete",
    };
    (
        kind,
        json!({
            "localFilename": record.local_path.clone().unwrap_or_default(),
            "remoteFilename": record.remote_path,
            "transfer": transfer(record),
        }),
    )
}

/// The fields of `DownloadDirectoryComplete`.
#[must_use]
pub fn directory_complete(local_directory: &str, remote_directory: &str, user: &str) -> Value {
    json!({
        "localDirectoryName": local_directory,
        "remoteDirectoryName": remote_directory,
        "username": user,
    })
}

/// The fields of `PrivateMessageReceived`.
#[must_use]
pub fn private_message_received(record: &MessageRecord, own: &str) -> Value {
    json!({"message": private_message(record, own)})
}

/// The fields of `RoomMessageReceived`.
#[must_use]
pub fn room_message_received(record: &MessageRecord, own: &str) -> Value {
    json!({"message": room_message(record, own)})
}

/// The fields of `SoulseekClientConnected`.
#[must_use]
pub fn client_connected(address: &str, username: &str) -> Value {
    json!({"address": address, "ipEndPoint": null, "username": username})
}

/// The fields of `SoulseekClientDisconnected`.
#[must_use]
pub fn client_disconnected(message: &str) -> Value {
    json!({"message": message, "exception": null})
}

/// The fields of `WantAdded`.
#[must_use]
pub fn want_fields(want: &WantRecord) -> Value {
    json!({
        "wantId": want.id,
        "kind": want.kind.as_str(),
        "target": want.target,
        "title": want.title,
        "artist": want.artist,
        "date": want.date,
        "enabled": want.enabled,
        "parentId": want.parent_id,
    })
}

/// The fields of the `AutomationJob…` events.
#[must_use]
pub fn job_fields(job: &JobRecord) -> Value {
    json!({
        "jobId": job.id,
        "wantId": job.want_id,
        "kind": job.kind.as_str(),
        "title": job.title,
        "artist": job.artist,
        "date": job.date,
        "stage": job.stage.as_str(),
        "candidate": job.candidate,
        "error": job.error,
        "libraryDir": job.library_dir.as_ref().map(|dir| dir.to_string_lossy().into_owned()),
    })
}

/// How many reported directories are remembered before the memory starts over.
const REPORTED_MAX: usize = 10_000;

/// Which directories were already reported complete, so `DownloadDirectoryComplete` is raised
/// once for each.
#[derive(Debug, Default)]
pub struct DirectoryTracker {
    /// As `user\0batch\0dir`.
    reported: Mutex<HashSet<String>>,
}

/// The key a directory's completion is remembered under: `user\0batch\0dir`.
fn directory_key(record: &TransferRecord) -> String {
    format!(
        "{}\0{}\0{}",
        record.username,
        record.batch_id.as_deref().unwrap_or(""),
        remote_directory(&record.remote_path)
    )
}

impl DirectoryTracker {
    /// A download that starts again makes its folder's completion news again.
    pub fn forget(&self, record: &TransferRecord) {
        self.reported
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&directory_key(record));
    }

    /// The remote directory of `record` when `record` just completed it: every download of the
    /// same user, batch and directory in `downloads` succeeded, and it was not reported before.
    #[must_use]
    pub fn completed(
        &self,
        record: &TransferRecord,
        downloads: &[TransferRecord],
    ) -> Option<String> {
        let remote_dir = remote_directory(&record.remote_path);
        let siblings: Vec<&TransferRecord> = downloads
            .iter()
            .filter(|row| {
                row.username == record.username
                    && remote_directory(&row.remote_path) == remote_dir
                    && row.batch_id == record.batch_id
            })
            .collect();
        if siblings.is_empty() || !siblings.iter().all(|row| row.state.is_succeeded()) {
            return None;
        }
        let mut reported = self.reported.lock().unwrap_or_else(PoisonError::into_inner);
        if reported.len() >= REPORTED_MAX {
            reported.clear();
        }
        reported
            .insert(directory_key(record))
            .then(|| remote_dir.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_are_written_in_value_order() {
        let states = TransferStates::COMPLETED | TransferStates::SUCCEEDED;
        assert_eq!(states_string(states), "Completed, Succeeded");
        assert_eq!(
            states_string(TransferStates::QUEUED | TransferStates::REMOTELY),
            "Queued, Remotely"
        );
        assert_eq!(states_string(TransferStates::NONE), "None");
    }
}
