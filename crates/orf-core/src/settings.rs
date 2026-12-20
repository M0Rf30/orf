// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The small sections of `orf.toml`: own profile, downloads, search limits, retention and rooms.
//! The larger ones live with the code they configure: [`crate::shares::ShareSettings`],
//! [`crate::uploads::UploadSettings`] and [`crate::nat::NatSettings`].

use std::path::PathBuf;

use orf_api::naming::DEFAULT_NAMING;
use serde::{Deserialize, Serialize};

/// What other users see when they look at us (`[profile]`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProfileSettings {
    /// The text of our user info.
    pub description: String,
    /// An image file shown in our user info.
    pub picture: Option<PathBuf>,
}

/// How downloads are handled (`[downloads]`); the destination is the top-level `download_dir`.
/// Speeds are KiB/s; zero means no limit.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DownloadSettings {
    /// Where files are kept until they are complete; the download directory when absent.
    pub incomplete_dir: Option<PathBuf>,
    pub speed_limit: u64,
    /// The speed limit to switch to for a while ("alternative speed").
    pub speed_limit_alt: u64,
    /// Regular expressions; a file whose name matches one is not downloaded.
    pub filters: Vec<String>,
}

/// How streams are cached (`[streaming]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StreamSettings {
    /// Where streamed files are cached; `orf/stream-cache` in the XDG cache directory when absent.
    pub cache_dir: Option<PathBuf>,
    /// The cache's size cap in MiB; the least recently used files go first. Zero for no cap.
    pub cache_mib: u64,
    /// A seek this far (MiB) past the download's frontier restarts the transfer at the seek
    /// offset, when the peer advertised a free slot. A nearer seek waits for the frontier.
    pub restart_gap_mib: u64,
}

impl Default for StreamSettings {
    fn default() -> Self {
        Self {
            cache_dir: None,
            cache_mib: 4096,
            restart_gap_mib: 8,
        }
    }
}

/// Limits on searching, ours and other people's (`[search]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SearchSettings {
    /// A search of ours keeps this many responses (slskd's `ResponseLimit`); zero for no limit.
    pub response_limit: u32,
    /// A search of ours keeps this many files (slskd's `FileLimit`); zero for no limit.
    pub file_limit: u32,
    /// Files sent back for one incoming search.
    pub incoming_max_results: u32,
    /// Incoming searches answered at once; the rest are dropped.
    pub incoming_concurrency: u32,
    /// Incoming searches answered per second, the surplus dropped; zero answers every one.
    pub incoming_per_second: u32,
    /// Incoming searches waiting for a turn before new ones are dropped (slskd's
    /// `throttling.search.incoming.circuit_breaker`); zero for no limit.
    pub incoming_circuit_breaker: u32,
    /// Regular expressions; an incoming search whose text matches one is not answered
    /// (slskd's `filters.search.request`).
    pub incoming_filters: Vec<String>,
}

impl Default for SearchSettings {
    fn default() -> Self {
        Self {
            response_limit: 100,
            file_limit: 10_000,
            incoming_max_results: 150,
            incoming_concurrency: 10,
            incoming_per_second: 0,
            incoming_circuit_breaker: 500,
            incoming_filters: Vec::new(),
        }
    }
}

impl SearchSettings {
    /// What the protocol library is told: our own searches' caps, the size of a reply and the
    /// answering rate.
    #[must_use]
    pub fn limits(&self) -> soulseek_rs::SearchLimits {
        // Zero is "no limit", as everywhere in the settings.
        let count = |n: u32| match n {
            0 => usize::MAX,
            n => usize::try_from(n).unwrap_or(usize::MAX),
        };
        soulseek_rs::SearchLimits {
            max_responses: count(self.response_limit),
            max_files: count(self.file_limit),
            reply_files: count(self.incoming_max_results),
            incoming_per_second: (self.incoming_per_second > 0).then_some(self.incoming_per_second),
            incoming_backlog: (self.incoming_circuit_breaker > 0)
                .then(|| usize::try_from(self.incoming_circuit_breaker).unwrap_or(usize::MAX)),
        }
    }
}

