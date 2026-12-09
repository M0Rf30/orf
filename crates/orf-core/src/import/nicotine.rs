// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Nicotine+: `~/.config/nicotine/config` and the transfer lists in `~/.local/share/nicotine`.
//!
//! The settings file is an INI file whose values are Python literals, except that a value the
//! program keeps as a string is written bare. The transfer lists are JSON, one row per file:
//! `[user, virtual path, folder, status, size, offset, attributes]`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::config::Config;
use crate::shares::ShareRootConfig;
use crate::store::{
    Direction, FileAttributes, ListKind, NewTransfer, PermissionLevel, TransferStates, UserEntry,
};
use crate::uploads::QueueStrategy;

use super::pyliteral::{Literal, parse};
use super::{ImportError, Imported, ListItem, epoch_seconds};

/// Where Nicotine+ keeps its settings by default.
#[must_use]
pub fn default_config_path() -> Option<PathBuf> {
    dirs::config_dir().map(|dir| dir.join("nicotine").join("config"))
}

/// Where Nicotine+ keeps `downloads.json` and `uploads.json` by default.
#[must_use]
pub fn default_data_dir() -> Option<PathBuf> {
    dirs::data_dir().map(|dir| dir.join("nicotine"))
}

/// Reads the settings file and the transfer lists in `data_dir`; a missing list is skipped
/// with a note, a missing settings file is an error.
pub fn import_files(
    config_path: &Path,
    data_dir: &Path,
    base: Config,
    at: i64,
) -> Result<Imported, ImportError> {
    let read = |path: &Path| {
        std::fs::read_to_string(path).map_err(|source| ImportError::Read {
            path: path.to_owned(),
            source,
        })
    };
    let config_text = read(config_path)?;
    let mut lists = [None, None];
    let mut missing = Vec::new();
    for (slot, name) in lists.iter_mut().zip(["downloads.json", "uploads.json"]) {
        let path = data_dir.join(name);
        match read(&path) {
            Ok(text) => *slot = Some(text),
            Err(ImportError::Read { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                missing.push(path.display().to_string());
            }
            Err(error) => return Err(error),
        }
    }
    let [downloads, uploads] = lists;
    let mut imported = import(
        &config_text,
        downloads.as_deref(),
        uploads.as_deref(),
        base,
        at,
    )?;
    imported.notes.extend(
        missing
            .into_iter()
            .map(|path| format!("{path} not found; no transfers imported from it")),
    );
    Ok(imported)
}

/// Converts the text of the settings file and of the two transfer lists. `at` stamps the
/// transfers, whose files carry no time.
pub fn import(
    config_text: &str,
    downloads_json: Option<&str>,
    uploads_json: Option<&str>,
    base: Config,
    at: i64,
) -> Result<Imported, ImportError> {
    let ini = Ini::parse(config_text);
    if ini.sections.is_empty() {
        return Err(ImportError::Format {
            what: "Nicotine+ settings".to_owned(),
            reason: "no [section] found, this is not a Nicotine+ config file".to_owned(),
        });
    }
    let mut imported = Imported {
        config: base,
        ..Imported::default()
    };
    let mut reader = Reader {
        ini: &ini,
        notes: Vec::new(),
    };
    settings(&mut reader, &mut imported.config);
    imported.users = reader.buddies();
    imported.list_entries = reader.lists();
    imported.wishlist = reader.strings("server", "autosearch");
    if reader.ini.has("searches", "history") {
        reader
            .notes
            .push("the search history is not imported".to_owned());
    }
    imported.notes = reader.notes;
    for (json, direction) in [
        (downloads_json, Direction::Download),
        (uploads_json, Direction::Upload),
    ] {
        if let Some(json) = json {
            let (transfers, notes) = transfers(json, direction, at)?;
            imported.transfers.extend(transfers);
            imported.notes.extend(notes);
        }
    }
    imported.config.validate()?;
    Ok(imported)
}

struct Ini {
    sections: BTreeMap<String, BTreeMap<String, String>>,
}

impl Ini {
    fn parse(text: &str) -> Self {
        let mut sections: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
        let mut current: Option<(String, Option<String>)> = None;
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
                continue;
            }
            if let Some(name) = trimmed
                .strip_prefix('[')
                .and_then(|rest| rest.strip_suffix(']'))
            {
                sections.entry(name.to_owned()).or_default();
                current = Some((name.to_owned(), None));
                continue;
            }
            let Some((section, key)) = current.as_mut() else {
                continue;
            };
            let Some(values) = sections.get_mut(section.as_str()) else {
                continue;
            };
            // An indented line goes on with the value above it.
            if line.starts_with(char::is_whitespace) {
                if let Some(value) = key.as_ref().and_then(|key| values.get_mut(key)) {
                    value.push('\n');
                    value.push_str(trimmed);
                }
                continue;
            }
            let split = trimmed.find(['=', ':']);
            if let Some(at) = split {
                let (name, value) = trimmed.split_at(at);
                let name = name.trim().to_owned();
                values.insert(
                    name.clone(),
                    value.get(1..).unwrap_or_default().trim().to_owned(),
                );
                *key = Some(name);
            }
        }
        Self { sections }
    }

    fn raw(&self, section: &str, key: &str) -> Option<&str> {
        self.sections.get(section)?.get(key).map(String::as_str)
    }

    fn has(&self, section: &str, key: &str) -> bool {
        self.raw(section, key).is_some()
    }
}

