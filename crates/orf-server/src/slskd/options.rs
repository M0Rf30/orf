// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! `OptionsController`. orf has fewer options than slskd; `GET /options` reports the ones it
//! shares, with secrets as `*****`, and `slskd.yml` is what the writes change. They apply
//! at the next start.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::IntoResponse;
use orf_api::v1::Role;
use orf_core::Config;
use serde_json::{Map, Value, json};

use super::{Reply, empty, json};
use crate::auth::Identity;
use crate::daemon::Daemon;
use crate::error::ApiError;
use crate::settings::ServerSettings;
use crate::settings_file;
use orf_hooks::time;

const REDACTED: &str = "*****";

fn plain(text: String) -> axum::response::Response {
    let mut response = text.into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response
}

/// What `GET /options` shows.
fn options_json(daemon: &Daemon) -> Value {
    let config = daemon.config();
    let settings = &daemon.settings;
    let (host, port) = config
        .server
        .rsplit_once(':')
        .and_then(|(host, port)| Some((host, port.parse::<u16>().ok()?)))
        .unwrap_or((config.server.as_str(), 2271));
    let api_keys: Map<String, Value> = settings
        .auth
        .api_keys
        .iter()
        .map(|key| {
            (
                key.name.clone(),
                json!({
                    "key": REDACTED,
                    "role": match key.role {
                        Role::ReadOnly => "ReadOnly",
                        Role::ReadWrite => "ReadWrite",
                        Role::Administrator => "Administrator",
                    },
                    "cidr": key.cidrs.iter().map(ToString::to_string).collect::<Vec<_>>().join(","),
                }),
            )
        })
        .collect();
    let incomplete = config
        .downloads
        .incomplete_dir
        .as_ref()
        .unwrap_or(&config.download_dir);
    json!({
        "debug": false,
        "headless": false,
        "remoteConfiguration": true,
        "remoteFileManagement": true,
        "instanceName": settings.instance_name,
        "directories": {
            "incomplete": incomplete,
            "downloads": config.download_dir,
        },
        "shares": {
            "directories": config.shares.roots.iter().map(|root| match &root.name {
                Some(name) => format!("[{name}]{}", root.path.display()),
                None => root.path.display().to_string(),
            }).collect::<Vec<_>>(),
            "filters": [],
        },
        "soulseek": {
            "address": host,
            "port": port,
            "username": config.username,
            "password": REDACTED,
            "listenPort": config.listen_port,
        },
        "web": {
            "port": settings.http_port,
            "ipAddress": settings.http_ip.map(|ip| ip.to_string()),
            "urlBase": if settings.url_base.is_empty() { "/" } else { settings.url_base.as_str() },
            "authentication": {
                "disabled": settings.auth.disabled,
                "username": settings.auth.username,
                "password": REDACTED,
                "jwt": {"key": REDACTED, "ttl": settings.auth.jwt_ttl_ms},
                "apiKeys": api_keys,
            },
        },
        "relay": {
            "enabled": settings.relay.enabled,
            "mode": settings.relay.mode.api_name().to_ascii_lowercase(),
            "controller": {
                "address": settings.relay.controller.address,
                "ignoreCertificateErrors": settings.relay.controller.ignore_certificate_errors,
                "apiKey": REDACTED,
                "secret": REDACTED,
                "downloads": settings.relay.controller.downloads,
            },
            "agents": settings.relay.agents.iter().map(|agent| {
                (
                    agent.instance_name.clone(),
                    json!({
                        "instanceName": agent.instance_name,
                        "secret": REDACTED,
                        "cidr": agent.cidrs.iter().map(ToString::to_string).collect::<Vec<_>>().join(","),
                    }),
                )
            }).collect::<Map<String, Value>>(),
        },
        "metrics": {
            "enabled": settings.metrics.enabled,
            "url": settings.metrics.url,
            "authentication": {
                "disabled": settings.metrics.auth_disabled,
                "username": settings.metrics.username,
                "password": REDACTED,
            },
        },
    })
}

pub async fn current(State(daemon): State<Arc<Daemon>>) -> Reply {
    Ok(json(&options_json(&daemon)))
}

pub async fn startup(
    State(daemon): State<Arc<Daemon>>,
    axum::Extension(identity): axum::Extension<Identity>,
) -> Reply {
    identity.require(Role::Administrator)?;
    Ok(json(&options_json(&daemon)))
}

pub async fn debug(
    State(daemon): State<Arc<Daemon>>,
    axum::Extension(identity): axum::Extension<Identity>,
) -> Reply {
    identity.require_login_admin()?;
    Ok(json(&options_json(&daemon)))
}

/// Where `slskd.yml` is read and written.
fn yaml_path(daemon: &Daemon) -> PathBuf {
    daemon
        .paths
        .slskd_yml
        .clone()
        .unwrap_or_else(|| daemon.paths.app_dir.join("slskd.yml"))
}

pub async fn yaml_location(
    State(daemon): State<Arc<Daemon>>,
    axum::Extension(identity): axum::Extension<Identity>,
) -> Reply {
    identity.require_login_admin()?;
    Ok(plain(yaml_path(&daemon).display().to_string()))
}

pub async fn yaml(
    State(daemon): State<Arc<Daemon>>,
    axum::Extension(identity): axum::Extension<Identity>,
) -> Reply {
    identity.require_login_admin()?;
    let text = std::fs::read_to_string(yaml_path(&daemon)).unwrap_or_default();
    Ok(plain(text))
}

