// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Settings: `orf.toml` in the XDG config directory, overridden by `ORF_*` variables.
//!
//! | Key             | Variable            | Default                |
//! |-----------------|---------------------|------------------------|
//! | `server`        | `ORF_SERVER`        | `server.slsknet.org:2416` |
//! | `username`      | `ORF_USERNAME`      | none                   |
//! | `password`      | `ORF_PASSWORD`      | none                   |
//! | `password_file` | `ORF_PASSWORD_FILE` | none                   |
//! | `listen_port`   | `ORF_LISTEN_PORT`   | `2234` (`0`: any port) |
//! | `download_dir`  | `ORF_DOWNLOAD_DIR`  | `<XDG downloads>/orf`  |
//!
//! Beyond those, `orf.toml` has the tables `[profile]`, `[downloads]`, `[streaming]`, `[search]`, `[retention]`,
//! `[rooms]`, `[shares]`, `[uploads]`, `[network]`, `[ui]`, `[automation]`, `[scripts]`, `[helpers]`, `[now_playing]` and `[daemon]` (see `docs/configuration/settings-and-migration.md`),
//! and a few more variables: `ORF_DATABASE`, `ORF_SHARED_DIRS` (a `:`-separated list), `ORF_UPLOAD_SLOTS`,
//! `ORF_UPLOAD_SPEED_LIMIT`, `ORF_DOWNLOAD_SPEED_LIMIT`, `ORF_UPNP`, `ORF_PORT_CHECK` and `ORF_ACCEPT_CHILDREN`.
//!
//! `ORF_CONFIG` names a different file. A password set in the environment replaces the file's
//! password and password file; there is no keyring yet.

use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::ConfigError;
use crate::nat::NatSettings;
use crate::settings::{
    AutomationSettings, DownloadSettings, HelperSettings, NowPlayingSettings, ProfileSettings,
    RetentionSettings, RoomSettings, ScriptSettings, SearchSettings, StreamSettings, UiSettings,
};
use crate::shares::{ShareRootConfig, ShareSettings};
use crate::uploads::UploadSettings;

const DEFAULT_SERVER: &str = "server.slsknet.org:2416";
const DEFAULT_SERVER_PORT: u16 = 2416;
const DEFAULT_LISTEN_PORT: u16 = 2234;

/// The engine's settings.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// `host` or `host:port` of the Soulseek server.
    pub server: String,
    pub username: Option<String>,
    pub password: Option<String>,
    /// A file holding the password, for services that keep secrets in files.
    pub password_file: Option<PathBuf>,
    /// The port peers connect to; `0` takes any free port.
    pub listen_port: u16,
    pub download_dir: PathBuf,
    /// The SQLite database; `orf/orf.db` in the XDG data directory when absent.
    pub database: Option<PathBuf>,
    pub profile: ProfileSettings,
    pub downloads: DownloadSettings,
    pub streaming: StreamSettings,
    pub search: SearchSettings,
    pub retention: RetentionSettings,
    pub rooms: RoomSettings,
    pub shares: ShareSettings,
    pub uploads: UploadSettings,
    pub network: NatSettings,
    pub ui: UiSettings,
    pub automation: AutomationSettings,
    pub scripts: ScriptSettings,
    pub helpers: HelperSettings,
    pub now_playing: NowPlayingSettings,
    /// The daemon's own settings (`[daemon]`, slskd's `web`, `integration`, `metrics` and `relay`
    /// layout). The engine never reads them; `orfd` and the desktop's webhooks do. Kept so a
    /// file the desktop writes back loses nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub daemon: Option<toml::Table>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            server: DEFAULT_SERVER.to_owned(),
            username: None,
            password: None,
            password_file: None,
            listen_port: DEFAULT_LISTEN_PORT,
            download_dir: dirs::download_dir()
                .unwrap_or_else(|| PathBuf::from("downloads"))
                .join("orf"),
            database: None,
            profile: ProfileSettings::default(),
            downloads: DownloadSettings::default(),
            streaming: StreamSettings::default(),
            search: SearchSettings::default(),
            retention: RetentionSettings::default(),
            rooms: RoomSettings::default(),
            shares: ShareSettings::default(),
            uploads: UploadSettings::default(),
            network: NatSettings::default(),
            ui: UiSettings::default(),
            automation: AutomationSettings::default(),
            scripts: ScriptSettings::default(),
            helpers: HelperSettings::default(),
            now_playing: NowPlayingSettings::default(),
            daemon: None,
        }
    }
}

