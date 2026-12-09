// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! slskd: `slskd.yml`, the `SLSKD_*` environment variables that override it, and the transfer
//! history in slskd's `transfers.db`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer};

use crate::config::Config;
use crate::shares::ShareRootConfig;
use crate::store::{Direction, ListKind, NewTransfer, PermissionLevel, TransferStates};
use crate::uploads::{GroupSettings, QueueStrategy};

use super::{ImportError, Imported, ListItem, epoch_seconds};

/// A table that is written as `~` or left empty counts as absent.
fn or_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

macro_rules! table {
    (struct $name:ident { $($field:ident : $ty:ty),* $(,)? }) => {
        #[derive(Debug, Default, Deserialize)]
        #[serde(default)]
        struct $name {
            $(#[serde(deserialize_with = "or_default")] $field: $ty,)*
        }
    };
}

table!(
    struct Options {
        directories: Directories,
        shares: Shares,
        transfers: Transfers,
        blacklist: Blacklist,
        filters: Filters,
        rooms: Vec<Option<String>>,
        retention: Retention,
        throttling: Throttling,
        soulseek: Soulseek,
    }
);
table!(
    struct Directories {
        incomplete: Option<String>,
        downloads: Option<String>,
    }
);
table!(
    struct Shares {
        directories: Vec<Option<String>>,
        filters: Vec<Option<String>>,
    }
);
table!(
    struct Transfers {
        upload: Upload,
        download: Download,
        groups: Groups,
    }
);
table!(
    struct Upload {
        slots: Option<u32>,
        speed_limit: Option<u64>,
        limits: Limits,
    }
);
table!(
    struct Download {
        speed_limit: Option<u64>,
    }
);
table!(
    struct Limits {
        queued: Queued,
        daily: Option<serde::de::IgnoredAny>,
        weekly: Option<serde::de::IgnoredAny>,
    }
);
table!(
    struct Queued {
        files: Option<u32>,
        megabytes: Option<u64>,
    }
);
table!(
    struct Groups {
        default: GroupUpload,
        leechers: Leechers,
        blacklisted: Blacklisted,
        user_defined: BTreeMap<String, UserGroup>,
    }
);
table!(
    struct GroupUpload {
        upload: UploadRules,
    }
);
table!(
    struct UploadRules {
        priority: Option<i32>,
        strategy: Option<String>,
        slots: Option<u32>,
        speed_limit: Option<u64>,
        limits: Limits,
    }
);
table!(
    struct Leechers {
        thresholds: Thresholds,
        upload: UploadRules,
    }
);
table!(
    struct Thresholds {
        files: Option<u32>,
        directories: Option<u32>,
    }
);
table!(
    struct Blacklisted {
        members: Vec<Option<String>>,
        patterns: Vec<Option<String>>,
        cidrs: Vec<Option<String>>,
    }
);
table!(
    struct UserGroup {
        upload: UploadRules,
        members: Vec<Option<String>>,
    }
);
table!(
    struct Blacklist {
        file: Option<String>,
    }
);
table!(
    struct Filters {
        search: SearchFilters,
    }
);
table!(
    struct SearchFilters {
        request: Vec<Option<String>>,
    }
);
table!(
    struct Retention {
        search: Option<u64>,
        transfers: RetentionTransfers,
        logs: Option<u64>,
    }
);
table!(
    struct RetentionTransfers {
        upload: BTreeMap<String, Option<u64>>,
        download: BTreeMap<String, Option<u64>>,
    }
);
table!(
    struct Throttling {
        search: SearchThrottling,
    }
);
table!(
    struct SearchThrottling {
        incoming: Incoming,
    }
);
table!(
    struct Incoming {
        concurrency: Option<u32>,
        circuit_breaker: Option<u32>,
        response_file_limit: Option<u32>,
    }
);
table!(
    struct Soulseek {
        address: Option<String>,
        port: Option<u16>,
        username: Option<String>,
        password: Option<String>,
        description: Option<String>,
        picture: Option<String>,
        listen_port: Option<u16>,
    }
);

/// Reads `slskd.yml` (when given), applies the `SLSKD_*` variables over it, and converts the
/// result.
pub fn import_files(
    yaml_path: Option<&Path>,
    env: &dyn Fn(&str) -> Option<String>,
    base: Config,
) -> Result<Imported, ImportError> {
    let yaml = yaml_path
        .map(|path| {
            std::fs::read_to_string(path).map_err(|source| ImportError::Read {
                path: path.to_owned(),
                source,
            })
        })
        .transpose()?;
    import(yaml.as_deref(), env, base)
}

/// Converts the text of `slskd.yml` and the environment; the file may be absent.
pub fn import(
    yaml: Option<&str>,
    env: &dyn Fn(&str) -> Option<String>,
    base: Config,
) -> Result<Imported, ImportError> {
    let mut options: Options = match yaml.filter(|text| !text.trim().is_empty()) {
        Some(text) => yaml_serde::from_str(text).map_err(|error| ImportError::Format {
            what: "slskd.yml".to_owned(),
            reason: error.to_string(),
        })?,
        None => Options::default(),
    };
    apply_env(&mut options, env)?;
    let mut imported = Imported {
        config: base,
        ..Imported::default()
    };
    convert(&options, &mut imported);
    imported.config.validate()?;
    Ok(imported)
}

fn apply_env(
    options: &mut Options,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<(), ImportError> {
    let get = |name: &str| env(&format!("SLSKD_{name}")).filter(|value| !value.trim().is_empty());
    let number = |name: &str| -> Result<Option<u64>, ImportError> {
        get(name)
            .map(|value| {
                value.trim().parse().map_err(|_| ImportError::Format {
                    what: format!("SLSKD_{name}"),
                    reason: format!("'{value}' is not a whole number"),
                })
            })
            .transpose()
    };
    let number32 = |name: &str| -> Result<Option<u32>, ImportError> {
        Ok(number(name)?.map(|value| u32::try_from(value).unwrap_or(u32::MAX)))
    };
    let port = |name: &str| -> Result<Option<u16>, ImportError> {
        number(name)?
            .map(|value| {
                u16::try_from(value).map_err(|_| ImportError::Format {
                    what: format!("SLSKD_{name}"),
                    reason: format!("{value} is not a port"),
                })
            })
            .transpose()
    };
    // slskd separates the items of a list variable with semicolons.
    let list = |name: &str| {
        get(name).map(|value| {
            value
                .split(';')
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(|item| Some(item.to_owned()))
                .collect::<Vec<_>>()
        })
    };

    let soulseek = &mut options.soulseek;
    soulseek.address = get("SLSK_ADDRESS").or(soulseek.address.take());
    soulseek.port = port("SLSK_PORT")?.or(soulseek.port);
    soulseek.username = get("SLSK_USERNAME").or(soulseek.username.take());
    soulseek.password = get("SLSK_PASSWORD").or(soulseek.password.take());
    soulseek.description = get("SLSK_DESCRIPTION").or(soulseek.description.take());
    soulseek.picture = get("SLSK_PICTURE").or(soulseek.picture.take());
    soulseek.listen_port = port("SLSK_LISTEN_PORT")?.or(soulseek.listen_port);

    let directories = &mut options.directories;
    directories.incomplete = get("INCOMPLETE_DIR").or(directories.incomplete.take());
    directories.downloads = get("DOWNLOADS_DIR").or(directories.downloads.take());
    if let Some(shared) = list("SHARED_DIR") {
        options.shares.directories = shared;
    }
    if let Some(filters) = list("SHARE_FILTER") {
        options.shares.filters = filters;
    }
    if let Some(rooms) = list("ROOMS") {
        options.rooms = rooms;
    }
    if let Some(filters) = list("SEARCH_REQUEST_FILTER") {
        options.filters.search.request = filters;
    }
    let transfers = &mut options.transfers;
    transfers.upload.slots = number32("UPLOAD_SLOTS")?.or(transfers.upload.slots);
    transfers.upload.speed_limit = number("UPLOAD_SPEED_LIMIT")?.or(transfers.upload.speed_limit);
    transfers.download.speed_limit =
        number("DOWNLOAD_SPEED_LIMIT")?.or(transfers.download.speed_limit);
    options.blacklist.file = get("BLACKLIST_FILE").or(options.blacklist.file.take());
    let incoming = &mut options.throttling.search.incoming;
    incoming.concurrency =
        number32("THROTTLING_SEARCH_INCOMING_CONCURRENCY")?.or(incoming.concurrency);
    incoming.circuit_breaker =
        number32("THROTTLING_SEARCH_INCOMING_CIRCUIT_BREAKER")?.or(incoming.circuit_breaker);
    incoming.response_file_limit = number32("THROTTLING_SEARCH_INCOMING_RESPONSE_FILE_LIMIT")?
        .or(incoming.response_file_limit);
    Ok(())
}

fn present(items: &[Option<String>]) -> impl Iterator<Item = &str> {
    items
        .iter()
        .filter_map(|item| item.as_deref())
        .map(str::trim)
        .filter(|item| !item.is_empty())
}

fn strategy(name: &str, notes: &mut Vec<String>) -> Option<QueueStrategy> {
    match name.to_ascii_lowercase().as_str() {
        "roundrobin" => Some(QueueStrategy::RoundRobin),
        "firstinfirstout" => Some(QueueStrategy::Fifo),
        other => {
            notes.push(format!(
                "the queue strategy '{other}' is not known; skipped"
            ));
            None
        }
    }
}

/// Keeps the expressions that compile, and says so for the others.
fn regexes(items: &[Option<String>], what: &str, notes: &mut Vec<String>) -> Vec<String> {
    present(items)
        .filter(|pattern| match regex::Regex::new(pattern) {
            Ok(_) => true,
            Err(_) => {
                notes.push(format!(
                    "the {what} '{pattern}' is not a regular expression orf understands; skipped"
                ));
                false
            }
        })
        .map(str::to_owned)
        .collect()
}

fn days(minutes: u64) -> u32 {
    u32::try_from(minutes.div_ceil(1440)).unwrap_or(u32::MAX)
}

fn convert(options: &Options, imported: &mut Imported) {
    let config = &mut imported.config;
    let notes = &mut imported.notes;

    let soulseek = &options.soulseek;
    if let Some(address) = &soulseek.address {
        config.server = format!("{address}:{}", soulseek.port.unwrap_or(2271));
    }
    if let Some(username) = &soulseek.username {
        config.username = Some(username.clone());
    }
    if let Some(password) = &soulseek.password {
        config.password = Some(password.clone());
        notes.push("the password was copied into orf.toml in plain text; use password_file or ORF_PASSWORD instead if you prefer".to_owned());
    }
    if let Some(description) = &soulseek.description {
        config.profile.description = description.trim_end().to_owned();
    }
    if let Some(picture) = &soulseek.picture {
        config.profile.picture = Some(PathBuf::from(picture));
    }
    if let Some(port) = soulseek.listen_port {
        config.listen_port = port;
    }

    if let Some(dir) = &options.directories.downloads {
        config.download_dir = PathBuf::from(dir);
    }
    if let Some(dir) = &options.directories.incomplete {
        config.downloads.incomplete_dir = Some(PathBuf::from(dir));
    }

    // Shares: `[Alias]/path` names the folder, `!/path` leaves a folder out.
    for entry in present(&options.shares.directories) {
        if entry.starts_with('!') || entry.starts_with('-') {
            notes.push(format!(
                "the exclusion '{entry}' is not imported; use shares.filters to leave files out"
            ));
            continue;
        }
        let (name, path) = match entry
            .strip_prefix('[')
            .and_then(|rest| rest.split_once(']'))
        {
            Some((alias, path)) => (Some(alias.to_owned()), path.trim()),
            None => (None, entry),
        };
        let root = ShareRootConfig {
            path: PathBuf::from(path),
            name,
            level: PermissionLevel::Public,
        };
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
    let filters = regexes(&options.shares.filters, "share filter", notes);
    if !filters.is_empty() {
        config.shares.filters = filters;
    }

    // Uploads.
    let upload = &options.transfers.upload;
    if let Some(slots) = upload.slots {
        config.uploads.slots = slots;
    }
    if let Some(speed) = upload.speed_limit {
        config.uploads.speed_limit = speed;
    }
    let default = &options.transfers.groups.default.upload;
    // slskd enforces the global queue limits and the default group's together, so the tighter
    // of the two is the limit a user meets.
    let tighter = |a: Option<u64>, b: Option<u64>| match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    if let Some(files) = tighter(
        upload.limits.queued.files.map(u64::from),
        default.limits.queued.files.map(u64::from),
    ) {
        config.uploads.queue_files = u32::try_from(files).unwrap_or(u32::MAX);
    }
    if let Some(megabytes) = tighter(
        upload.limits.queued.megabytes,
        default.limits.queued.megabytes,
    ) {
        config.uploads.queue_megabytes = megabytes;
    }
    if let Some(name) = &default.strategy
        && let Some(strategy) = strategy(name, notes)
    {
        config.uploads.strategy = strategy;
    }
    if let Some(speed) = options.transfers.download.speed_limit {
        config.downloads.speed_limit = speed;
    }

    let period = |limits: &Limits| limits.daily.is_some() || limits.weekly.is_some();
    let mut has_period_limits = period(&upload.limits) || period(&default.limits);

    // Leechers. The group exists in every slskd, so it is carried over when the file says
    // anything about it.
    let leechers = &options.transfers.groups.leechers;
    let rules = &leechers.upload;
    let leechers_set = leechers.thresholds.files.is_some()
        || leechers.thresholds.directories.is_some()
        || rules.priority.is_some()
        || rules.strategy.is_some()
        || rules.slots.is_some()
        || rules.speed_limit.is_some()
        || rules.limits.queued.files.is_some()
        || rules.limits.queued.megabytes.is_some();
    if leechers_set {
        let target = &mut config.uploads.leechers;
        target.enabled = true;
        if let Some(files) = leechers.thresholds.files {
            target.min_files = files;
        }
        if let Some(directories) = leechers.thresholds.directories {
            target.min_directories = directories;
        }
        target.priority = rules.priority.or(target.priority);
        target.strategy = rules
            .strategy
            .as_deref()
            .and_then(|name| strategy(name, notes))
            .or(target.strategy);
        target.slots = rules.slots.or(target.slots);
        target.speed_limit = rules.speed_limit.or(target.speed_limit);
        target.queue_files = rules.limits.queued.files.or(target.queue_files);
        target.queue_megabytes = rules.limits.queued.megabytes.or(target.queue_megabytes);
        has_period_limits |= period(&rules.limits);
    }

    // Groups of users.
    for (name, group) in &options.transfers.groups.user_defined {
        let rules = &group.upload;
        config.uploads.groups.insert(
            name.clone(),
            GroupSettings {
                members: present(&group.members).map(str::to_owned).collect(),
                priority: rules.priority,
                strategy: rules
                    .strategy
                    .as_deref()
                    .and_then(|name| strategy(name, notes)),
                slots: rules.slots,
                speed_limit: rules.speed_limit,
                queue_files: rules.limits.queued.files,
                queue_megabytes: rules.limits.queued.megabytes,
            },
        );
        has_period_limits |= period(&rules.limits);
    }
    if has_period_limits {
        notes.push(
            "daily and weekly upload limits are not supported; only the queue limits were imported"
                .to_owned(),
        );
    }

    // The blacklist group.
    let blacklisted = &options.transfers.groups.blacklisted;
    for member in present(&blacklisted.members) {
        imported.list_entries.push(ListItem {
            kind: ListKind::BannedUsers,
            value: member.to_owned(),
            reason: String::new(),
        });
    }
    for cidr in present(&blacklisted.cidrs) {
        imported.list_entries.push(ListItem {
            kind: ListKind::BannedIps,
            value: cidr.to_owned(),
            reason: String::new(),
        });
    }
    if present(&blacklisted.patterns).next().is_some() {
        notes.push("blacklisted username patterns are not supported; skipped".to_owned());
    }
    if let Some(file) = &options.blacklist.file {
        notes.push(format!(
            "the address blacklist file '{file}' is not read; add its entries with the ban list"
        ));
    }

    // The rest.
    let rooms: Vec<String> = present(&options.rooms).map(str::to_owned).collect();
    if !rooms.is_empty() {
        config.rooms.auto_join = rooms;
    }
    let search_filters = regexes(&options.filters.search.request, "search filter", notes);
    if !search_filters.is_empty() {
        config.search.incoming_filters = search_filters;
    }
    let incoming = &options.throttling.search.incoming;
    if let Some(value) = incoming.concurrency {
        config.search.incoming_concurrency = value;
    }
    if let Some(value) = incoming.circuit_breaker {
        config.search.incoming_circuit_breaker = value;
    }
    if let Some(value) = incoming.response_file_limit {
        config.search.incoming_max_results = value;
    }
    let retention = &options.retention;
    if let Some(minutes) = retention.search {
        config.retention.searches_days = days(minutes);
    }
    let longest = retention
        .transfers
        .upload
        .values()
        .chain(retention.transfers.download.values())
        .flatten()
        .max();
    if let Some(minutes) = longest {
        config.retention.transfers_days = days(*minutes);
    }
    if let Some(logs) = retention.logs {
        config.retention.events_days = u32::try_from(logs).unwrap_or(u32::MAX);
    }
}

/// `<app dir>/data/transfers.db`, where slskd keeps its transfer history: the app directory
/// is `SLSKD_APP_DIR` or `slskd` in the local data directory.
#[must_use]
pub fn default_database_path(env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let app_dir = env("SLSKD_APP_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::data_local_dir().map(|dir| dir.join("slskd")))?;
    Some(app_dir.join("data").join("transfers.db"))
}

/// Reads the transfers of slskd's database, opened read-only; the ones slskd marked removed
/// are left out.
pub fn read_transfers(path: &Path) -> Result<Vec<NewTransfer>, ImportError> {
    use rusqlite::{Connection, OpenFlags};

    let format_error = |error: rusqlite::Error| ImportError::Format {
        what: path.display().to_string(),
        reason: error.to_string(),
    };
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(format_error)?;
    let mut statement = connection
        .prepare(
            "SELECT Username, Direction, Filename, Size, State, RequestedAt, BytesTransferred, \
             BatchId FROM Transfers WHERE Removed = 0 ORDER BY RequestedAt",
        )
        .map_err(format_error)?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, Option<String>>(7)?,
            ))
        })
        .map_err(format_error)?;
    let mut transfers = Vec::new();
    for row in rows {
        let (user, direction, filename, size, state, requested, bytes, batch) =
            row.map_err(format_error)?;
        let direction = if direction.eq_ignore_ascii_case("Upload") {
            Direction::Upload
        } else {
            Direction::Download
        };
        let size = u64::try_from(size).unwrap_or(0);
        let mut transfer = NewTransfer::new(direction, &user, &filename, size);
        transfer.state = TransferStates(u32::try_from(state).unwrap_or(0));
        transfer.start_offset = u64::try_from(bytes).unwrap_or(0).min(size);
        transfer.batch_id = batch;
        if let Some(at) = requested.as_deref().and_then(timestamp) {
            transfer.requested_at = at;
        }
        transfers.push(transfer);
    }
    Ok(transfers)
}

