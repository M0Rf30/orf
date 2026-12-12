// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Library hooks: MPD/rmpd `update` and OpenSubsonic `startScan` after an import.

use std::fmt::Write as _;
use std::path::{Component, Path};
use std::time::Duration;

use md5::{Digest, Md5};
use orf_core::settings::{AutomationSettings, MpdTarget, SubsonicTarget};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

/// How long a server has to answer.
const TIMEOUT: Duration = Duration::from_secs(10);
/// The Subsonic API version orf speaks (token authentication needs 1.13 or later).
const SUBSONIC_VERSION: &str = "1.16.1";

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
        let dir = mpd_path(&target, library_dir, imported);
        let backoff = backoff.to_vec();
        tasks.push(tokio::spawn(async move {
            retrying(&backoff, || mpd_update(&target, dir.as_deref()))
                .await
                .err()
                .map(|error| format!("mpd {}: {error}", target.address))
        }));
    }
    for target in &settings.opensubsonic {
        let target = target.clone();
        let backoff = backoff.to_vec();
        tasks.push(tokio::spawn(async move {
            retrying(&backoff, || subsonic_scan(&target))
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

/// Sends `update` to an MPD or rmpd server over its text protocol (TCP `host:port`, or a Unix
/// socket path): reads the `OK MPD` greeting, sends `password` when set, then `update "<dir>"`
/// with `dir` quoted and escaped, or a bare `update` for `None`, and expects `updating_db`
/// then `OK`. Times out after 10 seconds.
pub async fn mpd_update(target: &MpdTarget, dir: Option<&str>) -> Result<(), String> {
    let work = async {
        if target.address.starts_with('/') {
            #[cfg(unix)]
            {
                let stream = tokio::net::UnixStream::connect(&target.address)
                    .await
                    .map_err(|error| error.to_string())?;
                converse(stream, target.password.as_deref(), dir).await
            }
            #[cfg(not(unix))]
            {
                Err("Unix sockets are not supported on this system".to_owned())
            }
        } else {
            let stream = tokio::net::TcpStream::connect(&target.address)
                .await
                .map_err(|error| error.to_string())?;
            converse(stream, target.password.as_deref(), dir).await
        }
    };
    tokio::time::timeout(TIMEOUT, work)
        .await
        .map_err(|_| "timed out".to_owned())?
}

/// A quoted MPD argument: `"` and `\` escaped. A line break would end the command, so it is
/// refused.
fn quote(argument: &str) -> Result<String, String> {
    if argument.contains(['\n', '\r']) {
        return Err("a line break cannot be sent to MPD".to_owned());
    }
    let mut quoted = String::with_capacity(argument.len() + 2);
    quoted.push('"');
    for character in argument.chars() {
        if matches!(character, '"' | '\\') {
            quoted.push('\\');
        }
        quoted.push(character);
    }
    quoted.push('"');
    Ok(quoted)
}

/// One line from the server, without its line end.
async fn line<R: AsyncBufReadExt + Unpin>(reader: &mut R) -> Result<String, String> {
    let mut text = String::new();
    let read = reader
        .read_line(&mut text)
        .await
        .map_err(|error| error.to_string())?;
    if read == 0 {
        return Err("the server closed the connection".to_owned());
    }
    Ok(text.trim_end_matches(['\r', '\n']).to_owned())
}

/// Reads a command's answer up to its `OK`; an `ACK` line is the error.
async fn answer<R: AsyncBufReadExt + Unpin>(reader: &mut R) -> Result<(), String> {
    loop {
        let reply = line(reader).await?;
        if reply == "OK" {
            return Ok(());
        }
        if reply.starts_with("ACK") {
            return Err(reply);
        }
    }
}

async fn converse<S>(stream: S, password: Option<&str>, dir: Option<&str>) -> Result<(), String>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (read, mut write) = tokio::io::split(stream);
    let mut reader = BufReader::new(read);
    let greeting = line(&mut reader).await?;
    if !greeting.starts_with("OK MPD") {
        return Err(format!("not an MPD server (it said {greeting:?})"));
    }
    if let Some(password) = password {
        let command = format!("password {}\n", quote(password)?);
        write
            .write_all(command.as_bytes())
            .await
            .map_err(|error| error.to_string())?;
        answer(&mut reader).await?;
    }
    let command = match dir {
        Some(dir) => format!("update {}\n", quote(dir)?),
        None => "update\n".to_owned(),
    };
    write
        .write_all(command.as_bytes())
        .await
        .map_err(|error| error.to_string())?;
    // `updating_db: <job>` comes before the `OK`.
    answer(&mut reader).await
}

/// The path `update` names for `imported`: relative to the target's `music_dir` (or
/// `library_dir`), `/` separated; `None` when `imported` is not under it (the whole database
/// is updated).
#[must_use]
pub fn mpd_path(target: &MpdTarget, library_dir: &Path, imported: &Path) -> Option<String> {
    let base = target.music_dir.as_deref().unwrap_or(library_dir);
    let relative = imported.strip_prefix(base).ok()?;
    let mut parts = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_string_lossy()),
            _ => return None,
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// Calls `GET <url>/rest/startScan` with token authentication (`u`, `t` = md5(password +
/// salt), `s`, `v=1.16.1`, `c=orf`, `f=json`) and checks `subsonic-response.status == "ok"`.
pub async fn subsonic_scan(target: &SubsonicTarget) -> Result<(), String> {
    let mut salt = [0u8; 8];
    getrandom::fill(&mut salt).map_err(|error| format!("no random salt: {error}"))?;
    let salt = hex(&salt);
    let token = hex(&Md5::digest(format!("{}{salt}", target.password)));
    let url = format!(
        "{}/rest/startScan?u={}&t={token}&s={salt}&v={SUBSONIC_VERSION}&c=orf&f=json",
        target.url.trim().trim_end_matches('/'),
        tagcore::http::encode_query(&target.username),
    );
    let client = reqwest::Client::builder()
        .timeout(TIMEOUT)
        .build()
        .map_err(|error| error.to_string())?;
    let response = client
        .get(&url)
        .send()
        .await
        .map_err(|error| error.without_url().to_string())?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("HTTP status {status}"));
    }
    let body: serde_json::Value = response
        .json()
        .await
        .map_err(|error| format!("not a Subsonic answer: {error}"))?;
    let text = |path: &str| body.pointer(path).and_then(serde_json::Value::as_str);
    if text("/subsonic-response/status") == Some("ok") {
        return Ok(());
    }
    Err(text("/subsonic-response/error/message")
        .unwrap_or("the server did not answer ok")
        .to_owned())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use tokio::io::AsyncReadExt;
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

    #[tokio::test]
    async fn mpd_is_told_to_update_a_folder() {
        let (address, received) = fake_mpd("OK MPD 0.23.5\n", vec!["updating_db: 7\nOK\n"]).await;
        mpd_update(&mpd(&address, None), Some("Artist/Album (1997)"))
            .await
            .unwrap();
        assert_eq!(
            *received.lock().unwrap(),
            [r#"update "Artist/Album (1997)""#]
        );
    }

    #[tokio::test]
    async fn the_password_comes_first_and_quotes_are_escaped() {
        let (address, received) =
            fake_mpd("OK MPD 0.23.5\n", vec!["OK\n", "updating_db: 1\nOK\n"]).await;
        mpd_update(&mpd(&address, Some(r#"pa"ss\word"#)), Some(r#"AC"DC\Back"#))
            .await
            .unwrap();
        assert_eq!(
            *received.lock().unwrap(),
            [
                r#"password "pa\"ss\\word""#.to_owned(),
                r#"update "AC\"DC\\Back""#.to_owned()
            ]
        );
    }

    #[tokio::test]
    async fn without_a_folder_the_whole_database_is_updated() {
        let (address, received) = fake_mpd("OK MPD 0.23.5\n", vec!["updating_db: 2\nOK\n"]).await;
        mpd_update(&mpd(&address, None), None).await.unwrap();
        assert_eq!(*received.lock().unwrap(), ["update"]);
    }

    #[tokio::test]
    async fn a_refusal_is_the_error() {
        let (address, _) = fake_mpd(
            "OK MPD 0.23.5\n",
            vec!["ACK [3@0] {password} incorrect password\n"],
        )
        .await;
        let error = mpd_update(&mpd(&address, Some("wrong")), None)
            .await
            .unwrap_err();
        assert_eq!(error, "ACK [3@0] {password} incorrect password");

        let (address, _) = fake_mpd(
            "OK MPD 0.23.5\n",
            vec!["ACK [50@0] {update} Directory not found\n"],
        )
        .await;
        let error = mpd_update(&mpd(&address, None), Some("Nope"))
            .await
            .unwrap_err();
        assert_eq!(error, "ACK [50@0] {update} Directory not found");
    }

    #[tokio::test]
    async fn something_that_is_not_mpd_is_refused() {
        let (address, received) = fake_mpd("SSH-2.0-OpenSSH\n", vec!["OK\n"]).await;
        let error = mpd_update(&mpd(&address, None), None).await.unwrap_err();
        assert!(error.starts_with("not an MPD server"), "{error}");
        assert!(received.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_line_break_in_a_path_is_never_sent() {
        let (address, received) = fake_mpd("OK MPD 0.23.5\n", vec!["OK\n"]).await;
        let error = mpd_update(&mpd(&address, None), Some("a\nclear"))
            .await
            .unwrap_err();
        assert!(error.contains("line break"), "{error}");
        assert!(received.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_closed_port_is_an_error() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        drop(listener);
        assert!(mpd_update(&mpd(&address, None), None).await.is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn mpd_is_reached_over_a_unix_socket() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mpd.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = tokio::io::split(stream);
            let mut reader = BufReader::new(read);
            write.write_all(b"OK MPD 0.23.5\n").await.unwrap();
            let mut command = String::new();
            reader.read_line(&mut command).await.unwrap();
            write.write_all(b"updating_db: 1\nOK\n").await.unwrap();
            command
        });
        mpd_update(&mpd(path.to_str().unwrap(), None), Some("Dir"))
            .await
            .unwrap();
        assert_eq!(server.await.unwrap(), "update \"Dir\"\n");
    }

    #[test]
    fn mpd_names_the_folder_relative_to_its_music_dir() {
        let library = Path::new("/srv/library");
        let imported = Path::new("/srv/library/Artist/Album (1997)");
        let own = MpdTarget {
            music_dir: Some(PathBuf::from("/srv")),
            ..MpdTarget::default()
        };
        assert_eq!(
            mpd_path(&MpdTarget::default(), library, imported).as_deref(),
            Some("Artist/Album (1997)")
        );
        assert_eq!(
            mpd_path(&own, library, imported).as_deref(),
            Some("library/Artist/Album (1997)")
        );
        let outside = MpdTarget {
            music_dir: Some(PathBuf::from("/music")),
            ..MpdTarget::default()
        };
        assert_eq!(mpd_path(&outside, library, imported), None);
        // The library itself is the whole database.
        assert_eq!(mpd_path(&MpdTarget::default(), library, library), None);
        // A sibling that merely shares a name prefix is not inside.
        assert_eq!(
            mpd_path(
                &MpdTarget::default(),
                library,
                Path::new("/srv/library2/Artist")
            ),
            None
        );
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
    async fn subsonic_is_scanned_with_a_salted_token() {
        let (url, request) = fake_http(
            "200 OK",
            r#"{"subsonic-response":{"status":"ok","version":"1.16.1"}}"#,
        )
        .await;
        subsonic_scan(&subsonic(&url)).await.unwrap();
        let line = request.await.unwrap();
        let target = line
            .strip_prefix("GET /rest/startScan?")
            .and_then(|rest| rest.strip_suffix(" HTTP/1.1"))
            .unwrap();
        let params: std::collections::HashMap<_, _> = target
            .split('&')
            .map(|pair| pair.split_once('=').unwrap())
            .collect();
        assert_eq!(params["u"], "al%20ice");
        assert_eq!(params["v"], "1.16.1");
        assert_eq!(params["c"], "orf");
        assert_eq!(params["f"], "json");
        assert_eq!(params["s"].len(), 16);
        assert!(params["s"].chars().all(|c| c.is_ascii_hexdigit()));
        let expected = hex(&Md5::digest(format!("sesame{}", params["s"])));
        assert_eq!(params["t"], expected);
        assert!(!target.contains("sesame"));
    }

    #[tokio::test]
    async fn two_scans_use_different_salts() {
        let mut salts = Vec::new();
        for _ in 0..2 {
            let (url, request) =
                fake_http("200 OK", r#"{"subsonic-response":{"status":"ok"}}"#).await;
            subsonic_scan(&subsonic(&url)).await.unwrap();
            let line = request.await.unwrap();
            salts.push(
                line.split("&s=")
                    .nth(1)
                    .unwrap()
                    .split('&')
                    .next()
                    .unwrap()
                    .to_owned(),
            );
        }
        assert_ne!(salts[0], salts[1]);
    }

    #[tokio::test]
    async fn a_subsonic_failure_carries_the_servers_message() {
        let (url, _) = fake_http(
            "200 OK",
            r#"{"subsonic-response":{"status":"failed","error":{"code":40,"message":"Wrong username or password"}}}"#,
        )
        .await;
        assert_eq!(
            subsonic_scan(&subsonic(&url)).await.unwrap_err(),
            "Wrong username or password"
        );

        let (url, _) = fake_http("503 Service Unavailable", "{}").await;
        assert!(
            subsonic_scan(&subsonic(&url))
                .await
                .unwrap_err()
                .contains("503")
        );

        let (url, _) = fake_http("200 OK", "<html>").await;
        assert!(
            subsonic_scan(&subsonic(&url))
                .await
                .unwrap_err()
                .starts_with("not a Subsonic answer")
        );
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
        assert!(request.await.unwrap().starts_with("GET /rest/startScan?"));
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
