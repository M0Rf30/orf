// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! MusicBrainz through tagcore: release lookups, searches to add wants, a followed artist's
//! releases, and the cover. Every function here blocks; call it from `spawn_blocking`.

use std::io::Read;
use std::path::Path;
use std::sync::{Arc, LazyLock, Once};
use std::time::Duration;

use orf_api::v1::MusicBrainzHit;
use orf_core::settings::AutomationSettings;
use serde_json::Value;
use tagcore::coverart::{self, CoverOptions};
use tagcore::http::{self, Headers, MAX_BODY, Response, ServiceConfig, Transport};
use tagcore::identify::{self, IdentifyOptions};
use tagcore::mb::browse::is_official;
pub use tagcore::mb::browse::{ArtistRelease, parse_mbid};
use tagcore::mb::{self, browse, search};
use tagcore::settings::MetadataSettings;
use tagcore::{CoverImage, Metadata, Release};

use crate::Expected;
use crate::verify::Checked;

/// MusicBrainz requires an identifying `User-Agent` and blocks generic ones.
const USER_AGENT: &str = concat!(
    "orf/",
    env!("CARGO_PKG_VERSION"),
    " ( https://github.com/M0Rf30/orf )"
);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// A whole request, cover art download included.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(90);
/// Results MusicBrainz is asked for on a search.
const SEARCH_LIMIT: u32 = 25;
/// MusicBrainz asks for at most one request per second.
const OFFICIAL_DELAY: Duration = Duration::from_secs(1);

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

/// How a release is loaded: tagcore's defaults, with the genres the settings ask for
/// (`genres`, `max_genres`, `genre_separator`, `genre_min_usage`).
#[must_use]
pub fn metadata_settings(settings: &AutomationSettings) -> MetadataSettings {
    let mut metadata = MetadataSettings::default();
    metadata.genres.use_genres = settings.genres;
    metadata.genres.max_genres = settings.max_genres;
    metadata.genres.join_genres = settings.genre_separator.clone();
    metadata.genres.min_genre_usage = settings.genre_min_usage;
    metadata
}

