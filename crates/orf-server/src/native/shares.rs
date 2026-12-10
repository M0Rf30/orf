// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use orf_api::v1::{AddShareRoot, Role, ShareRootInfo, ShareStatus};
use orf_core::shares::ShareRootConfig;
use orf_core::store::PermissionLevel;

use crate::auth::Identity;
use crate::daemon::Daemon;
use crate::error::{ApiError, NativeResult};
use crate::share_state;

pub async fn status(State(daemon): State<Arc<Daemon>>) -> NativeResult<Json<ShareStatus>> {
    Ok(Json(share_state::status(&daemon).await?))
}

pub async fn rescan(State(daemon): State<Arc<Daemon>>) -> NativeResult<StatusCode> {
    share_state::rescan(&daemon).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn add_root(
    State(daemon): State<Arc<Daemon>>,
    Extension(identity): Extension<Identity>,
    Json(root): Json<AddShareRoot>,
) -> NativeResult<(StatusCode, Json<ShareRootInfo>)> {
    // What is shared is what every peer on the network can read.
    identity.require(Role::Administrator)?;
    let level = match root.level.as_deref().unwrap_or("public") {
        "public" => PermissionLevel::Public,
        "buddy" => PermissionLevel::Buddy,
        "trusted" => PermissionLevel::Trusted,
        other => {
            return Err(ApiError::bad_request(format!(
                "the level '{other}' must be public, buddy or trusted"
            ))
            .into());
        }
    };
    let added = share_state::add_root(
        &daemon,
        ShareRootConfig {
            path: root.path.into(),
            name: root.name,
            level,
        },
    )
    .await?;
    Ok((StatusCode::CREATED, Json(added)))
}

pub async fn remove_root(
    State(daemon): State<Arc<Daemon>>,
    Extension(identity): Extension<Identity>,
    Path(name): Path<String>,
) -> NativeResult<StatusCode> {
    identity.require(Role::Administrator)?;
    share_state::remove_root(&daemon, &name).await?;
    Ok(StatusCode::NO_CONTENT)
}