/// How long history is kept, in days; zero keeps it for ever (`[retention]`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RetentionSettings {
    pub searches_days: u32,
    /// Finished transfers.
    pub transfers_days: u32,
    pub messages_days: u32,
    pub events_days: u32,
    /// Finished automation jobs (the latest job of each want is kept).
    pub jobs_days: u32,
}

/// Chat rooms (`[rooms]`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RoomSettings {
    /// Rooms to join after logging in.
    pub auto_join: Vec<String>,
}

/// How the windows look (`[ui]`). The engine never reads it: the desktop window and the web
/// interface do, and the daemon only keeps it for them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UiSettings {
    /// The size of the whole interface, in percent (75 to 200 in the preferences, 50 to 300
    /// accepted); absent follows the system, whose own display scale and browser zoom already
    /// apply.
    pub scale: Option<u16>,
}

impl UiSettings {
    /// The smallest and largest scale in percent that `orf.toml` may hold.
    pub const SCALE_RANGE: std::ops::RangeInclusive<u16> = 50..=300;
}

/// The automation pipeline (`[automation]`): wants become tagged files in the library. The
/// engine never reads it; `orf-automation` does.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AutomationSettings {
    /// Runs the pipeline. Off, wants are kept but nothing is searched or downloaded for them.
    pub enabled: bool,
    /// Where imported releases go; `<download_dir>/library` when absent.
    pub library_dir: Option<PathBuf>,
    /// Where candidate folders are downloaded before they are verified;
    /// `<download_dir>/.automation` when absent.
    pub staging_dir: Option<PathBuf>,
    /// The path of an imported file under `library_dir`, without its extension, in Picard's
    /// naming script (`%tag%` variables and `$functions`). `/` separates folders.
    pub naming: String,
    /// What an import does when the destination file exists.
    pub on_conflict: Conflict,
    /// Search query templates for release wants, tried in order until one finds a candidate,
    /// with `%artist%` and `%album%`. A query want searches its own text.
    pub queries: Vec<String>,
    /// Words sent as exclusions (`-word`) with every automation search.
    pub excluded_phrases: Vec<String>,
    /// Seconds that must pass between two automation searches, so automation cannot flood the
    /// server. Never below 10.
    pub search_interval_secs: u64,
    /// How long an automation search collects responses, in seconds.
    pub search_timeout_secs: u64,
    /// Audio formats by file extension, best first. A folder in no listed format is rejected.
    pub formats: Vec<String>,
    /// The lowest bitrate a lossy file may have, in kbit/s; zero accepts any.
    pub min_bitrate: u32,
    /// How far, in seconds, a file's duration may be from its track's.
    pub duration_tolerance_secs: u32,
    /// How many candidate folders are tried before a job fails.
    pub max_candidates: u32,
    /// Minutes a candidate's download may go without progress before the next one is tried.
    pub stall_minutes: u64,
    /// Hours before a failed want is tried again; zero never retries on its own.
    pub retry_hours: u64,
    /// Decodes every downloaded file to the end, to catch truncated or corrupt ones.
    pub verify_decode: bool,
    /// Looks at the spectrum of every lossless file (FLAC, WAV, …) for the sharp cut-off a
    /// lossy encoder leaves, and fails a folder whose files are lossy audio in a lossless
    /// container. Needs the decode, which it then does whatever `verify_decode` says.
    pub verify_spectrum: bool,
    /// Measures the loudness of every downloaded file during the decode and writes the
    /// ReplayGain 2.0 tags (track and album gain and peak, reference -18 LUFS).
    pub replaygain: bool,
    /// Replaces ReplayGain tags a file already has; off keeps them.
    pub replaygain_overwrite: bool,
    /// AcoustID application key; empty skips the fingerprint check.
    pub acoustid_key: String,
    /// Embeds the release's front cover in the files and writes `cover.jpg` next to them.
    pub cover_art: bool,
    /// The shortest side, in pixels, a cover may have; smaller ones are skipped for the next
    /// source. Zero accepts any.
    pub cover_min_px: u32,
    /// The longest side, in pixels, of the cover embedded in the files; a larger one is scaled
    /// down for the tags while `cover.jpg` keeps the full size. Zero never scales.
    pub cover_max_px: u32,
    /// A Discogs personal access token: with one, Discogs is the cover source after the
    /// folder's own image and the Cover Art Archive. Empty never asks Discogs.
    pub discogs_token: String,
    /// Writes the release's MusicBrainz genres to the `genre` tag.
    pub genres: bool,
    /// The most genres written.
    pub max_genres: u32,
    /// Joins the genres into one value with this text; empty writes one value per genre.
    pub genre_separator: String,
    /// Keeps genres voted at least this many percent as often as the most voted one.
    pub genre_min_usage: u32,
    /// Identifies the folder of a query want as a MusicBrainz release (AcoustID with a key,
    /// else a search on the files' tags) and tags it from that release.
    pub identify_queries: bool,
    /// `scheme://host[:port]` of the MusicBrainz server.
    pub musicbrainz_url: String,
    /// Hours between two checks of a followed artist for new releases.
    pub artist_check_hours: u64,
    /// The primary types of a followed artist's release groups that become wants
    /// (MusicBrainz names, lowercase: `album`, `ep`, `single`, …).
    pub artist_release_types: Vec<String>,
    /// Hours between two checks of a followed ListenBrainz or Last.fm user for new loved
    /// tracks.
    pub loved_check_hours: u64,
    /// How many of a followed user's newest loved tracks each check looks at.
    pub loved_limit: u32,
    /// `scheme://host[:port]` of the ListenBrainz API.
    pub listenbrainz_url: String,
    /// The address of the Last.fm API (`…/2.0/`).
    pub lastfm_url: String,
    /// A Last.fm API key; without one a followed Last.fm user cannot be checked.
    pub lastfm_api_key: String,
    /// MPD or rmpd servers told `update <dir>` after an import.
    pub mpd: Vec<MpdTarget>,
    /// OpenSubsonic servers (Navidrome, …) told `startScan` after an import.
    pub opensubsonic: Vec<SubsonicTarget>,
}