/// Loads a release with its tracks (tagcore's `lookup_release`, with genres per
/// [`metadata_settings`]), and what a job expects from it.
pub fn release(mbid: &str, settings: &AutomationSettings) -> Result<(Release, Expected), String> {
    let release = mb::lookup_release(mbid, &metadata_settings(settings), None)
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

/// One release per release group of the followed artist whose primary type is in `types`
/// (see [`mb::browse::artist_releases`]), oldest first.
pub fn artist_releases(mbid: &str, types: &[String]) -> Result<Vec<ArtistRelease>, String> {
    browse::artist_releases(mbid, types).map_err(|error| error.to_string())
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

/// The release's cover: an image shipped in `folder`, else the Cover Art Archive, else
/// Discogs (with a `discogs_token`), each at least `cover_min_px` on its shorter side (see
/// [`coverart::fetch`]); `None` when no source has one.
#[must_use]
pub fn cover(
    release: &Release,
    folder: Option<&Path>,
    settings: &AutomationSettings,
) -> Option<CoverImage> {
    let options = CoverOptions {
        min_px: settings.cover_min_px,
        discogs_token: Some(settings.discogs_token.as_str()),
    };
    coverart::fetch(release, folder, &options)
}

/// Identifies the verified `files` (in track order, from one release's folder) as a
/// MusicBrainz release: AcoustID fingerprints with an `acoustid_key`, else a search on the
/// files' artist and album tags (the folder's name when they have none), each candidate held
/// against the files' track count, lengths and titles. `None` when nothing matches
/// confidently or MusicBrainz cannot be asked (logged).
#[must_use]
pub fn identify(
    files: &[Checked],
    settings: &AutomationSettings,
) -> Option<(Release, Expected, identify::Route)> {
    let paths: Vec<&Path> = files.iter().map(|file| file.path.as_path()).collect();
    let tags: Vec<Metadata> = files.iter().map(|file| file.metadata.clone()).collect();
    let folder = files
        .first()
        .and_then(|file| file.path.parent())
        .and_then(Path::file_name)
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let metadata = metadata_settings(settings);
    let options = IdentifyOptions {
        acoustid_key: Some(settings.acoustid_key.as_str()),
        tolerance: Duration::from_secs(u64::from(settings.duration_tolerance_secs)),
        metadata: &metadata,
        fallback_album: &folder,
    };
    match identify::identify(&paths, &tags, &options) {
        Ok(found) => found.map(|found| {
            let expected = Expected::from_release(&found.release);
            (found.release, expected, found.route)
        }),
        Err(error) => {
            tracing::warn!("the folder could not be identified: {error}");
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
    const RELEASE_WITH_GENRES: &str =
        include_str!("../tests/fixtures/musicbrainz/release-genres.json");
    const RELEASE_SEARCH: &str = include_str!("../tests/fixtures/musicbrainz/release-search.json");
    const ARTIST_SEARCH: &str = include_str!("../tests/fixtures/musicbrainz/artist-search.json");
    const ARTIST: &str = include_str!("../tests/fixtures/musicbrainz/artist.json");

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
    fn a_release_becomes_what_a_job_expects() {
        let fake = Fake::start(vec![("/ws/2/release/", RELEASE)]);
        let (release, expected) = release(
            "6a09041b-0f79-3278-88d9-0552dd28d37f",
            &AutomationSettings::default(),
        )
        .unwrap();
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
        let error = release(
            "6a09041b-0f79-3278-88d9-0552dd28d37f",
            &AutomationSettings::default(),
        )
        .unwrap_err();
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

    fn settings(min_px: u32) -> AutomationSettings {
        AutomationSettings {
            cover_min_px: min_px,
            ..AutomationSettings::default()
        }
    }

    #[test]
    fn genres_are_asked_for_and_joined_by_the_settings() {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&asked);
        let _fake = testing::install(move |url, _| {
            log.lock().unwrap().push(url.to_owned());
            testing::ok("application/json", RELEASE_WITH_GENRES)
        });
        let id = "6a09041b-0f79-3278-88d9-0552dd28d37f";

        let on = AutomationSettings {
            max_genres: 2,
            genre_separator: "; ".to_owned(),
            ..AutomationSettings::default()
        };
        let (loaded, _) = release(id, &on).unwrap();
        let url = asked.lock().unwrap().pop().unwrap();
        assert!(url.contains("genres") && url.contains("tags"), "{url}");
        assert_eq!(
            loaded.tracks[0].metadata.get_all("genre"),
            ["Alternative Rock; Rock"]
        );

        let multi = AutomationSettings {
            genre_separator: String::new(),
            max_genres: 3,
            ..AutomationSettings::default()
        };
        let (loaded, _) = release(id, &multi).unwrap();
        assert_eq!(
            loaded.tracks[0].metadata.get_all("genre"),
            ["Alternative Rock", "Pop", "Rock"]
        );

        let off = AutomationSettings {
            genres: false,
            ..AutomationSettings::default()
        };
        let (loaded, _) = release(id, &off).unwrap();
        assert!(asked.lock().unwrap().pop().unwrap().contains("inc="));
        assert!(loaded.tracks[0].metadata.get_all("genre").is_empty());
    }

    #[test]
    fn the_cover_is_the_archives_and_small_ones_are_skipped() {
        let release = mapped_release();
        let (_fake, asked) = archive(&release.id.id, |variant| match variant {
            "front-500" => testing::ok("image/jpeg", COVER),
            _ => testing::status(404),
        });
        let found = cover(&release, None, &settings(0)).unwrap();
        assert_eq!(&*found.data, COVER);
        assert_eq!(found.kind, tagcore::ImageType::Front);
        assert_eq!(asked.lock().unwrap().len(), 1);
        // The fixture is 16 px: below the minimum it is no cover.
        assert!(cover(&release, None, &settings(500)).is_none());
    }

    #[test]
    fn a_cover_in_the_folder_comes_before_the_archive() {
        let release = mapped_release();
        let (_fake, asked) = archive(&release.id.id, |_| testing::ok("image/jpeg", COVER));
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Folder.jpg"), COVER).unwrap();
        let found = cover(&release, Some(dir.path()), &settings(0)).unwrap();
        assert!(found.source.starts_with("LOCAL: "));
        assert!(asked.lock().unwrap().is_empty());
        // Too small a folder image falls through to the archive.
        let found = cover(&release, Some(dir.path()), &settings(16)).unwrap();
        assert!(found.source.starts_with("LOCAL: "));
    }

    #[test]
    fn a_cover_that_cannot_be_fetched_is_none() {
        let release = mapped_release();
        let (fake, _) = archive(&release.id.id, |_| {
            Err(tagcore::Error::Http("connection refused".to_owned()))
        });
        assert!(cover(&release, None, &settings(0)).is_none());
        drop(fake);

        let (_fake, _) = archive(&release.id.id, |_| {
            testing::ok("text/html", "<html>oops</html>")
        });
        assert!(cover(&release, None, &settings(0)).is_none());
    }
}
