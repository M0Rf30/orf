// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! `/api/v0` against slskd's own description of itself (openapi.yml at f373cd3, reduced by
//! `scripts/slskd-fixtures.py`, plus `anonymous.json` for the responses the spec leaves untyped):
//! the routes served, and the field names, types and enum values of what the DTO builders and the
//! live handlers write.

#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::collections::BTreeSet;

use orf_api::SharedFile;
use orf_core::store::{
    Direction, MessageKind, MessageRecord, StoredResponse, TransferRecord, TransferStates,
};
use serde_json::Value;

struct Contract {
    schemas: Value,
    anonymous: Value,
    paths: Value,
}

fn contract() -> Contract {
    let read = |text: &str| serde_json::from_str::<Value>(text).expect("a fixture is JSON");
    Contract {
        schemas: read(include_str!("fixtures/slskd/schemas.json")),
        anonymous: read(include_str!("fixtures/slskd/anonymous.json")),
        paths: read(include_str!("fixtures/slskd/paths.json")),
    }
}

impl Contract {
    fn named(&self, name: &str) -> &Value {
        self.schemas
            .get(name)
            .or_else(|| self.anonymous.get(name))
            .unwrap_or_else(|| panic!("no schema {name}"))
    }

    /// Checks `value` against `schema`, naming every difference in `errors`.
    fn check(
        &self,
        value: &Value,
        schema: &Value,
        at: &str,
        owner: &str,
        errors: &mut Vec<String>,
    ) {
        if let Some(name) = schema.get("$ref").and_then(Value::as_str) {
            return self.check(value, self.named(name), at, name, errors);
        }
        if value.is_null() {
            if schema["nullable"] != true {
                errors.push(format!("{at}: null where {owner} is not nullable"));
            }
            return;
        }
        if let Some(allowed) = schema.get("enum").and_then(Value::as_array) {
            let Some(text) = value.as_str() else {
                return errors.push(format!("{at}: {value} is not an enum name"));
            };
            // A flags enum is written as `Completed, Succeeded`.
            for part in text.split(", ") {
                if !allowed.iter().any(|name| name == part) {
                    errors.push(format!("{at}: '{part}' is not one of {allowed:?}"));
                }
            }
            return;
        }
        let kind = schema
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("object");
        let format = schema.get("format").and_then(Value::as_str).unwrap_or("");
        match kind {
            "string" => match value.as_str() {
                None => errors.push(format!("{at}: {value} is not a string")),
                Some(text) => {
                    let ok = match format {
                        "date-time" => {
                            text.len() >= 19
                                && text.as_bytes()[4] == b'-'
                                && text.as_bytes()[10] == b'T'
                                && text.as_bytes()[13] == b':'
                        }
                        "uuid" => text.len() == 36 && text.matches('-').count() == 4,
                        "date-span" => text.contains(':'),
                        _ => true,
                    };
                    if !ok {
                        errors.push(format!("{at}: '{text}' is not a {format}"));
                    }
                }
            },
            "integer" => {
                if !(value.is_i64() || value.is_u64()) {
                    errors.push(format!("{at}: {value} is not an integer"));
                }
            }
            "number" => {
                if !value.is_number() {
                    errors.push(format!("{at}: {value} is not a number"));
                }
            }
            "boolean" => {
                if !value.is_boolean() {
                    errors.push(format!("{at}: {value} is not a boolean"));
                }
            }
            "array" => match value.as_array() {
                None => errors.push(format!("{at}: {value} is not an array")),
                Some(items) => {
                    for (index, item) in items.iter().enumerate() {
                        self.check(
                            item,
                            &schema["items"],
                            &format!("{at}[{index}]"),
                            owner,
                            errors,
                        );
                    }
                }
            },
            _ => {
                let Some(map) = value.as_object() else {
                    return errors.push(format!("{at}: {value} is not an object"));
                };
                let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
                    return;
                };
                for (key, item) in map {
                    match properties.get(key) {
                        None => errors.push(format!("{at}: '{key}' is not a property of {owner}")),
                        Some(property) => {
                            self.check(item, property, &format!("{at}.{key}"), owner, errors);
                        }
                    }
                }
                // slskd leaves nulls out (WhenWritingNull), so only a property that cannot be
                // null has to be there. A `$ref` cannot say it is nullable in OpenAPI 3.0.
                for (key, property) in properties {
                    let target = property
                        .get("$ref")
                        .and_then(Value::as_str)
                        .map(|n| self.named(n));
                    let optional = property["nullable"] == true
                        || target.is_some_and(|t| t.get("enum").is_none());
                    if !optional && !map.contains_key(key) {
                        errors.push(format!("{at}: '{key}' of {owner} is missing"));
                    }
                }
            }
        }
    }

    fn assert_matches(&self, value: &Value, schema: &str) {
        let mut errors = Vec::new();
        self.check(
            value,
            &serde_json::json!({ "$ref": schema }),
            schema,
            schema,
            &mut errors,
        );
        assert!(
            errors.is_empty(),
            "{schema}: {value}\n{}",
            errors.join("\n")
        );
    }
}

fn shared(path: &str, tags: bool) -> SharedFile {
    SharedFile {
        path: path.to_owned(),
        size: 1234,
        bitrate: tags.then_some(320),
        duration: tags.then_some(200),
        sample_rate: tags.then_some(44100),
        bit_depth: tags.then_some(16),
    }
}