// Keeps the password out of logs.
impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("server", &self.server)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("password_file", &self.password_file)
            .field("listen_port", &self.listen_port)
            .field("download_dir", &self.download_dir)
            .field("database", &self.database)
            .field("profile", &self.profile)
            .field("downloads", &self.downloads)
            .field("streaming", &self.streaming)
            .field("search", &self.search)
            .field("retention", &self.retention)
            .field("rooms", &self.rooms)
            .field("shares", &self.shares)
            .field("uploads", &self.uploads)
            .field("network", &self.network)
            .field("ui", &self.ui)
            .field("automation", &self.automation)
            .field("scripts", &self.scripts)
            .field("helpers", &self.helpers)
            .field("now_playing", &self.now_playing)
            .field("daemon", &self.daemon.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// A username and its password.
#[derive(Clone)]
pub struct Credentials {
    pub username: String,
    pub password: String,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

impl Config {
    /// Where the settings file lives: `$ORF_CONFIG`, else `<XDG config>/orf/orf.toml`.
    #[must_use]
    pub fn path() -> Option<PathBuf> {
        match std::env::var_os("ORF_CONFIG") {
            Some(path) if !path.is_empty() => Some(PathBuf::from(path)),
            _ => dirs::config_dir().map(|dir| dir.join("orf").join("orf.toml")),
        }
    }

    /// Reads the settings file at [`Config::path`] and the environment.
    ///
    /// A missing file is not an error unless `ORF_CONFIG` named it.
    pub fn load() -> Result<Self, ConfigError> {
        let explicit = std::env::var_os("ORF_CONFIG").is_some_and(|path| !path.is_empty());
        match Self::path() {
            Some(path) => Self::read(&path, !explicit),
            None => Self::from_sources(None, &process_env),
        }
    }

    /// Reads the settings file at `path`, which must exist, and the environment.
    pub fn load_from(path: &Path) -> Result<Self, ConfigError> {
        Self::read(path, false)
    }

    fn read(path: &Path, optional: bool) -> Result<Self, ConfigError> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => Some(text),
            Err(error) if optional && error.kind() == std::io::ErrorKind::NotFound => None,
            Err(source) => {
                return Err(ConfigError::Read {
                    path: path.to_owned(),
                    source,
                });
            }
        };
        Self::from_sources(text.as_deref(), &process_env)
    }

    /// Builds the settings from the text of a settings file and an environment lookup.
    pub fn from_sources(
        file: Option<&str>,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Self, ConfigError> {
        let mut config: Self = match file {
            Some(text) => toml::from_str(text)?,
            None => Self::default(),
        };
        let env = |name: &str| env(name).filter(|value| !value.is_empty());

        if let Some(server) = env("ORF_SERVER") {
            config.server = server;
        }
        if let Some(username) = env("ORF_USERNAME") {
            config.username = Some(username);
        }
        let password = env("ORF_PASSWORD");
        let password_file = env("ORF_PASSWORD_FILE");
        if password.is_some() || password_file.is_some() {
            config.password = password;
            config.password_file = password_file.map(PathBuf::from);
        }
        if let Some(port) = env("ORF_LISTEN_PORT") {
            config.listen_port = port.parse().map_err(|_| ConfigError::Invalid {
                key: "listen_port",
                reason: format!("'{port}' is not a port number"),
            })?;
        }
        if let Some(dir) = env("ORF_DOWNLOAD_DIR") {
            config.download_dir = PathBuf::from(dir);
        }
        if let Some(path) = env("ORF_DATABASE") {
            config.database = Some(PathBuf::from(path));
        }
        if let Some(dirs) = env("ORF_SHARED_DIRS") {
            config.shares.roots = std::env::split_paths(&dirs)
                .filter(|path| !path.as_os_str().is_empty())
                .map(|path| ShareRootConfig {
                    path,
                    name: None,
                    level: crate::store::PermissionLevel::Public,
                })
                .collect();
        }
        if let Some(slots) = env("ORF_UPLOAD_SLOTS") {
            config.uploads.slots = number("ORF_UPLOAD_SLOTS", "uploads.slots", &slots)?;
        }
        if let Some(speed) = env("ORF_UPLOAD_SPEED_LIMIT") {
            config.uploads.speed_limit =
                number("ORF_UPLOAD_SPEED_LIMIT", "uploads.speed_limit", &speed)?;
        }
        if let Some(speed) = env("ORF_DOWNLOAD_SPEED_LIMIT") {
            config.downloads.speed_limit =
                number("ORF_DOWNLOAD_SPEED_LIMIT", "downloads.speed_limit", &speed)?;
        }
        if let Some(value) = env("ORF_UPNP") {
            config.network.upnp = flag("network.upnp", &value)?;
        }
        if let Some(value) = env("ORF_PORT_CHECK") {
            config.network.port_check = flag("network.port_check", &value)?;
        }
        if let Some(value) = env("ORF_ACCEPT_CHILDREN") {
            config.network.accept_children = flag("network.accept_children", &value)?;
        }
        config.server_address()?;
        config.validate()?;
        Ok(config)
    }

    /// Checks what parsing cannot: that the regular expressions compile and that the geo-block
    /// has a database.
    pub fn validate(&self) -> Result<(), ConfigError> {
        let invalid = |key: &'static str, reason: String| ConfigError::Invalid { key, reason };
        regex::RegexSet::new(&self.shares.filters)
            .map_err(|error| invalid("shares.filters", error.to_string()))?;
        regex::RegexSet::new(&self.downloads.filters)
            .map_err(|error| invalid("downloads.filters", error.to_string()))?;
        regex::RegexSet::new(&self.search.incoming_filters)
            .map_err(|error| invalid("search.incoming_filters", error.to_string()))?;
        if let Some(scale) = self.ui.scale
            && !UiSettings::SCALE_RANGE.contains(&scale)
        {
            return Err(invalid(
                "ui.scale",
                format!(
                    "{scale} is outside {} to {} percent",
                    UiSettings::SCALE_RANGE.start(),
                    UiSettings::SCALE_RANGE.end()
                ),
            ));
        }
        let geoblock = &self.uploads.geoblock;
        if geoblock.enabled && geoblock.database.is_none() {
            return Err(invalid(
                "uploads.geoblock.database",
                "the geo-block is on but no country database is set".to_owned(),
            ));
        }
        let automation = &self.automation;
        if automation.naming.trim().is_empty() {
            return Err(invalid(
                "automation.naming",
                "the naming script is empty".to_owned(),
            ));
        }
        if let Err(error) = tagcore::naming::Script::parse(&automation.naming) {
            return Err(invalid("automation.naming", error.to_string()));
        }
        if automation.formats.is_empty() {
            return Err(invalid(
                "automation.formats",
                "no audio format is accepted".to_owned(),
            ));
        }
        for (key, url) in [
            ("automation.listenbrainz_url", &automation.listenbrainz_url),
            ("automation.lastfm_url", &automation.lastfm_url),
        ] {
            if url.trim().is_empty() {
                return Err(invalid(key, "the address is empty".to_owned()));
            }
        }
        if automation
            .mpd
            .iter()
            .any(|mpd| mpd.address.trim().is_empty())
        {
            return Err(invalid(
                "automation.mpd",
                "an MPD server has no address".to_owned(),
            ));
        }
        if automation
            .opensubsonic
            .iter()
            .any(|server| server.url.trim().is_empty())
        {
            return Err(invalid(
                "automation.opensubsonic",
                "an OpenSubsonic server has no URL".to_owned(),
            ));
        }
        let scripts = &self.scripts;
        if !ScriptSettings::TIMEOUT_RANGE_MS.contains(&scripts.timeout_ms) {
            return Err(invalid(
                "scripts.timeout_ms",
                format!(
                    "{} is outside {} to {} milliseconds",
                    scripts.timeout_ms,
                    ScriptSettings::TIMEOUT_RANGE_MS.start(),
                    ScriptSettings::TIMEOUT_RANGE_MS.end()
                ),
            ));
        }
        if !ScriptSettings::MEMORY_RANGE_MB.contains(&scripts.memory_limit_mb) {
            return Err(invalid(
                "scripts.memory_limit_mb",
                format!(
                    "{} is outside {} to {} MiB",
                    scripts.memory_limit_mb,
                    ScriptSettings::MEMORY_RANGE_MB.start(),
                    ScriptSettings::MEMORY_RANGE_MB.end()
                ),
            ));
        }
        let helpers = &self.helpers;
        if helpers.anti_shout.max_caps_percent > 100 {
            return Err(invalid(
                "helpers.anti_shout.max_caps_percent",
                format!("{} is above 100", helpers.anti_shout.max_caps_percent),
            ));
        }
        for (key, lines) in [
            (
                "helpers.multipaste.max_public_lines",
                helpers.multipaste.max_public_lines,
            ),
            (
                "helpers.multipaste.max_private_lines",
                helpers.multipaste.max_private_lines,
            ),
        ] {
            if lines == 0 {
                return Err(invalid(key, "at least one line must be sent".to_owned()));
            }
        }
        if helpers.leech_detector.min_folders == 0 {
            return Err(invalid(
                "helpers.leech_detector.min_folders",
                "the minimum is 1".to_owned(),
            ));
        }
        if helpers
            .spam_filter
            .phrases
            .iter()
            .any(|phrase| phrase.trim().is_empty())
        {
            return Err(invalid(
                "helpers.spam_filter.phrases",
                "a phrase is blank".to_owned(),
            ));
        }
        if self.now_playing.format.trim().is_empty() {
            return Err(invalid(
                "now_playing.format",
                "the format is empty".to_owned(),
            ));
        }
        if let Some(root) = self
            .shares
            .roots
            .iter()
            .find(|root| root.path.as_os_str().is_empty())
        {
            return Err(invalid(
                "shares.roots",
                format!("a shared folder has an empty path ({root:?})"),
            ));
        }
        Ok(())
    }

    /// Where the database lives: the `database` setting, else `orf/orf.db` in the XDG data
    /// directory; none when the platform has no data directory.
    #[must_use]
    pub fn database_path(&self) -> Option<PathBuf> {
        self.database
            .clone()
            .or_else(|| dirs::data_dir().map(|dir| dir.join("orf").join("orf.db")))
    }

    /// Where streamed files are cached: the `streaming.cache_dir` setting, else `orf/stream-cache`
    /// in the XDG cache directory, else a folder in the temporary directory.
    #[must_use]
    pub fn stream_cache_dir(&self) -> PathBuf {
        self.streaming.cache_dir.clone().unwrap_or_else(|| {
            dirs::cache_dir()
                .unwrap_or_else(std::env::temp_dir)
                .join("orf")
                .join("stream-cache")
        })
    }

    /// The settings as the text of an `orf.toml` that holds only what differs from the defaults,
    /// so a file written by an importer stays short and follows later changes of the defaults.
    pub fn to_toml(&self) -> Result<String, ConfigError> {
        let mut table = toml::Table::try_from(self)?;
        let defaults = toml::Table::try_from(Self::default())?;
        prune_defaults(&mut table, &defaults);
        Ok(toml::to_string_pretty(&table)?)
    }

    /// The server as host and port.
    pub fn server_address(&self) -> Result<(String, u16), ConfigError> {
        let invalid = |reason: String| ConfigError::Invalid {
            key: "server",
            reason,
        };
        let server = self.server.trim();
        match server.rsplit_once(':') {
            Some((host, port)) if !host.is_empty() => {
                let port = port
                    .parse()
                    .map_err(|_| invalid(format!("'{port}' is not a port number")))?;
                Ok((host.to_owned(), port))
            }
            Some(_) => Err(invalid(format!("'{server}' has no host"))),
            None if server.is_empty() => Err(invalid("empty".to_owned())),
            None => Ok((server.to_owned(), DEFAULT_SERVER_PORT)),
        }
    }

    /// The username and password, reading the password file when that is where it is kept.
    pub fn credentials(&self) -> Result<Credentials, ConfigError> {
        let username = self
            .username
            .clone()
            .ok_or(ConfigError::Missing("username"))?;
        let password = match (&self.password, &self.password_file) {
            (Some(password), _) => password.clone(),
            (None, Some(path)) => read_secret(path)?,
            (None, None) => return Err(ConfigError::Missing("password")),
        };
        Ok(Credentials { username, password })
    }
}

/// Removes from `table` what equals `defaults`, and tables that end up empty.
fn prune_defaults(table: &mut toml::Table, defaults: &toml::Table) {
    table.retain(|key, value| match (value, defaults.get(key)) {
        (toml::Value::Table(inner), Some(toml::Value::Table(default_inner))) => {
            prune_defaults(inner, default_inner);
            !inner.is_empty()
        }
        (value, Some(default)) => value != default,
        (_, None) => true,
    });
}

fn number<T: std::str::FromStr>(
    variable: &str,
    key: &'static str,
    value: &str,
) -> Result<T, ConfigError> {
    value.trim().parse().map_err(|_| ConfigError::Invalid {
        key,
        reason: format!("{variable}='{value}' is not a whole number"),
    })
}

fn flag(key: &'static str, value: &str) -> Result<bool, ConfigError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        other => Err(ConfigError::Invalid {
            key,
            reason: format!("'{other}' is not true or false"),
        }),
    }
}