/// Whether `text` is a `slskd.yml` orf accepts; the tree on success, the reason on failure.
fn check(text: &str) -> Result<Value, String> {
    let tree: Value = if text.trim().is_empty() {
        Value::Object(Map::new())
    } else {
        yaml_serde::from_str(text).map_err(|error| error.to_string())?
    };
    if !tree.is_object() {
        return Err("the document must be a mapping".to_owned());
    }
    let mut settings = ServerSettings::default();
    settings
        .apply(tree.clone())
        .map_err(|error| error.to_string())?;
    settings
        .relay
        .validate(&settings.instance_name)
        .map_err(|error| error.to_string())?;
    orf_core::import::slskd::import(Some(text), &|_| None, Config::default())
        .map_err(|error| error.to_string())?;
    Ok(tree)
}

/// A body that is a JSON string, or the text itself.
fn text_body(body: &Bytes) -> String {
    serde_json::from_slice::<String>(body)
        .unwrap_or_else(|_| String::from_utf8_lossy(body).into_owned())
}

fn save(daemon: &Daemon, text: &str) -> Result<(), ApiError> {
    let path = yaml_path(daemon);
    if path.exists() {
        let mut backup = path.as_os_str().to_owned();
        backup.push(".bak");
        std::fs::copy(&path, PathBuf::from(backup)).map_err(|error| {
            ApiError::internal(format!("cannot back up {}: {error}", path.display()))
        })?;
    }
    settings_file::write_text(&path, text)?;
    daemon.pending_restart.store(true, Ordering::Relaxed);
    Ok(())
}

pub async fn update_yaml(
    State(daemon): State<Arc<Daemon>>,
    axum::Extension(identity): axum::Extension<Identity>,
    body: Bytes,
) -> Reply {
    identity.require_login_admin()?;
    let text = text_body(&body);
    check(&text).map_err(ApiError::bad_request)?;
    let _editing = settings_file::editing();
    save(&daemon, &text)?;
    Ok(empty(StatusCode::OK))
}

pub async fn validate_yaml(
    axum::Extension(identity): axum::Extension<Identity>,
    body: Bytes,
) -> Reply {
    identity.require(Role::Administrator)?;
    Ok(match check(&text_body(&body)) {
        Ok(_) => empty(StatusCode::OK),
        Err(reason) => plain(reason),
    })
}

/// Applies a JSON merge patch (RFC 7396): objects merge, `null` removes.
fn merge(target: &mut Value, patch: &Value) {
    let Value::Object(patch) = patch else {
        *target = patch.clone();
        return;
    };
    if !target.is_object() {
        *target = Value::Object(Map::new());
    }
    if let Value::Object(map) = target {
        for (key, value) in patch {
            if value.is_null() {
                map.remove(key);
            } else {
                merge(map.entry(key.clone()).or_insert(Value::Null), value);
            }
        }
    }
}

/// `PATCH /options`: the body overlays `slskd.yml`.
pub async fn overlay(
    State(daemon): State<Arc<Daemon>>,
    axum::Extension(identity): axum::Extension<Identity>,
    Json(patch): Json<Value>,
) -> Reply {
    identity.require_login_admin()?;
    if !patch.is_object() {
        return Err(ApiError::bad_request("the body must be an object").into());
    }
    let _editing = settings_file::editing();
    let current = std::fs::read_to_string(yaml_path(&daemon)).unwrap_or_default();
    let mut tree = check(&current).map_err(|reason| {
        ApiError::internal(format!("the current slskd.yml is not valid: {reason}"))
    })?;
    merge(&mut tree, &patch);
    let text =
        yaml_serde::to_string(&tree).map_err(|error| ApiError::internal(error.to_string()))?;
    check(&text).map_err(ApiError::bad_request)?;
    save(&daemon, &text)?;
    tracing::info!(
        at = time::now_ms(),
        "slskd.yml changed through the API; restart to apply"
    );
    redact(&mut tree);
    Ok(json(&tree))
}

/// Replaces the value of every secret-looking key (passwords, keys, tokens) with `*****`.
fn redact(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (name, child) in map.iter_mut() {
                let lower = name.to_ascii_lowercase();
                let secret = matches!(
                    lower.as_str(),
                    "password" | "pass" | "key" | "token" | "secret" | "api_key" | "apikey"
                ) || lower.ends_with("_password")
                    || lower.ends_with("_token")
                    || lower.ends_with("_secret");
                if secret && !child.is_null() {
                    *child = Value::String(REDACTED.to_owned());
                } else {
                    redact(child);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(redact),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_patch_merges_objects_and_null_removes() {
        let mut target = json!({"web": {"port": 5030, "url_base": "/x"}, "a": 1});
        merge(
            &mut target,
            &json!({"web": {"port": 6000, "url_base": null}, "b": [1]}),
        );
        assert_eq!(target, json!({"web": {"port": 6000}, "a": 1, "b": [1]}));
    }

    #[test]
    fn redaction_hides_secrets_at_any_depth() {
        let mut tree = json!({"web": {"port": 1, "authentication": {"password": "p",
            "jwt": {"key": "k"}, "api_keys": {"a": {"key": "abc", "role": "x"}}}}});
        redact(&mut tree);
        assert_eq!(tree["web"]["authentication"]["password"], REDACTED);
        assert_eq!(tree["web"]["authentication"]["jwt"]["key"], REDACTED);
        assert_eq!(
            tree["web"]["authentication"]["api_keys"]["a"]["key"],
            REDACTED
        );
        assert_eq!(tree["web"]["authentication"]["api_keys"]["a"]["role"], "x");
    }

    #[test]
    fn yaml_that_is_not_a_mapping_is_refused() {
        assert!(check("- a\n- b\n").is_err());
        assert!(check("").is_ok());
        assert!(check("web:\n  port: 5031\n").is_ok());
    }
}
