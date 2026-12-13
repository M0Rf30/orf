// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The scripts of the scripts folder: how each stands, and switching them on and off.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use orf_api::v1::{ScriptInfo, ScriptPatch};
use serde_json::json;

use crate::auth::Identity;
use crate::daemon::Daemon;
use crate::error::{ApiError, NativeResult};
use crate::settings_file;

/// Keeps what is switched on in `orf.toml`, so the next start has the same scripts running.
fn remember(daemon: &Daemon) -> Result<(), ApiError> {
    let patch = json!({"scripts": {"enabled": daemon.scripts.enabled()}});
    settings_file::edit(&daemon.paths.orf_toml, |table| {
        settings_file::merge(table, &patch).map_err(ApiError::bad_request)?;
        settings_file::validate(table).map_err(ApiError::bad_request)?;
        Ok(())
    })
}

pub async fn list(State(daemon): State<Arc<Daemon>>) -> Json<Vec<ScriptInfo>> {
    Json(daemon.scripts.list())
}

pub async fn set(
    State(daemon): State<Arc<Daemon>>,
    axum::Extension(identity): axum::Extension<Identity>,
    Path(name): Path<String>,
    Json(patch): Json<ScriptPatch>,
) -> NativeResult<Json<ScriptInfo>> {
    // A script acts as the account: a login, not an API key.
    identity.require_login_admin()?;
    let info = daemon.scripts.set_enabled(&name, patch.enabled).await?;
    remember(&daemon)?;
    Ok(Json(info))
}

pub async fn reload(
    State(daemon): State<Arc<Daemon>>,
    axum::Extension(identity): axum::Extension<Identity>,
) -> NativeResult<Json<Vec<ScriptInfo>>> {
    identity.require_login_admin()?;
    Ok(Json(daemon.scripts.reload().await))
}
