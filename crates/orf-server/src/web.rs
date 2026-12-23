// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The web UI: the `trunk build` output of `crates/orf-web`, embedded compressed with
//! brotli and gzip (`build.rs`) and served at the root of the URL base.
//!
//! A client that takes `br` or `gzip` gets the stored bytes as they are (browsers offer `br` only
//! over HTTPS); any other gets them decompressed.
//! A path that is no file and looks like a page falls back to `index.html`, so the UI can own its
//! own addresses.

use std::io::Cursor;

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "$OUT_DIR/web"]
struct Dist;

/// The content type of a file of the dist.
fn content_type(path: &str) -> &'static str {
    match path.rsplit_once('.').map(|(_, extension)| extension) {
        Some("html") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("wasm") => "application/wasm",
        Some("json" | "map") => "application/json",
        Some("webmanifest") => "application/manifest+json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("ico") => "image/x-icon",
        Some("txt") => "text/plain; charset=utf-8",
        Some("woff2") => "font/woff2",
        Some("ttf") => "font/ttf",
        _ => "application/octet-stream",
    }
}

/// Whether the client's `Accept-Encoding` takes `encoding`.
fn takes(headers: &HeaderMap, encoding: &str) -> bool {
    headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|item| {
            let mut parts = item.split(';');
            let name = parts.next().unwrap_or_default().trim();
            let refused = parts.any(|param| {
                param
                    .trim()
                    .strip_prefix("q=")
                    .and_then(|q| q.trim().parse::<f32>().ok())
                    .is_some_and(|q| q <= 0.0)
            });
            name.eq_ignore_ascii_case(encoding) && !refused
        })
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

fn decompress(packed: &[u8]) -> Option<Vec<u8>> {
    let mut plain = Vec::with_capacity(packed.len().saturating_mul(4));
    brotli_decompressor::BrotliDecompress(&mut Cursor::new(packed), &mut plain).ok()?;
    Some(plain)
}

/// Whether `path` names something that is not a page: the UI's own addresses have no extension.
fn looks_like_file(path: &str) -> bool {
    path.rsplit('/')
        .next()
        .is_some_and(|name| name.contains('.'))
}

/// The router's fallback: the UI's files for `GET` and `HEAD`.
pub async fn serve(request: Request) -> Response {
    let (parts, _) = request.into_parts();
    let head = match parts.method {
        Method::GET => false,
        Method::HEAD => true,
        _ => return StatusCode::METHOD_NOT_ALLOWED.into_response(),
    };
    let path = path_of(&parts.uri);
    // An API path that matched no route is not a page.
    if path.starts_with("api/") {
        return StatusCode::NOT_FOUND.into_response();
    }
    // What is stored, and its `Content-Encoding`; without one the brotli copy is decompressed.
    let (extension, encoding) = if takes(&parts.headers, "br") {
        ("br", Some("br"))
    } else if takes(&parts.headers, "gzip") {
        ("gz", Some("gzip"))
    } else {
        ("br", None)
    };
    let (name, file) = match Dist::get(&format!("{path}.{extension}")) {
        Some(file) if !path.is_empty() => (path.to_owned(), file),
        _ if looks_like_file(path) => return StatusCode::NOT_FOUND.into_response(),
        _ => match Dist::get(&format!("index.html.{extension}")) {
            Some(file) => ("index.html".to_owned(), file),
            None => return StatusCode::NOT_FOUND.into_response(),
        },
    };
    let hash = file.metadata.sha256_hash();
    let etag = format!("\"{}\"", hex(hash.get(..16).unwrap_or(&hash)));
    let mut headers = HeaderMap::new();
    if let Ok(value) = HeaderValue::from_str(&etag) {
        headers.insert(header::ETAG, value);
    }
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    headers.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(content_type(&name)),
    );
    if parts
        .headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|tags| tags.split(',').any(|tag| tag.trim() == etag))
    {
        return (StatusCode::NOT_MODIFIED, headers).into_response();
    }
    let body = if let Some(encoding) = encoding {
        headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static(encoding));
        file.data.into_owned()
    } else {
        match decompress(&file.data) {
            Some(plain) => plain,
            None => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    };
    if let Ok(length) = HeaderValue::from_str(&body.len().to_string()) {
        headers.insert(header::CONTENT_LENGTH, length);
    }
    let body = if head {
        Body::empty()
    } else {
        Body::from(body)
    };
    (StatusCode::OK, headers, body).into_response()
}

/// The request path without its leading slash.
fn path_of(uri: &Uri) -> &str {
    uri.path().trim_start_matches('/')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(value: &str) -> HeaderMap {
        let mut map = HeaderMap::new();
        map.insert(
            header::ACCEPT_ENCODING,
            HeaderValue::from_str(value).unwrap_or(HeaderValue::from_static("")),
        );
        map
    }

    #[test]
    fn an_encoding_is_taken_only_when_asked_for() {
        assert!(takes(&headers("gzip, deflate, br"), "br"));
        assert!(takes(&headers("br;q=0.8, gzip"), "br"));
        assert!(!takes(&headers("gzip, deflate"), "br"));
        assert!(!takes(&headers("br;q=0, gzip"), "br"));
        assert!(!takes(&HeaderMap::new(), "br"));
        assert!(takes(&headers("gzip, deflate"), "gzip"));
        assert!(!takes(&headers("br, gzip;q=0"), "gzip"));
    }

    #[test]
    fn pages_fall_back_and_files_do_not() {
        assert!(!looks_like_file(""));
        assert!(!looks_like_file("downloads"));
        assert!(!looks_like_file("a.b/downloads"));
        assert!(looks_like_file("orf-web_bg.wasm"));
        assert!(looks_like_file("assets/app.js"));
    }
}