fn process_env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

fn read_secret(path: &Path) -> Result<String, ConfigError> {
    let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
        path: path.to_owned(),
        source,
    })?;
    // A file written with `echo` ends in a newline that is not part of the password.
    Ok(text.trim_end_matches(['\r', '\n']).to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        }
    }

    #[test]
    fn the_environment_overrides_the_file() {
        let file = "server = \"file.example:1111\"\nusername = \"from_file\"\nlisten_port = 5\n";
        let config = Config::from_sources(
            Some(file),
            &env(&[("ORF_SERVER", "127.0.0.1:9999"), ("ORF_LISTEN_PORT", "0")]),
        )
        .unwrap();
        assert_eq!(
            config.server_address().unwrap(),
            ("127.0.0.1".to_owned(), 9999)
        );
        assert_eq!(config.username.as_deref(), Some("from_file"));
        assert_eq!(config.listen_port, 0);
    }

    #[test]
    fn an_environment_password_replaces_the_files_password_and_file() {
        let file = "password = \"p1\"\npassword_file = \"/nonexistent\"\nusername = \"u\"\n";
        let config =
            Config::from_sources(Some(file), &env(&[("ORF_PASSWORD", "from_env")])).unwrap();
        assert_eq!(config.credentials().unwrap().password, "from_env");
        assert!(config.password_file.is_none());
    }

    #[test]
    fn a_password_file_loses_its_trailing_newline() {
        let path = std::env::temp_dir().join(format!("orf-core-pw-{}", std::process::id()));
        std::fs::write(&path, "s3cret\n").unwrap();
        let config = Config {
            username: Some("u".into()),
            password_file: Some(path.clone()),
            ..Config::default()
        };
        let password = config.credentials().unwrap().password;
        std::fs::remove_file(&path).unwrap();
        assert_eq!(password, "s3cret");
    }

    #[test]
    fn credentials_name_what_is_missing() {
        let config = Config::from_sources(None, &env(&[])).unwrap();
        assert!(matches!(
            config.credentials(),
            Err(ConfigError::Missing("username"))
        ));
        let config = Config::from_sources(None, &env(&[("ORF_USERNAME", "u")])).unwrap();
        assert!(matches!(
            config.credentials(),
            Err(ConfigError::Missing("password"))
        ));
    }

    #[test]
    fn a_server_without_a_port_gets_the_default_one() {
        let config = Config::from_sources(None, &env(&[("ORF_SERVER", "localhost")])).unwrap();
        assert_eq!(
            config.server_address().unwrap(),
            ("localhost".to_owned(), 2416)
        );
    }

    #[test]
    fn bad_values_are_rejected_with_their_key() {
        for (name, value, key) in [
            ("ORF_LISTEN_PORT", "99999", "listen_port"),
            ("ORF_SERVER", "host:notaport", "server"),
            ("ORF_SERVER", ":2416", "server"),
        ] {
            let error = Config::from_sources(None, &env(&[(name, value)])).unwrap_err();
            assert!(
                matches!(error, ConfigError::Invalid { key: k, .. } if k == key),
                "{name}={value}: {error}"
            );
        }
    }

    #[test]
    fn the_ui_scale_is_kept_and_kept_within_range() {
        let config = Config::from_sources(Some("[ui]\nscale = 150\n"), &env(&[])).unwrap();
        assert_eq!(config.ui.scale, Some(150));
        assert_eq!(
            Config::from_sources(None, &env(&[])).unwrap().ui.scale,
            None
        );
        for bad in ["10", "400"] {
            let text = format!("[ui]\nscale = {bad}\n");
            let error = Config::from_sources(Some(&text), &env(&[])).unwrap_err();
            assert!(
                matches!(
                    error,
                    ConfigError::Invalid {
                        key: "ui.scale",
                        ..
                    }
                ),
                "{bad}: {error}"
            );
        }
    }

    #[test]
    fn unknown_keys_in_the_file_are_an_error() {
        assert!(Config::from_sources(Some("usrname = \"typo\"\n"), &env(&[])).is_err());
    }

    #[test]
    fn debug_output_hides_the_password() {
        let config = Config {
            password: Some("hunter2".into()),
            ..Config::default()
        };
        assert!(!format!("{config:?}").contains("hunter2"));
    }

    #[test]
    fn every_section_parses_from_one_file() {
        let file = r#"
            database = "/var/lib/orf/orf.db"
            rooms = { auto_join = ["indie", "jazz"] }

            [profile]
            description = "hello"
            picture = "/me.png"

            [downloads]
            incomplete_dir = "/tmp/incomplete"
            speed_limit = 500
            filters = ['\.exe$']

            [search]
            response_limit = 50

            [retention]
            searches_days = 30

            [shares]
            hidden = true
            filters = ['\.tmp$']
            [[shares.roots]]
            path = "/music"
            [[shares.roots]]
            path = "/friends"
            name = "Pals"
            level = "buddy"

            [uploads]
            slots = 3
            strategy = "fifo"
            queue_files = 100
            [uploads.geoblock]
            enabled = true
            database = "/dbip.mmdb"
            countries = ["XX"]
            [uploads.leechers]
            enabled = true
            [uploads.groups.pals]
            members = ["a"]
            priority = 10

            [network]
            upnp = false
            port_check = true
            accept_children = false
        "#;
        let config = Config::from_sources(Some(file), &env(&[])).unwrap();
        assert_eq!(
            config.database.as_deref(),
            Some(Path::new("/var/lib/orf/orf.db"))
        );
        assert_eq!(config.rooms.auto_join, ["indie", "jazz"]);
        assert_eq!(config.profile.description, "hello");
        assert_eq!(
            (config.downloads.speed_limit, config.downloads.filters.len()),
            (500, 1)
        );
        assert_eq!(config.search.response_limit, 50);
        assert_eq!(
            config.search.file_limit, 10_000,
            "unset keys keep their defaults"
        );
        assert_eq!(config.retention.searches_days, 30);
        assert_eq!(config.shares.roots.len(), 2);
        assert_eq!(
            config.shares.roots[1].level,
            crate::store::PermissionLevel::Buddy
        );
        assert_eq!(config.uploads.groups["pals"].priority, Some(10));
        assert!(!config.network.upnp && config.network.nat_pmp && config.network.port_check);
        assert!(!config.network.accept_children);
        assert!(Config::default().network.accept_children);
    }

    #[test]
    fn the_environment_sets_shares_limits_and_network() {
        let config = Config::from_sources(
            Some("[uploads]\nslots = 9\n"),
            &env(&[
                ("ORF_SHARED_DIRS", "/music:/more"),
                ("ORF_UPLOAD_SLOTS", "4"),
                ("ORF_UPLOAD_SPEED_LIMIT", "250"),
                ("ORF_DOWNLOAD_SPEED_LIMIT", "1000"),
                ("ORF_UPNP", "off"),
                ("ORF_PORT_CHECK", "Yes"),
                ("ORF_ACCEPT_CHILDREN", "no"),
                ("ORF_DATABASE", "/data/orf.db"),
            ]),
        )
        .unwrap();
        let roots: Vec<_> = config.shares.roots.iter().map(|r| r.path.clone()).collect();
        assert_eq!(roots, [PathBuf::from("/music"), PathBuf::from("/more")]);
        assert_eq!((config.uploads.slots, config.uploads.speed_limit), (4, 250));
        assert_eq!(config.downloads.speed_limit, 1000);
        assert!(!config.network.upnp && config.network.port_check);
        assert!(!config.network.accept_children);
        assert_eq!(config.database_path(), Some(PathBuf::from("/data/orf.db")));
    }

    #[test]
    fn bad_section_values_are_rejected_with_their_key() {
        for (name, value, key) in [
            ("ORF_UPLOAD_SLOTS", "many", "uploads.slots"),
            ("ORF_UPNP", "maybe", "network.upnp"),
        ] {
            let error = Config::from_sources(None, &env(&[(name, value)])).unwrap_err();
            assert!(
                matches!(error, ConfigError::Invalid { key: k, .. } if k == key),
                "{error}"
            );
        }
        for (file, key) in [
            ("[shares]\nfilters = [\"(\"]\n", "shares.filters"),
            ("[downloads]\nfilters = [\"[\"]\n", "downloads.filters"),
            (
                "[uploads.geoblock]\nenabled = true\n",
                "uploads.geoblock.database",
            ),
            ("[[shares.roots]]\npath = \"\"\n", "shares.roots"),
            (
                "[automation]\nnaming = \"$if(%title%\"\n",
                "automation.naming",
            ),
        ] {
            let error = Config::from_sources(Some(file), &env(&[])).unwrap_err();
            assert!(
                matches!(error, ConfigError::Invalid { key: k, .. } if k == key),
                "{file}: {error}"
            );
        }
        assert!(Config::from_sources(Some("[uploads]\nslotz = 1\n"), &env(&[])).is_err());
        assert!(
            Config::from_sources(Some("[uploads.leechers]\nmin_file = 1\n"), &env(&[])).is_err()
        );
    }

    #[test]
    fn to_toml_writes_only_what_differs_and_reads_back_the_same() {
        assert_eq!(Config::default().to_toml().unwrap().trim(), "");
        let mut config = Config {
            username: Some("alice".into()),
            password: Some("pw".into()),
            ..Config::default()
        };
        config.uploads.slots = 5;
        config.uploads.groups.insert(
            "g".into(),
            crate::uploads::GroupSettings {
                members: vec!["b".into()],
                ..Default::default()
            },
        );
        config.shares.roots.push(ShareRootConfig {
            path: "/music".into(),
            name: Some("M".into()),
            level: crate::store::PermissionLevel::Trusted,
        });
        config.profile.description = "hi".into();
        let text = config.to_toml().unwrap();
        assert!(
            text.contains("slots = 5") && !text.contains("speed_limit_alt"),
            "{text}"
        );
        assert!(
            !text.contains("[search]") && !text.contains("[network]"),
            "{text}"
        );
        let back = Config::from_sources(Some(&text), &env(&[])).unwrap();
        assert_eq!(back, config);
    }

    #[test]
    fn the_daemon_table_survives_a_write_back() {
        let text =
            "[daemon.web]\nport = 5030\n\n[[daemon.integration.webhooks]]\nurl = \"http://x\"\n";
        let config = Config::from_sources(Some(text), &env(&[])).unwrap();
        let written = config.to_toml().unwrap();
        let back = Config::from_sources(Some(&written), &env(&[])).unwrap();
        assert_eq!(back.daemon, config.daemon);
        assert!(back.daemon.is_some_and(|daemon| {
            daemon.contains_key("web") && daemon.contains_key("integration")
        }));
    }

    #[test]
    fn the_helper_and_now_playing_settings_are_checked() {
        let bad = |text: &str| Config::from_sources(Some(text), &env(&[])).is_err();
        assert!(bad("[helpers.anti_shout]\nmax_caps_percent = 101\n"));
        assert!(bad("[helpers.multipaste]\nmax_public_lines = 0\n"));
        assert!(bad("[helpers.multipaste]\nmax_private_lines = 0\n"));
        assert!(bad("[helpers.leech_detector]\nmin_folders = 0\n"));
        assert!(bad("[helpers.spam_filter]\nphrases = [\"ok\", \"  \"]\n"));
        assert!(bad("[now_playing]\nformat = \" \"\n"));
        assert!(
            Config::from_sources(
                Some("[helpers.anti_shout]\nmax_caps_percent = 100\n"),
                &env(&[])
            )
            .is_ok()
        );
    }

    #[test]
    fn scripts_are_off_until_listed_and_their_limits_are_checked() {
        let config = Config::from_sources(None, &env(&[])).unwrap();
        assert!(config.scripts.enabled.is_empty());
        assert_eq!(
            config.scripts.dir(std::path::Path::new("/etc/orf")),
            std::path::PathBuf::from("/etc/orf/scripts")
        );

        let file =
            "[scripts]\nenabled = [\"auto-reply.rhai\"]\ndir = \"/srv/js\"\ntimeout_ms = 250\n";
        let config = Config::from_sources(Some(file), &env(&[])).unwrap();
        assert!(config.scripts.is_enabled("auto-reply.rhai"));
        assert!(!config.scripts.is_enabled("other.rhai"));
        assert_eq!(
            config.scripts.dir(std::path::Path::new("/etc/orf")),
            std::path::PathBuf::from("/srv/js")
        );

        for file in [
            "[scripts]\ntimeout_ms = 1\n",
            "[scripts]\nmemory_limit_mb = 0\n",
        ] {
            let error = Config::from_sources(Some(file), &env(&[])).unwrap_err();
            assert!(
                matches!(error, ConfigError::Invalid { key, .. } if key.starts_with("scripts.")),
                "{file}: {error}"
            );
        }
    }
}