/// `YYYY-MM-DD HH:MM:SS` with optional fractions, a `T` for the space and a `Z`, as Entity
/// Framework writes a date.
fn timestamp(text: &str) -> Option<i64> {
    let text = text.trim().trim_end_matches('Z');
    let (date, time) = text.split_once([' ', 'T'])?;
    let mut date = date.split('-').map(|part| part.parse::<i64>().ok());
    let time = time.split('.').next()?;
    let mut time = time.split(':').map(|part| part.parse::<i64>().ok());
    epoch_seconds(
        date.next()??,
        date.next()??,
        date.next()??,
        time.next()??,
        time.next()??,
        time.next().flatten().unwrap_or(0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_of_entity_framework() {
        assert_eq!(
            timestamp("2024-02-29 12:30:15.1234567"),
            Some(1_709_209_815)
        );
        assert_eq!(timestamp("2024-02-29T12:30:15Z"), Some(1_709_209_815));
        assert_eq!(timestamp("never"), None);
    }
}

#[cfg(test)]
mod import_tests {
    use super::*;
    use crate::store::Store;

    const YAML: &str = include_str!("../../tests/fixtures/slskd/slskd.yml");
    const EXAMPLE: &str = include_str!("../../tests/fixtures/slskd/slskd.example.yml");

    fn no_env(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn the_settings_file_becomes_settings() {
        let imported = import(Some(YAML), &no_env, Config::default()).unwrap();
        let config = &imported.config;
        assert_eq!(config.server, "vps.slsknet.org:2271");
        assert_eq!(config.username.as_deref(), Some("alice_example"));
        assert_eq!(config.password.as_deref(), Some("not-a-real-password"));
        assert_eq!(config.listen_port, 50_300);
        assert_eq!(config.profile.description, "An example user.");
        assert_eq!(
            config.profile.picture.as_deref(),
            Some(Path::new("path/to/slsk-profile-picture.jpg"))
        );
        assert_eq!(config.download_dir, Path::new("/data/downloads"));
        assert_eq!(
            config.downloads.incomplete_dir.as_deref(),
            Some(Path::new("/data/incomplete"))
        );
        assert_eq!(config.downloads.speed_limit, 1000);
        assert_eq!(config.rooms.auto_join, ["indie", "jazz"]);

        let roots: Vec<_> = config
            .shares
            .roots
            .iter()
            .map(|root| (root.path.to_str().unwrap(), root.name.as_deref()))
            .collect();
        assert_eq!(
            roots,
            [("/data/music", None), ("/data/mixes", Some("Mixes"))]
        );
        assert_eq!(
            config.shares.filters,
            [r"\.ini$", "Thumbs.db$", r"\.DS_Store$"]
        );

        let uploads = &config.uploads;
        assert_eq!((uploads.slots, uploads.speed_limit), (20, 1000));
        assert_eq!(
            (uploads.queue_files, uploads.queue_megabytes),
            (150, 1500),
            "the tighter limit wins"
        );
        assert_eq!(uploads.strategy, QueueStrategy::RoundRobin);
        let leechers = &uploads.leechers;
        assert!(leechers.enabled);
        assert_eq!((leechers.min_files, leechers.min_directories), (1, 1));
        assert_eq!(
            (leechers.priority, leechers.slots, leechers.speed_limit),
            (Some(999), Some(1), Some(100))
        );
        assert_eq!(
            (leechers.queue_files, leechers.queue_megabytes),
            (Some(15), Some(150))
        );
        let buddies = &uploads.groups["my_buddies"];
        assert_eq!(buddies.members, ["alice", "bob"]);
        assert_eq!(
            (buddies.priority, buddies.strategy, buddies.slots),
            (Some(250), Some(QueueStrategy::Fifo), Some(10))
        );
        assert_eq!(buddies.queue_files, Some(1000));

        assert_eq!(config.search.incoming_filters, ["^.{1,2}$"]);
        assert_eq!(
            (
                config.search.incoming_concurrency,
                config.search.incoming_circuit_breaker,
                config.search.incoming_max_results
            ),
            (10, 500, 500)
        );
        assert_eq!(config.retention.searches_days, 7);
        assert_eq!(config.retention.transfers_days, 14);
        assert_eq!(config.retention.events_days, 180);

        let items: Vec<_> = imported
            .list_entries
            .iter()
            .map(|item| (item.kind, item.value.as_str()))
            .collect();
        assert_eq!(
            items,
            [
                (ListKind::BannedUsers, "mallory"),
                (ListKind::BannedIps, "203.0.113.0/24")
            ]
        );
        let notes = imported.notes.join("\n");
        for expected in [
            "plain text",
            "daily and weekly",
            "exclusion '!/data/music/private'",
            "patterns",
            "blacklist.cidr",
        ] {
            assert!(
                notes.contains(expected),
                "no note about '{expected}' in:\n{notes}"
            );
        }
        let text = config.to_toml().unwrap();
        assert_eq!(&Config::from_sources(Some(&text), &no_env).unwrap(), config);
    }

    #[test]
    fn the_example_file_alone_changes_nothing() {
        let imported = import(Some(EXAMPLE), &no_env, Config::default()).unwrap();
        assert_eq!(imported.config, Config::default());
        assert!(imported.notes.is_empty() && imported.list_entries.is_empty());
    }

    #[test]
    fn variables_override_the_file_and_lists_use_semicolons() {
        let vars = BTreeMap::from([
            ("SLSKD_SLSK_USERNAME", "bob_env"),
            ("SLSKD_SLSK_LISTEN_PORT", "50400"),
            ("SLSKD_SHARED_DIR", "/a; /b;;"),
            ("SLSKD_DOWNLOADS_DIR", "/dl"),
            ("SLSKD_UPLOAD_SLOTS", "7"),
            ("SLSKD_UPLOAD_SPEED_LIMIT", "300"),
            ("SLSKD_ROOMS", "one;two"),
            ("SLSKD_SHARE_FILTER", r"\.tmp$"),
            ("SLSKD_THROTTLING_SEARCH_INCOMING_CONCURRENCY", "3"),
        ]);
        let env = |name: &str| vars.get(name).map(|value| (*value).to_owned());
        let imported = import(Some(YAML), &env, Config::default()).unwrap();
        let config = &imported.config;
        assert_eq!(config.username.as_deref(), Some("bob_env"));
        assert_eq!(
            config.password.as_deref(),
            Some("not-a-real-password"),
            "the file still fills the rest"
        );
        assert_eq!(config.listen_port, 50_400);
        assert_eq!(config.download_dir, Path::new("/dl"));
        assert_eq!((config.uploads.slots, config.uploads.speed_limit), (7, 300));
        assert_eq!(config.rooms.auto_join, ["one", "two"]);
        assert_eq!(config.shares.filters, [r"\.tmp$"]);
        let roots: Vec<_> = config
            .shares
            .roots
            .iter()
            .map(|root| root.path.to_str().unwrap())
            .collect();
        assert_eq!(roots, ["/a", "/b"]);
        assert_eq!(config.search.incoming_concurrency, 3);

        // The variables alone are enough.
        let only = import(None, &env, Config::default()).unwrap();
        assert_eq!(only.config.uploads.slots, 7);
        assert!(
            import(
                None,
                &|name: &str| (name == "SLSKD_UPLOAD_SLOTS").then(|| "many".to_owned()),
                Config::default()
            )
            .is_err()
        );
        assert!(
            import(
                None,
                &|name: &str| (name == "SLSKD_SLSK_LISTEN_PORT").then(|| "70000".to_owned()),
                Config::default()
            )
            .is_err()
        );
    }

    #[test]
    fn bad_input_is_refused_or_skipped() {
        assert!(matches!(
            import(Some("transfers: [unclosed"), &no_env, Config::default()),
            Err(ImportError::Format { .. })
        ));
        let imported = import(
            Some("filters:\n  search:\n    request:\n      - '('\ntransfers:\n  groups:\n    default:\n      upload:\n        strategy: sideways\nrooms: ~\n"),
            &no_env,
            Config::default(),
        )
        .unwrap();
        assert_eq!(imported.config, Config::default());
        assert_eq!(imported.notes.len(), 2, "{:?}", imported.notes);
    }

    #[test]
    fn the_transfer_history_is_read_without_the_removed_rows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("transfers.db");
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE Transfers (Id TEXT, BatchId TEXT, Username TEXT, Direction TEXT, Filename TEXT, \
                 Size INTEGER, State INTEGER, StateDescription TEXT, RequestedAt TEXT, BytesTransferred INTEGER, Removed INTEGER);
                 INSERT INTO Transfers VALUES ('1', 'b1', 'peer', 'Download', 'music\\a.flac', 100, 48, 'Completed, Succeeded', '2024-02-29 12:30:15.5', 100, 0);
                 INSERT INTO Transfers VALUES ('2', NULL, 'peer', 'Upload', 'music\\b.flac', 200, 2050, 'Queued, Locally', '2024-03-01 00:00:00', 0, 0);
                 INSERT INTO Transfers VALUES ('3', NULL, 'peer', 'Download', 'music\\gone.flac', 5, 48, 'x', '2024-03-02 00:00:00', 5, 1);",
            )
            .unwrap();
        drop(connection);
        let transfers = read_transfers(&path).unwrap();
        assert_eq!(transfers.len(), 2);
        let download = &transfers[0];
        assert_eq!(
            (download.direction, download.size),
            (Direction::Download, 100)
        );
        assert!(download.state.is_succeeded());
        assert_eq!(download.requested_at, 1_709_209_815);
        assert_eq!(download.batch_id.as_deref(), Some("b1"));
        assert_eq!(transfers[1].direction, Direction::Upload);
        assert!(transfers[1].state.contains(TransferStates::QUEUED));

        let store = Store::open_in_memory().unwrap();
        let imported = Imported {
            transfers,
            ..Imported::default()
        };
        assert_eq!(imported.apply(&store, 1).unwrap().transfers, 2);
        assert!(read_transfers(&dir.path().join("missing.db")).is_err());
        std::fs::write(dir.path().join("junk.db"), "not a database").unwrap();
        assert!(read_transfers(&dir.path().join("junk.db")).is_err());
    }

    #[test]
    fn the_history_is_looked_for_in_the_app_directory() {
        let env = |name: &str| (name == "SLSKD_APP_DIR").then(|| "/srv/slskd".to_owned());
        assert_eq!(
            default_database_path(&env),
            Some(PathBuf::from("/srv/slskd/data/transfers.db"))
        );
    }
}
