// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! MusicBrainz through tagcore: release lookups, searches to add wants, a followed artist's
//! releases, and the cover. Every function here blocks; call it from `spawn_blocking`.

use std::io::Read;
use std::sync::{Arc, LazyLock, Once};
use std::time::Duration;

use orf_api::v1::MusicBrainzHit;
use orf_core::settings::AutomationSettings;
use serde_json::Value;
use tagcore::http::{self, Headers, MAX_BODY, Response, ServiceConfig, Transport};
use tagcore::mb::{self, search};
use tagcore::settings::MetadataSettings;
use tagcore::{CoverImage, Release};

use crate::Expected;

/// MusicBrainz requires an identifying `User-Agent` and blocks generic ones.
const USER_AGENT: &str = concat!(
    "orf/",
    env!("CARGO_PKG_VERSION"),
    " ( https://github.com/M0Rf30/orf )"
);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// A whole request, cover art download included.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(90);
/// Results MusicBrainz is asked for on a search, and per page of a browse.
const SEARCH_LIMIT: u32 = 25;
const BROWSE_LIMIT: usize = 100;
/// MusicBrainz asks for at most one request per second.
const OFFICIAL_DELAY: Duration = Duration::from_secs(1);

/// A release of a followed artist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtistRelease {
    pub mbid: String,
    pub title: String,
    pub artist: String,
    pub date: String,
}

/// The blocking client, built on first use (on the blocking thread that makes the request).
static CLIENT: LazyLock<Result<reqwest::blocking::Client, String>> = LazyLock::new(|| {
    reqwest::blocking::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|error| error.to_string())
});

/// tagcore's HTTP requests over a blocking reqwest client.
struct ReqwestTransport;

impl ReqwestTransport {
    fn client() -> tagcore::Result<&'static reqwest::blocking::Client> {
        CLIENT
            .as_ref()
            .map_err(|error| tagcore::Error::Http(error.clone()))
    }

    fn finish(request: reqwest::blocking::RequestBuilder) -> tagcore::Result<Response> {
        let response = request
            .send()
            .map_err(|error| tagcore::Error::Http(error.without_url().to_string()))?;
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .map(|value| value.trim().to_ascii_lowercase())
            .unwrap_or_default();
        let mut body = Vec::new();
        response
            .take(MAX_BODY + 1)
            .read_to_end(&mut body)
            .map_err(|error| tagcore::Error::Http(format!("reading the response body: {error}")))?;
        if body.len() as u64 > MAX_BODY {
            return Err(tagcore::Error::Http(format!(
                "response larger than {MAX_BODY} bytes"
            )));
        }
        Ok(Response {
            status,
            content_type,
            body,
        })
    }
}

impl Transport for ReqwestTransport {
    fn get(&self, url: &str, headers: Headers<'_>) -> tagcore::Result<Response> {
        let mut request = Self::client()?.get(url);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        Self::finish(request)
    }

    fn post_form(&self, url: &str, form: &[(&str, &str)]) -> tagcore::Result<Response> {
        let body = form
            .iter()
            .map(|(key, value)| {
                format!("{}={}", http::encode_query(key), http::encode_query(value))
            })
            .collect::<Vec<_>>()
            .join("&");
        Self::finish(
            Self::client()?
                .post(url)
                .header(
                    reqwest::header::CONTENT_TYPE,
                    "application/x-www-form-urlencoded",
                )
                .body(body),
        )
    }
}

/// Installs tagcore's HTTP transport (a blocking reqwest client with orf's `User-Agent`,
/// which MusicBrainz requires) and points tagcore at `settings.musicbrainz_url`. Safe to call
/// more than once; the last settings win.
pub fn configure(settings: &AutomationSettings) {
    static INSTALLED: Once = Once::new();
    INSTALLED.call_once(|| {
        http::set_transport(Arc::new(ReqwestTransport));
    });
    let origin = settings.musicbrainz_url.trim().trim_end_matches('/');
    http::configure(ServiceConfig {
        server_origin: origin.to_owned(),
        submission_origin: origin.to_owned(),
        // Only musicbrainz.org asks for a pause; a mirror or a test server does not.
        mb_request_delay: if is_official(origin) {
            OFFICIAL_DELAY
        } else {
            Duration::ZERO
        },
    });
}

