// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use orf_api::v1::{Conversation, JoinedRoom, PrivateMessage, RoomMessage, RoomSummary, TextBody};

use crate::chat::{private_message, room_message};
use crate::daemon::Daemon;
use crate::error::{ApiError, NativeResult};

const HISTORY: usize = 500;

pub async fn conversations(
    State(daemon): State<Arc<Daemon>>,
) -> NativeResult<Json<Vec<Conversation>>> {
    let rows = daemon.db(|store| store.conversations()).await?;
    Ok(Json(
        rows.into_iter()
            .map(|(user, last, unread)| Conversation {
                user,
                unread: u32::try_from(unread).unwrap_or(u32::MAX),
                last_message_at: Some(last),
            })
            .collect(),
    ))
}

pub async fn messages(
    State(daemon): State<Arc<Daemon>>,
    Path(user): Path<String>,
) -> NativeResult<Json<Vec<PrivateMessage>>> {
    let rows = daemon
        .db(move |store| store.private_messages(&user, HISTORY))
        .await?;
    Ok(Json(rows.iter().map(private_message).collect()))
}

pub async fn send(
    State(daemon): State<Arc<Daemon>>,
    Path(user): Path<String>,
    Json(body): Json<TextBody>,
) -> NativeResult<(StatusCode, Json<PrivateMessage>)> {
    let record = daemon.send_private(&user, &body.text).await?;
    Ok((StatusCode::CREATED, Json(private_message(&record))))
}

pub async fn delete(
    State(daemon): State<Arc<Daemon>>,
    Path(user): Path<String>,
) -> NativeResult<StatusCode> {
    daemon
        .db(move |store| store.delete_private_conversation(&user))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn acknowledge(
    State(daemon): State<Arc<Daemon>>,
    Path(user): Path<String>,
) -> NativeResult<StatusCode> {
    daemon
        .db(move |store| store.mark_private_read(&user))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn available(State(daemon): State<Arc<Daemon>>) -> NativeResult<Json<Vec<RoomSummary>>> {
    // The list arrives some moments after it is asked for; what is there now is what is shown.
    daemon.engine.request_room_list().map_err(ApiError::from)?;
    Ok(Json(daemon.engine.room_list().map_err(ApiError::from)?))
}

pub async fn joined(State(daemon): State<Arc<Daemon>>) -> Json<Vec<JoinedRoom>> {
    Json(
        daemon
            .chat
            .joined()
            .iter()
            .map(|name| daemon.joined_room(name))
            .collect(),
    )
}

/// Joins a room and waits a few seconds for the server to confirm.
pub async fn join(
    State(daemon): State<Arc<Daemon>>,
    Path(room): Path<String>,
) -> NativeResult<Json<JoinedRoom>> {
    if daemon.chat.view(&room).is_none() {
        daemon.engine.join_room(&room).map_err(ApiError::from)?;
        for _ in 0..100 {
            if daemon.chat.view(&room).is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    if daemon.chat.view(&room).is_none() {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            format!("the server did not let us into {room}"),
        )
        .into());
    }
    Ok(Json(daemon.joined_room(&room)))
}

pub async fn leave(
    State(daemon): State<Arc<Daemon>>,
    Path(room): Path<String>,
) -> NativeResult<StatusCode> {
    if daemon.chat.view(&room).is_none() {
        return Err(ApiError::not_found(format!("not in {room}")).into());
    }
    daemon.engine.leave_room(&room).map_err(ApiError::from)?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn room_messages(
    State(daemon): State<Arc<Daemon>>,
    Path(room): Path<String>,
) -> NativeResult<Json<Vec<RoomMessage>>> {
    let own = daemon.own_name();
    let rows = daemon
        .db(move |store| store.room_messages(&room, HISTORY))
        .await?;
    Ok(Json(rows.iter().map(|r| room_message(r, &own)).collect()))
}

pub async fn say(
    State(daemon): State<Arc<Daemon>>,
    Path(room): Path<String>,
    Json(body): Json<TextBody>,
) -> NativeResult<StatusCode> {
    if daemon.chat.view(&room).is_none() {
        return Err(ApiError::not_found(format!("not in {room}")).into());
    }
    daemon
        .engine
        .say_in_room(&room, &body.text)
        .map_err(ApiError::from)?;
    Ok(StatusCode::NO_CONTENT)
}
