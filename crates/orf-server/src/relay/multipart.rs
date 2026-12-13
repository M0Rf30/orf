// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! `multipart/form-data` as the relay's two uploads use it: a reader that hands the parts on
//! as they arrive (a file is never held whole), and the pieces to write one.

use std::collections::HashMap;
use std::io;

use axum::body::Bytes;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures_util::{Stream, StreamExt};

/// The longest header block a part may have.
const MAX_HEADERS: usize = 16 * 1024;

/// The `boundary` of a `multipart/form-data` content type.
#[must_use]
pub fn boundary(content_type: &str) -> Option<String> {
    let mut parts = content_type.split(';');
    if !parts
        .next()?
        .trim()
        .eq_ignore_ascii_case("multipart/form-data")
    {
        return None;
    }
    let parameters = parameters(&parts.collect::<Vec<_>>().join(";"));
    parameters
        .get("boundary")
        .filter(|boundary| !boundary.is_empty())
        .cloned()
}

/// The `key=value` pairs of a header's parameters; values may be quoted; a `\` and what follows it stay in the value.
fn parameters(text: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut chars = text.chars().peekable();
    loop {
        let mut key = String::new();
        while let Some(&c) = chars.peek() {
            if c == '=' || c == ';' {
                break;
            }
            key.push(c);
            chars.next();
        }
        let key = key.trim().to_ascii_lowercase();
        let mut value = String::new();
        if chars.peek() == Some(&'=') {
            chars.next();
            while chars.peek() == Some(&' ') {
                chars.next();
            }
            if chars.peek() == Some(&'"') {
                chars.next();
                while let Some(c) = chars.next() {
                    match c {
                        // A pair is no end of the value, and is kept as it is: a path is
                        // full of backslashes, and .NET reads them the same way.
                        '\\' => {
                            value.push(c);
                            value.extend(chars.next());
                        }
                        '"' => break,
                        other => value.push(other),
                    }
                }
            } else {
                while let Some(&c) = chars.peek() {
                    if c == ';' {
                        break;
                    }
                    value.push(c);
                    chars.next();
                }
                value = value.trim().to_owned();
            }
        }
        if !key.is_empty() {
            out.entry(key).or_insert(value);
        }
        if chars.next().is_none() {
            return out;
        }
    }
}

/// Reads RFC 5987's `charset'language'percent-encoded`.
fn extended(value: &str) -> Option<String> {
    let mut parts = value.splitn(3, '\'');
    let charset = parts.next()?;
    parts.next()?;
    let encoded = parts.next()?;
    let mut bytes = Vec::with_capacity(encoded.len());
    let raw = encoded.as_bytes();
    let mut at = 0;
    while let Some(&byte) = raw.get(at) {
        if byte == b'%' {
            let hex = encoded.get(at + 1..at + 3)?;
            bytes.push(u8::from_str_radix(hex, 16).ok()?);
            at += 3;
        } else {
            bytes.push(byte);
            at += 1;
        }
    }
    if charset.eq_ignore_ascii_case("iso-8859-1") {
        Some(bytes.into_iter().map(char::from).collect())
    } else {
        String::from_utf8(bytes).ok()
    }
}

/// Reads RFC 2047's `=?utf-8?B?...?=` (and `?Q?`), which is how .NET writes a name that is not ASCII.
fn encoded_word(value: &str) -> Option<String> {
    let inner = value.strip_prefix("=?")?.strip_suffix("?=")?;
    let mut parts = inner.splitn(3, '?');
    let charset = parts.next()?;
    let encoding = parts.next()?;
    let text = parts.next()?;
    let bytes = match encoding {
        "B" | "b" => STANDARD.decode(text).ok()?,
        "Q" | "q" => {
            let raw = text.as_bytes();
            let mut out = Vec::new();
            let mut at = 0;
            while let Some(&byte) = raw.get(at) {
                match byte {
                    b'_' => out.push(b' '),
                    b'=' => {
                        out.push(u8::from_str_radix(text.get(at + 1..at + 3)?, 16).ok()?);
                        at += 2;
                    }
                    other => out.push(other),
                }
                at += 1;
            }
            out
        }
        _ => return None,
    };
    if charset.eq_ignore_ascii_case("iso-8859-1") {
        Some(bytes.into_iter().map(char::from).collect())
    } else {
        String::from_utf8(bytes).ok()
    }
}

/// What a part's `Content-Disposition` names.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Part {
    pub name: Option<String>,
    pub filename: Option<String>,
}

