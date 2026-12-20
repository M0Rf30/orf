// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! What is playing now, ported from Nicotine+'s `nowplaying.py`.

use std::collections::HashMap;
use std::time::Duration;

use orf_core::settings::{NowPlayingSettings, NowPlayingSource};
use serde_json::Value;
use tagcore::scrobble::{NowPlaying, ReadError, audioscrobbler, listenbrainz};

/// How long a lookup may take.
const TIMEOUT: Duration = Duration::from_secs(10);

/// The track playing now. Fields a source does not know are `?`, as in Nicotine+.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Track {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub comment: String,
    pub year: String,
    /// The track number.
    pub track: String,
    /// `m:ss` or `h:mm:ss`.
    pub length: String,
    pub bitrate: String,
    /// The file or URL being played.
    pub filename: String,
    /// The MPRIS player's name.
    pub program: String,
    /// `artist - title`, or the command's output.
    pub nowplaying: String,
}

/// Why the track could not be found out.
#[derive(Debug, thiserror::Error)]
pub enum NowPlayingError {
    #[error("no MPRIS player is running")]
    NoPlayer,
    #[error("MPRIS needs Linux")]
    MprisNeedsLinux,
    #[error("MPRIS: could not query {player}: {message}")]
    Mpris { player: String, message: String },
    #[error("{0} needs a user name")]
    NeedsUser(&'static str),
    #[error("Last.fm needs an API key")]
    NeedsApiKey,
    #[error("the now-playing command is empty")]
    NeedsCommand,
    #[error("the now-playing command failed: {0}")]
    Command(String),
    #[error("{service}: could not connect: {message}")]
    Http {
        service: &'static str,
        message: String,
    },
    #[error("{service}: could not read the answer: {message}")]
    Parse {
        service: &'static str,
        message: String,
    },
    #[error("{service}: {message}")]
    Service {
        service: &'static str,
        message: String,
    },
}

/// The track playing now; `None` when nothing is.
pub async fn current(settings: &NowPlayingSettings) -> Result<Option<Track>, NowPlayingError> {
    match settings.source {
        NowPlayingSource::Mpris => mpris(&settings.player).await,
        NowPlayingSource::Listenbrainz => {
            let user = user(settings, "ListenBrainz")?;
            let url = listenbrainz::user_url(listenbrainz::DEFAULT_BASE_URL, user, "playing-now");
            let body = fetch("ListenBrainz", &url).await?;
            parse_listenbrainz(&body)
        }
        NowPlayingSource::Lastfm => {
            let user = user(settings, "Last.fm")?;
            let key = settings
                .lastfm_api_key
                .as_deref()
                .map(str::trim)
                .filter(|key| !key.is_empty())
                .ok_or(NowPlayingError::NeedsApiKey)?;
            let url =
                audioscrobbler::recent_tracks_url(audioscrobbler::LASTFM_ENDPOINT, key, user, 1, 1);
            let body = fetch("Last.fm", &url).await?;
            parse_audioscrobbler("Last.fm", &body)
        }
        NowPlayingSource::Librefm => {
            let user = user(settings, "Libre.fm")?;
            let url =
                audioscrobbler::recent_tracks_url(audioscrobbler::LIBREFM_ENDPOINT, "", user, 1, 1);
            let body = fetch("Libre.fm", &url).await?;
            parse_audioscrobbler("Libre.fm", &body)
        }
        NowPlayingSource::Command => command(&settings.command).await,
    }
}

/// The track formatted with `settings.format`; `None` when nothing plays or the text is empty.
pub async fn text(settings: &NowPlayingSettings) -> Result<Option<String>, NowPlayingError> {
    Ok(current(settings)
        .await?
        .map(|track| format(&settings.format, &track))
        .filter(|text| !text.is_empty()))
}

/// Replaces Nicotine+'s placeholders: `$t` title, `$a` artist, `$b` album, `$c` comment, `$n`
/// artist - title, `$k` track number, `$l` length, `$y` year, `$r` bitrate, `$f` file, `$p`
/// player. Line breaks collapse into spaces so the result is one line.
#[must_use]
pub fn format(format: &str, track: &Track) -> String {
    let mut out = String::with_capacity(format.len());
    let mut chars = format.chars();
    while let Some(c) = chars.next() {
        if c != '$' {
            out.push(c);
            continue;
        }
        // A `$` that is not followed by a placeholder letter stays as it is.
        let rest = chars.as_str();
        let value = match rest.chars().next() {
            Some('t') => Some(&track.title),
            Some('a') => Some(&track.artist),
            Some('b') => Some(&track.album),
            Some('c') => Some(&track.comment),
            Some('n') => Some(&track.nowplaying),
            Some('k') => Some(&track.track),
            Some('l') => Some(&track.length),
            Some('y') => Some(&track.year),
            Some('r') => Some(&track.bitrate),
            Some('f') => Some(&track.filename),
            Some('p') => Some(&track.program),
            _ => None,
        };
        match value {
            Some(value) => {
                out.push_str(value);
                chars.next();
            }
            None => out.push('$'),
        }
    }
    out.replace('\r', "\n")
        .split('\n')
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_owned()
}

fn user<'a>(
    settings: &'a NowPlayingSettings,
    service: &'static str,
) -> Result<&'a str, NowPlayingError> {
    let user = settings.username.trim();
    if user.is_empty() {
        Err(NowPlayingError::NeedsUser(service))
    } else {
        Ok(user)
    }
}

