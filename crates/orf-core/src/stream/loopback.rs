// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! A gateway for the desktop app, which has no daemon: `GET /stream/{id}` with `Range` on the
//! loopback address, for the players the app hands a stream to. `orfd`'s gateway
//! (`orf-server`) is the full one; this answers the same way (`206`, a body that follows the
//! download, `X-Orf-Progressive`) with a thread per connection and no HTTP library.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::time::Duration;

use tokio::runtime::Handle;

use super::http::{Wanted, content_type, parse_range};
use super::{Stream, StreamManager};

/// Bytes read from the cache per write to the socket.
const CHUNK: usize = 256 * 1024;
/// A request head longer than this is not a player's.
const MAX_HEAD: usize = 16 * 1024;

/// A running gateway; it stops serving when the process ends.
#[derive(Debug, Clone, Copy)]
pub struct Gateway {
    port: u16,
}

impl Gateway {
    /// Listens on a free loopback port.
    ///
    /// # Errors
    /// When the socket cannot be bound.
    pub fn start(streams: StreamManager, handle: Handle) -> io::Result<Self> {
        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))?;
        let port = listener.local_addr()?.port();
        std::thread::Builder::new()
            .name("orf-gateway".to_owned())
            .spawn(move || {
                for connection in listener.incoming().flatten() {
                    let (streams, handle) = (streams.clone(), handle.clone());
                    let _ = std::thread::Builder::new()
                        .name("orf-gateway-conn".to_owned())
                        .spawn(move || {
                            let _ = serve(connection, &streams, &handle);
                        });
                }
            })?;
        Ok(Self { port })
    }

    /// Where `stream` is served.
    #[must_use]
    pub fn url(&self, stream: &Stream) -> String {
        format!("http://127.0.0.1:{}/stream/{}", self.port, stream.id())
    }
}

fn status_only(out: &mut impl Write, status: &str) -> io::Result<()> {
    write!(
        out,
        "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
}

fn serve(connection: TcpStream, streams: &StreamManager, handle: &Handle) -> io::Result<()> {
    connection.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut out = connection.try_clone()?;
    let mut reader = BufReader::new(connection.take(MAX_HEAD as u64));
    let mut request = String::new();
    reader.read_line(&mut request)?;
    let mut parts = request.split_whitespace();
    let (method, target) = (
        parts.next().unwrap_or_default(),
        parts.next().unwrap_or_default(),
    );
    let mut range = None;
    let mut head = request.len();
    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line)?;
        head += read;
        if read == 0 || line.trim().is_empty() || head > MAX_HEAD {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.trim().eq_ignore_ascii_case("range")
        {
            range = Some(value.trim().to_owned());
        }
    }
    if method != "GET" && method != "HEAD" {
        return status_only(&mut out, "405 Method Not Allowed");
    }
    let stream = target
        .strip_prefix("/stream/")
        .and_then(|id| streams.get(id));
    let Some(stream) = stream else {
        return status_only(&mut out, "404 Not Found");
    };
    handle.block_on(stream.settle_head());
    let size = stream.size();
    let (status, first, length) = match parse_range(range.as_deref(), size) {
        Wanted::Whole => ("200 OK", 0, size),
        Wanted::Bytes(first, last) => ("206 Partial Content", first, last - first + 1),
        Wanted::Unsatisfiable => {
            return write!(
                out,
                "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{size}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
        }
    };
    let mut headers = format!(
        "HTTP/1.1 {status}\r\nAccept-Ranges: bytes\r\nCache-Control: no-store\r\nContent-Type: {}\r\nContent-Length: {length}\r\nConnection: close\r\n",
        content_type(stream.file_name())
    );
    if status.starts_with("206") {
        headers.push_str(&format!(
            "Content-Range: bytes {first}-{}/{size}\r\n",
            first + length - 1
        ));
    }
    if !stream.needs_whole_file() {
        headers.push_str("X-Orf-Progressive: 1\r\n");
    }
    headers.push_str("\r\n");
    out.write_all(headers.as_bytes())?;
    if method == "HEAD" {
        return Ok(());
    }
    let _reader = stream.reader();
    let (mut at, mut left) = (first, length);
    while left > 0 {
        let want = usize::try_from(left).map_or(CHUNK, |left| left.min(CHUNK));
        let bytes = handle
            .block_on(stream.read_at(at, want))
            .map_err(io::Error::other)?;
        if bytes.is_empty() {
            break;
        }
        out.write_all(&bytes)?;
        at += bytes.len() as u64;
        left -= bytes.len() as u64;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_for_a_stream_nobody_made_is_a_404() {
        let (mut near, far) = {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let near = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            (near, listener.accept().unwrap().0)
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let _entered = runtime.enter();
        let streams = StreamManager::new(crate::Engine::new(crate::Config::default()));
        near.write_all(b"GET /stream/nope HTTP/1.1\r\nHost: x\r\n\r\n")
            .unwrap();
        serve(far, &streams, runtime.handle()).unwrap();
        let mut answer = String::new();
        io::Read::read_to_string(&mut near, &mut answer).unwrap();
        assert!(answer.starts_with("HTTP/1.1 404"));
    }
}
