// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Library hooks: MPD/rmpd `update` and OpenSubsonic `startScan` after an import. The protocols
//! live in [`tagcore::library`]; this module fans out over the configured servers and retries.

use std::path::Path;
use std::time::Duration;

use orf_core::settings::{AutomationSettings, MpdTarget, SubsonicTarget};
use tagcore::http::{Headers, MAX_BODY, Response, Transport};
use tagcore::library::{mpd, subsonic};

/// How long a Subsonic server has to answer.
const TIMEOUT: Duration = Duration::from_secs(10);
/// The `c` (client) parameter of Subsonic requests.
const CLIENT_NAME: &str = "orf";

/// The waits before the second and third try of a server that did not answer: it may be
/// restarting, or its disk still busy with the import.
pub const RETRY_BACKOFF: [Duration; 2] = [Duration::from_secs(2), Duration::from_secs(10)];

/// Tells every configured server about `imported` (a folder under `library_dir`), all at once,
/// trying a server that fails again after each wait of [`RETRY_BACKOFF`]. Returns one line
/// per server that still failed (`"mpd localhost:6600: connection refused"`), with the error
/// of its last try; a failure never stops the others.
pub async fn notify(
    settings: &AutomationSettings,
    library_dir: &Path,
    imported: &Path,
) -> Vec<String> {
    notify_with(settings, library_dir, imported, &RETRY_BACKOFF).await
}

/// [`notify`] with its own waits between tries: one try more than `backoff` has waits.
pub async fn notify_with(
    settings: &AutomationSettings,
    library_dir: &Path,
    imported: &Path,
    backoff: &[Duration],
) -> Vec<String> {
    let mut tasks = Vec::new();
    for target in &settings.mpd {
        let target = target.clone();
        let dir = mpd::path(target.music_dir.as_deref(), library_dir, imported);
        let backoff = backoff.to_vec();
        tasks.push(tokio::spawn(async move {
            retrying(&backoff, || update_mpd(&target, dir.as_deref()))
                .await
                .err()
                .map(|error| format!("mpd {}: {error}", target.address))
        }));
    }
    for target in &settings.opensubsonic {
        let target = target.clone();
        let backoff = backoff.to_vec();
        tasks.push(tokio::spawn(async move {
            retrying(&backoff, || scan_subsonic(&target))
                .await
                .err()
                .map(|error| format!("opensubsonic {}: {error}", target.url))
        }));
    }
    let mut failures = Vec::new();
    for task in tasks {
        match task.await {
            Ok(Some(failure)) => failures.push(failure),
            Ok(None) => {}
            Err(error) => failures.push(format!("library hook failed: {error}")),
        }
    }
    failures
}

/// Runs `attempt`, and again after each of `backoff` while it fails; the last result.
async fn retrying<F, Fut>(backoff: &[Duration], mut attempt: F) -> Result<(), String>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    let mut result = attempt().await;
    for wait in backoff {
        if result.is_ok() {
            break;
        }
        tokio::time::sleep(*wait).await;
        result = attempt().await;
    }
    result
}

async fn update_mpd(target: &MpdTarget, dir: Option<&str>) -> Result<(), String> {
    let target = target.clone();
    let dir = dir.map(str::to_owned);
    tokio::task::spawn_blocking(move || {
        mpd::update(&target.address, target.password.as_deref(), dir.as_deref())
    })
    .await
    .map_err(|error| error.to_string())?
}

async fn scan_subsonic(target: &SubsonicTarget) -> Result<(), String> {
    let target = target.clone();
    tokio::task::spawn_blocking(move || {
        subsonic::start_scan(
            &ScanTransport,
            &target.url,
            &target.username,
            &target.password,
            CLIENT_NAME,
        )
    })
    .await
    .map_err(|error| error.to_string())?
}

/// A blocking reqwest GET with a 10 second timeout, for tagcore's Subsonic call.
struct ScanTransport;

impl Transport for ScanTransport {
    fn get(&self, url: &str, headers: Headers<'_>) -> tagcore::Result<Response> {
        let http = |message: String| tagcore::Error::Http(message);
        let client = reqwest::blocking::Client::builder()
            .timeout(TIMEOUT)
            .build()
            .map_err(|error| http(error.to_string()))?;
        let mut request = client.get(url);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let response = request
            .send()
            .map_err(|error| http(error.without_url().to_string()))?;
        let status = response.status().as_u16();
        let mut body = Vec::new();
        std::io::Read::read_to_end(&mut std::io::Read::take(response, MAX_BODY), &mut body)
            .map_err(|error| http(format!("reading the response body: {error}")))?;
        Ok(Response {
            status,
            content_type: String::new(),
            body,
        })
    }

