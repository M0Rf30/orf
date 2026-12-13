// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! `/rest`: Soulseek as an OpenSubsonic server, so any Subsonic client can search and play.
//!
//! | Call | Served by |
//! |---|---|
//! | `search3` | a Soulseek search with a wait budget of about 4 s, then cached results |
//! | `getMusicDirectory`, `getAlbum`, `getSong` | folders on the peer, shown as albums |
//! | `stream`, `download` | the [`crate::stream`] gateway |
//! | `getCoverArt` | the folder's image, fetched from the peer |
//! | `ping`, `getLicense`, `getOpenSubsonicExtensions`, `getMusicFolders` | static answers |
//!
//! Ids are `base64url(user|path|size)`: the peer, the peer-side path (a folder when the size is
//! zero and the path has no extension of a file) and the size the peer reported. Replies are
//! JSON with `f=json` and XML otherwise.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::{Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use orf_api::v1::Role;
use orf_api::{SearchHit, SharedFile, SharedListing};
use serde_json::{Map, Value, json};

use crate::auth;
use crate::daemon::Daemon;
use crate::error::ApiError;
use crate::stream::serve_stream;
use orf_core::stream::http::content_type;

const API_VERSION: &str = "1.16.1";
/// How long `search3` waits for responses before it answers with what it has.
const SEARCH_BUDGET: Duration = Duration::from_secs(4);
const BROWSE_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a search or a browse is remembered.
const FRESH: Duration = Duration::from_secs(300);
const MAX_HITS: usize = 50_000;
/// Remembered searches and share lists, at most.
const MAX_SEARCHES: usize = 32;
/// Hits held by all remembered searches together.
const MAX_CACHED_HITS: usize = 100_000;
const MAX_LISTINGS: usize = 16;
const AUDIO: [&str; 15] = [
    "flac", "mp3", "ogg", "oga", "opus", "m4a", "m4b", "mp4", "aac", "wav", "aif", "aiff", "wma",
    "wv", "ape",
];
const IMAGES: [&str; 4] = ["jpg", "jpeg", "png", "webp"];
const COVER_NAMES: [&str; 5] = ["cover", "folder", "front", "album", "art"];