impl Default for AutomationSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            library_dir: None,
            staging_dir: None,
            naming: DEFAULT_NAMING.to_owned(),
            on_conflict: Conflict::default(),
            queries: vec!["%artist% %album%".to_owned(), "%album%".to_owned()],
            excluded_phrases: Vec::new(),
            search_interval_secs: 60,
            search_timeout_secs: 15,
            formats: ["flac", "mp3", "opus", "ogg", "m4a"]
                .map(str::to_owned)
                .to_vec(),
            min_bitrate: 192,
            duration_tolerance_secs: 3,
            max_candidates: 5,
            stall_minutes: 30,
            retry_hours: 24,
            verify_decode: true,
            verify_spectrum: true,
            replaygain: true,
            replaygain_overwrite: false,
            acoustid_key: String::new(),
            cover_art: true,
            cover_min_px: 500,
            cover_max_px: 1000,
            discogs_token: String::new(),
            genres: true,
            max_genres: 3,
            genre_separator: ", ".to_owned(),
            genre_min_usage: 90,
            identify_queries: true,
            musicbrainz_url: "https://musicbrainz.org".to_owned(),
            artist_check_hours: 24,
            artist_release_types: vec!["album".to_owned(), "ep".to_owned()],
            loved_check_hours: 24,
            loved_limit: 100,
            listenbrainz_url: "https://api.listenbrainz.org".to_owned(),
            lastfm_url: "https://ws.audioscrobbler.com/2.0/".to_owned(),
            lastfm_api_key: String::new(),
            mpd: Vec::new(),
            opensubsonic: Vec::new(),
        }
    }
}

impl AutomationSettings {
    /// The shortest `search_interval_secs` honoured.
    pub const MIN_SEARCH_INTERVAL_SECS: u64 = 10;

    /// Where imported releases go.
    #[must_use]
    pub fn library_dir(&self, download_dir: &std::path::Path) -> PathBuf {
        self.library_dir
            .clone()
            .unwrap_or_else(|| download_dir.join("library"))
    }