fn disposition(headers: &str) -> Part {
    let value = headers.split("\r\n").find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case("content-disposition")
            .then(|| value.trim().to_owned())
    });
    let Some(value) = value else {
        return Part::default();
    };
    let parameters = parameters(value.split_once(';').map_or("", |(_, rest)| rest));
    Part {
        name: parameters.get("name").cloned(),
        filename: parameters
            .get("filename*")
            .and_then(|value| extended(value))
            .or_else(|| {
                parameters
                    .get("filename")
                    .map(|name| encoded_word(name).unwrap_or_else(|| name.clone()))
            }),
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

enum State {
    /// Before the first part, or between two: looking for the next boundary.
    Between,
    /// In a part's body.
    Body,
    /// The closing boundary was read, or the stream ended there.
    Done,
}

/// Reads the parts of a body one after the other.
pub struct Reader<S> {
    stream: S,
    /// `\r\n--boundary`: what ends a body.
    delimiter: Vec<u8>,
    buffer: Vec<u8>,
    state: State,
    ended: bool,
}

fn truncated() -> io::Error {
    io::Error::new(
        io::ErrorKind::UnexpectedEof,
        "the multipart body ended early",
    )
}

impl<S: Stream<Item = io::Result<Bytes>> + Unpin> Reader<S> {
    #[must_use]
    pub fn new(stream: S, boundary: &str) -> Self {
        Self {
            stream,
            delimiter: format!("\r\n--{boundary}").into_bytes(),
            // The first boundary has no line break in front of it.
            buffer: b"\r\n".to_vec(),
            state: State::Between,
            ended: false,
        }
    }

    /// Takes more of the stream into the buffer; `false` when there is no more.
    async fn fill(&mut self) -> io::Result<bool> {
        if self.ended {
            return Ok(false);
        }
        match self.stream.next().await {
            Some(chunk) => {
                self.buffer.extend_from_slice(&chunk?);
                Ok(true)
            }
            None => {
                self.ended = true;
                Ok(false)
            }
        }
    }

    /// Moves to the next part and says what it is, or `None` after the last. What is left of
    /// the part before is skipped.
    pub async fn next_part(&mut self) -> io::Result<Option<Part>> {
        while matches!(self.state, State::Body) {
            self.chunk().await?;
        }
        if matches!(self.state, State::Done) {
            return Ok(None);
        }
        // The delimiter, then either `--` (the end) or the line break before the headers.
        let after = loop {
            if let Some(at) = find(&self.buffer, &self.delimiter) {
                let after = at + self.delimiter.len();
                if self.buffer.len() >= after + 2 {
                    break after;
                }
            } else if self.buffer.len() > MAX_HEADERS + self.delimiter.len() {
                // Nothing but a preamble so far: a body without a boundary is not worth
                // holding on to.
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "no multipart boundary where one is due",
                ));
            }
            if !self.fill().await? {
                return Err(truncated());
            }
        };
        let marker = self
            .buffer
            .get(after..after + 2)
            .unwrap_or_default()
            .to_vec();
        if marker == b"--" {
            self.state = State::Done;
            self.buffer.clear();
            return Ok(None);
        }
        // Whatever follows the delimiter on its line is padding; the headers start after it.
        let headers_at = loop {
            if let Some(line) = find(self.buffer.get(after..).unwrap_or_default(), b"\r\n") {
                break after + line + 2;
            }
            if self.buffer.len() > after + MAX_HEADERS || !self.fill().await? {
                return Err(truncated());
            }
        };
        self.buffer.drain(..headers_at);
        let end = loop {
            // A part with no headers has its blank line right away.
            if self.buffer.starts_with(b"\r\n") {
                break 0;
            }
            if let Some(at) = find(&self.buffer, b"\r\n\r\n") {
                break at;
            }
            if self.buffer.len() > MAX_HEADERS {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "a part's headers are too long",
                ));
            }
            if !self.fill().await? {
                return Err(truncated());
            }
        };
        let headers =
            String::from_utf8_lossy(self.buffer.get(..end).unwrap_or_default()).into_owned();
        self.buffer.drain(..(end + if end == 0 { 2 } else { 4 }));
        self.state = State::Body;
        Ok(Some(disposition(&headers)))
    }

    /// The next piece of the current part's body; `None` when it is over.
    pub async fn chunk(&mut self) -> io::Result<Option<Vec<u8>>> {
        if !matches!(self.state, State::Body) {
            return Ok(None);
        }
        loop {
            if let Some(at) = find(&self.buffer, &self.delimiter) {
                self.state = State::Between;
                let body: Vec<u8> = self.buffer.drain(..at).collect();
                return Ok((!body.is_empty()).then_some(body));
            }
            // What could still be the start of the delimiter stays; the rest is the body.
            let safe = self.buffer.len().saturating_sub(self.delimiter.len() - 1);
            if safe > 0 {
                return Ok(Some(self.buffer.drain(..safe).collect()));
            }
            if !self.fill().await? {
                return Err(truncated());
            }
        }
    }

    /// The current part's body as text, up to `limit` bytes.
    pub async fn text(&mut self, limit: usize) -> io::Result<String> {
        let mut body = Vec::new();
        while let Some(chunk) = self.chunk().await? {
            if body.len() + chunk.len() > limit {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "a field is too long",
                ));
            }
            body.extend_from_slice(&chunk);
        }
        String::from_utf8(body).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    }
}

/// A boundary no content is likely to hold.
#[must_use]
pub fn new_boundary() -> String {
    format!("orf-{}", uuid::Uuid::new_v4().simple())
}