/// What the facade remembers between calls.
#[derive(Default)]
pub struct Cache {
    hits: Mutex<HashMap<String, SearchHit>>,
    searches: Mutex<HashMap<String, (Instant, Vec<SearchHit>)>>,
    listings: Mutex<HashMap<String, (Instant, Arc<SharedListing>)>>,
    /// One gate per query being searched, so the same query is not searched twice at once.
    running: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

/// Inserts into a map of timestamped entries, dropping the stale ones and, when it is still
/// full, the oldest.
fn insert_bounded<V>(map: &mut HashMap<String, (Instant, V)>, limit: usize, key: String, value: V) {
    map.retain(|_, (at, _)| at.elapsed() < FRESH);
    while map.len() >= limit {
        let Some(oldest) = map
            .iter()
            .min_by_key(|(_, (at, _))| *at)
            .map(|(key, _)| key.clone())
        else {
            break;
        };
        map.remove(&oldest);
    }
    map.insert(key, (Instant::now(), value));
}

fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `base64url(user|path|size)`.
#[must_use]
pub fn encode_id(user: &str, path: &str, size: u64) -> String {
    URL_SAFE_NO_PAD.encode(format!("{user}|{path}|{size}"))
}

/// The user, the path and the size an id names.
#[must_use]
pub fn decode_id(id: &str) -> Option<(String, String, u64)> {
    let text = String::from_utf8(URL_SAFE_NO_PAD.decode(id).ok()?).ok()?;
    let (user, rest) = text.split_once('|')?;
    let (path, size) = rest.rsplit_once('|')?;
    Some((user.to_owned(), path.to_owned(), size.parse().ok()?))
}

fn extension(path: &str) -> String {
    name_of(path)
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default()
}

fn name_of(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

fn dir_of(path: &str) -> &str {
    path.rsplit_once(['\\', '/']).map_or("", |(dir, _)| dir)
}

fn is_audio(path: &str) -> bool {
    AUDIO.contains(&extension(path).as_str())
}

/// A request's parameters, from the query and a form body.
struct Params(Vec<(String, String)>);

impl Params {
    fn parse(text: &str) -> Vec<(String, String)> {
        text.split('&')
            .filter(|pair| !pair.is_empty())
            .map(|pair| {
                let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
                (auth::percent_decode(key), auth::percent_decode(value))
            })
            .collect()
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find_map(|(key, value)| (key == name).then_some(value.as_str()))
    }

    fn number(&self, name: &str, default: usize) -> usize {
        self.get(name)
            .and_then(|value| value.parse().ok())
            .unwrap_or(default)
    }

    fn xml(&self) -> bool {
        !matches!(self.get("f"), Some("json" | "jsonp"))
    }
}

/// The error a Subsonic client understands.
struct Failure {
    code: u32,
    message: String,
}

impl Failure {
    fn new(code: u32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    fn missing(name: &str) -> Self {
        Self::new(10, format!("required parameter '{name}' is missing"))
    }

    fn not_found(what: impl Into<String>) -> Self {
        Self::new(70, what)
    }
}

impl From<ApiError> for Failure {
    fn from(error: ApiError) -> Self {
        let code = match error.status {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS => 40,
            StatusCode::NOT_FOUND => 70,
            _ => 0,
        };
        Self::new(code, error.message)
    }
}

impl From<orf_core::Error> for Failure {
    fn from(error: orf_core::Error) -> Self {
        ApiError::from(error).into()
    }
}

/// The parts of the request a media answer needs.
struct Meta {
    method: Method,
    headers: axum::http::HeaderMap,
}

type Reply = Result<Answer, Failure>;

enum Answer {
    /// The payload of a `subsonic-response`.
    Data(Map<String, Value>),
    /// A response of its own: media.
    Raw(Response),
}

fn data(key: &str, value: Value) -> Reply {
    let mut map = Map::new();
    map.insert(key.to_owned(), value);
    Ok(Answer::Data(map))
}

// ---- XML -------------------------------------------------------------------------------------

fn escape(text: &str, out: &mut String) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if c.is_control() && !matches!(c, '\n' | '\t') => {}
            c => out.push(c),
        }
    }
}

fn scalar(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(flag) => Some(flag.to_string()),
        _ => None,
    }
}

