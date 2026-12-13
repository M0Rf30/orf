// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! `/now-playing`: what the now-playing settings make of the music playing on the daemon's
//! host, tried out or said in chat.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use orf_api::v1::{NowPlayingPreviewRequest, NowPlayingTarget, NowPlayingText};
use orf_core::settings::NowPlayingSettings;

use crate::daemon::Daemon;
use crate::error::{ApiError, NativeResult};
use crate::settings_file::REDACTED;

/// What the settings find playing; a source that fails is an upstream failure.
async fn playing(settings: &NowPlayingSettings) -> Result<Option<String>, ApiError> {
    orf_helpers::now_playing::text(settings)
        .await
        .map_err(|error| ApiError::new(StatusCode::BAD_GATEWAY, error.to_string()))
}

/// Tries settings out, or the saved ones, without sending anything.
pub async fn preview(
    State(daemon): State<Arc<Daemon>>,
    Json(body): Json<NowPlayingPreviewRequest>,
) -> NativeResult<Json<NowPlayingText>> {
    let saved = &daemon.config().now_playing;
    let settings = match body.now_playing {
        None => saved.clone(),
        Some(mut tree) => {
            // The placeholder the settings are shown with stands for the saved key.
            if let Some(map) = tree.as_object_mut()
                && map
                    .get("lastfm_api_key")
                    .and_then(serde_json::Value::as_str)
                    == Some(REDACTED)
            {
                match &saved.lastfm_api_key {
                    Some(key) => map.insert("lastfm_api_key".to_owned(), key.clone().into()),
                    None => map.remove("lastfm_api_key"),
                };
            }
            serde_json::from_value(tree)
                .map_err(|error| ApiError::bad_request(format!("now_playing: {error}")))?
        }
    };
    let text = playing(&settings).await?;
    Ok(Json(NowPlayingText { text }))
}

/// Says what is playing in a joined room or to a user.
pub async fn say(
    State(daemon): State<Arc<Daemon>>,
    Json(target): Json<NowPlayingTarget>,
) -> NativeResult<Json<NowPlayingText>> {
    let Some(line) = playing(&daemon.config().now_playing).await? else {
        return Ok(Json(NowPlayingText { text: None }));
    };
    match &target {
        NowPlayingTarget::Room(room) => {
            if daemon.chat.view(room).is_none() {
                return Err(ApiError::not_found(format!("not in {room}")).into());
            }
            daemon
                .engine
                .say_in_room(room, &line)
                .map_err(ApiError::from)?;
        }
        NowPlayingTarget::User(user) => {
            daemon.send_private(user, &line).await?;
        }
    }
    Ok(Json(NowPlayingText { text: Some(line) }))
}