    /// Where candidate folders are downloaded.
    #[must_use]
    pub fn staging_dir(&self, download_dir: &std::path::Path) -> PathBuf {
        self.staging_dir
            .clone()
            .unwrap_or_else(|| download_dir.join(".automation"))
    }

    /// The pause between two automation searches.
    #[must_use]
    pub fn search_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(
            self.search_interval_secs
                .max(Self::MIN_SEARCH_INTERVAL_SECS),
        )
    }
}

// Keeps the AcoustID key and the servers' passwords out of logs.
impl std::fmt::Debug for AutomationSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AutomationSettings")
            .field("enabled", &self.enabled)
            .field("library_dir", &self.library_dir)
            .field("staging_dir", &self.staging_dir)
            .field("naming", &self.naming)
            .field("on_conflict", &self.on_conflict)
            .field("queries", &self.queries)
            .field("excluded_phrases", &self.excluded_phrases)
            .field("search_interval_secs", &self.search_interval_secs)
            .field("search_timeout_secs", &self.search_timeout_secs)
            .field("formats", &self.formats)
            .field("min_bitrate", &self.min_bitrate)
            .field("duration_tolerance_secs", &self.duration_tolerance_secs)
            .field("max_candidates", &self.max_candidates)
            .field("stall_minutes", &self.stall_minutes)
            .field("retry_hours", &self.retry_hours)
            .field("verify_decode", &self.verify_decode)
            .field("verify_spectrum", &self.verify_spectrum)
            .field("replaygain", &self.replaygain)
            .field("replaygain_overwrite", &self.replaygain_overwrite)
            .field(
                "acoustid_key",
                &(!self.acoustid_key.is_empty()).then_some("<redacted>"),
            )
            .field("cover_art", &self.cover_art)
            .field("cover_min_px", &self.cover_min_px)
            .field("cover_max_px", &self.cover_max_px)
            .field(
                "discogs_token",
                &(!self.discogs_token.is_empty()).then_some("<redacted>"),
            )
            .field("genres", &self.genres)
            .field("max_genres", &self.max_genres)
            .field("genre_separator", &self.genre_separator)
            .field("genre_min_usage", &self.genre_min_usage)
            .field("identify_queries", &self.identify_queries)
            .field("musicbrainz_url", &self.musicbrainz_url)
            .field("artist_check_hours", &self.artist_check_hours)
            .field("artist_release_types", &self.artist_release_types)
            .field("loved_check_hours", &self.loved_check_hours)
            .field("loved_limit", &self.loved_limit)
            .field("listenbrainz_url", &self.listenbrainz_url)
            .field("lastfm_url", &self.lastfm_url)
            .field(
                "lastfm_api_key",
                &(!self.lastfm_api_key.is_empty()).then_some("<redacted>"),
            )
            .field("mpd", &self.mpd)
            .field("opensubsonic", &self.opensubsonic)
            .finish()
    }
}

/// What an import does when the destination file exists.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Conflict {
    /// Adds ` (1)`, ` (2)`, … to the new file's name.
    #[default]
    Rename,
    Overwrite,
    /// Leaves the existing file and drops the new one.
    Skip,
}

/// An MPD or rmpd server (`[[automation.mpd]]`).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MpdTarget {
    /// `host:port`, or the path of a Unix socket.
    pub address: String,
    pub password: Option<String>,
    /// The local path of the server's music directory, so `update` names the imported folder
    /// relative to it; the library directory when absent. An import outside it updates the
    /// whole database.
    pub music_dir: Option<PathBuf>,
}

impl Default for MpdTarget {
    fn default() -> Self {
        Self {
            address: "localhost:6600".to_owned(),
            password: None,
            music_dir: None,
        }
    }
}

impl std::fmt::Debug for MpdTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MpdTarget")
            .field("address", &self.address)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("music_dir", &self.music_dir)
            .finish()
    }
}

/// An OpenSubsonic server (`[[automation.opensubsonic]]`).
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SubsonicTarget {
    /// The server's base URL, e.g. `http://navidrome.lan:4533`.
    pub url: String,
    pub username: String,
    pub password: String,
}