struct Reader<'a> {
    ini: &'a Ini,
    notes: Vec<String>,
}

impl Reader<'_> {
    /// The value as a literal; one that cannot be read is noted and skipped.
    fn literal(&mut self, section: &str, key: &str) -> Option<Literal> {
        let raw = self.ini.raw(section, key)?;
        match parse(raw) {
            Ok(value) => Some(value),
            Err(reason) => {
                self.notes.push(format!(
                    "[{section}] {key} could not be read ({reason}); skipped"
                ));
                None
            }
        }
    }

    fn text(&self, section: &str, key: &str) -> Option<String> {
        self.ini
            .raw(section, key)
            .map(str::to_owned)
            .filter(|text| !text.is_empty())
    }

    /// A string kept in Python notation, as the profile text is.
    fn quoted(&mut self, section: &str, key: &str) -> Option<String> {
        let raw = self.ini.raw(section, key)?;
        Some(match parse(raw) {
            Ok(Literal::Str(text)) => text,
            _ => raw.to_owned(),
        })
    }

    fn int(&mut self, section: &str, key: &str) -> Option<i64> {
        self.literal(section, key)?.as_int()
    }

    fn unsigned(&mut self, section: &str, key: &str) -> Option<u64> {
        u64::try_from(self.int(section, key)?).ok()
    }

    fn flag(&mut self, section: &str, key: &str) -> Option<bool> {
        self.literal(section, key)?.as_bool()
    }

    fn strings(&mut self, section: &str, key: &str) -> Vec<String> {
        self.literal(section, key)
            .as_ref()
            .and_then(Literal::as_list)
            .unwrap_or_default()
            .iter()
            .filter_map(|item| item.as_str().filter(|text| !text.is_empty()))
            .map(str::to_owned)
            .collect()
    }

    fn buddies(&mut self) -> Vec<UserEntry> {
        let Some(Literal::List(rows)) = self.literal("server", "userlist") else {
            return Vec::new();
        };
        rows.iter()
            .filter_map(|row| {
                let row = row.as_list()?;
                let name = row.first()?.as_str().filter(|name| !name.is_empty())?;
                let mut user = UserEntry::buddy(name);
                let text = |index: usize| row.get(index).and_then(Literal::as_str);
                let flag =
                    |index: usize| row.get(index).and_then(Literal::as_bool).unwrap_or(false);
                user.note = text(1).unwrap_or_default().to_owned();
                user.notify = flag(2);
                user.prioritized = flag(3);
                user.trusted = flag(4);
                user.last_seen = text(5).and_then(last_seen);
                user.country = text(6)
                    .and_then(|flag| flag.strip_prefix("flag_"))
                    .filter(|code| !code.is_empty())
                    .map(str::to_uppercase);
                Some(user)
            })
            .collect()
    }

    fn lists(&mut self) -> Vec<ListItem> {
        let mut items = Vec::new();
        for (key, kind) in [
            ("banlist", ListKind::BannedUsers),
            ("ignorelist", ListKind::IgnoredUsers),
        ] {
            for value in self.strings("server", key) {
                items.push(ListItem {
                    kind,
                    value,
                    reason: String::new(),
                });
            }
        }
        // An address list maps each address to the user it was saved for.
        for (key, kind) in [
            ("ipblocklist", ListKind::BannedIps),
            ("ipignorelist", ListKind::IgnoredIps),
        ] {
            let Some(Literal::Dict(entries)) = self.literal("server", key) else {
                continue;
            };
            for (address, user) in entries {
                if let Some(address) = address.as_str().filter(|address| !address.is_empty()) {
                    items.push(ListItem {
                        kind,
                        value: address.to_owned(),
                        reason: user.as_str().unwrap_or_default().to_owned(),
                    });
                }
            }
        }
        items
    }

    /// `[(name, path)]` pairs of a share list.
    fn share_roots(&mut self, key: &str, level: PermissionLevel) -> Vec<ShareRootConfig> {
        let Some(Literal::List(rows)) = self.literal("transfers", key) else {
            return Vec::new();
        };
        rows.iter()
            .filter_map(|row| {
                let row = row.as_list()?;
                let name = row.first()?.as_str()?;
                let path = row.get(1)?.as_str().filter(|path| !path.is_empty())?;
                Some(ShareRootConfig {
                    path: PathBuf::from(path),
                    name: Some(name.to_owned()).filter(|name| !name.is_empty()),
                    level,
                })
            })
            .collect()
    }
}