/// The host of a `scheme://host[:port]` origin.
fn host_of(url: &str) -> Option<String> {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.rsplit('@').next()?.split(':').next()?;
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

fn is_musicbrainz_host(host: &str) -> bool {
    host == "musicbrainz.org" || host.ends_with(".musicbrainz.org")
}

fn is_official(origin: &str) -> bool {
    host_of(origin).is_some_and(|host| is_musicbrainz_host(&host))
}

/// The MBID in `input`: a bare MBID, or a musicbrainz.org URL that holds one.
#[must_use]
pub fn parse_mbid(input: &str) -> Option<String> {
    let input = input.trim();
    if mb::is_mbid(input) {
        return Some(input.to_ascii_lowercase());
    }
    let rest = input
        .strip_prefix("https://")
        .or_else(|| input.strip_prefix("http://"))?;
    let (_, path) = rest.split_once('/')?;
    if !is_musicbrainz_host(&host_of(rest)?) {
        return None;
    }
    path.split(['/', '?', '#'])
        .find(|segment| mb::is_mbid(segment))
        .map(str::to_ascii_lowercase)
}

/// Loads a release with its tracks (tagcore's `lookup_release` with default metadata
/// settings), and what a job expects from it.
pub fn release(mbid: &str) -> Result<(Release, Expected), String> {
    let release = mb::lookup_release(mbid, &MetadataSettings::default(), None)
        .map_err(|error| error.to_string())?;
    let expected = Expected::from_release(&release);
    Ok((release, expected))
}

/// An artist's name.
pub fn artist_name(mbid: &str) -> Result<String, String> {
    let url = format!(
        "{}/artist/{}?fmt=json",
        mb::ws_base(),
        http::encode_query(mbid.trim())
    );
    let json = http::mb_get_json(&url).map_err(|error| error.to_string())?;
    json.get("name")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("MusicBrainz sent no name for artist {mbid}"))
}

/// Every entry of a paged browse request: `query` is the request after `/ws/2/`, without
/// paging parameters; `key` the array of the answer and `count` its total.
fn browse(query: &str, key: &str, count: &str) -> Result<Vec<Value>, String> {
    let mut items = Vec::new();
    loop {
        let url = format!(
            "{}/{query}&limit={BROWSE_LIMIT}&offset={}&fmt=json",
            mb::ws_base(),
            items.len()
        );
        let json = http::mb_get_json(&url).map_err(|error| error.to_string())?;
        let page = json
            .get(key)
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        items.extend(page.iter().cloned());
        let total = json
            .get(count)
            .and_then(Value::as_u64)
            .and_then(|total| usize::try_from(total).ok())
            .unwrap_or(0);
        if page.is_empty() || items.len() >= total {
            return Ok(items);
        }
    }
}

/// The string at JSON pointer `path`.
fn text<'a>(json: &'a Value, path: &str) -> Option<&'a str> {
    json.pointer(path).and_then(Value::as_str)
}

/// Oldest first; releases without a date last. Dates are `YYYY`, `YYYY-MM` or `YYYY-MM-DD`,
/// so text order is date order.
fn by_date(a: &ArtistRelease, b: &ArtistRelease) -> std::cmp::Ordering {
    a.date
        .is_empty()
        .cmp(&b.date.is_empty())
        .then_with(|| a.date.cmp(&b.date))
}

/// An artist credit as one string: each name followed by its join phrase.
fn credit_text(credit: &Value) -> String {
    credit
        .as_array()
        .into_iter()
        .flatten()
        .map(|part| {
            let name = text(part, "/name")
                .or_else(|| text(part, "/artist/name"))
                .unwrap_or_default();
            format!("{name}{}", text(part, "/joinphrase").unwrap_or_default())
        })
        .collect()
}

