// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The loved tracks of a ListenBrainz or Last.fm user, newest first: what a followed feed turns
//! into query wants. Paging and parsing are tagcore's; this fetches the pages.

use std::time::Duration;

use serde_json::Value;
pub use tagcore::scrobble::loved::LovedTrack;
use tagcore::scrobble::loved::{FeedError, LovedFeed, LovedService};

/// How long a service has to answer one page.
const TIMEOUT: Duration = Duration::from_secs(20);
/// The most one request asks for (ListenBrainz allows more, Last.fm up to 1000).
const PAGE: u32 = 100;
/// Identifies orf to the services, as MusicBrainz asks of its clients.
const USER_AGENT: &str = concat!(
    "orf/",
    env!("CARGO_PKG_VERSION"),
    " ( https://github.com/M0Rf30/orf )"
);

/// Which service a feed reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Service<'a> {
    /// The ListenBrainz API at this base URL.
    ListenBrainz(&'a str),
    /// The Last.fm API at this URL, with this API key.
    LastFm { url: &'a str, key: &'a str },
}

/// The user's `limit` newest loved tracks (the ones the service knows an artist and a title
/// for, each once).
pub async fn fetch(
    service: Service<'_>,
    user: &str,
    limit: u32,
) -> Result<Vec<LovedTrack>, String> {
    let (source, name) = match service {
        Service::ListenBrainz(base) => (LovedService::ListenBrainz(base), "ListenBrainz"),
        Service::LastFm { url, key } => (LovedService::Audioscrobbler { url, key }, "Last.fm"),
    };
    let mut feed = LovedFeed::new(source, user, limit, PAGE).map_err(|error| match error {
        FeedError::NoKey => "no Last.fm API key is set ([automation] lastfm_api_key)".to_owned(),
        error @ FeedError::BadUser(_) => error.to_string(),
    })?;
    let client = reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(TIMEOUT)
        .build()
        .map_err(|error| error.to_string())?;
    let user = user.trim();
    while let Some(url) = feed.next_url() {
        let body = get(&client, &url, name, user).await?;
        feed.accept(&body)
            .map_err(|message| format!("{name}: {message}"))?;
    }
    Ok(feed.into_tracks())
}