/// What goes before a part's body: the boundary line and the part's headers. `filename` is
/// written between quotes as it is (a path's backslashes are no escapes, as .NET has it), and
/// also as RFC 5987's `filename*` when it holds what a quoted name cannot (a quote, or what is
/// not ASCII): that is the one readers prefer.
#[must_use]
pub fn part_head(boundary: &str, name: &str, filename: Option<&str>, binary: bool) -> Vec<u8> {
    let plain = |text: &str| text.replace('"', "'");
    let mut head = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"",
        plain(name)
    );
    if let Some(filename) = filename {
        head.push_str(&format!("; filename=\"{}\"", plain(filename)));
        if filename.contains('"') || !filename.is_ascii() {
            head.push_str("; filename*=UTF-8''");
            for byte in filename.bytes() {
                if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                    head.push(char::from(byte));
                } else {
                    head.push_str(&format!("%{byte:02X}"));
                }
            }
        }
    }
    if binary {
        head.push_str("\r\nContent-Type: application/octet-stream");
    }
    head.push_str("\r\n\r\n");
    head.into_bytes()
}

/// What goes after the last part's body.
#[must_use]
pub fn tail(boundary: &str) -> Vec<u8> {
    format!("\r\n--{boundary}--\r\n").into_bytes()
}

#[cfg(test)]
mod tests {
    use futures_util::stream;

    use super::*;

    fn body(boundary: &str, parts: &[(&str, Option<&str>, &[u8])], cut: usize) -> Vec<Vec<u8>> {
        let mut all = Vec::new();
        for (index, (name, filename, content)) in parts.iter().enumerate() {
            let mut head = part_head(boundary, name, *filename, filename.is_some());
            if index > 0 {
                all.extend_from_slice(b"\r\n");
            }
            all.append(&mut head);
            all.extend_from_slice(content);
        }
        all.extend_from_slice(&tail(boundary));
        all.chunks(cut).map(<[u8]>::to_vec).collect()
    }

    async fn read_all(chunks: Vec<Vec<u8>>, boundary: &str) -> io::Result<Vec<(Part, Vec<u8>)>> {
        let stream = stream::iter(chunks.into_iter().map(|chunk| Ok(Bytes::from(chunk))));
        let mut reader = Reader::new(Box::pin(stream), boundary);
        let mut out = Vec::new();
        while let Some(part) = reader.next_part().await? {
            let mut content = Vec::new();
            while let Some(chunk) = reader.chunk().await? {
                content.extend_from_slice(&chunk);
            }
            out.push((part, content));
        }
        Ok(out)
    }

    #[tokio::test]
    async fn parts_come_out_whole_however_the_body_was_cut_up() {
        // A body that holds the boundary's start, and ends in a line break.
        let binary: Vec<u8> = b"data\r\n--orf-\r\n--orf\r\n-\r\n".to_vec();
        let parts: [(&str, Option<&str>, &[u8]); 2] = [
            ("shares", None, b"[{\"id\":1}]"),
            ("file", Some("Müsic \"live\"\\x.flac"), &binary),
        ];
        for cut in [1, 2, 3, 7, 64, 4096] {
            let read = read_all(body("orf-b", &parts, cut), "orf-b").await.unwrap();
            assert_eq!(read.len(), 2, "cut {cut}");
            assert_eq!(read[0].0.name.as_deref(), Some("shares"));
            assert_eq!(read[0].1, b"[{\"id\":1}]");
            assert_eq!(
                read[1].0.filename.as_deref(),
                Some("Müsic \"live\"\\x.flac")
            );
            assert_eq!(read[1].1, binary, "cut {cut}");
        }
    }

    #[tokio::test]
    async fn an_empty_body_part_and_a_cut_body_are_told_apart() {
        let parts: [(&str, Option<&str>, &[u8]); 1] = [("file", Some("a"), b"")];
        let read = read_all(body("b", &parts, 5), "b").await.unwrap();
        assert_eq!(read[0].1, b"");
        let mut cut = body("b", &parts, 1000).concat();
        cut.truncate(cut.len() - 6);
        let error = read_all(vec![cut], "b").await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn a_name_comes_as_dotnet_writes_it_or_as_a_browser_does() {
        let plain = "Content-Disposition: form-data; name=\"file\"; filename=\"a;b.mp3\"";
        assert_eq!(disposition(plain).filename.as_deref(), Some("a;b.mp3"));
        let star = "Content-Disposition: form-data; name=file; filename=\"?.mp3\"; filename*=utf-8''%C3%A9.mp3";
        assert_eq!(disposition(star).filename.as_deref(), Some("é.mp3"));
        let word =
            "content-disposition: form-data; name=\"file\"; filename=\"=?utf-8?B?w6kubXAz?=\"";
        assert_eq!(disposition(word).filename.as_deref(), Some("é.mp3"));
        assert_eq!(disposition("X-Other: 1"), Part::default());
    }

    #[test]
    fn the_boundary_is_found_quoted_or_not_and_only_for_form_data() {
        assert_eq!(
            boundary("multipart/form-data; boundary=abc").as_deref(),
            Some("abc")
        );
        assert_eq!(
            boundary("multipart/form-data; boundary=\"a b\"").as_deref(),
            Some("a b")
        );
        assert_eq!(boundary("application/json"), None);
        assert_eq!(boundary("multipart/form-data"), None);
    }
}