/// An element for `object`: scalar fields become attributes, objects and arrays child elements
/// (an array repeats its element), the way Subsonic writes XML.
fn element(name: &str, object: &Map<String, Value>, out: &mut String) {
    out.push('<');
    out.push_str(name);
    for (key, value) in object {
        if let Some(text) = scalar(value) {
            out.push(' ');
            out.push_str(key);
            out.push_str("=\"");
            escape(&text, out);
            out.push('"');
        }
    }
    let children: Vec<_> = object
        .iter()
        .filter(|(_, value)| matches!(value, Value::Object(_) | Value::Array(_)))
        .collect();
    if children.is_empty() {
        out.push_str("/>");
        return;
    }
    out.push('>');
    for (key, value) in children {
        match value {
            Value::Object(child) => element(key, child, out),
            Value::Array(items) => {
                for item in items {
                    match item {
                        Value::Object(child) => element(key, child, out),
                        other => {
                            if let Some(text) = scalar(other) {
                                out.push('<');
                                out.push_str(key);
                                out.push('>');
                                escape(&text, out);
                                out.push_str("</");
                                out.push_str(key);
                                out.push('>');
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    out.push_str("</");
    out.push_str(name);
    out.push('>');
}

fn envelope(payload: Map<String, Value>, failure: Option<&Failure>) -> Map<String, Value> {
    let mut body = Map::new();
    body.insert(
        "status".to_owned(),
        json!(if failure.is_some() { "failed" } else { "ok" }),
    );
    body.insert("version".to_owned(), json!(API_VERSION));
    body.insert("type".to_owned(), json!("orf"));
    body.insert("serverVersion".to_owned(), json!(crate::VERSION));
    body.insert("openSubsonic".to_owned(), json!(true));
    if let Some(failure) = failure {
        body.insert(
            "error".to_owned(),
            json!({"code": failure.code, "message": failure.message}),
        );
    }
    body.extend(payload);
    body
}

/// A JavaScript function path such as `app.on_reply`: nothing that could carry code.
fn is_callback(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '$'))
}

fn render(params: &Params, body: Map<String, Value>) -> Response {
    if params.xml() {
        let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
        let mut root = body;
        root.insert("xmlns".to_owned(), json!("http://subsonic.org/restapi"));
        element("subsonic-response", &root, &mut out);
        ([(header::CONTENT_TYPE, "text/xml; charset=utf-8")], out).into_response()
    } else {
        let text = json!({ "subsonic-response": body }).to_string();
        match params.get("callback") {
            Some(callback) if params.get("f") == Some("jsonp") && is_callback(callback) => (
                [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                format!("{callback}({text});"),
            )
                .into_response(),
            _ => ([(header::CONTENT_TYPE, "application/json")], text).into_response(),
        }
    }
}

// ---- Items -----------------------------------------------------------------------------------

fn folder_id(user: &str, dir: &str) -> String {
    encode_id(user, dir, 0)
}

/// The folder above `dir`, or the user's root.
fn parent_id(user: &str, dir: &str) -> String {
    folder_id(user, dir_of(dir))
}

/// `01 - Title.flac` as a track number and a title.
fn title_of(path: &str) -> (Option<i32>, String) {
    let name = name_of(path);
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    let digits = stem.chars().take_while(char::is_ascii_digit).count();
    if (1..=3).contains(&digits)
        && let Some((number, rest)) = stem.split_at_checked(digits)
    {
        let title = rest.trim_start_matches([' ', '.', '-', '_']).trim();
        if !title.is_empty() && title.len() < rest.len() {
            return (number.parse().ok(), title.to_owned());
        }
    }
    (None, stem.to_owned())
}

fn song(user: &str, file: &SharedFile) -> Value {
    let dir = dir_of(&file.path);
    let (track, title) = title_of(&file.path);
    let suffix = extension(&file.path);
    let mut child = json!({
        "id": encode_id(user, &file.path, file.size),
        "parent": folder_id(user, dir),
        "isDir": false,
        "title": title,
        "album": name_of(dir),
        "artist": user,
        "size": file.size,
        "contentType": content_type(&file.path),
        "suffix": suffix,
        "path": file.path.replace('\\', "/"),
        "type": "music",
        "isVideo": false,
        "displayArtist": user,
    });
    let fields = child.as_object_mut();
    if let Some(fields) = fields {
        let mut put = |key: &str, value: Option<i64>| {
            if let Some(value) = value {
                fields.insert(key.to_owned(), json!(value));
            }
        };
        put("track", track.map(i64::from));
        put("duration", file.duration.map(i64::from));
        put("bitRate", file.bitrate.map(i64::from));
        put("bitDepth", file.bit_depth.map(i64::from));
        put("samplingRate", file.sample_rate.map(i64::from));
    }
    child
}

fn directory_child(user: &str, dir: &str, cover: bool) -> Value {
    let mut child = json!({
        "id": folder_id(user, dir),
        "parent": parent_id(user, dir),
        "isDir": true,
        "title": name_of(dir),
        "artist": user,
    });
    if cover && let Some(fields) = child.as_object_mut() {
        fields.insert("coverArt".to_owned(), json!(folder_id(user, dir)));
    }
    child
}

fn album(user: &str, dir: &str, files: &[&SharedFile]) -> Value {
    let duration: i64 = files
        .iter()
        .filter_map(|file| file.duration.map(i64::from))
        .sum();
    json!({
        "id": folder_id(user, dir),
        "name": name_of(dir),
        "artist": user,
        "artistId": folder_id(user, ""),
        "songCount": files.len(),
        "duration": duration,
        "created": "1970-01-01T00:00:00Z",
    })
}

fn hit_file(hit: &SearchHit) -> SharedFile {
    SharedFile {
        path: hit.path.clone(),
        size: hit.size,
        bitrate: hit.bitrate,
        duration: hit.duration,
        sample_rate: hit.sample_rate,
        bit_depth: hit.bit_depth,
    }
}

/// What a folder holds, as a peer lists it.
struct Folder<'a> {
    folders: BTreeSet<String>,
    files: Vec<&'a SharedFile>,
}

fn folder_contents<'a>(files: &'a [SharedFile], dir: &str) -> Folder<'a> {
    let mut folders = BTreeSet::new();
    let mut here = Vec::new();
    for file in files {
        let rest = if dir.is_empty() {
            Some(file.path.as_str())
        } else {
            file.path
                .strip_prefix(dir)
                .and_then(|rest| rest.strip_prefix('\\'))
        };
        let Some(rest) = rest else { continue };
        match rest.split_once('\\') {
            None => here.push(file),
            Some((first, _)) => {
                folders.insert(if dir.is_empty() {
                    first.to_owned()
                } else {
                    format!("{dir}\\{first}")
                });
            }
        }
    }
    here.sort_by_key(|file| file.path.to_lowercase());
    Folder {
        folders,
        files: here,
    }
}

fn cover_in<'a>(files: &[&'a SharedFile]) -> Option<&'a SharedFile> {
    let images: Vec<&&SharedFile> = files
        .iter()
        .filter(|file| IMAGES.contains(&extension(&file.path).as_str()))
        .collect();
    images
        .iter()
        .find(|file| {
            let name = name_of(&file.path).to_lowercase();
            COVER_NAMES.iter().any(|cover| name.starts_with(cover))
        })
        .or_else(|| images.first())
        .map(|file| **file)
}