/// `mm/dd/YYYY HH:MM:SS`, as Nicotine+ writes a buddy's last seen time; "Never seen" and the
/// empty string (online) are none.
fn last_seen(text: &str) -> Option<i64> {
    let (date, time) = text.split_once(' ')?;
    let mut date = date.split('/').map(|part| part.parse::<i64>().ok());
    let mut time = time.split(':').map(|part| part.parse::<i64>().ok());
    let (month, day, year) = (date.next()??, date.next()??, date.next()??);
    epoch_seconds(
        year,
        month,
        day,
        time.next()??,
        time.next()??,
        time.next()??,
    )
}

fn settings(reader: &mut Reader<'_>, config: &mut Config) {
    let note = |reader: &mut Reader<'_>, text: &str| reader.notes.push(text.to_owned());

    // [server]
    if let Some(Literal::List(address)) = reader.literal("server", "server")
        && let (Some(host), Some(port)) = (
            address.first().and_then(Literal::as_str),
            address.get(1).and_then(Literal::as_int),
        )
    {
        config.server = format!("{host}:{port}");
    }
    if let Some(login) = reader.text("server", "login") {
        config.username = Some(login);
    }
    if let Some(password) = reader.text("server", "passw") {
        config.password = Some(password);
        note(
            reader,
            "the password was copied into orf.toml in plain text, as Nicotine+ keeps it; use password_file or ORF_PASSWORD instead if you prefer",
        );
    }
    if let Some(Literal::List(range)) = reader.literal("server", "portrange") {
        let ends: Vec<_> = range.iter().filter_map(Literal::as_int).collect();
        if let Some(port) = ends.first().and_then(|port| u16::try_from(*port).ok()) {
            config.listen_port = port;
        }
        if ends.first() != ends.get(1) {
            note(
                reader,
                "Nicotine+ listens on the first free port of a range; orf uses the first port of it only",
            );
        }
    }
    if let Some(upnp) = reader.flag("server", "upnp") {
        config.network.upnp = upnp;
    }
    let rooms = reader.strings("server", "autojoin");
    if !rooms.is_empty() {
        config.rooms.auto_join = rooms;
    }

    // [transfers]: folders
    if let Some(dir) = reader.text("transfers", "downloaddir") {
        config.download_dir = PathBuf::from(dir);
    }
    if let Some(dir) = reader.text("transfers", "incompletedir") {
        config.downloads.incomplete_dir = Some(PathBuf::from(dir));
    }
    let mut roots = reader.share_roots("shared", PermissionLevel::Public);
    roots.extend(reader.share_roots("buddyshared", PermissionLevel::Buddy));
    roots.extend(reader.share_roots("trustedshared", PermissionLevel::Trusted));
    for root in roots {
        match config
            .shares
            .roots
            .iter_mut()
            .find(|known| known.path == root.path)
        {
            Some(known) => *known = root,
            None => config.shares.roots.push(root),
        }
    }
    if let Some(flag) = reader.flag("transfers", "reveal_buddy_shares") {
        config.shares.reveal_buddy = flag;
    }
    if let Some(flag) = reader.flag("transfers", "reveal_trusted_shares") {
        config.shares.reveal_trusted = flag;
    }
    if let Some(flag) = reader.flag("transfers", "rescanonstartup") {
        config.shares.scan_on_startup = flag;
    }

    // [transfers]: speeds. The mode says which limit Nicotine+ applies.
    for (mode_key, primary_key, alt_key, primary, alt, what) in [
        (
            "use_upload_speed_limit",
            "uploadlimit",
            "uploadlimitalt",
            &mut config.uploads.speed_limit,
            &mut config.uploads.speed_limit_alt,
            "upload",
        ),
        (
            "use_download_speed_limit",
            "downloadlimit",
            "downloadlimitalt",
            &mut config.downloads.speed_limit,
            &mut config.downloads.speed_limit_alt,
            "download",
        ),
    ] {
        let primary_limit = reader.unsigned("transfers", primary_key).unwrap_or(0);
        let alt_limit = reader.unsigned("transfers", alt_key).unwrap_or(0);
        *alt = alt_limit;
        *primary = match reader.text("transfers", mode_key).as_deref() {
            Some("primary") => primary_limit,
            Some("alternative") => alt_limit,
            Some(_) => 0,
            // Before the mode existed, a limit was on when it was not zero.
            None => primary_limit,
        };
        if *primary == 0 && primary_limit > 0 {
            note(
                reader,
                &format!(
                    "the {what} speed limit of {primary_limit} KiB/s is off in Nicotine+, so it is not set"
                ),
            );
        }
    }

    // [transfers]: upload queue
    if reader.flag("transfers", "useupslots") == Some(true) {
        if let Some(slots) = reader.unsigned("transfers", "uploadslots") {
            config.uploads.slots = u32::try_from(slots).unwrap_or(u32::MAX);
        }
    } else if reader.ini.has("transfers", "useupslots") {
        note(
            reader,
            "Nicotine+ limits uploads by bandwidth, not by slots; the slot count of orf stays at its default",
        );
    }
    if let Some(fifo) = reader.flag("transfers", "fifoqueue") {
        config.uploads.strategy = if fifo {
            QueueStrategy::Fifo
        } else {
            QueueStrategy::RoundRobin
        };
    }
    if let Some(flag) = reader.flag("transfers", "preferfriends") {
        config.uploads.prioritize_buddies = flag;
    }
    if let Some(flag) = reader.flag("transfers", "friendsnolimits") {
        config.uploads.buddies_no_limits = flag;
    }
    if let Some(files) = reader.unsigned("transfers", "filelimit") {
        config.uploads.queue_files = u32::try_from(files).unwrap_or(u32::MAX);
    }
    if let Some(megabytes) = reader.unsigned("transfers", "queuelimit") {
        config.uploads.queue_megabytes = megabytes;
    }
    if reader.flag("transfers", "usecustomban") == Some(true)
        && let Some(message) = reader.text("transfers", "customban")
    {
        config.uploads.ban_message = message;
    }
    let countries: Vec<String> = reader
        .strings("transfers", "geoblockcc")
        .into_iter()
        .map(|code| code.to_uppercase())
        .collect();
    if !countries.is_empty() {
        config.uploads.geoblock.countries = countries;
        if reader.flag("transfers", "usecustomgeoblock") == Some(true)
            && let Some(message) = reader.text("transfers", "customgeoblock")
        {
            config.uploads.geoblock.message = message;
        }
        if reader.flag("transfers", "geoblock") == Some(true) {
            note(
                reader,
                "the geo-block countries were imported but the geo-block is off: orf needs a country database (uploads.geoblock.database) before it can be enabled",
            );
        }
    }

    // [transfers]: download filters
    if reader.flag("transfers", "enablefilters") == Some(true) {
        if let Some(Literal::List(rows)) = reader.literal("transfers", "downloadfilters") {
            for row in &rows {
                let Some([pattern, escaped, ..]) = row.as_list() else {
                    continue;
                };
                let (Some(pattern), Some(escaped)) = (pattern.as_str(), escaped.as_bool()) else {
                    continue;
                };
                let source = if escaped {
                    regex::escape(pattern).replace("\\*", ".*")
                } else {
                    pattern.to_owned()
                };
                let filter = format!("(?i)^(?:{source})$");
                if regex::Regex::new(&filter).is_ok() {
                    if !config.downloads.filters.contains(&filter) {
                        config.downloads.filters.push(filter);
                    }
                } else {
                    note(
                        reader,
                        &format!(
                            "the download filter '{pattern}' is not a regular expression orf understands; skipped"
                        ),
                    );
                }
            }
        }
    } else if reader.ini.has("transfers", "downloadfilters") {
        note(
            reader,
            "the download filters are off in Nicotine+, so they are not imported",
        );
    }

    // [userinfo], [searches]
    if let Some(text) = reader.quoted("userinfo", "descr") {
        config.profile.description = text;
    }
    if let Some(picture) = reader.text("userinfo", "pic") {
        config.profile.picture = Some(PathBuf::from(picture));
    }
    if let Some(max) = reader.unsigned("searches", "maxresults") {
        config.search.incoming_max_results = u32::try_from(max).unwrap_or(u32::MAX);
    }
}

