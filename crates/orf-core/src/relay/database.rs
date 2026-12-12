// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The share database an agent uploads to its controller: an SQLite file in slskd's schema, so
//! an slskd agent's upload is read here and an slskd controller reads ours.
//!
//! Only `files` and `directories` carry what the controller needs; the other tables exist because
//! slskd checks the schema of a database it is handed table by table.

use std::collections::BTreeSet;
use std::path::Path;

use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};

use super::{RelayError, RemoteFile};
use crate::store::FileAttributes;

/// The tables of a share database as `sqlite_master` spells them. slskd refuses a database
/// whose tables are anything else.
const SCHEMA: &[(&str, &str)] = &[
    ("version", "CREATE TABLE version (a INTEGER PRIMARY KEY)"),
    (
        "scans",
        "CREATE TABLE scans (timestamp INTEGER PRIMARY KEY, options TEXT NOT NULL, end INTEGER DEFAULT NULL, suspect INTEGER DEFAULT 0)",
    ),
    (
        "directories",
        "CREATE TABLE directories (name TEXT PRIMARY KEY, timestamp INTEGER NOT NULL)",
    ),
    (
        "filenames",
        "CREATE VIRTUAL TABLE filenames USING fts5(maskedFilename)",
    ),
    (
        "files",
        "CREATE TABLE files (maskedFilename TEXT PRIMARY KEY, originalFilename TEXT NOT NULL, size BIGINT NOT NULL, touchedAt TEXT NOT NULL, code INTEGER DEFAULT 1 NOT NULL, extension TEXT, attributeJson TEXT NOT NULL, timestamp INTEGER NOT NULL)",
    ),
];

const CREATE: &str = "\
CREATE TABLE version (a INTEGER PRIMARY KEY);
CREATE TABLE scans (timestamp INTEGER PRIMARY KEY, options TEXT NOT NULL, end INTEGER DEFAULT NULL, suspect INTEGER DEFAULT 0);
CREATE TABLE directories (name TEXT PRIMARY KEY, timestamp INTEGER NOT NULL);
CREATE VIRTUAL TABLE filenames USING fts5(maskedFilename);
CREATE TABLE files (maskedFilename TEXT PRIMARY KEY, originalFilename TEXT NOT NULL, size BIGINT NOT NULL, touchedAt TEXT NOT NULL, code INTEGER DEFAULT 1 NOT NULL, extension TEXT, attributeJson TEXT NOT NULL, timestamp INTEGER NOT NULL);
CREATE INDEX idx_files_timestamp ON files(timestamp);
CREATE INDEX idx_directories_timestamp ON directories(timestamp);
CREATE INDEX idx_scans_timestamp ON scans(timestamp DESC);";

/// slskd's `FileAttributeType` names and codes.
const ATTRIBUTE_TYPES: &[(&str, u64)] = &[
    ("BitRate", 0),
    ("Length", 1),
    ("VariableBitRate", 2),
    ("SampleRate", 4),
    ("BitDepth", 5),
];