// ---- Calls -----------------------------------------------------------------------------------

impl Daemon {
    /// A peer's share list, from the cache when it is recent.
    async fn listing(&self, user: &str) -> Result<Arc<SharedListing>, Failure> {
        if let Some((at, listing)) = locked(&self.subsonic.listings).get(user)
            && at.elapsed() < FRESH
        {
            return Ok(listing.clone());
        }
        let listing = Arc::new(self.engine.browse(user, BROWSE_TIMEOUT).await?);
        insert_bounded(
            &mut locked(&self.subsonic.listings),
            MAX_LISTINGS,
            user.to_owned(),
            listing.clone(),
        );
        Ok(listing)
    }

    fn remember(&self, hits: &[SearchHit]) {
        let mut cache = locked(&self.subsonic.hits);
        if cache.len() + hits.len() > MAX_HITS {
            cache.clear();
        }
        for hit in hits {
            cache.insert(encode_id(&hit.user, &hit.path, hit.size), hit.clone());
        }
    }

    fn cached_search(&self, key: &str) -> Option<Vec<SearchHit>> {
        locked(&self.subsonic.searches)
            .get(key)
            .filter(|(at, _)| at.elapsed() < FRESH)
            .map(|(_, hits)| hits.clone())
    }

    async fn search_hits(&self, query: &str) -> Result<Vec<SearchHit>, Failure> {
        let key = query.to_lowercase();
        if let Some(hits) = self.cached_search(&key) {
            return Ok(hits);
        }
        let gate = locked(&self.subsonic.running)
            .entry(key.clone())
            .or_default()
            .clone();
        let result = {
            let _turn = gate.lock().await;
            match self.cached_search(&key) {
                Some(hits) => Ok(hits),
                None => self.search_remote(query, &key).await,
            }
        };
        let mut running = locked(&self.subsonic.running);
        // Only this call and the map hold the gate when nobody else waits on it.
        if Arc::strong_count(&gate) <= 2 {
            running.remove(&key);
        }
        result
    }