type Rows = (Vec<NewTransfer>, Vec<String>);

/// Reads one transfer list.
fn transfers(json: &str, direction: Direction, at: i64) -> Result<Rows, ImportError> {
    let name = match direction {
        Direction::Download => "downloads.json",
        Direction::Upload => "uploads.json",
    };
    let rows: serde_json::Value =
        serde_json::from_str(json).map_err(|error| ImportError::Format {
            what: name.to_owned(),
            reason: error.to_string(),
        })?;
    let rows = rows.as_array().ok_or_else(|| ImportError::Format {
        what: name.to_owned(),
        reason: "expected a list of rows".to_owned(),
    })?;
    let mut transfers = Vec::new();
    let mut skipped = 0usize;
    for row in rows {
        match transfer(
            row.as_array().map(Vec::as_slice).unwrap_or_default(),
            direction,
            at,
        ) {
            Some(transfer) => transfers.push(transfer),
            None => skipped += 1,
        }
    }
    let notes = if skipped > 0 {
        vec![format!(
            "{skipped} rows of {name} were not understood; skipped"
        )]
    } else {
        Vec::new()
    };
    Ok((transfers, notes))
}

fn transfer(row: &[serde_json::Value], direction: Direction, at: i64) -> Option<NewTransfer> {
    let text = |index: usize| row.get(index).and_then(serde_json::Value::as_str);
    let number = |index: usize| row.get(index).and_then(serde_json::Value::as_u64);
    let username = text(0).filter(|name| !name.is_empty())?;
    let virtual_path = text(1)?;
    let folder = text(2)?;
    let mut transfer = NewTransfer::new(direction, username, virtual_path, number(4).unwrap_or(0));
    transfer.state = match text(3) {
        Some("Finished") => TransferStates::COMPLETED | TransferStates::SUCCEEDED,
        // Nicotine+ calls a stopped transfer "Paused" and loads an old "Aborted" as one.
        Some("Paused" | "Aborted") => {
            TransferStates::QUEUED | TransferStates::LOCALLY | TransferStates::PAUSED
        }
        Some("Filtered") => {
            TransferStates::COMPLETED | TransferStates::REJECTED | TransferStates::LOCALLY
        }
        // What was left when the program closed is a transfer the peer went away from.
        _ => TransferStates::COMPLETED | TransferStates::ERRORED,
    };
    // The store counts the bytes done from the start offset.
    transfer.start_offset = if transfer.state.is_succeeded() {
        transfer.size
    } else {
        number(5).unwrap_or(0).min(transfer.size)
    };
    if !folder.is_empty() {
        let name = virtual_path
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or(virtual_path);
        transfer.local_path = Some(Path::new(folder).join(name).to_string_lossy().into_owned());
    }
    transfer.attributes = attributes(row);
    transfer.requested_at = at;
    Some(transfer)
}

