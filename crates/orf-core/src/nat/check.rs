// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Asks an outside web service whether our listen port is open, the way Nicotine+ does: a plain
//! HTTP GET whose answer says `<port>/tcp open` or `<port>/tcp closed`.

use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

/// The answer of a port check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortStatus {
    Open,
    Closed,
}

#[derive(Debug, thiserror::Error)]
pub enum PortCheckError {
    #[error("the port check URL must be a plain http:// URL: {0}")]
    BadUrl(String),
    #[error("port check failed: {0}")]
    Io(#[from] io::Error),
    #[error("the port check service answered HTTP {0}")]
    Http(u16),
    #[error("the port check service gave an answer orf does not understand")]
    Unrecognized,
}

/// Asks the service at `url_template` (`{port}` marks where the port goes) about `port`.
/// Blocks for up to `timeout` per step; call it from a blocking task.
pub fn check_port(
    url_template: &str,
    port: u16,
    timeout: Duration,
) -> Result<PortStatus, PortCheckError> {
    let url = url_template.replace("{port}", &port.to_string());
    let (host, port_number, path) = split_url(&url)?;
    let address = (host.as_str(), port_number)
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| PortCheckError::BadUrl(url.clone()))?;
    let mut stream = TcpStream::connect_timeout(&address, timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: orf\r\nAccept: text/*\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes())?;
    let mut answer = Vec::new();
    stream.take(64 * 1024).read_to_end(&mut answer)?;
    parse_answer(&String::from_utf8_lossy(&answer), port)
}

/// `http://host[:port]/path?query` into host, port and path with query.
fn split_url(url: &str) -> Result<(String, u16, String), PortCheckError> {
    let bad = || PortCheckError::BadUrl(url.to_owned());
    let rest = url.strip_prefix("http://").ok_or_else(bad)?;
    let (authority, path) = rest.find(['/', '?']).map_or((rest, "/".to_owned()), |at| {
        let (authority, path) = rest.split_at(at);
        (
            authority,
            if path.starts_with('?') {
                format!("/{path}")
            } else {
                path.to_owned()
            },
        )
    });
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => (host, port.parse().map_err(|_| bad())?),
        None => (authority, 80),
    };
    if host.is_empty() {
        return Err(bad());
    }
    Ok((host.to_owned(), port, path))
}

fn parse_answer(answer: &str, port: u16) -> Result<PortStatus, PortCheckError> {
    let status: u16 = answer
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .ok_or(PortCheckError::Unrecognized)?;
    if status != 200 {
        return Err(PortCheckError::Http(status));
    }
    let body = answer
        .split_once("\r\n\r\n")
        .map_or("", |(_, body)| body)
        .to_ascii_lowercase();
    // The port must start a token: `12234/tcp open` is not an answer about 2234.
    let says = |state: &str| {
        let needle = format!("{port}/tcp {state}");
        body.match_indices(&needle).any(|(at, _)| {
            body.get(..at)
                .and_then(|before| before.chars().next_back())
                .is_none_or(|c| !c.is_ascii_digit())
        })
    };
    if says("open") {
        Ok(PortStatus::Open)
    } else if says("closed") {
        Ok(PortStatus::Closed)
    } else {
        Err(PortCheckError::Unrecognized)
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::sync::mpsc;

    use super::*;

    /// A one-shot HTTP server answering `reply`; hands the request it got to the test.
    fn serve(reply: &'static str) -> (u16, mpsc::Receiver<String>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut chunk = [0_u8; 512];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut chunk).unwrap();
                if n == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..n]);
            }
            let _ = tx.send(String::from_utf8_lossy(&request).into_owned());
            stream.write_all(reply.as_bytes()).unwrap();
        });
        (port, rx)
    }

    #[test]
    fn the_answer_says_whether_the_port_is_open() {
        let (server, request) = serve(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\r\n<p>Port 2234/TCP OPEN</p>2234/tcp open",
        );
        let url = format!("http://127.0.0.1:{server}/porttest.php?port={{port}}");
        assert_eq!(
            check_port(&url, 2234, Duration::from_secs(3)).unwrap(),
            PortStatus::Open
        );
        let request = request.recv().unwrap();
        assert!(
            request.starts_with("GET /porttest.php?port=2234 HTTP/1.1\r\n"),
            "{request}"
        );
        assert!(request.contains("Host: 127.0.0.1\r\n"));

        let (server, _) = serve("HTTP/1.1 200 OK\r\n\r\n2234/tcp closed");
        let url = format!("http://127.0.0.1:{server}/?p={{port}}");
        assert_eq!(
            check_port(&url, 2234, Duration::from_secs(3)).unwrap(),
            PortStatus::Closed
        );
    }

    #[test]
    fn a_port_is_not_matched_as_the_tail_of_another() {
        let answer = "HTTP/1.1 200 OK\r\n\r\n12234/tcp open";
        assert!(matches!(
            parse_answer(answer, 2234),
            Err(PortCheckError::Unrecognized)
        ));
        let answer = "HTTP/1.1 200 OK\r\n\r\nPORT 2234/tcp open";
        assert_eq!(parse_answer(answer, 2234).unwrap(), PortStatus::Open);
    }

    #[test]
    fn odd_answers_are_errors_not_guesses() {
        let (server, _) = serve("HTTP/1.1 200 OK\r\n\r\nwelcome to the site");
        let url = format!("http://127.0.0.1:{server}/{{port}}");
        assert!(matches!(
            check_port(&url, 2234, Duration::from_secs(3)),
            Err(PortCheckError::Unrecognized)
        ));
        let (server, _) = serve("HTTP/1.1 301 Moved\r\nLocation: https://x/\r\n\r\n");
        let url = format!("http://127.0.0.1:{server}/{{port}}");
        assert!(matches!(
            check_port(&url, 2234, Duration::from_secs(3)),
            Err(PortCheckError::Http(301))
        ));
        // The answer for another port does not count.
        let (server, _) = serve("HTTP/1.1 200 OK\r\n\r\n80/tcp open");
        let url = format!("http://127.0.0.1:{server}/{{port}}");
        assert!(matches!(
            check_port(&url, 2234, Duration::from_secs(3)),
            Err(PortCheckError::Unrecognized)
        ));
    }

    #[test]
    fn only_plain_http_urls_are_accepted() {
        for url in [
            "https://example.org/{port}",
            "example.org",
            "http://",
            "http://:80/x",
            "http://h:notaport/",
        ] {
            assert!(
                matches!(
                    check_port(url, 1, Duration::from_millis(50)),
                    Err(PortCheckError::BadUrl(_))
                ),
                "{url}"
            );
        }
        assert_eq!(
            split_url("http://h.example?port=1").unwrap(),
            ("h.example".to_owned(), 80, "/?port=1".to_owned())
        );
        assert_eq!(
            split_url("http://h.example:8080").unwrap(),
            ("h.example".to_owned(), 8080, "/".to_owned())
        );
    }
}
