// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Editing `orf.toml` on behalf of the API, keeping what the daemon does not own (comments
//! are not kept; the `[daemon]` table is).

use std::path::Path;

use orf_core::Config;
use orf_core::shares::ShareRootConfig;
use serde_json::Value as Json;
use toml::{Table, Value};

use crate::error::ApiError;

/// The table of the file; empty when there is no file yet.
pub fn load(path: &Path) -> Result<Table, ApiError> {
    match std::fs::read_to_string(path) {
        Ok(text) => text.parse::<Table>().map_err(|error| {
            ApiError::internal(format!("{} is not valid TOML: {error}", path.display()))
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Table::new()),
        Err(error) => Err(ApiError::internal(format!(
            "cannot read {}: {error}",
            path.display()
        ))),
    }
}

/// Writes the table, replacing the file in one step.
pub fn store(path: &Path, table: &Table) -> Result<(), ApiError> {
    let text = toml::to_string_pretty(table)
        .map_err(|error| ApiError::internal(format!("cannot write the settings: {error}")))?;
    write_text(path, &text)
}

/// Writes a settings file, replacing it in one step.
pub fn write_text(path: &Path, text: &str) -> Result<(), ApiError> {
    let io = |error: std::io::Error| {
        ApiError::internal(format!("cannot write {}: {error}", path.display()))
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(io)?;
    }
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".tmp");
    let temporary = std::path::PathBuf::from(temporary);
    std::fs::write(&temporary, text).map_err(io)?;
    std::fs::rename(&temporary, path).map_err(io)
}

fn to_toml(value: &Json) -> Result<Option<Value>, String> {
    Ok(Some(match value {
        Json::Null => return Ok(None),
        Json::Bool(flag) => Value::Boolean(*flag),
        Json::Number(number) => match number.as_i64() {
            Some(int) => Value::Integer(int),
            None => Value::Float(number.as_f64().ok_or("a number is out of range")?),
        },
        Json::String(text) => Value::String(text.clone()),
        Json::Array(items) => Value::Array(
            items
                .iter()
                .map(to_toml)
                .collect::<Result<Vec<_>, _>>()?
                .into_iter()
                .flatten()
                .collect(),
        ),
        Json::Object(map) => {
            let mut table = Table::new();
            for (key, value) in map {
                if let Some(value) = to_toml(value)? {
                    table.insert(key.clone(), value);
                }
            }
            Value::Table(table)
        }
    }))
}

/// Merges a JSON patch into the table: objects merge, anything else replaces, `null` removes.
pub fn merge(table: &mut Table, patch: &Json) -> Result<(), String> {
    let Json::Object(map) = patch else {
        return Err("the patch must be a JSON object".to_owned());
    };
    for (key, value) in map {
        if value.is_null() {
            table.remove(key);
        } else if let (Json::Object(_), Some(Value::Table(inner))) = (value, table.get_mut(key)) {
            merge(inner, value)?;
        } else if let Some(converted) = to_toml(value)? {
            table.insert(key.clone(), converted);
        }
    }
    Ok(())
}

/// Checks that the engine's part of the settings would load: the `[daemon]` table is the
/// daemon's, the rest must be a [`Config`].
pub fn validate(table: &Table) -> Result<Config, String> {
    let mut engine = table.clone();
    engine.remove("daemon");
    let text = toml::to_string(&engine).map_err(|error| error.to_string())?;
    Config::from_sources(Some(&text), &|_| None).map_err(|error| error.to_string())
}

/// The `[shares] roots` of the file become `roots`.
pub fn set_share_roots(path: &Path, roots: &[ShareRootConfig]) -> Result<(), ApiError> {
    let mut table = load(path)?;
    let values = roots
        .iter()
        .map(|root| Value::try_from(root).map_err(|error| ApiError::internal(error.to_string())))
        .collect::<Result<Vec<_>, _>>()?;
    let shares = table
        .entry("shares")
        .or_insert_with(|| Value::Table(Table::new()));
    if let Value::Table(shares) = shares {
        shares.insert("roots".to_owned(), Value::Array(values));
    }
    store(path, &table)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_patch_merges_replaces_and_removes() {
        let mut table: Table = "username = \"a\"\n[search]\nresponse_limit = 5\nfile_limit = 9\n"
            .parse()
            .unwrap();
        merge(
            &mut table,
            &json!({"username": "b", "search": {"response_limit": 7, "file_limit": null}}),
        )
        .unwrap();
        assert_eq!(table["username"].as_str(), Some("b"));
        assert_eq!(table["search"]["response_limit"].as_integer(), Some(7));
        assert!(table["search"].get("file_limit").is_none());
    }

    #[test]
    fn a_setting_the_engine_would_refuse_is_refused_and_the_daemon_table_is_not_its_business() {
        let mut table: Table = "[daemon.web]\nport = 1\n".parse().unwrap();
        assert!(validate(&table).is_ok());
        merge(&mut table, &json!({"listen_port": "x"})).unwrap();
        assert!(validate(&table).is_err());
    }
}