/// The attributes of a row: the dictionary of Nicotine+ 3.3 and later, or the bitrate and
/// length strings before it.
fn attributes(row: &[serde_json::Value]) -> FileAttributes {
    let mut attributes = FileAttributes::default();
    let Some(raw) = row.get(6) else {
        return attributes;
    };
    let dictionary = match raw {
        serde_json::Value::Object(map) => Some(map.clone()),
        serde_json::Value::String(text) => match parse(text) {
            Ok(Literal::Dict(entries)) => Some(
                entries
                    .into_iter()
                    .filter_map(|(key, value)| {
                        Some((
                            key.as_str()
                                .map(str::to_owned)
                                .or(key.as_int().map(|k| k.to_string()))?,
                            value.as_int().map(serde_json::Value::from)?,
                        ))
                    })
                    .collect(),
            ),
            _ => None,
        },
        _ => None,
    };
    let get = |map: &serde_json::Map<String, serde_json::Value>, key: &str| {
        map.get(key)
            .and_then(serde_json::Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
    };
    if let Some(map) = dictionary {
        attributes.bitrate = get(&map, "0");
        attributes.duration = get(&map, "1");
        attributes.vbr = get(&map, "2").is_some_and(|vbr| vbr != 0);
        attributes.sample_rate = get(&map, "4");
        attributes.bit_depth = get(&map, "5");
        return attributes;
    }
    // Legacy: "256" or "256 (vbr)", and the length as "H:MM:SS" in the next column.
    let legacy = match raw {
        serde_json::Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    attributes.vbr = legacy.contains("(vbr)");
    attributes.bitrate = legacy.replace(" (vbr)", "").trim().parse().ok();
    if let Some(length) = row
        .get(7)
        .and_then(serde_json::Value::as_str)
        .filter(|l| l.contains(':'))
    {
        let seconds = length.split(':').try_fold(0u32, |total, part| {
            total.checked_mul(60)?.checked_add(part.parse().ok()?)
        });
        attributes.duration = seconds;
    }
    attributes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    const CONFIG: &str = include_str!("../../tests/fixtures/nicotine/config");
    const DOWNLOADS: &str = include_str!("../../tests/fixtures/nicotine/downloads.json");
    const UPLOADS: &str = include_str!("../../tests/fixtures/nicotine/uploads.json");

    /// The fixture with some of its lines replaced; each must be there.
    fn edited(changes: &[(&str, &str)]) -> String {
        let mut text = CONFIG.to_owned();
        for (from, to) in changes {
            assert!(text.contains(from), "the fixture has no '{from}'");
            text = text.replace(from, to);
        }
        text
    }

    fn run(config: &str) -> Imported {
        import(
            config,
            Some(DOWNLOADS),
            Some(UPLOADS),
            Config::default(),
            1_000,
        )
        .unwrap()
    }

    #[test]
    fn a_real_looking_config_becomes_settings() {
        let imported = run(CONFIG);
        let config = &imported.config;
        assert_eq!(config.server, "server.slsknet.org:2242");
        assert_eq!(config.username.as_deref(), Some("alice_example"));
        assert_eq!(config.password.as_deref(), Some("not-a-real-password"));
        assert_eq!(config.listen_port, 2234);
        assert!(config.network.upnp);
        assert_eq!(
            config.download_dir,
            Path::new("/home/user/Downloads/nicotine")
        );
        assert_eq!(
            config.downloads.incomplete_dir.as_deref(),
            Some(Path::new("/home/user/.local/share/nicotine/incomplete"))
        );
        assert_eq!(config.rooms.auto_join, ["nicotine", "indie"]);
        assert_eq!(
            config.shares.roots,
            [ShareRootConfig {
                path: "/home/user/Music".into(),
                name: Some("Music".into()),
                level: PermissionLevel::Public,
            }]
        );
        // The limits are saved but off in this config; the queue limits are on.
        assert_eq!(config.uploads.speed_limit, 0);
        assert_eq!(config.uploads.speed_limit_alt, 100);
        assert_eq!(config.downloads.speed_limit_alt, 100);
        assert_eq!(
            (config.uploads.queue_files, config.uploads.queue_megabytes),
            (100, 10_000)
        );
        assert_eq!(config.search.incoming_max_results, 150);
        assert!(config.downloads.filters.is_empty());
        assert_eq!(imported.wishlist, ["autechre confield", "burial untrue"]);
        let notes = imported.notes.join("\n");
        for expected in [
            "plain text",
            "first port of it",
            "bandwidth",
            "download filters are off",
            "search history",
        ] {
            assert!(
                notes.contains(expected),
                "no note about '{expected}' in:\n{notes}"
            );
        }
        // What was written can be read again.
        let text = config.to_toml().unwrap();
        assert_eq!(
            &Config::from_sources(Some(&text), &|_| None).unwrap(),
            config
        );
    }

    #[test]
    fn buddies_keep_their_flags_note_country_and_last_seen() {
        let users = run(CONFIG).users;
        let names: Vec<_> = users.iter().map(|user| user.username.as_str()).collect();
        assert_eq!(names, ["friend_one", "friend_two", "friend_three"]);
        let one = &users[0];
        assert!(one.buddy && !one.trusted && !one.notify && !one.prioritized);
        assert_eq!(one.note, "met on a forum");
        assert_eq!(one.country.as_deref(), Some("IT"));
        assert_eq!(one.last_seen, epoch_seconds(2026, 12, 8, 1, 15, 25));
        let two = &users[1];
        assert!(two.trusted && two.notify && two.prioritized);
        assert_eq!((two.last_seen, two.country.as_deref()), (None, None));
        assert_eq!(
            users[2].last_seen, None,
            "online buddies have an empty last seen"
        );
    }

    #[test]
    fn transfers_keep_their_state_progress_and_attributes() {
        let imported = run(CONFIG);
        let downloads: Vec<_> = imported
            .transfers
            .iter()
            .filter(|transfer| transfer.direction == Direction::Download)
            .collect();
        assert_eq!(downloads.len(), 6);
        let done = downloads[0];
        assert_eq!(done.username, "peer_one");
        assert!(done.remote_path.starts_with("music\\Enya\\"));
        assert!(done.state.is_succeeded());
        assert_eq!((done.size, done.start_offset), (18_400_025, 18_400_025));
        assert_eq!(
            done.attributes,
            FileAttributes {
                duration: Some(208),
                sample_rate: Some(44_100),
                bit_depth: Some(16),
                ..FileAttributes::default()
            }
        );
        let local = done.local_path.as_deref().unwrap();
        assert!(
            local.starts_with("/home/user/Downloads/nicotine/Paint the Sky"),
            "{local}"
        );
        assert!(local.ends_with("16 - Boadicea.flac"), "{local}");

        let paused = downloads[3];
        assert!(paused.state.is_paused() && !paused.state.is_completed());
        assert_eq!((paused.size, paused.start_offset), (5_000_000, 1_200_000));
        assert_eq!(
            (paused.attributes.bitrate, paused.attributes.vbr),
            (Some(192), false)
        );

        let timed_out = downloads[4];
        assert!(timed_out.state.is_failed());
        assert_eq!(
            (timed_out.attributes.bitrate, timed_out.attributes.vbr),
            (Some(256), true)
        );
        assert_eq!(
            timed_out.attributes.duration,
            Some(205),
            "legacy H:MM:SS length"
        );

        let filtered = downloads[5];
        assert!(filtered.state.contains(TransferStates::REJECTED));

        let uploads: Vec<_> = imported
            .transfers
            .iter()
            .filter(|transfer| transfer.direction == Direction::Upload)
            .collect();
        assert_eq!(uploads.len(), 1);
        assert_eq!(uploads[0].username, "friend_one");
    }

    #[test]
    fn every_other_setting_has_a_home() {
        let imported = run(&edited(&[
            (
                "use_upload_speed_limit = unlimited",
                "use_upload_speed_limit = primary",
            ),
            (
                "use_download_speed_limit = unlimited",
                "use_download_speed_limit = alternative",
            ),
            ("useupslots = False", "useupslots = True"),
            ("uploadslots = 2", "uploadslots = 4"),
            ("fifoqueue = False", "fifoqueue = True"),
            ("preferfriends = False", "preferfriends = True"),
            ("friendsnolimits = False", "friendsnolimits = True"),
            ("usecustomban = False", "usecustomban = True"),
            ("\ngeoblock = False", "\ngeoblock = True"),
            ("geoblockcc = ['']", "geoblockcc = ['de', 'FR']"),
            ("usecustomgeoblock = False", "usecustomgeoblock = True"),
            (
                "buddyshared = []",
                "buddyshared = [('Pals', '/home/user/Pals')]",
            ),
            (
                "trustedshared = []",
                "trustedshared = [('Inner', '/home/user/Inner')]",
            ),
            ("reveal_buddy_shares = False", "reveal_buddy_shares = True"),
            ("banlist = []", "banlist = ['mallory', 'trudy']"),
            ("ignorelist = []", "ignorelist = ['spammer']"),
            (
                "ipblocklist = {}",
                "ipblocklist = {'203.0.113.7': 'mallory', '10.*.*.*': ''}",
            ),
            (
                "ipignorelist = {}",
                "ipignorelist = {'198.51.100.2': 'spammer'}",
            ),
            ("descr = ''", "descr = 'hello\\nthere'"),
            ("pic = \n", "pic = /home/user/me.png\n"),
            ("maxresults = 150", "maxresults = 75"),
        ]));
        let config = &imported.config;
        assert_eq!(config.uploads.speed_limit, 1000);
        assert_eq!(
            config.downloads.speed_limit, 100,
            "the alternative limit is the active one"
        );
        assert_eq!(config.uploads.slots, 4);
        assert_eq!(config.uploads.strategy, QueueStrategy::Fifo);
        assert!(config.uploads.prioritize_buddies && config.uploads.buddies_no_limits);
        assert_eq!(config.uploads.ban_message, "Banned, don't bother retrying");
        assert_eq!(config.uploads.geoblock.countries, ["DE", "FR"]);
        assert_eq!(
            config.uploads.geoblock.message,
            "Sorry, your country is blocked"
        );
        assert!(
            !config.uploads.geoblock.enabled,
            "it needs a database first"
        );
        let levels: Vec<_> = config
            .shares
            .roots
            .iter()
            .map(|root| (root.path.to_str().unwrap(), root.level))
            .collect();
        assert_eq!(
            levels,
            [
                ("/home/user/Music", PermissionLevel::Public),
                ("/home/user/Pals", PermissionLevel::Buddy),
                ("/home/user/Inner", PermissionLevel::Trusted),
            ]
        );
        assert!(config.shares.reveal_buddy && !config.shares.reveal_trusted);
        assert_eq!(config.profile.description, "hello\nthere");
        assert_eq!(
            config.profile.picture.as_deref(),
            Some(Path::new("/home/user/me.png"))
        );
        assert_eq!(config.search.incoming_max_results, 75);
        let items: Vec<_> = imported
            .list_entries
            .iter()
            .map(|item| (item.kind, item.value.as_str(), item.reason.as_str()))
            .collect();
        assert_eq!(
            items,
            [
                (ListKind::BannedUsers, "mallory", ""),
                (ListKind::BannedUsers, "trudy", ""),
                (ListKind::IgnoredUsers, "spammer", ""),
                (ListKind::BannedIps, "203.0.113.7", "mallory"),
                (ListKind::BannedIps, "10.*.*.*", ""),
                (ListKind::IgnoredIps, "198.51.100.2", "spammer"),
            ]
        );
        assert!(imported.notes.iter().any(|note| note.contains("geo-block")));
    }

    #[test]
    fn download_filters_become_file_name_expressions() {
        let imported = run(&edited(&[(
            "enablefilters = False\ndownloadregexp",
            "enablefilters = True\ndownloadregexp",
        )]));
        let filters = &imported.config.downloads.filters;
        let set = regex::RegexSet::new(filters).unwrap();
        for name in ["desktop.ini", "Desktop.INI", "x.url", "THUMBS.DB"] {
            assert!(set.is_match(name), "{name}");
        }
        for name in ["song.flac", "desktop.ini.flac", "xurl", "my-folder.jpg"] {
            assert!(!set.is_match(name), "{name}");
        }
        // A pattern the regex engine of orf cannot compile is dropped, and said so.
        assert!(
            imported.notes.iter().any(|note| note.contains("albumart")),
            "{:?}",
            imported.notes
        );
    }

    #[test]
    fn what_cannot_be_read_is_noted_and_the_rest_still_imports() {
        let imported = run(&edited(&[
            ("uploadlimit = 1000", "uploadlimit = lots"),
            ("banlist = []", "banlist = ['a'"),
        ]));
        assert_eq!(imported.config.uploads.speed_limit, 0);
        assert!(imported.list_entries.is_empty());
        let notes = imported.notes.join("\n");
        assert!(
            notes.contains("[transfers] uploadlimit") && notes.contains("[server] banlist"),
            "{notes}"
        );
        assert_eq!(imported.config.username.as_deref(), Some("alice_example"));
    }

    #[test]
    fn a_file_that_is_not_a_config_or_a_list_is_refused() {
        assert!(matches!(
            import("just text", None, None, Config::default(), 0),
            Err(ImportError::Format { .. })
        ));
        assert!(matches!(
            import(CONFIG, Some("{\"a\": 1}"), None, Config::default(), 0),
            Err(ImportError::Format { .. })
        ));
        assert!(matches!(
            import(
                CONFIG,
                Some("[[\"u\"], 7, [\"u\", \"p\", \"/f\", \"Finished\", 5, 5]]"),
                None,
                Config::default(),
                0
            )
            .map(|imported| imported.transfers.len()),
            Ok(1)
        ));
    }

    #[test]
    fn files_are_read_from_the_config_path_and_the_data_directory() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config");
        std::fs::write(&config_path, CONFIG).unwrap();
        std::fs::write(dir.path().join("downloads.json"), DOWNLOADS).unwrap();
        let imported = import_files(&config_path, dir.path(), Config::default(), 5).unwrap();
        assert_eq!(imported.transfers.len(), 6);
        assert!(
            imported
                .notes
                .iter()
                .any(|note| note.contains("uploads.json not found"))
        );
        assert!(matches!(
            import_files(&dir.path().join("nope"), dir.path(), Config::default(), 5),
            Err(ImportError::Read { .. })
        ));
    }

    #[test]
    fn the_import_lands_in_the_store_once() {
        let store = Store::open_in_memory().unwrap();
        let imported = run(CONFIG);
        let first = imported.apply(&store, 10).unwrap();
        assert_eq!(first.users, 3);
        assert_eq!(first.wishlist, 2);
        assert_eq!(first.transfers, 7);
        assert_eq!(
            imported.apply(&store, 20).unwrap(),
            super::super::ImportCounts::default()
        );
        let record = &store.transfers(Direction::Download, None).unwrap()[0];
        assert!(record.state.is_succeeded());
        assert_eq!(record.bytes_transferred, record.size);
        assert!(store.user("friend_two").unwrap().unwrap().trusted);
    }
}