/// The earliest official release of a release group; releases without a date come last.
fn earliest_official(group: &str) -> Result<Option<ArtistRelease>, String> {
    let query = format!(
        "release?release-group={}&status=official&inc=artist-credits",
        http::encode_query(group)
    );
    let releases = browse(&query, "releases", "release-count")?;
    Ok(releases
        .iter()
        .filter_map(|release| {
            Some(ArtistRelease {
                mbid: text(release, "/id")?.to_owned(),
                title: text(release, "/title").unwrap_or_default().to_owned(),
                artist: release
                    .get("artist-credit")
                    .map(credit_text)
                    .unwrap_or_default(),
                date: text(release, "/date").unwrap_or_default().to_owned(),
            })
        })
        // The first of equal dates wins.
        .min_by(by_date))
}

/// One release per release group of the artist whose primary type is in `types`
/// (lowercase), with no secondary type (no live albums, compilations, …): the earliest
/// official release of each group. Oldest first.
pub fn artist_releases(mbid: &str, types: &[String]) -> Result<Vec<ArtistRelease>, String> {
    let wanted: Vec<String> = types
        .iter()
        .map(|kind| kind.trim().to_lowercase())
        .filter(|kind| !kind.is_empty())
        .collect();
    if wanted.is_empty() {
        return Ok(Vec::new());
    }
    let query = format!(
        "release-group?artist={}&type={}",
        http::encode_query(mbid.trim()),
        http::encode_query(&wanted.join("|"))
    );
    let mut releases = Vec::new();
    for group in browse(&query, "release-groups", "release-group-count")? {
        let primary = text(&group, "/primary-type").unwrap_or_default();
        let plain = group
            .get("secondary-types")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty);
        let Some(id) = text(&group, "/id") else {
            continue;
        };
        if plain && wanted.contains(&primary.to_lowercase()) {
            releases.extend(earliest_official(id)?);
        }
    }
    releases.sort_by(by_date);
    Ok(releases)
}

/// Searches releases by free text (at most 25).
pub fn search_releases(query: &str) -> Result<Vec<MusicBrainzHit>, String> {
    let page = search::search_releases_query(query, false, SEARCH_LIMIT, 0)
        .map_err(|error| error.to_string())?;
    Ok(page
        .items
        .into_iter()
        .take(SEARCH_LIMIT as usize)
        .map(|hit| MusicBrainzHit {
            mbid: hit.id.id,
            title: hit.title,
            artist: hit.artist,
            date: hit.date,
            country: hit.country,
            format: hit.format,
            tracks: hit.tracks.unwrap_or(0),
            score: hit.score,
        })
        .collect())
}

/// Searches artists by name (at most 25).
pub fn search_artists(query: &str) -> Result<Vec<MusicBrainzHit>, String> {
    let page = search::search_artists_query(query, false, SEARCH_LIMIT, 0)
        .map_err(|error| error.to_string())?;
    Ok(page
        .items
        .into_iter()
        .take(SEARCH_LIMIT as usize)
        .map(|hit| MusicBrainzHit {
            mbid: hit.id,
            title: hit.name,
            artist: hit.comment,
            date: hit.begin,
            country: hit.area,
            format: String::new(),
            tracks: 0,
            score: hit.score,
        })
        .collect())
}

/// The release's front cover from the Cover Art Archive; `None` when it has none or it
/// cannot be fetched (logged).
#[must_use]
pub fn front_cover(release: &Release) -> Option<CoverImage> {
    match tagcore::caa::fetch_front_cover(&release.id.id) {
        Ok(cover) => cover,
        Err(error) => {
            tracing::warn!(release = %release.id.id, "no cover art: {error}");
            None
        }
    }
}

/// A fake of tagcore's global HTTP transport for the tests of this crate that reach
/// AcoustID or the Cover Art Archive. tagcore's transport and server settings are
/// process-wide, so everything that touches them takes [`lock`] first.
#[cfg(test)]
pub(crate) mod testing {
    use std::sync::{Mutex, MutexGuard, PoisonError};

    use super::*;

    static TAGCORE: Mutex<()> = Mutex::new(());

    /// Holds tagcore's global state for one test.
    pub(crate) fn lock() -> MutexGuard<'static, ()> {
        TAGCORE.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Answers a request: the URL, and the form of a POST.
    type Handler = dyn Fn(&str, Option<&[(&str, &str)]>) -> tagcore::Result<Response> + Send + Sync;