impl std::fmt::Debug for SubsonicTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubsonicTarget")
            .field("url", &self.url)
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

/// The script runtime (`[scripts]`): sandboxed Rhai scripts that react to events. The engine never
/// reads it; `orf-script` does.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ScriptSettings {
    /// Where the `*.rhai` files are; a `scripts` folder next to `orf.toml` when absent.
    pub dir: Option<PathBuf>,
    /// The file names (`auto-reply.rhai`) of the scripts that run. A script that is not listed is
    /// found but stays off.
    pub enabled: Vec<String>,
    /// How long one run of a script (loading it, or one event handler) may take, in
    /// milliseconds, before it is interrupted.
    pub timeout_ms: u64,
    /// How much memory one script may use, in MiB.
    pub memory_limit_mb: u32,
    /// How many actions (messages, searches, downloads) one script may start in a minute.
    pub actions_per_minute: u32,
}

impl Default for ScriptSettings {
    fn default() -> Self {
        Self {
            dir: None,
            enabled: Vec::new(),
            timeout_ms: 1000,
            memory_limit_mb: 32,
            actions_per_minute: 60,
        }
    }
}

impl ScriptSettings {
    /// The `timeout_ms` values `orf.toml` may hold.
    pub const TIMEOUT_RANGE_MS: std::ops::RangeInclusive<u64> = 10..=60_000;
    /// The `memory_limit_mb` values `orf.toml` may hold.
    pub const MEMORY_RANGE_MB: std::ops::RangeInclusive<u32> = 1..=1024;

    /// Where the scripts are, given the folder of `orf.toml`.
    #[must_use]
    pub fn dir(&self, config_dir: &std::path::Path) -> PathBuf {
        self.dir
            .clone()
            .unwrap_or_else(|| config_dir.join("scripts"))
    }

    /// Whether the file `name` is switched on.
    #[must_use]
    pub fn is_enabled(&self, name: &str) -> bool {
        self.enabled.iter().any(|enabled| enabled == name)
    }

    /// Switches `name` on or off, keeping the list free of duplicates.
    pub fn set_enabled(&mut self, name: &str, on: bool) {
        self.enabled.retain(|enabled| enabled != name);
        if on {
            self.enabled.push(name.to_owned());
        }
    }
}

/// The built-in helpers (`[helpers]`): what replaces the useful plugins Nicotine+ bundles. Each
/// is off until its `enabled` is set.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HelperSettings {
    pub anti_shout: AntiShoutSettings,
    pub spam_filter: SpamFilterSettings,
    pub multipaste: MultipasteSettings,
    pub leech_detector: LeechDetectorSettings,
    pub auto_browse: AutoBrowseSettings,
    pub now_playing_sender: NowPlayingSenderSettings,
}

/// Nicotine+'s `anti_shout`: a chat line in capitals is shown capitalised like a sentence, with
/// ` [as]` after it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AntiShoutSettings {
    pub enabled: bool,
    /// Capitals per hundred lowercase letters above which a line counts as shouting.
    pub max_caps_percent: u32,
    /// Lines this long or shorter are left alone.
    pub min_length: u32,
}

impl Default for AntiShoutSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            max_caps_percent: 60,
            min_length: 10,
        }
    }
}

/// Nicotine+'s `spamfilter`: drops ASCII art and walls of text in rooms, and messages with an
/// unwanted phrase in rooms and private chats.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SpamFilterSettings {
    pub enabled: bool,
    /// A room line at least this long made of fewer than `max_diff_characters` different
    /// characters is ASCII art.
    pub min_length: u32,
    pub max_diff_characters: u32,
    /// A room line longer than this is dropped.
    pub max_length: u32,
    /// A message containing one of these, in any case, is dropped.
    pub phrases: Vec<String>,
}

impl Default for SpamFilterSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            min_length: 200,
            max_diff_characters: 10,
            max_length: 400,
            phrases: Vec::new(),
        }
    }
}