    async fn search_remote(&self, query: &str, key: &str) -> Result<Vec<SearchHit>, Failure> {
        let mut stream = self.engine.search(query, SEARCH_BUDGET)?;
        let mut hits: Vec<SearchHit> = Vec::new();
        while let Some(response) = stream.next().await {
            let Ok(response) = response else { break };
            hits.extend(response.hits().filter(|hit| is_audio(&hit.path)));
            if hits.len() >= MAX_HITS {
                hits.truncate(MAX_HITS);
                break;
            }
        }
        // Peers with a free slot play soonest.
        hits.sort_by_key(|hit| std::cmp::Reverse(hit.free_slot));
        self.remember(&hits);
        // An empty answer may only mean the peers were slow: ask again next time.
        if !hits.is_empty() {
            let mut searches = locked(&self.subsonic.searches);
            insert_bounded(&mut searches, MAX_SEARCHES, key.to_owned(), hits.clone());
            let mut total: usize = searches.values().map(|(_, hits)| hits.len()).sum();
            while total > MAX_CACHED_HITS {
                let Some(oldest) = searches
                    .iter()
                    .min_by_key(|(_, (at, _))| *at)
                    .map(|(key, _)| key.clone())
                else {
                    break;
                };
                if let Some((_, gone)) = searches.remove(&oldest) {
                    total -= gone.len();
                }
            }
        }
        Ok(hits)
    }
}

async fn search3(daemon: &Daemon, params: &Params) -> Reply {
    let query = params
        .get("query")
        .unwrap_or_default()
        .trim_matches('"')
        .trim();
    let mut result = Map::new();
    if query.is_empty() || query == "*" {
        return data("searchResult3", Value::Object(result));
    }
    let hits = daemon.search_hits(query).await?;
    let (artists, albums, songs) = (
        params.number("artistCount", 20),
        params.number("albumCount", 20),
        params.number("songCount", 20),
    );
    let (artist_from, album_from, song_from) = (
        params.number("artistOffset", 0),
        params.number("albumOffset", 0),
        params.number("songOffset", 0),
    );

    // Both lists keep the order the hits first appear in.
    let mut by_user: Vec<&str> = Vec::new();
    let mut user_seen: HashSet<&str> = HashSet::new();
    let mut albums_of: HashMap<&str, usize> = HashMap::new();
    let mut by_dir: Vec<((&str, &str), Vec<SharedFile>)> = Vec::new();
    let mut dir_at: HashMap<(&str, &str), usize> = HashMap::new();
    for hit in &hits {
        if user_seen.insert(hit.user.as_str()) {
            by_user.push(hit.user.as_str());
        }
        let key = (hit.user.as_str(), dir_of(&hit.path));
        match dir_at.get(&key).and_then(|&at| by_dir.get_mut(at)) {
            Some((_, files)) => files.push(hit_file(hit)),
            None => {
                dir_at.insert(key, by_dir.len());
                *albums_of.entry(key.0).or_default() += 1;
                by_dir.push((key, vec![hit_file(hit)]));
            }
        }
    }
    let artist_list: Vec<Value> = by_user
        .iter()
        .skip(artist_from)
        .take(artists)
        .map(|user| {
            json!({
                "id": folder_id(user, ""),
                "name": user,
                "albumCount": albums_of.get(user).copied().unwrap_or(0),
            })
        })
        .collect();
    let album_list: Vec<Value> = by_dir
        .iter()
        .skip(album_from)
        .take(albums)
        .map(|((user, dir), files)| album(user, dir, &files.iter().collect::<Vec<_>>()))
        .collect();
    let song_list: Vec<Value> = hits
        .iter()
        .skip(song_from)
        .take(songs)
        .map(|hit| song(&hit.user, &hit_file(hit)))
        .collect();
    result.insert("artist".to_owned(), Value::Array(artist_list));
    result.insert("album".to_owned(), Value::Array(album_list));
    result.insert("song".to_owned(), Value::Array(song_list));
    data("searchResult3", Value::Object(result))
}