async fn get(client: &reqwest::Client, url: &str, name: &str, user: &str) -> Result<Value, String> {
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|error| format!("{name} cannot be reached: {}", error.without_url()))?;
    let status = response.status();
    let body: Value = response.json().await.unwrap_or(Value::Null);
    if status == reqwest::StatusCode::NOT_FOUND {
        let why = body
            .get("message")
            .or_else(|| body.get("error"))
            .and_then(Value::as_str)
            .unwrap_or("it does not know the user");
        return Err(format!("{name}: {why} ({user})"));
    }
    if !status.is_success() {
        let why = body
            .get("message")
            .or_else(|| body.get("error"))
            .and_then(Value::as_str)
            .map_or_else(|| format!("HTTP status {status}"), str::to_owned);
        return Err(format!("{name}: {why}"));
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    /// Serves the canned answers (status, body) one after the other, and records the request
    /// lines.
    async fn fake(
        answers: Vec<(u16, Value)>,
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            for (status, body) in answers {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let mut buffer = vec![0u8; 8192];
                let read = stream.read(&mut buffer).await.unwrap_or(0);
                let request = String::from_utf8_lossy(&buffer[..read]).into_owned();
                log.lock()
                    .unwrap()
                    .push(request.lines().next().unwrap_or_default().to_owned());
                let body = body.to_string();
                let answer = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(answer.as_bytes()).await;
            }
        });
        (base, seen)
    }

    fn feedback(tracks: &[(&str, &str)]) -> Value {
        json!({"feedback": tracks.iter().map(|(artist, title)| json!({
            "score": 1,
            "recording_mbid": "x",
            "track_metadata": {"artist_name": artist, "track_name": title}
        })).collect::<Vec<_>>()})
    }

    #[tokio::test]
    async fn listenbrainz_loved_tracks_are_read_newest_first() {
        let (base, seen) = fake(vec![(
            200,
            json!({"feedback": [
                {"score": 1, "track_metadata": {"artist_name": "Boards of Canada", "track_name": "Roygbiv"}},
                {"score": 1, "recording_mbid": "no metadata was found"},
                {"score": -1, "track_metadata": {"artist_name": "Hated", "track_name": "Song"}},
                {"score": 1, "track_metadata": {"artist_name": "  Boards of Canada ", "track_name": "Roygbiv"}},
                {"score": 1, "track_metadata": {"artist_name": "Aphex Twin", "track_name": "Xtal"}}
            ]}),
        )])
        .await;
        let tracks = fetch(Service::ListenBrainz(&base), "some one", 100)
            .await
            .unwrap();
        assert_eq!(
            tracks,
            [
                LovedTrack {
                    artist: "Boards of Canada".into(),
                    title: "Roygbiv".into()
                },
                LovedTrack {
                    artist: "Aphex Twin".into(),
                    title: "Xtal".into()
                }
            ]
        );
        assert_eq!(
            seen.lock().unwrap().as_slice(),
            [
                "GET /1/feedback/user/some%20one/get-feedback?score=1&metadata=true&count=100&offset=0 HTTP/1.1"
            ]
        );
    }

    #[tokio::test]
    async fn listenbrainz_is_paged_until_the_limit_or_the_end() {
        let first: Vec<(String, String)> = (0..100)
            .map(|n| ("Artist".to_owned(), format!("Song {n}")))
            .collect();
        let page = |tracks: &[(String, String)]| {
            feedback(
                &tracks
                    .iter()
                    .map(|(a, t)| (a.as_str(), t.as_str()))
                    .collect::<Vec<_>>(),
            )
        };
        let (base, seen) = fake(vec![
            (200, page(&first)),
            (200, feedback(&[("Artist", "Last one")])),
        ])
        .await;
        let tracks = fetch(Service::ListenBrainz(&base), "alice", 150)
            .await
            .unwrap();
        assert_eq!(tracks.len(), 101);
        let seen = seen.lock().unwrap();
        assert!(seen[0].contains("count=100&offset=0"), "{seen:?}");
        assert!(seen[1].contains("count=100&offset=100"), "{seen:?}");
    }

    #[tokio::test]
    async fn the_limit_cuts_a_long_page() {
        let (base, _) = fake(vec![(
            200,
            feedback(&[("A", "One"), ("A", "Two"), ("A", "Three")]),
        )])
        .await;
        let tracks = fetch(Service::ListenBrainz(&base), "alice", 2)
            .await
            .unwrap();
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].title, "One");
    }

    #[tokio::test]
    async fn an_unknown_listenbrainz_user_is_said_so() {
        let (base, _) = fake(vec![(
            404,
            json!({"code": 404, "error": "Cannot find user: nobody"}),
        )])
        .await;
        let error = fetch(Service::ListenBrainz(&base), "nobody", 10)
            .await
            .unwrap_err();
        assert_eq!(error, "ListenBrainz: Cannot find user: nobody (nobody)");
    }

    #[tokio::test]
    async fn lastfm_loved_tracks_come_with_artist_and_title() {
        let (base, seen) = fake(vec![(
            200,
            json!({"lovedtracks": {"track": [
                {"name": "Idioteque", "artist": {"name": "Radiohead", "mbid": "m"}},
                {"name": "Everything In Its Right Place", "artist": {"#text": "Radiohead"}},
                {"name": "", "artist": {"name": "Nobody"}}
            ]}}),
        )])
        .await;
        let url = format!("{base}/2.0/");
        let tracks = fetch(
            Service::LastFm {
                url: &url,
                key: "k e y",
            },
            "rj",
            100,
        )
        .await
        .unwrap();
        assert_eq!(
            tracks.iter().map(LovedTrack::text).collect::<Vec<_>>(),
            [
                "Radiohead Idioteque",
                "Radiohead Everything In Its Right Place"
            ]
        );
        assert_eq!(
            seen.lock().unwrap().as_slice(),
            [
                "GET /2.0/?method=user.getLovedTracks&user=rj&api_key=k%20e%20y&limit=100&page=1&format=json HTTP/1.1"
            ]
        );
    }

    #[tokio::test]
    async fn a_lastfm_error_is_the_message_and_one_track_is_an_object() {
        let (base, _) = fake(vec![
            (200, json!({"error": 6, "message": "User not found"})),
            (
                200,
                json!({"lovedtracks": {"track": {"name": "Only", "artist": {"name": "One"}}}}),
            ),
        ])
        .await;
        let service = Service::LastFm {
            url: &base,
            key: "key",
        };
        assert_eq!(
            fetch(service, "ghost", 10).await.unwrap_err(),
            "Last.fm: User not found"
        );
        assert_eq!(fetch(service, "solo", 10).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn lastfm_needs_a_key_and_a_name_that_is_one() {
        let service = Service::LastFm {
            url: "http://127.0.0.1:1/",
            key: "  ",
        };
        assert!(
            fetch(service, "rj", 10)
                .await
                .unwrap_err()
                .contains("lastfm_api_key")
        );
        assert!(
            fetch(Service::ListenBrainz("http://x"), "  ", 10)
                .await
                .is_err()
        );
    }
}
