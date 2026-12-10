// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Editing `orf.toml` on behalf of the API, keeping what the daemon does not own (comments
//! are not kept; the `[daemon]` table is).

use std::io::Write as _;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use orf_core::Config;
use orf_core::shares::ShareRootConfig;
use serde_json::Value as Json;
use toml::{Table, Value};

use crate::error::ApiError;
use crate::settings::ServerSettings;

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

/// Writes a settings file, replacing it in one step. The file holds credentials, so only its
/// owner may read it.
pub fn write_text(path: &Path, text: &str) -> Result<(), ApiError> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let io = |error: std::io::Error| {
        ApiError::internal(format!("cannot write {}: {error}", path.display()))
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(io)?;
    }
    // A name of its own, so two writers never share a temporary file.
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(format!(
        ".{}.{}.tmp",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let temporary = std::path::PathBuf::from(temporary);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let written = options
        .open(&temporary)
        .and_then(|mut file| {
            file.write_all(text.as_bytes())?;
            file.sync_all()
        })
        .and_then(|()| std::fs::rename(&temporary, path));
    if let Err(error) = written {
        let _ = std::fs::remove_file(&temporary);
        return Err(io(error));
    }
    Ok(())
}

/// Held while a settings file is read, changed and written back, so two changes do not undo each
/// other.
static EDITING: Mutex<()> = Mutex::new(());

/// Takes the lock every read-modify-write of a settings file holds.
pub fn editing() -> std::sync::MutexGuard<'static, ()> {
    EDITING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Reads the file, lets `change` edit its table, and writes the result back; nothing is written
/// when `change` fails.
pub fn edit<T>(
    path: &Path,
    change: impl FnOnce(&mut Table) -> Result<T, ApiError>,
) -> Result<T, ApiError> {
    let _editing = editing();
    let mut table = load(path)?;
    let done = change(&mut table)?;
    store(path, &table)?;
    Ok(done)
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

/// Checks that both parts of the settings would load, since a file that does not stops the
/// daemon from starting: the `[daemon]` table must be the daemon's settings, the rest must be a
/// [`Config`].
pub fn validate(table: &Table) -> Result<Config, String> {
    let mut engine = table.clone();
    if let Some(daemon) = engine.remove("daemon") {
        let tree = serde_json::to_value(daemon).map_err(|error| error.to_string())?;
        ServerSettings::default()
            .apply(tree)
            .map_err(|error| error.to_string())?;
    }
    let text = toml::to_string(&engine).map_err(|error| error.to_string())?;
    Config::from_sources(Some(&text), &|_| None).map_err(|error| error.to_string())
}

/// The `[shares] roots` of the file become `roots`.
pub fn set_share_roots(path: &Path, roots: &[ShareRootConfig]) -> Result<(), ApiError> {
    let values = roots
        .iter()
        .map(|root| Value::try_from(root).map_err(|error| ApiError::internal(error.to_string())))
        .collect::<Result<Vec<_>, _>>()?;
    edit(path, |table| {
        let shares = table
            .entry("shares")
            .or_insert_with(|| Value::Table(Table::new()));
        if let Value::Table(shares) = shares {
            shares.insert("roots".to_owned(), Value::Array(values));
        }
        Ok(())
    })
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

    #[test]
    fn a_daemon_table_the_daemon_would_refuse_to_start_with_is_refused() {
        let mut table = Table::new();
        merge(&mut table, &json!({"daemon": {"web": {"port": "x"}}})).unwrap();
        assert!(validate(&table).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_written_file_is_private_and_leaves_no_temporary_behind() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = std::env::temp_dir().join(format!("orf-settings-{}", std::process::id()));
        let path = dir.join("orf.toml");
        write_text(&path, "a = 1\n").unwrap();
        write_text(&path, "a = 2\n").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "a = 2\n");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
