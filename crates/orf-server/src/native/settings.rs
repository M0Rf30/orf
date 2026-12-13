// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;

use axum::Json;
use axum::extract::{Query, State};
use orf_api::v1::EventInfo;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::Identity;
use crate::daemon::Daemon;
use crate::error::{ApiError, NativeResult};
use crate::settings_file;

/// The engine's settings as the daemon runs with them, the password left out.
pub fn shown(daemon: &Daemon) -> Result<Value, ApiError> {
    let mut value = serde_json::to_value(daemon.config())
        .map_err(|error| ApiError::internal(error.to_string()))?;
    if let Value::Object(map) = &mut value {
        map.remove("password");
        // The daemon's own settings are not the engine's; `/integrations` shows what they hold.
        map.remove("daemon");
        // The window's own settings take effect without a restart, so the file is the truth.
        let saved = settings_file::load(&daemon.paths.orf_toml)?;
        let ui = saved
            .get("ui")
            .and_then(|ui| serde_json::to_value(ui).ok())
            .unwrap_or_else(|| json!({}));
        map.insert("ui".to_owned(), ui);
    }
    settings_file::redact_automation(&mut value);
    settings_file::redact_now_playing(&mut value);
    Ok(value)
}

pub async fn show(State(daemon): State<Arc<Daemon>>) -> NativeResult<Json<Value>> {
    Ok(Json(shown(&daemon)?))
}

/// Merges a JSON object into `orf.toml` and says that a restart applies it; `[ui]` (the scale
/// of the windows) applies at once, so a patch of only that asks for no restart.
pub async fn change(
    State(daemon): State<Arc<Daemon>>,
    axum::Extension(identity): axum::Extension<Identity>,
    Json(mut patch): Json<Value>,
) -> NativeResult<Json<Value>> {
    // Settings hold the credentials of the account: a login, not an API key.
    identity.require_login_admin()?;
    settings_file::edit(&daemon.paths.orf_toml, |table| {
        settings_file::restore_automation_secrets(&mut patch, table);
        settings_file::restore_now_playing_secret(&mut patch, table);
        settings_file::merge(table, &patch).map_err(ApiError::bad_request)?;
        settings_file::validate(table).map_err(ApiError::bad_request)?;
        Ok(())
    })?;
    let restart = patch
        .as_object()
        .is_none_or(|keys| keys.keys().any(|key| key != "ui"));
    if restart {
        daemon
            .pending_restart
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
    Ok(Json(json!({ "restart_required": restart })))
}

#[derive(Debug, Deserialize)]
pub struct EventsQuery {
    #[serde(default)]
    after: i64,
    #[serde(default = "default_limit")]
    limit: u32,
}

const fn default_limit() -> u32 {
    100
}

pub async fn events(
    State(daemon): State<Arc<Daemon>>,
    Query(query): Query<EventsQuery>,
) -> NativeResult<Json<Vec<EventInfo>>> {
    let (after, limit) = (query.after, query.limit.clamp(1, 1000) as usize);
    let rows = daemon
        .db(move |store| store.events(after, None, limit))
        .await?;
    Ok(Json(
        rows.into_iter()
            .map(|row| EventInfo {
                id: row.id,
                at: row.at,
                kind: row.kind,
                data: row.data,
            })
            .collect(),
    ))
}