/// Nicotine+'s `multipaste`: a message of several lines goes out as one message per line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MultipasteSettings {
    pub enabled: bool,
    /// The most lines sent to a room; the rest are dropped.
    pub max_public_lines: u32,
    /// The most lines sent to a user.
    pub max_private_lines: u32,
}

impl Default for MultipasteSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            max_public_lines: 4,
            max_private_lines: 8,
        }
    }
}

/// Nicotine+'s `leech_detector`: a user who downloads from us but shares fewer files or folders
/// than this gets `message` once their upload is done, once ever. Buddies are never messaged.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LeechDetectorSettings {
    pub enabled: bool,
    pub min_files: u32,
    pub min_folders: u32,
    /// Each line is a message of its own; `%files%` and `%folders%` stand for the minimums. An
    /// empty message only logs the leecher.
    pub message: String,
}

impl Default for LeechDetectorSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            min_files: 1,
            min_folders: 1,
            message: "Please consider sharing more files if you would like to download from me \
                      again. Thanks :)"
                .to_owned(),
        }
    }
}

/// Nicotine+'s `auto_user_browse`: the shares of these users are browsed when they come online.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AutoBrowseSettings {
    pub enabled: bool,
    pub users: Vec<String>,
}

/// Nicotine+'s `now_playing_sender`: each new track of `[now_playing]` is said in these rooms.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NowPlayingSenderSettings {
    pub enabled: bool,
    pub rooms: Vec<String>,
}

/// Where the track playing now is read from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NowPlayingSource {
    /// A media player on the session bus (aulos, rmpd's MPRIS bridge, …).
    #[default]
    Mpris,
    /// `playing-now` of a ListenBrainz user.
    Listenbrainz,
    /// The latest scrobble of a Last.fm user; needs an API key.
    Lastfm,
    /// The latest scrobble of a Libre.fm user.
    Librefm,
    /// The first line a shell command prints.
    Command,
}

/// What `/now` says and the now-playing sender sends (`[now_playing]`).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NowPlayingSettings {
    pub source: NowPlayingSource,
    /// The MPRIS player (`aulos` for `org.mpris.MediaPlayer2.aulos`); empty takes the first one.
    pub player: String,
    /// The ListenBrainz, Last.fm or Libre.fm user.
    pub username: String,
    pub lastfm_api_key: Option<String>,
    /// Run by `sh -c` for the `command` source.
    pub command: String,
    /// Nicotine+'s placeholders: `$n` artist - title, `$t` title, `$a` artist, `$b` album, `$c`
    /// comment, `$k` track number, `$l` length, `$y` year, `$r` bitrate, `$f` file, `$p` player.
    pub format: String,
}

impl Default for NowPlayingSettings {
    fn default() -> Self {
        Self {
            source: NowPlayingSource::default(),
            player: String::new(),
            username: String::new(),
            lastfm_api_key: None,
            command: String::new(),
            format: "$n".to_owned(),
        }
    }
}

