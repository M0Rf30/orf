// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! slskd's JSON, written by hand from its C# types (slskd f373cd3): camelCase, enums as
//! names, flag enums as comma separated names, and absent values left out.

use orf_api::SharedFile;
use orf_core::store::{Direction, MessageRecord, StoredResponse, TransferRecord, TransferStates};
use serde_json::{Map, Value, json};

use crate::searches::SearchEntry;
use crate::time;

/// Sets `key` unless the value is absent.
fn put<T: Into<Value>>(map: &mut Map<String, Value>, key: &str, value: Option<T>) {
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
fn instant(seconds: i64) -> String {
    time::iso(seconds.saturating_mul(1000))
}

/// `slskd.Transfers.Transfer`.
#[must_use]
pub fn transfer(record: &TransferRecord) -> Value {
    let mut out = Map::new();
    put(&mut out, "batchId", record.batch_id.clone());
    out.insert("id".to_owned(), json!(crate::ids::guid(record.id)));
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

/// The extension of a file name, without the dot.
fn extension(name: &str) -> &str {
    let base = name.rsplit(['\\', '/']).next().unwrap_or(name);
    base.rsplit_once('.').map_or("", |(_, ext)| ext)
}

/// The base name of a remote path.
#[must_use]
pub fn base_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// `Soulseek.File` with the name it has in the listing.
fn soulseek_file(name: &str, file: &SharedFile, locked: Option<bool>) -> Value {
    let mut out = Map::new();
    let mut attributes = Vec::new();
    // The attribute types and numbers Soulseek.NET uses.
    for (kind, value) in [
        ("BitRate", file.bitrate),
        ("Length", file.duration),
        ("SampleRate", file.sample_rate),
        ("BitDepth", file.bit_depth),
    ] {
        if let Some(value) = value {
            attributes.push(json!({"type": kind, "value": value}));
        }
    }
    out.insert("attributeCount".to_owned(), json!(attributes.len()));
    out.insert("attributes".to_owned(), Value::Array(attributes));
    put(&mut out, "bitDepth", file.bit_depth);
    put(&mut out, "bitRate", file.bitrate);
    out.insert("code".to_owned(), json!(1));
    out.insert("extension".to_owned(), json!(extension(name)));
    out.insert("filename".to_owned(), json!(name));
    if let Some(locked) = locked {
        out.insert("isLocked".to_owned(), json!(locked));
    }
    put(&mut out, "length", file.duration);
    put(&mut out, "sampleRate", file.sample_rate);
    out.insert("size".to_owned(), json!(file.size));
    Value::Object(out)
}

/// A file of a search response.
#[must_use]
pub fn search_file(file: &SharedFile, locked: bool) -> Value {
    // `slskd.Search.File` has no attribute list, unlike `Soulseek.File`.
    let mut out = soulseek_file(&file.path, file, Some(locked));
    if let Value::Object(map) = &mut out {
        map.remove("attributeCount");
        map.remove("attributes");
    }
    out
}

/// A file of a directory listing: named by its base name.
#[must_use]
pub fn directory_file(file: &SharedFile) -> Value {
    soulseek_file(base_name(&file.path), file, None)
}

/// `Soulseek.Directory`: a name and the files in it, which are named by their base names.
#[must_use]
pub fn directory(name: &str, files: &[SharedFile]) -> Value {
    json!({
        "name": name,
        "fileCount": files.len(),
        "files": files.iter().map(directory_file).collect::<Vec<_>>(),
    })
}

/// `slskd.Search.Response`.
#[must_use]
pub fn response(token: u32, response: &StoredResponse) -> Value {
    json!({
        "fileCount": response.files.len(),
        "files": response.files.iter().map(|f| search_file(f, false)).collect::<Vec<_>>(),
        "hasFreeUploadSlot": response.free_slot,
        "lockedFileCount": response.locked_files.len(),
        "lockedFiles": response.locked_files.iter().map(|f| search_file(f, true)).collect::<Vec<_>>(),
        "queueLength": response.queue_length,
        "token": token,
        "uploadSpeed": response.upload_speed,
        "username": response.user,
    })
}

/// `slskd.Search.Search`; `responses` is the list to include, if any.
#[must_use]
pub fn search(entry: &SearchEntry, responses: Option<&[StoredResponse]>) -> Value {
    let state = entry.lock();
    let mut out = Map::new();
    put(&mut out, "endedAt", state.ended_at_ms.map(time::iso));
    out.insert("fileCount".to_owned(), json!(state.file_count));
    out.insert("id".to_owned(), json!(entry.id));
    out.insert("isComplete".to_owned(), json!(state.outcome.is_complete()));
    out.insert("lockedFileCount".to_owned(), json!(state.locked_file_count));
    out.insert("responseCount".to_owned(), json!(state.response_count));
    out.insert(
        "responses".to_owned(),
        Value::Array(
            responses
                .unwrap_or_default()
                .iter()
                .map(|r| response(entry.token, r))
                .collect(),
        ),
    );
    out.insert("searchText".to_owned(), json!(entry.query));
    out.insert(
        "startedAt".to_owned(),
        json!(time::iso(entry.started_at_ms)),
    );
    out.insert("state".to_owned(), json!(state.outcome.slskd()));
    out.insert("token".to_owned(), json!(entry.token));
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

    #[test]
    fn a_directory_file_is_named_by_its_base_name() {
        let file = SharedFile {
            path: "Music\\Album\\01 Song.FLAC".to_owned(),
            size: 10,
            bitrate: Some(900),
            duration: Some(120),
            sample_rate: None,
            bit_depth: Some(16),
        };
        let json = directory_file(&file);
        assert_eq!(json["filename"], "01 Song.FLAC");
        assert_eq!(json["extension"], "FLAC");
        assert_eq!(json["attributeCount"], 3);
        assert!(json.get("sampleRate").is_none());
    }
}
