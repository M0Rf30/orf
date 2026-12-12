// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The part of SignalR's JSON hub protocol the relay speaks: a handshake, then messages
//! that each end in the record separator.

use serde_json::{Value, json};

/// Ends every message.
pub const SEPARATOR: char = '\u{1e}';

/// What a connection can carry past the handshake.
#[derive(Debug, Clone, PartialEq)]
pub enum Frame {
    /// A call to `target`; the other side answers it when it has an `invocation_id`.
    Invocation {
        target: String,
        arguments: Vec<Value>,
        invocation_id: Option<String>,
    },
    /// How a call ended.
    Completion {
        invocation_id: String,
        result: Option<Value>,
        error: Option<String>,
    },
    Ping,
    Close(Option<String>),
}

/// The client's opening message.
#[must_use]
pub fn handshake_request() -> String {
    format!("{{\"protocol\":\"json\",\"version\":1}}{SEPARATOR}")
}

/// The server's answer to a handshake it accepts.
#[must_use]
pub fn handshake_response() -> String {
    format!("{{}}{SEPARATOR}")
}

/// The server's answer to a handshake it refuses.
#[must_use]
pub fn handshake_error(message: &str) -> String {
    format!("{}{SEPARATOR}", json!({ "error": message }))
}

/// Whether `text` (the first message of a connection) asks for the JSON protocol, version 1.
#[must_use]
pub fn accepts_handshake(text: &str) -> bool {
    let first = text.split(SEPARATOR).next().unwrap_or_default();
    serde_json::from_str::<Value>(first).is_ok_and(|value| {
        value.get("protocol").and_then(Value::as_str) == Some("json")
            && value.get("version").and_then(Value::as_u64) == Some(1)
    })
}

/// The server's answer, if `text` (the first message) is a handshake response: `Ok` when it
/// accepted, the reason when it did not.
pub fn read_handshake_response(text: &str) -> Result<(), String> {
    let first = text.split(SEPARATOR).next().unwrap_or_default();
    let value: Value = serde_json::from_str(first).map_err(|error| error.to_string())?;
    match value.get("error").and_then(Value::as_str) {
        Some(error) => Err(error.to_owned()),
        None => Ok(()),
    }
}

/// The messages of one WebSocket text frame, which may carry several; what is not a message
/// of the protocol is left out.
#[must_use]
pub fn parse(text: &str) -> Vec<Frame> {
    text.split(SEPARATOR)
        .filter(|part| !part.is_empty())
        .filter_map(|part| serde_json::from_str::<Value>(part).ok())
        .filter_map(|value| {
            let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
            match value.get("type").and_then(Value::as_u64)? {
                1 => Some(Frame::Invocation {
                    target: text("target")?,
                    arguments: value
                        .get("arguments")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default(),
                    invocation_id: text("invocationId"),
                }),
                3 => Some(Frame::Completion {
                    invocation_id: text("invocationId")?,
                    result: value
                        .get("result")
                        .filter(|result| !result.is_null())
                        .cloned(),
                    error: text("error"),
                }),
                6 => Some(Frame::Ping),
                7 => Some(Frame::Close(text("error"))),
                _ => None,
            }
        })
        .collect()
}

/// A call to `target` of the other side; with an `invocation_id` it is answered.
#[must_use]
pub fn invocation(target: &str, arguments: &[Value], invocation_id: Option<&str>) -> String {
    let mut message = json!({"type": 1, "target": target, "arguments": arguments});
    if let (Some(id), Some(map)) = (invocation_id, message.as_object_mut()) {
        map.insert("invocationId".to_owned(), Value::String(id.to_owned()));
    }
    format!("{message}{SEPARATOR}")
}

/// The answer to a call: its `result`, or why it failed.
#[must_use]
pub fn completion(invocation_id: &str, result: Option<Value>, error: Option<&str>) -> String {
    let mut message = json!({"type": 3, "invocationId": invocation_id});
    if let Some(map) = message.as_object_mut() {
        if let Some(error) = error {
            map.insert("error".to_owned(), Value::String(error.to_owned()));
        } else if let Some(result) = result {
            map.insert("result".to_owned(), result);
        }
    }
    format!("{message}{SEPARATOR}")
}

#[must_use]
pub fn ping() -> String {
    format!("{{\"type\":6}}{SEPARATOR}")
}

#[must_use]
pub fn close(error: Option<&str>) -> String {
    let message = match error {
        Some(error) => json!({"type": 7, "error": error}),
        None => json!({"type": 7}),
    };
    format!("{message}{SEPARATOR}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn several_messages_in_a_frame_are_read_in_order_and_strangers_are_skipped() {
        let text = format!(
            "{}{}{{\"type\":2,\"invocationId\":\"9\"}}{SEPARATOR}garbage{SEPARATOR}{}",
            invocation("Challenge", &[json!("abc")], None),
            completion("1", Some(json!("guid")), None),
            ping()
        );
        assert_eq!(
            parse(&text),
            [
                Frame::Invocation {
                    target: "Challenge".to_owned(),
                    arguments: vec![json!("abc")],
                    invocation_id: None
                },
                Frame::Completion {
                    invocation_id: "1".to_owned(),
                    result: Some(json!("guid")),
                    error: None
                },
                Frame::Ping,
            ]
        );
    }

    #[test]
    fn a_handshake_is_json_protocol_version_1_and_nothing_else() {
        assert!(accepts_handshake(&handshake_request()));
        assert!(!accepts_handshake(
            "{\"protocol\":\"messagepack\",\"version\":1}\u{1e}"
        ));
        assert!(!accepts_handshake(
            "{\"protocol\":\"json\",\"version\":2}\u{1e}"
        ));
        assert!(!accepts_handshake("nonsense"));
        assert!(read_handshake_response(&handshake_response()).is_ok());
        assert_eq!(
            read_handshake_response(&handshake_error("no")),
            Err("no".to_owned())
        );
    }
}
