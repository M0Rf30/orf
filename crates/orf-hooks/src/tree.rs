// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Reading slskd's settings tree, where a key's spelling does not matter: case, `_` and `-`
//! are ignored.

use serde_json::Value;

/// Why a settings tree was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct TreeError(pub String);

pub(crate) fn bad<T>(message: impl Into<String>) -> Result<T, TreeError> {
    Err(TreeError(message.into()))
}

/// The names of the maps whose keys are the user's own (`integration.webhooks.<name>`), and
/// which normalizing leaves alone.
const NAMED: &[&[&str]] = &[&["integration", "webhooks"], &["integration", "scripts"]];

/// Lowercases every key and drops `_` and `-` from it, so `ignore_certificate_errors`,
/// `IgnoreCertificateErrors` and `ignore-certificate-errors` read the same. The names of
/// webhooks and scripts are kept as written.
#[must_use]
pub fn normalize(value: Value) -> Value {
    walk(value, &mut Vec::new())
}

fn walk(value: Value, path: &mut Vec<String>) -> Value {
    match value {
        Value::Object(map) => {
            let keep = NAMED.iter().any(|named| {
                named.len() == path.len() && named.iter().zip(path.iter()).all(|(a, b)| a == b)
            });
            Value::Object(
                map.into_iter()
                    .map(|(key, value)| {
                        let key = if keep {
                            key
                        } else {
                            key.chars()
                                .filter(|c| !matches!(c, '_' | '-'))
                                .flat_map(char::to_lowercase)
                                .collect()
                        };
                        path.push(key.clone());
                        let value = walk(value, path);
                        path.pop();
                        (key, value)
                    })
                    .collect(),
            )
        }
        Value::Array(items) => {
            Value::Array(items.into_iter().map(|item| walk(item, path)).collect())
        }
        other => other,
    }
}

/// The node at `path` of a normalized tree, unless it is absent or null.
#[must_use]
pub fn at<'a>(root: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut node = root;
    for key in path {
        node = node.get(*key)?;
    }
    (!node.is_null()).then_some(node)
}

/// A scalar at `path`, as text.
#[must_use]
pub fn text(root: &Value, path: &[&str]) -> Option<String> {
    match at(root, path)? {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(flag) => Some(flag.to_string()),
        _ => None,
    }
}

/// A non-negative number at `path`, written as a number or as text.
pub fn number(root: &Value, path: &[&str]) -> Result<Option<u64>, TreeError> {
    match at(root, path) {
        None => Ok(None),
        Some(Value::Number(number)) => number
            .as_u64()
            .map(Some)
            .ok_or_else(|| TreeError(format!("{} must be a positive number", path.join(".")))),
        Some(Value::String(text)) => text
            .trim()
            .parse()
            .map(Some)
            .map_err(|_| TreeError(format!("{} must be a number", path.join(".")))),
        Some(_) => bad(format!("{} must be a number", path.join("."))),
    }
}

/// A flag at `path`, written as a boolean or as text.
pub fn flag(root: &Value, path: &[&str]) -> Result<Option<bool>, TreeError> {
    match at(root, path) {
        None => Ok(None),
        Some(Value::Bool(flag)) => Ok(Some(*flag)),
        Some(Value::String(text)) => match text.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" => Ok(Some(true)),
            "false" | "0" | "no" | "" => Ok(Some(false)),
            _ => bad(format!("{} must be true or false", path.join("."))),
        },
        Some(_) => bad(format!("{} must be true or false", path.join("."))),
    }
}

/// A list of strings at `path`: an array, or one comma separated text.
#[must_use]
pub fn strings(root: &Value, path: &[&str]) -> Vec<String> {
    match at(root, path) {
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            })
            .collect(),
        Some(Value::String(text)) => text
            .split(',')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}