fn record(state: TransferStates) -> TransferRecord {
    TransferRecord {
        id: 7,
        direction: Direction::Download,
        username: "peer".to_owned(),
        remote_path: "share\\album\\01 song.flac".to_owned(),
        local_path: None,
        size: 2000,
        start_offset: 0,
        bytes_transferred: 500,
        state,
        queue_position: Some(3),
        average_speed: 100,
        exception: Some("boom".to_owned()),
        batch_id: Some("51c9b072-f32b-11f1-bc9b-629bb06adcee".to_owned()),
        attributes: Default::default(),
        requested_at: 1_700_000_000,
        enqueued_at: Some(1_700_000_001),
        started_at: Some(1_700_000_002),
        ended_at: Some(1_700_000_003),
    }
}

fn message(incoming: bool, room: Option<&str>) -> MessageRecord {
    MessageRecord {
        id: 1,
        kind: if room.is_some() {
            MessageKind::Room
        } else {
            MessageKind::Private
        },
        peer: "peer".to_owned(),
        room: room.map(str::to_owned),
        text: "hi".to_owned(),
        incoming,
        sent_at: 1_700_000_000,
        server_id: None,
        read: false,
    }
}

#[test]
fn transfers_have_the_fields_types_and_enum_values_of_slskd() {
    let contract = contract();
    for state in [
        TransferStates::QUEUED | TransferStates::REMOTELY,
        TransferStates::IN_PROGRESS,
        TransferStates::COMPLETED | TransferStates::SUCCEEDED,
        TransferStates::COMPLETED | TransferStates::ERRORED,
        TransferStates::COMPLETED | TransferStates::CANCELLED,
        TransferStates::COMPLETED | TransferStates::TIMED_OUT,
        TransferStates::COMPLETED | TransferStates::REJECTED,
    ] {
        let mut row = record(state);
        contract.assert_matches(
            &orf_server::slskd::dto::transfer(&row),
            "slskd.Transfers.Transfer",
        );
        row.direction = Direction::Upload;
        row.started_at = None;
        row.ended_at = None;
        row.exception = None;
        row.queue_position = None;
        row.batch_id = None;
        contract.assert_matches(
            &orf_server::slskd::dto::transfer(&row),
            "slskd.Transfers.Transfer",
        );
    }
}

#[test]
fn search_responses_and_files_have_the_fields_of_slskd() {
    let contract = contract();
    let response = StoredResponse {
        user: "peer".to_owned(),
        free_slot: true,
        upload_speed: 1000,
        queue_length: 2,
        files: vec![
            shared("share\\a\\one.flac", true),
            shared("share\\a\\two.bin", false),
        ],
        locked_files: vec![shared("share\\b\\three.mp3", true)],
    };
    contract.assert_matches(
        &orf_server::slskd::dto::response(42, &response),
        "slskd.Search.Response",
    );
    contract.assert_matches(
        &orf_server::slskd::dto::directory("share\\a", &response.files),
        "Soulseek.Directory",
    );
    contract.assert_matches(
        &orf_server::slskd::dto::directory_file(&shared("share\\a\\one.flac", true)),
        "Soulseek.File",
    );
}

#[test]
fn messages_have_the_fields_of_slskd() {
    let contract = contract();
    for incoming in [true, false] {
        contract.assert_matches(
            &orf_server::slskd::dto::private_message(&message(incoming, None), "me"),
            "slskd.Messaging.PrivateMessage",
        );
    }
    contract.assert_matches(
        &orf_server::slskd::dto::room_message(&message(true, Some("room")), "me"),
        "slskd.Messaging.RoomMessage",
    );
    let own = orf_server::slskd::dto::room_message(&message(true, Some("room")), "peer");
    assert_eq!(own["direction"], "Out");
    contract.assert_matches(&own, "slskd.Messaging.RoomMessage");
}

/// What orf does with the routes slskd documents. A change here has to be a decision.
#[test]
fn the_routes_served_are_the_routes_slskd_documents() {
    let contract = contract();
    let expand = |method: &str, path: &str| -> Vec<String> {
        let path = path.replace("{area}", "{AREA}");
        if path.contains("{AREA}") {
            ["downloads", "incomplete"]
                .iter()
                .map(|area| format!("{method} {}", path.replace("{AREA}", area)))
                .collect()
        } else {
            vec![format!("{method} {path}")]
        }
    };
    let shape = |key: &str| -> String {
        // Parameter names differ (`{id}` against `{searchId}`): compare the shape.
        let mut out = String::new();
        let mut inside = false;
        for c in key.chars() {
            match c {
                '{' => {
                    inside = true;
                    out.push_str("{}");
                }
                '}' => inside = false,
                c if !inside => out.push(c),
                _ => {}
            }
        }
        out
    };
    let served: BTreeSet<String> = orf_server::slskd::route_table()
        .into_iter()
        .flat_map(|(method, path)| expand(method, path))
        .map(|key| {
            let (method, path) = key.split_once(' ').unwrap();
            shape(&format!("{method} /api/v0{path}"))
        })
        .collect();
    let documented: BTreeSet<String> = contract
        .paths
        .as_object()
        .unwrap()
        .keys()
        .map(|key| shape(key))
        .collect();
    let not_served: Vec<_> = documented.difference(&served).collect();
    let extra: Vec<_> = served.difference(&documented).collect();
    // The relay (agents and controller) is not part of orf.
    let relay = |key: &&String| key.contains("/relay/");
    let unexpected: Vec<_> = not_served.iter().filter(|key| !relay(key)).collect();
    assert!(
        unexpected.is_empty(),
        "documented by slskd, not served: {unexpected:?}"
    );
    assert!(
        extra.is_empty(),
        "served, not documented by slskd: {extra:?}"
    );
}