/// The files of a folder: its peer's listing, or what a search found there when the peer does
/// not answer a browse.
async fn files_of(
    daemon: &Daemon,
    user: &str,
    dir: &str,
) -> Result<(Option<Arc<SharedListing>>, Vec<SharedFile>), Failure> {
    match daemon.listing(user).await {
        Ok(listing) => Ok((Some(listing), Vec::new())),
        Err(error) => {
            let seen: Vec<SharedFile> = locked(&daemon.subsonic.hits)
                .values()
                .filter(|hit| hit.user == user && dir_of(&hit.path) == dir)
                .map(hit_file)
                .collect();
            if seen.is_empty() {
                Err(error)
            } else {
                Ok((None, seen))
            }
        }
    }
}

async fn directory(daemon: &Daemon, params: &Params, as_album: bool) -> Reply {
    let id = params.get("id").ok_or_else(|| Failure::missing("id"))?;
    let (user, dir, _) = decode_id(id).ok_or_else(|| Failure::not_found("no such folder"))?;
    let (listing, fallback) = files_of(daemon, &user, &dir).await?;
    let (folders, files): (BTreeSet<String>, Vec<&SharedFile>) = match &listing {
        Some(listing) if !listing.files.is_empty() => {
            let folder = folder_contents(&listing.files, &dir);
            (folder.folders, folder.files)
        }
        _ => (BTreeSet::new(), fallback.iter().collect()),
    };
    if folders.is_empty() && files.is_empty() {
        return Err(Failure::not_found("the folder is empty or not shared"));
    }
    let cover = cover_in(&files).is_some();
    let songs: Vec<Value> = files
        .iter()
        .filter(|file| is_audio(&file.path))
        .map(|file| song(&user, file))
        .collect();
    let name = if dir.is_empty() {
        user.as_str()
    } else {
        name_of(&dir)
    };
    if as_album {
        let audio: Vec<&SharedFile> = files
            .iter()
            .copied()
            .filter(|file| is_audio(&file.path))
            .collect();
        let mut value = album(&user, &dir, &audio);
        if let Some(fields) = value.as_object_mut() {
            fields.insert("name".to_owned(), json!(name));
            fields.insert("song".to_owned(), Value::Array(songs));
            if cover {
                fields.insert("coverArt".to_owned(), json!(id));
            }
        }
        return data("album", value);
    }
    let mut children: Vec<Value> = folders
        .iter()
        .map(|sub| directory_child(&user, sub, false))
        .collect();
    children.extend(songs);
    let mut value = json!({
        "id": id,
        "name": name,
        "child": children,
    });
    if !dir.is_empty()
        && let Some(fields) = value.as_object_mut()
    {
        fields.insert("parent".to_owned(), json!(parent_id(&user, &dir)));
    }
    if cover && let Some(fields) = value.as_object_mut() {
        fields.insert("coverArt".to_owned(), json!(id));
    }
    data("directory", value)
}

fn get_song(daemon: &Daemon, params: &Params) -> Reply {
    let id = params.get("id").ok_or_else(|| Failure::missing("id"))?;
    let (user, path, size) = decode_id(id).ok_or_else(|| Failure::not_found("no such song"))?;
    let file = locked(&daemon.subsonic.hits)
        .get(id)
        .map(hit_file)
        .unwrap_or(SharedFile {
            path,
            size,
            bitrate: None,
            duration: None,
            sample_rate: None,
            bit_depth: None,
        });
    data("song", song(&user, &file))
}