    fn post_form(&self, _url: &str, _form: &[(&str, &str)]) -> tagcore::Result<Response> {
        Err(tagcore::Error::Http("POST is not used".to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    use super::*;

    /// A fake MPD: greets, then answers each command with the next canned reply. Records the
    /// commands it received.
    async fn fake_mpd(
        greeting: &'static str,
        replies: Vec<&'static str>,
    ) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let received = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&received);
        tokio::spawn(async move {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let (read, mut write) = tokio::io::split(stream);
            let mut reader = BufReader::new(read);
            write.write_all(greeting.as_bytes()).await.unwrap();
            for reply in replies {
                let mut command = String::new();
                if reader.read_line(&mut command).await.unwrap_or(0) == 0 {
                    return;
                }
                log.lock().unwrap().push(command.trim_end().to_owned());
                write.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        (address, received)
    }

    fn mpd(address: &str, password: Option<&str>) -> MpdTarget {
        MpdTarget {
            address: address.to_owned(),
            password: password.map(str::to_owned),
            music_dir: None,
        }
    }

    /// A one-shot HTTP server; returns its base URL and the request line it gets.
    async fn fake_http(
        status: &'static str,
        body: &'static str,
    ) -> (String, tokio::sync::oneshot::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (sender, receiver) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut chunk = [0u8; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let n = stream.read(&mut chunk).await.unwrap();
                if n == 0 {
                    break;
                }
                request.extend_from_slice(chunk.get(..n).unwrap());
            }
            let request = String::from_utf8_lossy(&request).into_owned();
            let line = request.lines().next().unwrap_or_default().to_owned();
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
            let _ = sender.send(line);
        });
        (url, receiver)
    }

    fn subsonic(url: &str) -> SubsonicTarget {
        SubsonicTarget {
            url: format!("{url}/"),
            username: "al ice".to_owned(),
            password: "sesame".to_owned(),
        }
    }

    #[tokio::test]
    async fn notify_reaches_every_server_and_reports_each_failure() {
        let (good_mpd, received) = fake_mpd("OK MPD 0.23.5\n", vec!["updating_db: 1\nOK\n"]).await;
        let (bad_mpd, _) = fake_mpd("OK MPD 0.23.5\n", vec!["ACK [50@0] {update} no\n"]).await;
        let (url, request) = fake_http("200 OK", r#"{"subsonic-response":{"status":"ok"}}"#).await;
        let settings = AutomationSettings {
            mpd: vec![mpd(&good_mpd, None), mpd(&bad_mpd, None)],
            opensubsonic: vec![subsonic(&url)],
            ..AutomationSettings::default()
        };
        let failures = notify_with(
            &settings,
            Path::new("/srv/library"),
            Path::new("/srv/library/A/B"),
            &[],
        )
        .await;
        assert_eq!(
            failures,
            [format!("mpd {bad_mpd}: ACK [50@0] {{update}} no")]
        );
        assert_eq!(*received.lock().unwrap(), [r#"update "A/B""#]);
        let line = request.await.unwrap();
        assert!(
            line.starts_with("GET /rest/startScan?u=al%20ice&t="),
            "{line}"
        );
        assert!(line.contains("&c=orf&f=json"), "{line}");
    }

    #[tokio::test]
    async fn one_server_down_does_not_stop_the_others() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead = listener.local_addr().unwrap().to_string();
        drop(listener);
        let (url, request) = fake_http("200 OK", r#"{"subsonic-response":{"status":"ok"}}"#).await;
        let settings = AutomationSettings {
            mpd: vec![mpd(&dead, None)],
            opensubsonic: vec![subsonic(&url)],
            ..AutomationSettings::default()
        };
        let failures = notify_with(&settings, Path::new("/l"), Path::new("/l/x"), &[]).await;
        assert_eq!(failures.len(), 1);
        assert!(failures[0].starts_with(&format!("mpd {dead}: ")));
        assert!(request.await.is_ok());
    }

    #[tokio::test]
    async fn a_server_that_fails_is_tried_again_after_the_waits() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let tries = Arc::new(Mutex::new(0));
        let counted = Arc::clone(&tries);
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let nth = {
                    let mut tries = counted.lock().unwrap();
                    *tries += 1;
                    *tries
                };
                if nth < 3 {
                    // Hangs up without a greeting.
                    drop(stream);
                    continue;
                }
                let (read, mut write) = tokio::io::split(stream);
                let mut reader = BufReader::new(read);
                write.write_all(b"OK MPD 0.23.5\n").await.unwrap();
                let mut command = String::new();
                reader.read_line(&mut command).await.unwrap();
                write.write_all(b"updating_db: 1\nOK\n").await.unwrap();
            }
        });
        let settings = AutomationSettings {
            mpd: vec![mpd(&address, None)],
            ..AutomationSettings::default()
        };
        let wait = [Duration::from_millis(10), Duration::from_millis(10)];
        let failures = notify_with(&settings, Path::new("/l"), Path::new("/l/x"), &wait).await;
        assert!(failures.is_empty(), "{failures:?}");
        assert_eq!(*tries.lock().unwrap(), 3);

        // One wait less and the third try never comes.
        *tries.lock().unwrap() = 0;
        let failures = notify_with(&settings, Path::new("/l"), Path::new("/l/x"), &wait[..1]).await;
        assert_eq!(failures.len(), 1);
        assert_eq!(*tries.lock().unwrap(), 2);
    }

    #[tokio::test]
    async fn nothing_configured_notifies_nobody() {
        let failures = notify(
            &AutomationSettings::default(),
            Path::new("/l"),
            Path::new("/l/x"),
        )
        .await;
        assert!(failures.is_empty());
    }
}