async fn fetch(service: &'static str, url: &str) -> Result<String, NowPlayingError> {
    let http = |error: reqwest::Error| NowPlayingError::Http {
        service,
        message: error.without_url().to_string(),
    };
    let client = reqwest::Client::builder()
        .timeout(TIMEOUT)
        .user_agent(concat!("orf/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(http)?;
    let response = client.get(url).send().await.map_err(http)?;
    let status = response.status();
    let body = response.text().await.map_err(http)?;
    // The services put their own message in an error body; leave it to the parser.
    if !status.is_success() && serde_json::from_str::<Value>(&body).is_err() {
        return Err(NowPlayingError::Http {
            service,
            message: status.to_string(),
        });
    }
    Ok(body)
}

/// What a service reports as playing, with `?` for what it does not say (as Nicotine+ does).
fn track_of(playing: NowPlaying) -> Track {
    let or_unknown = |text: String| {
        if text.is_empty() {
            "?".to_owned()
        } else {
            text
        }
    };
    let artist = or_unknown(playing.artist);
    let title = or_unknown(playing.title);
    Track {
        nowplaying: format!("{artist} - {title}"),
        artist,
        title,
        album: or_unknown(playing.album),
        ..Track::default()
    }
}

fn read_error(service: &'static str, error: ReadError) -> NowPlayingError {
    match error {
        ReadError::Malformed(message) => NowPlayingError::Parse { service, message },
        ReadError::Service(message) => NowPlayingError::Service { service, message },
    }
}

/// Reads an audioscrobbler `user.getrecenttracks` answer. `None` unless the track is the one
/// playing now (`@attr.nowplaying == "true"`).
fn parse_audioscrobbler(
    service: &'static str,
    body: &str,
) -> Result<Option<Track>, NowPlayingError> {
    audioscrobbler::parse_now_playing(body)
        .map(|playing| playing.map(track_of))
        .map_err(|error| read_error(service, error))
}

/// Reads a ListenBrainz `playing-now` answer.
fn parse_listenbrainz(body: &str) -> Result<Option<Track>, NowPlayingError> {
    listenbrainz::parse_now_playing(body)
        .map(|playing| playing.map(track_of))
        .map_err(|error| read_error("ListenBrainz", error))
}

async fn command(command: &str) -> Result<Option<Track>, NowPlayingError> {
    if command.trim().is_empty() {
        return Err(NowPlayingError::NeedsCommand);
    }
    let mut process = tokio::process::Command::new("sh");
    process
        .arg("-c")
        .arg(command)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(TIMEOUT, process.output())
        .await
        .map_err(|_| NowPlayingError::Command("it did not finish within 10s".to_owned()))?
        .map_err(|error| NowPlayingError::Command(error.to_string()))?;
    let out = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if out.is_empty() {
        return Ok(None);
    }
    Ok(Some(Track {
        nowplaying: out,
        ..Track::default()
    }))
}

/// One value of an MPRIS `Metadata` map.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum MetaValue {
    Text(String),
    Texts(Vec<String>),
    Int(i64),
}

impl MetaValue {
    fn to_text(&self) -> String {
        match self {
            Self::Text(text) => text.clone(),
            Self::Texts(texts) => texts.join("+"),
            Self::Int(number) => number.to_string(),
        }
    }
}

/// `m:ss`, or `h:mm:ss` from an hour up.
fn human_length(seconds: i64) -> String {
    let seconds = seconds.max(0);
    let (hours, minutes, seconds) = (seconds / 3600, seconds % 3600 / 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// Maps an MPRIS `Metadata` the way Nicotine+ does. `None` when the player has no track (no
/// title and no URL).
pub(crate) fn track_from_metadata(
    player: &str,
    metadata: &HashMap<String, MetaValue>,
) -> Option<Track> {
    let get = |key: &str| {
        metadata
            .get(key)
            .map_or_else(|| "?".to_owned(), MetaValue::to_text)
    };
    let present = |key: &str| {
        metadata
            .get(key)
            .is_some_and(|value| !value.to_text().is_empty())
    };
    if !present("xesam:title") && !present("xesam:url") {
        return None;
    }
    let length = match metadata.get("mpris:length") {
        Some(MetaValue::Int(micros)) => human_length(micros / 1_000_000),
        _ => "?".to_owned(),
    };
    let artist = get("xesam:artist");
    let title = get("xesam:title");
    Some(Track {
        nowplaying: format!("{artist} - {title}"),
        artist,
        title,
        album: get("xesam:album"),
        year: get("xesam:contentCreated"),
        comment: get("xesam:comment"),
        bitrate: get("xesam:audioBitrate"),
        filename: get("xesam:url"),
        track: get("xesam:trackNumber"),
        length,
        program: player.to_owned(),
    })
}

#[cfg(target_os = "linux")]
async fn mpris(player: &str) -> Result<Option<Track>, NowPlayingError> {
    tokio::time::timeout(TIMEOUT, linux::query(player))
        .await
        .unwrap_or_else(|_| {
            Err(NowPlayingError::Mpris {
                player: player.to_owned(),
                message: "no answer within 10s".to_owned(),
            })
        })
}

#[cfg(not(target_os = "linux"))]
async fn mpris(_player: &str) -> Result<Option<Track>, NowPlayingError> {
    Err(NowPlayingError::MprisNeedsLinux)
}

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::HashMap;

    use zbus::fdo::{DBusProxy, PropertiesProxy};
    use zbus::names::InterfaceName;
    use zbus::{OwnedVariant, Variant};

    use super::{MetaValue, NowPlayingError, Track, track_from_metadata};

    const SERVICE: &str = "org.mpris.MediaPlayer2.";
    const PLAYER: &str = "org.mpris.MediaPlayer2.Player";

    pub(super) async fn query(player: &str) -> Result<Option<Track>, NowPlayingError> {
        let fail = |player: &str, error: &dyn std::fmt::Display| NowPlayingError::Mpris {
            player: player.to_owned(),
            message: error.to_string(),
        };
        let bus = zbus::Connection::session()
            .await
            .map_err(|error| fail(player, &error))?;
        let player = if player.is_empty() {
            let names = DBusProxy::new(&bus)
                .await
                .map_err(|error| fail("", &error))?
                .list_names()
                .await
                .map_err(|error| fail("", &error))?;
            names
                .iter()
                .find_map(|name| name.as_str().strip_prefix(SERVICE).map(str::to_owned))
                .ok_or(NowPlayingError::NoPlayer)?
        } else {
            player.to_owned()
        };
        let build = async {
            let properties = PropertiesProxy::builder(&bus)
                .destination(format!("{SERVICE}{player}"))
                .path("/org/mpris/MediaPlayer2")
                .build()
                .await?;
            let interface = InterfaceName::try_from(PLAYER)?;
            let status: Option<String> = properties
                .get(interface.clone(), "PlaybackStatus")
                .await
                .ok()
                .and_then(|value| value.try_into().ok());
            let metadata = properties.get(interface, "Metadata").await?;
            let metadata: HashMap<String, OwnedVariant> = metadata.try_into()?;
            Ok::<_, zbus::Error>((status, metadata))
        };
        let (status, metadata) = build.await.map_err(|error| fail(&player, &error))?;
        if status.as_deref() == Some("Stopped") {
            return Ok(None);
        }
        let metadata = metadata
            .iter()
            .filter_map(|(key, value)| Some((key.clone(), meta_value(value)?)))
            .collect();
        Ok(track_from_metadata(&player, &metadata))
    }

    fn meta_value(value: &Variant<'_>) -> Option<MetaValue> {
        Some(match value {
            Variant::Str(text) => MetaValue::Text(text.to_string()),
            Variant::ObjectPath(path) => MetaValue::Text(path.to_string()),
            Variant::U8(n) => MetaValue::Int(i64::from(*n)),
            Variant::I16(n) => MetaValue::Int(i64::from(*n)),
            Variant::U16(n) => MetaValue::Int(i64::from(*n)),
            Variant::I32(n) => MetaValue::Int(i64::from(*n)),
            Variant::U32(n) => MetaValue::Int(i64::from(*n)),
            Variant::I64(n) => MetaValue::Int(*n),
            Variant::U64(n) => MetaValue::Int(i64::try_from(*n).ok()?),
            Variant::Array(items) => MetaValue::Texts(
                items
                    .iter()
                    .filter_map(|item| match item {
                        Variant::Str(text) => Some(text.to_string()),
                        _ => None,
                    })
                    .collect(),
            ),
            Variant::Variant(inner) => return meta_value(inner),
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track() -> Track {
        Track {
            title: "Song".into(),
            artist: "Band".into(),
            album: "Album".into(),
            comment: "note".into(),
            year: "1999".into(),
            track: "3".into(),
            length: "3:05".into(),
            bitrate: "320".into(),
            filename: "file:///a.mp3".into(),
            program: "aulos".into(),
            nowplaying: "Band - Song".into(),
        }
    }

    #[test]
    fn format_fills_every_placeholder() {
        let text = format("$t|$a|$b|$c|$n|$k|$l|$y|$r|$f|$p", &track());
        assert_eq!(
            text,
            "Song|Band|Album|note|Band - Song|3|3:05|1999|320|file:///a.mp3|aulos"
        );
    }

    #[test]
    fn format_keeps_unknown_dollars_and_percents() {
        assert_eq!(format("100% $x $", &track()), "100% $x $");
    }

    #[test]
    fn format_makes_one_trimmed_line() {
        let mut track = track();
        track.comment = "one\r\ntwo\n\nthree".into();
        assert_eq!(format("now: $c\n$a", &track), "now: one two three Band");
        assert_eq!(format("\n\n", &track), "");
    }

    #[test]
    fn values_are_not_expanded_again() {
        let mut track = track();
        track.title = "$a".into();
        assert_eq!(format("$t", &track), "$a");
    }

    #[test]
    fn lengths_read_like_nicotine() {
        assert_eq!(human_length(5), "0:05");
        assert_eq!(human_length(185), "3:05");
        assert_eq!(human_length(3725), "1:02:05");
    }

    fn meta(pairs: &[(&str, MetaValue)]) -> HashMap<String, MetaValue> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), value.clone()))
            .collect()
    }

    #[test]
    fn mpris_metadata_maps_like_nicotine() {
        let metadata = meta(&[
            (
                "xesam:artist",
                MetaValue::Texts(vec!["A".into(), "B".into()]),
            ),
            ("xesam:title", MetaValue::Text("Song".into())),
            ("xesam:trackNumber", MetaValue::Int(7)),
            ("xesam:url", MetaValue::Text("file:///x.flac".into())),
            ("mpris:length", MetaValue::Int(185_000_000)),
            ("xesam:audioBitrate", MetaValue::Int(900)),
        ]);
        let track = track_from_metadata("aulos", &metadata).unwrap();
        assert_eq!(track.artist, "A+B");
        assert_eq!(track.nowplaying, "A+B - Song");
        assert_eq!(track.track, "7");
        assert_eq!(track.length, "3:05");
        assert_eq!(track.bitrate, "900");
        assert_eq!(track.filename, "file:///x.flac");
        assert_eq!(track.program, "aulos");
        assert_eq!(track.album, "?");
        assert_eq!(track.year, "?");
    }

    #[test]
    fn mpris_without_title_or_url_is_nothing() {
        assert_eq!(track_from_metadata("p", &HashMap::new()), None);
        let metadata = meta(&[("xesam:title", MetaValue::Text(String::new()))]);
        assert_eq!(track_from_metadata("p", &metadata), None);
        let url_only = meta(&[("xesam:url", MetaValue::Text("http://s".into()))]);
        assert_eq!(track_from_metadata("p", &url_only).unwrap().title, "?");
    }

    const PLAYING: &str = r##"{"recenttracks":{"track":[{"artist":{"#text":"Band"},"name":"Song","album":{"#text":"LP"},"@attr":{"nowplaying":"true"}}]}}"##;

    #[test]
    fn audioscrobbler_list_with_a_playing_track() {
        let track = parse_audioscrobbler("Last.fm", PLAYING).unwrap().unwrap();
        assert_eq!(track.nowplaying, "Band - Song");
        assert_eq!(track.album, "LP");
    }

    #[test]
    fn audioscrobbler_track_object_not_wrapped_in_a_list() {
        let body = r##"{"recenttracks":{"track":{"artist":{"#text":"Band"},"name":"Song","@attr":{"nowplaying":"true"}}}}"##;
        let track = parse_audioscrobbler("Libre.fm", body).unwrap().unwrap();
        assert_eq!(track.title, "Song");
        assert_eq!(track.album, "?");
    }

    #[test]
    fn audioscrobbler_a_finished_track_is_not_playing() {
        let body = r##"{"recenttracks":{"track":[{"artist":{"#text":"Band"},"name":"Song","date":{"uts":"1"}}]}}"##;
        assert_eq!(parse_audioscrobbler("Last.fm", body).unwrap(), None);
        let empty = r#"{"recenttracks":{"track":[]}}"#;
        assert_eq!(parse_audioscrobbler("Last.fm", empty).unwrap(), None);
    }

    #[test]
    fn audioscrobbler_error_field_is_an_error() {
        let body = r#"{"error":6,"message":"User not found"}"#;
        let error = parse_audioscrobbler("Last.fm", body).unwrap_err();
        assert_eq!(error.to_string(), "Last.fm: User not found (error code 6)");
        let nested = r##"{"error":{"code":10,"#text":"Invalid key"}}"##;
        let error = parse_audioscrobbler("Last.fm", nested).unwrap_err();
        assert!(error.to_string().contains("Invalid key"));
        assert!(parse_audioscrobbler("Last.fm", "not json").is_err());
        assert!(parse_audioscrobbler("Last.fm", "{}").is_err());
    }

    #[test]
    fn listenbrainz_playing_now() {
        let body = r#"{"payload":{"playing_now":true,"listens":[{"track_metadata":{"artist_name":"Band","track_name":"Song","release_name":"LP"}}]}}"#;
        let track = parse_listenbrainz(body).unwrap().unwrap();
        assert_eq!(track.nowplaying, "Band - Song");
        assert_eq!(track.album, "LP");
    }

    #[test]
    fn listenbrainz_nothing_playing() {
        let idle = r#"{"payload":{"playing_now":false,"listens":[]}}"#;
        assert_eq!(parse_listenbrainz(idle).unwrap(), None);
        let none = r#"{"payload":{"playing_now":true,"listens":[]}}"#;
        assert_eq!(parse_listenbrainz(none).unwrap(), None);
        assert!(parse_listenbrainz("{}").is_err());
    }

    #[tokio::test]
    async fn sources_report_missing_settings() {
        let mut settings = NowPlayingSettings {
            source: NowPlayingSource::Lastfm,
            username: "me".into(),
            ..NowPlayingSettings::default()
        };
        let error = current(&settings).await.unwrap_err();
        assert_eq!(error.to_string(), "Last.fm needs an API key");
        settings.source = NowPlayingSource::Listenbrainz;
        settings.username.clear();
        assert!(matches!(
            current(&settings).await,
            Err(NowPlayingError::NeedsUser("ListenBrainz"))
        ));
        settings.source = NowPlayingSource::Command;
        assert!(matches!(
            current(&settings).await,
            Err(NowPlayingError::NeedsCommand)
        ));
    }

    #[tokio::test]
    async fn command_output_is_the_text() {
        let settings = NowPlayingSettings {
            source: NowPlayingSource::Command,
            command: "printf 'A - B\\n'".into(),
            format: "♪ $n".into(),
            ..NowPlayingSettings::default()
        };
        assert_eq!(text(&settings).await.unwrap().as_deref(), Some("♪ A - B"));
        let silent = NowPlayingSettings {
            command: "true".into(),
            ..settings
        };
        assert_eq!(text(&silent).await.unwrap(), None);
    }
}