/// The file after `path` in its folder, when the peer's listing is known.
fn following(daemon: &Daemon, user: &str, path: &str) -> Vec<orf_api::v1::StreamNext> {
    let listings = locked(&daemon.subsonic.listings);
    let Some((_, listing)) = listings.get(user) else {
        return Vec::new();
    };
    let folder = folder_contents(&listing.files, dir_of(path));
    let tracks: Vec<&&SharedFile> = folder
        .files
        .iter()
        .filter(|file| is_audio(&file.path))
        .collect();
    tracks
        .iter()
        .position(|file| file.path == path)
        .and_then(|at| tracks.get(at + 1))
        .map(|next| {
            vec![orf_api::v1::StreamNext {
                path: next.path.clone(),
                size: Some(next.size),
            }]
        })
        .unwrap_or_default()
}

async fn media(daemon: &Arc<Daemon>, params: &Params, meta: &Meta, attachment: bool) -> Reply {
    let id = params.get("id").ok_or_else(|| Failure::missing("id"))?;
    let (user, path, size) = decode_id(id).ok_or_else(|| Failure::not_found("no such file"))?;
    if path.is_empty() {
        return Err(Failure::not_found("that is a folder"));
    }
    let free = locked(&daemon.subsonic.hits)
        .get(id)
        .is_some_and(|hit| hit.free_slot);
    let next = following(daemon, &user, &path);
    let stream = daemon
        .open_stream(&user, &path, Some(size), free, &next)
        .await?;
    Ok(Answer::Raw(
        serve_stream(&stream, &meta.method, &meta.headers, attachment).await,
    ))
}

async fn cover_art(daemon: &Arc<Daemon>, params: &Params, meta: &Meta) -> Reply {
    let id = params.get("id").ok_or_else(|| Failure::missing("id"))?;
    let (user, path, size) = decode_id(id).ok_or_else(|| Failure::not_found("no such cover"))?;
    // Folder ids carry size 0; a file id always has its size.
    let dir = if size == 0 {
        path.as_str()
    } else {
        dir_of(&path)
    };
    let listing = daemon.listing(&user).await?;
    let folder = folder_contents(&listing.files, dir);
    let image =
        cover_in(&folder.files).ok_or_else(|| Failure::not_found("the folder has no image"))?;
    let stream = daemon
        .open_stream(&user, &image.path, Some(image.size), false, &[])
        .await?;
    Ok(Answer::Raw(
        serve_stream(&stream, &meta.method, &meta.headers, false).await,
    ))
}

/// Calls that search the network or open streams need a role that may write.
fn needs_write(name: &str) -> bool {
    matches!(name, "search3" | "stream" | "download" | "getCoverArt")
}

async fn dispatch(daemon: &Arc<Daemon>, name: &str, params: &Params, meta: &Meta) -> Reply {
    match name {
        "ping" => Ok(Answer::Data(Map::new())),
        "getLicense" => data(
            "license",
            json!({"valid": true, "email": "", "licenseExpires": "2099-12-31T23:59:59Z"}),
        ),
        "getOpenSubsonicExtensions" => data(
            "openSubsonicExtensions",
            json!([
                {"name": "apiKeyAuthentication", "versions": [1]},
                {"name": "formPost", "versions": [1]},
            ]),
        ),
        "getMusicFolders" => data(
            "musicFolders",
            json!({"musicFolder": [{"id": 1, "name": "Soulseek"}]}),
        ),
        "search3" => search3(daemon, params).await,
        "getMusicDirectory" => directory(daemon, params, false).await,
        "getAlbum" => directory(daemon, params, true).await,
        "getSong" => get_song(daemon, params),
        "stream" => media(daemon, params, meta, false).await,
        "download" => media(daemon, params, meta, true).await,
        "getCoverArt" => cover_art(daemon, params, meta).await,
        other => Err(Failure::new(0, format!("{other} is not implemented"))),
    }
}

