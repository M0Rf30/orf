// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! `FilesController`: the download and incomplete directories, with paths as base64 of the
//! path below the directory.

use std::fs::Metadata;
use std::path::{Component, Path as FsPath, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use base64::Engine as _;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Reply, empty, json};
use crate::daemon::Daemon;
use crate::error::ApiError;
use orf_hooks::time;

fn instant(at: std::io::Result<SystemTime>) -> String {
    at.ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or_else(
            || time::iso(0),
            |d| time::iso(i64::try_from(d.as_millis()).unwrap_or(i64::MAX)),
        )
}

/// A `FilesystemDirectory` or `FilesystemFile` without its children.
pub fn entry(name: &str, full_name: &str, meta: &Metadata) -> Value {
    let mut out = json!({
        "name": name,
        "fullName": full_name,
        "attributes": if meta.is_dir() { "Directory" } else { "Normal" },
        "createdAt": instant(meta.created()),
        "modifiedAt": instant(meta.modified()),
    });
    if meta.is_file()
        && let Value::Object(map) = &mut out
    {
        map.insert("length".to_owned(), json!(meta.len()));
    }
    out
}

/// The area a request names: `downloads` or `incomplete`.
fn area_root(daemon: &Daemon, area: &str) -> Result<PathBuf, ApiError> {
    match area {
        "downloads" => Ok(daemon.config().download_dir.clone()),
        "incomplete" => daemon
            .config()
            .downloads
            .incomplete_dir
            .clone()
            .ok_or_else(|| ApiError::not_found("There is no incomplete directory")),
        _ => Err(ApiError::not_found("")),
    }
}

/// `root` and a path below it, from the base64 the request carries.
fn resolve(root: &FsPath, encoded: &str) -> Result<(PathBuf, bool), ApiError> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(encoded.trim()))
        .map_err(|_| ApiError::bad_request("The path is not valid base64"))?;
    let text =
        String::from_utf8(bytes).map_err(|_| ApiError::bad_request("The path is not text"))?;
    let relative = FsPath::new(&text);
    if relative.is_absolute() || text.starts_with(['/', '\\']) {
        return Err(ApiError::bad_request("Path must be relative"));
    }
    let mut path = root.to_path_buf();
    let mut depth = 0_usize;
    for part in relative.components() {
        match part {
            Component::Normal(name) => {
                path.push(name);
                depth += 1;
            }
            Component::CurDir => {}
            _ => return Err(ApiError::forbidden("The path is outside the directory")),
        }
    }
    Ok((path, depth == 0))
}

fn name_of(path: &FsPath) -> String {
    path.file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
}

fn relative(base: &FsPath, path: &FsPath) -> String {
    path.strip_prefix(base)
        .map(|rel| rel.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default()
}

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    #[serde(default, deserialize_with = "super::lenient_bool")]
    recursive: bool,
}

fn collect(
    base: &FsPath,
    dir: &FsPath,
    recursive: bool,
    files: &mut Vec<Value>,
    dirs: &mut Vec<Value>,
) -> std::io::Result<()> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)?.flatten().collect();
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for item in entries {
        let Ok(meta) = item.metadata() else { continue };
        let path = item.path();
        let json = entry(&name_of(&path), &relative(base, &path), &meta);
        if meta.is_dir() {
            dirs.push(json);
            if recursive {
                collect(base, &path, true, files, dirs)?;
            }
        } else {
            files.push(json);
        }
    }
    Ok(())
}

async fn list_at(root: PathBuf, path: PathBuf, recursive: bool) -> Reply {
    let listed = tokio::task::spawn_blocking(move || {
        let meta = std::fs::metadata(&path).map_err(|_| ApiError::not_found(""))?;
        if !meta.is_dir() {
            return Err(ApiError::not_found(""));
        }
        let canonical = path.canonicalize().map_err(|_| ApiError::not_found(""))?;
        let top = root.canonicalize().map_err(|_| ApiError::not_found(""))?;
        if !canonical.starts_with(&top) {
            return Err(ApiError::forbidden("The path is outside the directory"));
        }
        let (mut files, mut dirs) = (Vec::new(), Vec::new());
        collect(&path, &path, recursive, &mut files, &mut dirs)
            .map_err(|error| ApiError::internal(error.to_string()))?;
        let mut out = entry(&name_of(&path), "", &meta);
        if let Value::Object(map) = &mut out {
            map.insert("files".to_owned(), Value::Array(files));
            map.insert("directories".to_owned(), Value::Array(dirs));
        }
        Ok(out)
    })
    .await??;
    Ok(json(&listed))
}

pub async fn list_root(
    State(daemon): State<Arc<Daemon>>,
    Path(area): Path<String>,
    Query(query): Query<ListQuery>,
) -> Reply {
    let root = area_root(&daemon, &area)?;
    list_at(root.clone(), root, query.recursive).await
}

pub async fn list(
    State(daemon): State<Arc<Daemon>>,
    Path((area, encoded)): Path<(String, String)>,
    Query(query): Query<ListQuery>,
) -> Reply {
    let root = area_root(&daemon, &area)?;
    let (path, _) = resolve(&root, &encoded)?;
    list_at(root, path, query.recursive).await
}

async fn delete_at(root: PathBuf, path: PathBuf, whole: bool, directory: bool) -> Reply {
    tokio::task::spawn_blocking(move || {
        if whole {
            return Err(ApiError::forbidden(
                "The directory itself can not be deleted",
            ));
        }
        let meta = std::fs::symlink_metadata(&path).map_err(|_| ApiError::not_found(""))?;
        if meta.is_dir() != directory {
            return Err(ApiError::not_found(""));
        }
        let parent = path.parent().ok_or_else(|| ApiError::forbidden(""))?;
        let top = root.canonicalize().map_err(|_| ApiError::not_found(""))?;
        let inside = parent
            .canonicalize()
            .map_err(|_| ApiError::not_found(""))?
            .starts_with(&top);
        if !inside {
            return Err(ApiError::forbidden("The path is outside the directory"));
        }
        let done = if directory {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        done.map_err(|error| ApiError::internal(error.to_string()))
    })
    .await??;
    Ok(empty(StatusCode::NO_CONTENT))
}

pub async fn delete_directory(
    State(daemon): State<Arc<Daemon>>,
    Path((area, encoded)): Path<(String, String)>,
) -> Reply {
    let root = area_root(&daemon, &area)?;
    let (path, whole) = resolve(&root, &encoded)?;
    delete_at(root, path, whole, true).await
}

pub async fn delete_file(
    State(daemon): State<Arc<Daemon>>,
    Path((area, encoded)): Path<(String, String)>,
) -> Reply {
    let root = area_root(&daemon, &area)?;
    let (path, whole) = resolve(&root, &encoded)?;
    delete_at(root, path, whole, false).await
}