// Keeps the API key out of logs.
impl std::fmt::Debug for NowPlayingSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NowPlayingSettings")
            .field("source", &self.source)
            .field("player", &self.player)
            .field("username", &self.username)
            .field(
                "lastfm_api_key",
                &self.lastfm_api_key.as_ref().map(|_| "<redacted>"),
            )
            .field("command", &self.command)
            .field("format", &self.format)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use orf_api::naming::NAMING_PRESETS;
    use tagcore::Metadata;
    use tagcore::naming::Script;

    fn release(pairs: &[(&str, &str)]) -> Metadata {
        let mut metadata = Metadata::new();
        for (key, value) in pairs {
            metadata.set(key, *value);
        }
        metadata
    }

    fn named(preset: usize, metadata: &Metadata) -> PathBuf {
        let preset = NAMING_PRESETS.get(preset).unwrap();
        Script::parse(preset.script).unwrap().render(metadata)
    }

    fn single() -> Metadata {
        release(&[
            ("albumartist", "Radiohead"),
            ("artist", "Radiohead"),
            ("album", "OK Computer"),
            ("date", "1997-05-21"),
            ("tracknumber", "7"),
            ("discnumber", "1"),
            ("totaldiscs", "1"),
            ("title", "Lucky"),
        ])
    }

    fn box_set(discs: &str) -> Metadata {
        release(&[
            ("albumartist", "Artist"),
            ("artist", "Artist"),
            ("album", "Box"),
            ("date", "2001"),
            ("tracknumber", "7"),
            ("discnumber", "3"),
            ("totaldiscs", discs),
            ("title", "Song"),
        ])
    }

    fn various() -> Metadata {
        release(&[
            ("albumartist", "Various Artists"),
            ("artist", "Some Band"),
            ("album", "Hits"),
            ("date", "1999"),
            ("tracknumber", "4"),
            ("discnumber", "1"),
            ("totaldiscs", "1"),
            ("title", "Song"),
            ("~multiartist", "1"),
        ])
    }

    #[test]
    fn every_preset_parses_and_the_default_is_one() {
        for preset in NAMING_PRESETS {
            Script::parse(preset.script).unwrap_or_else(|e| panic!("{}: {e}", preset.name));
        }
        assert!(NAMING_PRESETS.iter().any(|p| p.script == DEFAULT_NAMING));
    }

    #[test]
    fn presets_name_a_single_artist_release() {
        let expected = [
            "Radiohead/OK Computer/07 Lucky",
            "Radiohead/OK Computer/7. Lucky",
            "Radiohead/OK Computer/07 Lucky",
            "Radiohead/OK Computer (1997)/07 Lucky",
            "Radiohead/1997 - OK Computer/07 - Lucky",
            "Radiohead/OK Computer/07 Lucky",
            "Radiohead/OK Computer (1997)/07 - Lucky",
        ];
        for (index, want) in expected.iter().enumerate() {
            let preset = NAMING_PRESETS.get(index).unwrap().name;
            assert_eq!(named(index, &single()), PathBuf::from(want), "{preset}");
        }
    }

    #[test]
    fn presets_name_a_multi_disc_release() {
        // Disc 3, track 7: of two discs, and of twelve.
        let two = [
            "Artist/Box/3-07 Song",
            "Artist/Box/7. Song",
            "Artist/Box/3-07 Song",
            "Artist/Box (2001)/3-07 Song",
            "Artist/2001 - Box/3-07 - Song",
            "Artist/Box/3-07 Song",
            "Artist/Box (2001)/Disc 3/07 - Song",
        ];
        for (index, want) in two.iter().enumerate() {
            let preset = NAMING_PRESETS.get(index).unwrap().name;
            assert_eq!(named(index, &box_set("2")), PathBuf::from(want), "{preset}");
        }
        // Only Picard's Preset 1 pads the disc number from ten discs on.
        assert_eq!(
            named(0, &box_set("12")),
            PathBuf::from("Artist/Box/03-07 Song")
        );
        assert_eq!(
            named(0, &box_set("9")),
            PathBuf::from("Artist/Box/3-07 Song")
        );
        assert_eq!(
            named(2, &box_set("12")),
            PathBuf::from("Artist/Box/3-07 Song")
        );
    }

    #[test]
    fn presets_name_a_various_artists_release() {
        let expected = [
            "Various Artists/Hits/04 Some Band - Song",
            "Various Artists/Hits/4. Song",
            "Various Artists/Hits/04 Some Band - Song",
            "Various Artists/Hits (1999)/04 Song",
            "Various Artists/1999 - Hits/04 - Song",
            "Compilations/Hits/04 Song",
            "Various Artists/Hits (1999)/04 - Some Band - Song",
        ];
        for (index, want) in expected.iter().enumerate() {
            let preset = NAMING_PRESETS.get(index).unwrap().name;
            assert_eq!(named(index, &various()), PathBuf::from(want), "{preset}");
        }
    }

    use super::*;

    #[test]
    fn the_circuit_breaker_becomes_the_librarys_backlog_cap_and_zero_lifts_it() {
        let limits = SearchSettings::default().limits();
        assert_eq!(limits.incoming_backlog, Some(500));
        let none = SearchSettings {
            incoming_circuit_breaker: 0,
            ..SearchSettings::default()
        };
        assert_eq!(none.limits().incoming_backlog, None);
    }
}