/// Writes `files` to a new share database at `path`. `timestamp` is Unix milliseconds.
///
/// The file must not exist yet.
pub fn write(path: &Path, files: &[RemoteFile], timestamp: i64) -> Result<(), RelayError> {
    let mut connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
    )?;
    connection.execute_batch(CREATE)?;
    let transaction = connection.transaction()?;
    {
        let mut file = transaction.prepare(
            "INSERT INTO files (maskedFilename, originalFilename, size, touchedAt, code, extension, attributeJson, timestamp) \
             VALUES (?1, ?2, ?3, ?4, 1, ?5, ?6, ?7)",
        )?;
        let mut directory =
            transaction.prepare("INSERT OR IGNORE INTO directories VALUES (?1, ?2)")?;
        let touched = long_date(timestamp / 1000);
        let mut folders = BTreeSet::new();
        for entry in files {
            // The agent's own paths never leave it: the controller asks for a file by the name
            // peers know, so that is all that is stored.
            file.execute(params![
                entry.virtual_path,
                entry.virtual_path,
                i64::try_from(entry.size).unwrap_or(i64::MAX),
                touched,
                extension(&entry.virtual_path),
                attributes_to_json(&entry.attributes),
                timestamp,
            ])?;
            let mut folder = entry
                .virtual_path
                .rsplit_once('\\')
                .map(|(folder, _)| folder);
            while let Some(name) = folder {
                if !folders.insert(name.to_owned()) {
                    break;
                }
                folder = name.rsplit_once('\\').map(|(parent, _)| parent);
            }
        }
        for name in &folders {
            directory.execute(params![name, timestamp])?;
        }
    }
    transaction.execute(
        "INSERT INTO scans (timestamp, options, end, suspect) VALUES (?1, '{}', ?1, 0)",
        params![timestamp],
    )?;
    transaction.execute_batch("INSERT INTO filenames SELECT maskedFilename FROM files")?;
    transaction.commit()?;
    // Leaves a single file behind: no journal to send along.
    connection
        .close()
        .map_err(|(_, error)| RelayError::Database(error))
}

/// The files in the share database at `path`, after checking that it is one.
pub fn read(path: &Path) -> Result<Vec<RemoteFile>, RelayError> {
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    validate(&connection)?;
    let mut statement =
        connection.prepare("SELECT maskedFilename, size, attributeJson FROM files")?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    let mut files = Vec::new();
    for row in rows {
        let (virtual_path, size, attributes) = row?;
        files.push(RemoteFile {
            virtual_path,
            size: u64::try_from(size).unwrap_or(0),
            attributes: attributes_from_json(&attributes),
        });
    }
    Ok(files)
}

/// Checks the tables slskd's schema has are there, and spelled the way slskd spells them.
fn validate(connection: &Connection) -> Result<(), RelayError> {
    let mut statement =
        connection.prepare("SELECT name, sql FROM sqlite_master WHERE type = 'table'")?;
    let tables: Vec<(String, Option<String>)> = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (name, expected) in SCHEMA {
        match tables.iter().find(|(table, _)| table == name) {
            None => return Err(RelayError::Invalid(format!("the table {name} is missing"))),
            Some((_, sql)) if sql.as_deref() != Some(*expected) => {
                return Err(RelayError::Invalid(format!(
                    "the table {name} is not the one of slskd's schema"
                )));
            }
            Some(_) => {}
        }
    }
    // The schema has the five tables and the shadow tables of the full-text one.
    if tables.len() != SCHEMA.len() + 5 {
        return Err(RelayError::Invalid(format!(
            "expected {} tables, found {}",
            SCHEMA.len() + 5,
            tables.len()
        )));
    }
    Ok(())
}

fn extension(virtual_path: &str) -> String {
    let name = virtual_path
        .rsplit_once('\\')
        .map_or(virtual_path, |(_, name)| name);
    name.rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default()
}

/// slskd's `FileAttribute` list: `[{"type":"BitRate","value":320}]`.
fn attributes_to_json(attributes: &FileAttributes) -> String {
    let mut list = Vec::new();
    let mut add = |name: &str, value: Option<u32>| {
        if let Some(value) = value {
            list.push(json!({ "type": name, "value": value }));
        }
    };
    add("BitRate", attributes.bitrate);
    add("Length", attributes.duration);
    add(
        "VariableBitRate",
        attributes.bitrate.map(|_| u32::from(attributes.vbr)),
    );
    add("SampleRate", attributes.sample_rate);
    add("BitDepth", attributes.bit_depth);
    Value::Array(list).to_string()
}