    struct Fake(Box<Handler>);

    impl Transport for Fake {
        fn get(&self, url: &str, _headers: Headers<'_>) -> tagcore::Result<Response> {
            (self.0)(url, None)
        }

        fn post_form(&self, url: &str, form: &[(&str, &str)]) -> tagcore::Result<Response> {
            (self.0)(url, Some(form))
        }
    }

    /// A 200 answer.
    pub(crate) fn ok(content_type: &str, body: impl Into<Vec<u8>>) -> tagcore::Result<Response> {
        Ok(Response {
            status: 200,
            content_type: content_type.to_owned(),
            body: body.into(),
        })
    }

    /// An answer with another status.
    pub(crate) fn status(status: u16) -> tagcore::Result<Response> {
        Ok(Response {
            status,
            content_type: "text/plain".to_owned(),
            body: Vec::new(),
        })
    }

    /// While alive, tagcore's requests go to the handler; the real transport comes back when
    /// it is dropped.
    pub(crate) struct Installed {
        _guard: MutexGuard<'static, ()>,
    }

    impl Drop for Installed {
        fn drop(&mut self) {
            http::set_transport(Arc::new(ReqwestTransport));
        }
    }

    /// Takes the lock and installs `handler` as tagcore's transport. [`configure`] has run by
    /// then, so a later call to it by another test does not replace the fake.
    pub(crate) fn install(
        handler: impl Fn(&str, Option<&[(&str, &str)]>) -> tagcore::Result<Response>
        + Send
        + Sync
        + 'static,
    ) -> Installed {
        let guard = lock();
        configure(&AutomationSettings::default());
        http::set_transport(Arc::new(Fake(Box::new(handler))));
        Installed { _guard: guard }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Mutex, MutexGuard};

    use super::*;

    const RELEASE: &str = include_str!("../tests/fixtures/musicbrainz/release.json");
    const RELEASE_SEARCH: &str = include_str!("../tests/fixtures/musicbrainz/release-search.json");
    const ARTIST_SEARCH: &str = include_str!("../tests/fixtures/musicbrainz/artist-search.json");
    const ARTIST: &str = include_str!("../tests/fixtures/musicbrainz/artist.json");
    const GROUPS_1: &str = include_str!("../tests/fixtures/musicbrainz/release-groups-1.json");
    const GROUPS_2: &str = include_str!("../tests/fixtures/musicbrainz/release-groups-2.json");
    const RELEASES_G1: &str = include_str!("../tests/fixtures/musicbrainz/releases-g1.json");
    const RELEASES_G3: &str = include_str!("../tests/fixtures/musicbrainz/releases-g3.json");
    const RELEASES_G5: &str = include_str!("../tests/fixtures/musicbrainz/releases-g5.json");

    /// A MusicBrainz that answers from a table of (request path fragment, body) and logs the
    /// requests it gets.
    struct Fake {
        requests: Arc<Mutex<Vec<String>>>,
        _guard: MutexGuard<'static, ()>,
    }