async fn handle(
    State(daemon): State<Arc<Daemon>>,
    Path(name): Path<String>,
    mut request: Request,
) -> Response {
    daemon
        .http_requests
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut params = Params(Params::parse(request.uri().query().unwrap_or_default()));
    if *request.method() == Method::POST {
        let body = std::mem::replace(request.body_mut(), Body::empty());
        if let Ok(bytes) = axum::body::to_bytes(body, 64 * 1024).await {
            params
                .0
                .extend(Params::parse(&String::from_utf8_lossy(&bytes)));
        }
    }
    let ip = auth::client_ip(request.extensions());
    let identity = match auth::authenticate_subsonic(&daemon, ip, &params.0) {
        Ok(identity) => identity,
        Err(error) => {
            return render(&params, envelope(Map::new(), Some(&Failure::from(error))));
        }
    };
    let name = name.strip_suffix(".view").unwrap_or(&name);
    if needs_write(name) && identity.require(Role::ReadWrite).is_err() {
        let failure = Failure::new(50, "this user is not authorized for that call");
        return render(&params, envelope(Map::new(), Some(&failure)));
    }
    let meta = Meta {
        method: request.method().clone(),
        headers: request.headers().clone(),
    };
    match dispatch(&daemon, name, &params, &meta).await {
        Ok(Answer::Data(payload)) => render(&params, envelope(payload, None)),
        Ok(Answer::Raw(response)) => response,
        Err(failure) => render(&params, envelope(Map::new(), Some(&failure))),
    }
}

/// The router of `/rest`.
pub fn router(daemon: &Arc<Daemon>) -> Router {
    Router::new()
        .route("/{name}", any(handle))
        .with_state(daemon.clone())
        .fallback(|| async { StatusCode::NOT_FOUND })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_id_round_trips_the_user_the_path_and_the_size() {
        let id = encode_id("bob", "music\\A | B\\01 - x.flac", 1234);
        assert_eq!(
            decode_id(&id),
            Some(("bob".into(), "music\\A | B\\01 - x.flac".into(), 1234))
        );
        assert_eq!(decode_id("not base64 !"), None);
        assert_eq!(decode_id(&URL_SAFE_NO_PAD.encode("nobars")), None);
    }

    #[test]
    fn a_folder_lists_its_files_and_its_subfolders() {
        let file = |path: &str| SharedFile {
            path: path.into(),
            size: 1,
            bitrate: None,
            duration: None,
            sample_rate: None,
            bit_depth: None,
        };
        let files = [
            file("m\\A\\2.flac"),
            file("m\\A\\1.flac"),
            file("m\\A\\cd2\\1.flac"),
            file("m\\B\\1.flac"),
        ];
        let top = folder_contents(&files, "");
        assert_eq!(top.folders.iter().collect::<Vec<_>>(), ["m"]);
        let a = folder_contents(&files, "m\\A");
        assert_eq!(
            a.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
            ["m\\A\\1.flac", "m\\A\\2.flac"]
        );
        assert_eq!(a.folders.iter().collect::<Vec<_>>(), ["m\\A\\cd2"]);
        assert!(folder_contents(&files, "m\\A\\cd").files.is_empty());
    }

    #[test]
    fn a_leading_track_number_is_not_part_of_the_title() {
        assert_eq!(title_of("a\\01 - Song.flac"), (Some(1), "Song".into()));
        assert_eq!(title_of("a\\1999.flac"), (None, "1999".into()));
        assert_eq!(title_of("a\\Song.mp3"), (None, "Song".into()));
    }

    #[test]
    fn xml_writes_scalars_as_attributes_and_arrays_as_repeated_elements() {
        let body = envelope(
            json!({"directory": {"id": "x", "child": [{"id": "1", "t": "a&b"}, {"id": "2"}]}})
                .as_object()
                .cloned()
                .unwrap_or_default(),
            None,
        );
        let mut out = String::new();
        element("subsonic-response", &body, &mut out);
        assert!(out.contains(r#"status="ok""#));
        assert!(out.contains(
            r#"<directory id="x"><child id="1" t="a&amp;b"/><child id="2"/></directory>"#
        ));
    }
}
