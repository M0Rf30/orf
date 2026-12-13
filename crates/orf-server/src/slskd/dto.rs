// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! slskd's JSON, written by hand from its C# types (slskd f373cd3): camelCase, enums as
//! names, flag enums as comma separated names, and absent values left out.

use orf_api::SharedFile;
use orf_core::store::StoredResponse;
use orf_hooks::payload::put;
use serde_json::{Map, Value, json};

use crate::searches::SearchEntry;
use orf_hooks::time;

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

#[cfg(test)]
mod tests {
    use super::*;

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