    impl Fake {
        fn start(routes: Vec<(&'static str, &'static str)>) -> Self {
            let guard = testing::lock();
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let requests = Arc::new(Mutex::new(Vec::new()));
            let log = Arc::clone(&requests);
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { return };
                    let mut request = Vec::new();
                    let mut chunk = [0u8; 1024];
                    while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                        match stream.read(&mut chunk) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => request.extend_from_slice(&chunk[..n]),
                        }
                    }
                    let text = String::from_utf8_lossy(&request).into_owned();
                    let line = text.lines().next().unwrap_or_default().to_owned();
                    let target = line.split(' ').nth(1).unwrap_or_default().to_owned();
                    log.lock().unwrap().push(target.clone());
                    let user_agent = text
                        .lines()
                        .find(|line| line.to_ascii_lowercase().starts_with("user-agent:"))
                        .unwrap_or_default()
                        .to_owned();
                    log.lock().unwrap().push(user_agent);
                    let (status, body) = routes
                        .iter()
                        .find(|(fragment, _)| target.contains(fragment))
                        .map_or(("404 Not Found", "{}"), |(_, body)| ("200 OK", *body));
                    let response = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes());
                }
            });
            configure(&AutomationSettings {
                musicbrainz_url: format!("http://127.0.0.1:{port}/"),
                ..AutomationSettings::default()
            });
            Self {
                requests,
                _guard: guard,
            }
        }

        /// The request targets seen so far (user agents left out).
        fn targets(&self) -> Vec<String> {
            self.requests
                .lock()
                .unwrap()
                .iter()
                .filter(|entry| entry.starts_with('/'))
                .cloned()
                .collect()
        }

        fn user_agents(&self) -> Vec<String> {
            self.requests
                .lock()
                .unwrap()
                .iter()
                .filter(|entry| entry.to_ascii_lowercase().starts_with("user-agent:"))
                .cloned()
                .collect()
        }
    }

    #[test]
    fn parse_mbid_takes_bare_ids_and_musicbrainz_urls() {
        let id = "6a09041b-0f79-3278-88d9-0552dd28d37f";
        assert_eq!(parse_mbid(id).as_deref(), Some(id));
        assert_eq!(
            parse_mbid(&format!("  {}\n", id.to_uppercase())).as_deref(),
            Some(id)
        );
        assert_eq!(
            parse_mbid(&format!("https://musicbrainz.org/release/{id}")).as_deref(),
            Some(id)
        );
        assert_eq!(
            parse_mbid(&format!("http://beta.musicbrainz.org/artist/{id}/?x=1#top")).as_deref(),
            Some(id)
        );
    }

    #[test]
    fn parse_mbid_refuses_junk_and_other_sites() {
        let id = "6a09041b-0f79-3278-88d9-0552dd28d37f";
        assert_eq!(parse_mbid(""), None);
        assert_eq!(parse_mbid("OK Computer"), None);
        assert_eq!(parse_mbid("6a09041b-0f79-3278-88d9-0552dd28d37"), None);
        assert_eq!(parse_mbid("6a09041b-0f79-3278-88d9-0552dd28d37g"), None);
        assert_eq!(parse_mbid("https://musicbrainz.org/release/nope"), None);
        assert_eq!(
            parse_mbid(&format!("https://example.com/release/{id}")),
            None
        );
        assert_eq!(
            parse_mbid(&format!("https://evilmusicbrainz.org/release/{id}")),
            None
        );
        assert_eq!(
            parse_mbid(&format!("https://musicbrainz.org.evil.com/release/{id}")),
            None
        );
    }

    #[test]
    fn only_musicbrainz_org_is_throttled() {
        assert!(is_official("https://musicbrainz.org"));
        assert!(is_official("https://beta.musicbrainz.org:443"));
        assert!(!is_official("http://127.0.0.1:5000"));
        assert!(!is_official("http://mb.lan"));
    }

    #[test]
    fn a_release_becomes_what_a_job_expects() {
        let fake = Fake::start(vec![("/ws/2/release/", RELEASE)]);
        let (release, expected) = release("6a09041b-0f79-3278-88d9-0552dd28d37f").unwrap();
        assert_eq!(release.tracks.len(), 3);
        assert_eq!(expected.album, "OK Computer");
        assert_eq!(expected.artist, "Radiohead");
        assert_eq!(expected.date, "1997-07-01");
        let titles: Vec<_> = expected.tracks.iter().map(|t| t.title.as_str()).collect();
        assert_eq!(
            titles,
            ["Airbag", "Paranoid Android", "Subterranean Homesick Alien"]
        );
        let numbers: Vec<_> = expected.tracks.iter().map(|t| (t.disc, t.number)).collect();
        assert_eq!(numbers, [(1, 1), (1, 2), (1, 3)]);
        assert_eq!(
            expected.tracks.first().and_then(|t| t.length),
            Some(Duration::from_millis(284_400))
        );
        assert_eq!(
            expected
                .tracks
                .first()
                .and_then(|t| t.recording_id.as_deref()),
            Some("4a7fea2e-545b-4c63-bc9a-9943cc3a29d7")
        );
        assert!(!expected.is_open());
        let targets = fake.targets();
        assert_eq!(targets.len(), 1);
        assert!(
            targets.first().is_some_and(
                |t| t.starts_with("/ws/2/release/6a09041b-0f79-3278-88d9-0552dd28d37f?")
            )
        );
        // MusicBrainz blocks generic clients.
        assert!(
            fake.user_agents()
                .iter()
                .all(|ua| ua.contains("orf/") && ua.contains("github.com/M0Rf30/orf"))
        );
    }

    #[test]
    fn a_missing_release_is_an_error() {
        let _fake = Fake::start(Vec::new());
        let error = release("6a09041b-0f79-3278-88d9-0552dd28d37f").unwrap_err();
        assert!(error.contains("404"), "{error}");
    }

    #[test]
    fn an_artist_has_a_name() {
        let fake = Fake::start(vec![("/ws/2/artist/", ARTIST)]);
        assert_eq!(
            artist_name("a74b1b7f-71a5-4011-9441-d0b5e4122711").unwrap(),
            "Radiohead"
        );
        assert!(
            fake.targets()
                .first()
                .is_some_and(|t| t.starts_with("/ws/2/artist/a74b1b7f-71a5-4011-9441-d0b5e4122711"))
        );
    }

    #[test]
    fn searches_become_hits() {
        let fake = Fake::start(vec![
            ("/ws/2/release?", RELEASE_SEARCH),
            ("/ws/2/artist?", ARTIST_SEARCH),
        ]);
        let releases = search_releases("ok computer").unwrap();
        let first = releases.first().unwrap();
        assert_eq!(first.mbid, "6a09041b-0f79-3278-88d9-0552dd28d37f");
        assert_eq!(first.title, "OK Computer");
        assert_eq!(first.artist, "Radiohead");
        assert_eq!(first.date, "1997-07-01");
        assert_eq!(first.country, "US");
        assert_eq!(first.format, "CD");
        assert_eq!(first.tracks, 12);
        assert_eq!(first.score, 100);

        let artists = search_artists("radiohead").unwrap();
        let first = artists.first().unwrap();
        assert_eq!(first.mbid, "a74b1b7f-71a5-4011-9441-d0b5e4122711");
        assert_eq!(first.title, "Radiohead");
        assert_eq!(first.tracks, 0);
        assert_eq!(first.score, 100);

        let targets = fake.targets();
        assert!(targets.iter().any(|t| t.contains("limit=25")));
        assert!(targets.iter().any(|t| t.contains("ok%20computer")));
    }

    #[test]
    fn a_blank_search_asks_nothing() {
        let fake = Fake::start(Vec::new());
        assert!(search_releases("  ").unwrap().is_empty());
        assert!(search_artists("").unwrap().is_empty());
        assert!(fake.targets().is_empty());
    }

    const G1: &str = "00000000-0000-4000-8000-000000000101";
    const G3: &str = "00000000-0000-4000-8000-000000000103";
    const G5: &str = "00000000-0000-4000-8000-000000000105";

    fn artist_routes() -> Vec<(&'static str, &'static str)> {
        vec![
            (
                "/ws/2/release-group?artist=A&type=album%7Cep&limit=100&offset=0",
                GROUPS_1,
            ),
            (
                "/ws/2/release-group?artist=A&type=album%7Cep&limit=100&offset=3",
                GROUPS_2,
            ),
            (G1, RELEASES_G1),
            (G3, RELEASES_G3),
            (G5, RELEASES_G5),
        ]
    }

    #[test]
    fn an_artists_releases_are_the_earliest_official_one_of_each_plain_group() {
        let fake = Fake::start(artist_routes());
        let types = vec!["Album".to_owned(), "ep".to_owned()];
        let releases = artist_releases("A", &types).unwrap();
        // Group 1 (album) and 3 (EP) qualify; 2 is a live album, 4 a single, 5 has no
        // official release. The earliest dated release of group 1 is the JP one.
        assert_eq!(
            releases,
            [
                ArtistRelease {
                    mbid: "00000000-0000-4000-8000-000000000205".to_owned(),
                    title: "Group 3".to_owned(),
                    artist: "Foo & Bar".to_owned(),
                    date: "1999".to_owned(),
                },
                ArtistRelease {
                    mbid: "00000000-0000-4000-8000-000000000203".to_owned(),
                    title: "Group 1 (JP)".to_owned(),
                    artist: "Foo & Bar".to_owned(),
                    date: "2001-03".to_owned(),
                },
            ]
        );
        let targets = fake.targets();
        // Both group pages were read, and only official releases of qualifying groups.
        assert!(targets.iter().any(|t| t.contains("offset=3")));
        let browsed: Vec<_> = targets
            .iter()
            .filter(|t| t.starts_with("/ws/2/release?"))
            .collect();
        assert_eq!(browsed.len(), 3);
        assert!(browsed.iter().all(|t| t.contains("status=official")));
        assert!(!targets.iter().any(|t| t.contains("0000000000102")));
        assert!(!targets.iter().any(|t| t.contains("0000000000104")));
    }

    #[test]
    fn no_wanted_types_asks_nothing() {
        let fake = Fake::start(artist_routes());
        assert!(artist_releases("A", &[]).unwrap().is_empty());
        assert!(fake.targets().is_empty());
    }

    const COVER: &[u8] = include_bytes!("../tests/fixtures/audio/cover.jpg");

    fn mapped_release() -> Release {
        let json = serde_json::from_str(RELEASE).unwrap();
        mb::map_release(&json, &MetadataSettings::default()).unwrap()
    }

    /// A Cover Art Archive that answers `answer(variant)` and logs the URLs it is asked for.
    fn archive(
        id: &str,
        answer: impl Fn(&str) -> tagcore::Result<Response> + Send + Sync + 'static,
    ) -> (testing::Installed, Arc<Mutex<Vec<String>>>) {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&asked);
        let prefix = format!("https://coverartarchive.org/release/{id}/");
        let installed = testing::install(move |url, form| {
            log.lock().unwrap().push(url.to_owned());
            match url.strip_prefix(&prefix) {
                Some(variant) if form.is_none() => answer(variant),
                _ => testing::status(404),
            }
        });
        (installed, asked)
    }

    #[test]
    fn the_front_cover_is_the_archives_500px_image() {
        let release = mapped_release();
        let (_fake, asked) = archive(&release.id.id, |variant| match variant {
            "front-500" => testing::ok("image/jpeg", COVER),
            _ => testing::status(404),
        });
        let cover = front_cover(&release).unwrap();
        assert_eq!(&*cover.data, COVER);
        assert_eq!(cover.mime, "image/jpeg");
        assert_eq!(cover.kind, tagcore::ImageType::Front);
        assert_eq!(asked.lock().unwrap().len(), 1);
    }

    #[test]
    fn the_original_cover_is_the_fallback_and_no_cover_is_none() {
        let release = mapped_release();
        let (fake, asked) = archive(&release.id.id, |variant| match variant {
            "front" => testing::ok("image/jpeg", COVER),
            _ => testing::status(404),
        });
        assert_eq!(&*front_cover(&release).unwrap().data, COVER);
        let variants: Vec<_> = asked
            .lock()
            .unwrap()
            .iter()
            .filter_map(|url| url.rsplit('/').next().map(str::to_owned))
            .collect();
        assert_eq!(variants, ["front-500", "front"]);
        drop(fake);

        let (_fake, _) = archive(&release.id.id, |_| testing::status(404));
        assert!(front_cover(&release).is_none());
    }

    #[test]
    fn a_cover_that_cannot_be_fetched_is_none() {
        let release = mapped_release();
        // The network fails.
        let (fake, _) = archive(&release.id.id, |_| {
            Err(tagcore::Error::Http("connection refused".to_owned()))
        });
        assert!(front_cover(&release).is_none());
        drop(fake);

        // The archive answers with a page instead of an image.
        let (_fake, _) = archive(&release.id.id, |_| {
            testing::ok("text/html", "<html>oops</html>")
        });
        assert!(front_cover(&release).is_none());
    }
}