/// The attributes in a database's JSON; what cannot be read is left out, as peers' own
/// databases are not to be trusted to be well formed.
fn attributes_from_json(text: &str) -> FileAttributes {
    let mut attributes = FileAttributes::default();
    let Ok(Value::Array(list)) = serde_json::from_str::<Value>(text) else {
        return attributes;
    };
    for entry in list {
        let code = match entry.get("type") {
            Some(Value::String(name)) => ATTRIBUTE_TYPES
                .iter()
                .find(|(known, _)| known.eq_ignore_ascii_case(name))
                .map(|(_, code)| *code),
            Some(Value::Number(code)) => code.as_u64(),
            _ => None,
        };
        let Some(value) = entry
            .get("value")
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
        else {
            continue;
        };
        match code {
            Some(0) => attributes.bitrate = Some(value),
            Some(1) => attributes.duration = Some(value),
            Some(2) => attributes.vbr = value != 0,
            Some(4) => attributes.sample_rate = Some(value),
            Some(5) => attributes.bit_depth = Some(value),
            _ => {}
        }
    }
    attributes
}

/// `Thursday, January 1, 1970`: what .NET's `ToLongDateString` gives, which is what slskd keeps
/// in `touchedAt`.
fn long_date(seconds: i64) -> String {
    const DAYS: [&str; 7] = [
        "Thursday",
        "Friday",
        "Saturday",
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
    ];
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let days = seconds.div_euclid(86_400);
    // Howard Hinnant's days-to-civil.
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{}, {} {day}, {year}",
        usize::try_from(days.rem_euclid(7))
            .ok()
            .and_then(|index| DAYS.get(index))
            .copied()
            .unwrap_or_default(),
        usize::try_from(month - 1)
            .ok()
            .and_then(|index| MONTHS.get(index))
            .copied()
            .unwrap_or_default(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, size: u64) -> RemoteFile {
        RemoteFile {
            virtual_path: path.to_owned(),
            size,
            attributes: FileAttributes {
                bitrate: Some(320),
                duration: Some(215),
                sample_rate: Some(44_100),
                bit_depth: None,
                vbr: false,
            },
        }
    }

    #[test]
    fn a_written_database_reads_back_with_its_attributes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shares.db");
        let files = vec![file("Music\\Album\\one.mp3", 5), file("Music\\two.flac", 9)];
        write(&path, &files, 1_700_000_000_000).unwrap();
        let mut read = read(&path).unwrap();
        read.sort_by(|a, b| a.virtual_path.cmp(&b.virtual_path));
        assert_eq!(read, files);
    }

    #[test]
    fn the_directories_table_lists_every_folder_and_its_parents() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shares.db");
        write(&path, &[file("A\\b\\c\\d.mp3", 1)], 1_000).unwrap();
        let connection = Connection::open(&path).unwrap();
        let names: Vec<String> = connection
            .prepare("SELECT name FROM directories ORDER BY name")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(names, ["A", "A\\b", "A\\b\\c"]);
    }

    #[test]
    fn a_database_of_another_schema_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("other.db");
        let connection = Connection::open(&path).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE files (maskedFilename TEXT, size INTEGER, attributeJson TEXT)",
            )
            .unwrap();
        drop(connection);
        assert!(matches!(read(&path), Err(RelayError::Invalid(_))));
        std::fs::write(dir.path().join("junk.db"), b"not a database at all").unwrap();
        assert!(read(&dir.path().join("junk.db")).is_err());
    }

    #[test]
    fn attributes_of_a_foreign_database_are_read_by_name_or_code() {
        let attributes = attributes_from_json(
            r#"[{"type":"BitRate","value":128},{"type":1,"value":60},{"type":"Nonsense","value":1},{"type":"VariableBitRate","value":1}]"#,
        );
        assert_eq!(attributes.bitrate, Some(128));
        assert_eq!(attributes.duration, Some(60));
        assert!(attributes.vbr);
        assert_eq!(attributes_from_json("not json"), FileAttributes::default());
    }

    #[test]
    fn the_long_date_matches_dotnets() {
        assert_eq!(long_date(0), "Thursday, January 1, 1970");
        assert_eq!(long_date(1_700_000_000), "Tuesday, November 14, 2023");
    }
}
