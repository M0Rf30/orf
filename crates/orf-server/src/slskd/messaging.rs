// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! `ConversationsController` and `RoomsController`. Bodies that slskd takes as a bare string
//! are JSON strings here too.

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use orf_core::store::MessageRecord;
use serde::Deserialize;
use serde_json::{Value, json};

use orf_hooks::payload;

use super::{Reply, empty, json};
use crate::daemon::Daemon;
use crate::error::ApiError;

const HISTORY: usize = 1000;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListQuery {
    #[serde(default, deserialize_with = "super::lenient_bool")]
    include_inactive: bool,
    #[serde(default, deserialize_with = "super::lenient_bool")]
    un_acknowledged_only: bool,
}

fn conversation_json(user: &str, unread: u64, messages: Option<Vec<Value>>) -> Value {
    let mut out = serde_json::Map::new();
    out.insert("username".to_owned(), json!(user));
    out.insert("isActive".to_owned(), json!(true));
    out.insert("unAcknowledgedMessageCount".to_owned(), json!(unread));
    out.insert("hasUnAcknowledgedMessages".to_owned(), json!(unread > 0));
    if let Some(messages) = messages {
        out.insert("messages".to_owned(), Value::Array(messages));
    }
    Value::Object(out)
}

fn private_messages(rows: &[MessageRecord]) -> Vec<Value> {
    rows.iter()
        .map(|row| payload::private_message(row, ""))
        .collect()
}

pub async fn conversations(
    State(daemon): State<Arc<Daemon>>,
    Query(query): Query<ListQuery>,
) -> Reply {
    // A conversation here stays active until it is closed (deleted), so inactive ones do not
    // exist.
    let _ = query.include_inactive;
    let rows = daemon.db(|store| store.conversations()).await?;
    Ok(json(
        &rows
            .into_iter()
            .filter(|(_, _, unread)| !query.un_acknowledged_only || *unread > 0)
            .map(|(user, _, unread)| conversation_json(&user, unread, None))
            .collect::<Vec<_>>(),
    ))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OneQuery {
    #[serde(default = "yes", deserialize_with = "super::lenient_bool")]
    include_messages: bool,
}

const fn yes() -> bool {
    true
}

async fn find(daemon: &Daemon, user: &str) -> Result<(u64, Vec<MessageRecord>), ApiError> {
    let name = user.to_owned();
    let rows = daemon
        .db(move |store| store.private_messages(&name, HISTORY))
        .await?;
    if rows.is_empty() {
        return Err(ApiError::not_found(""));
    }
    let unread = rows.iter().filter(|row| row.incoming && !row.read).count() as u64;
    Ok((unread, rows))
}

pub async fn conversation(
    State(daemon): State<Arc<Daemon>>,
    Path(user): Path<String>,
    Query(query): Query<OneQuery>,
) -> Reply {
    let (unread, rows) = find(&daemon, &user).await?;
    Ok(json(&conversation_json(
        &user,
        unread,
        query.include_messages.then(|| private_messages(&rows)),
    )))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagesQuery {
    #[serde(default, deserialize_with = "super::lenient_bool")]
    un_acknowledged_only: bool,
}

pub async fn messages(
    State(daemon): State<Arc<Daemon>>,
    Path(user): Path<String>,
    Query(query): Query<MessagesQuery>,
) -> Reply {
    let (_, rows) = find(&daemon, &user).await?;
    let rows: Vec<MessageRecord> = rows
        .into_iter()
        .filter(|row| !query.un_acknowledged_only || !row.read)
        .collect();
    Ok(json(&private_messages(&rows)))
}

pub async fn acknowledge(
    State(daemon): State<Arc<Daemon>>,
    Path((_, id)): Path<(String, i64)>,
) -> Reply {
    if daemon.db(move |store| store.mark_message_read(id)).await? {
        Ok(empty(StatusCode::OK))
    } else {
        Err(ApiError::not_found("").into())
    }
}

pub async fn acknowledge_all(State(daemon): State<Arc<Daemon>>, Path(user): Path<String>) -> Reply {
    find(&daemon, &user).await?;
    daemon
        .db(move |store| store.mark_private_read(&user))
        .await?;
    Ok(empty(StatusCode::OK))
}

pub async fn close(State(daemon): State<Arc<Daemon>>, Path(user): Path<String>) -> Reply {
    find(&daemon, &user).await?;
    daemon
        .db(move |store| store.delete_private_conversation(&user))
        .await?;
    Ok(empty(StatusCode::NO_CONTENT))
}

pub async fn send(
    State(daemon): State<Arc<Daemon>>,
    Path(user): Path<String>,
    Json(text): Json<String>,
) -> Reply {
    if text.is_empty() {
        return Err(ApiError::bad_request("").into());
    }
    daemon.send_private(&user, &text).await?;
    Ok(empty(StatusCode::CREATED))
}

// ---- rooms ----

pub async fn available(State(daemon): State<Arc<Daemon>>) -> Reply {
    daemon.engine.request_room_list().map_err(ApiError::from)?;
    let list = daemon.engine.room_list().map_err(ApiError::from)?;
    Ok(json(
        &list
            .into_iter()
            .map(|room| {
                json!({
                    "name": room.name,
                    "userCount": room.users,
                    "isPrivate": room.private,
                    "isOwned": false,
                    "isModerated": false,
                })
            })
            .collect::<Vec<_>>(),
    ))
}

pub async fn joined(State(daemon): State<Arc<Daemon>>) -> Reply {
    Ok(json(&daemon.chat.joined()))
}

fn user_json(name: &str) -> Value {
    json!({
        "averageSpeed": 0,
        "directoryCount": 0,
        "fileCount": 0,
        "status": "Online",
        "uploadCount": 0,
        "username": name,
    })
}

async fn room_json(daemon: &Daemon, name: &str) -> Result<Value, ApiError> {
    let own = daemon.own_name();
    let view = daemon
        .chat
        .view(name)
        .ok_or_else(|| ApiError::not_found(""))?;
    let joined = daemon.joined_room(name);
    let room = name.to_owned();
    let rows = daemon
        .db(move |store| store.room_messages(&room, HISTORY))
        .await?;
    let mut out = serde_json::Map::new();
    out.insert("name".to_owned(), json!(name));
    out.insert("isPrivate".to_owned(), json!(view.private));
    out.insert("operatorCount".to_owned(), json!(view.operators.len()));
    out.insert("operators".to_owned(), json!(view.operators));
    out.insert(
        "users".to_owned(),
        Value::Array(joined.users.iter().map(|u| user_json(u)).collect()),
    );
    out.insert(
        "messages".to_owned(),
        Value::Array(
            rows.iter()
                .map(|r| payload::room_message(r, &own))
                .collect(),
        ),
    );
    Ok(Value::Object(out))
}

pub async fn join(State(daemon): State<Arc<Daemon>>, Json(name): Json<String>) -> Reply {
    if daemon.chat.view(&name).is_some() {
        return Ok(empty(StatusCode::OK));
    }
    daemon.engine.join_room(&name).map_err(ApiError::from)?;
    for _ in 0..100 {
        if daemon.chat.view(&name).is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    if daemon.chat.view(&name).is_none() {
        return Err(ApiError::forbidden(format!(
            "The server rejected your request to join {name}"
        ))
        .into());
    }
    let mut response = json(&room_json(&daemon, &name).await?);
    *response.status_mut() = StatusCode::CREATED;
    Ok(response)
}

pub async fn room(State(daemon): State<Arc<Daemon>>, Path(name): Path<String>) -> Reply {
    Ok(json(&room_json(&daemon, &name).await?))
}

pub async fn leave(State(daemon): State<Arc<Daemon>>, Path(name): Path<String>) -> Reply {
    if daemon.chat.view(&name).is_none() {
        return Err(ApiError::not_found("").into());
    }
    daemon.engine.leave_room(&name).map_err(ApiError::from)?;
    Ok(empty(StatusCode::NO_CONTENT))
}

fn joined_only(daemon: &Daemon, name: &str) -> Result<(), ApiError> {
    daemon
        .chat
        .view(name)
        .map(|_| ())
        .ok_or_else(|| ApiError::not_found(""))
}

pub async fn room_messages(State(daemon): State<Arc<Daemon>>, Path(name): Path<String>) -> Reply {
    joined_only(&daemon, &name)?;
    let own = daemon.own_name();
    let room = name.clone();
    let rows = daemon
        .db(move |store| store.room_messages(&room, HISTORY))
        .await?;
    Ok(json(
        &rows
            .iter()
            .map(|r| payload::room_message(r, &own))
            .collect::<Vec<_>>(),
    ))
}

pub async fn say(
    State(daemon): State<Arc<Daemon>>,
    Path(name): Path<String>,
    Json(text): Json<String>,
) -> Reply {
    joined_only(&daemon, &name)?;
    daemon
        .engine
        .say_in_room(&name, &text)
        .map_err(ApiError::from)?;
    Ok(empty(StatusCode::CREATED))
}

pub async fn ticker(
    State(daemon): State<Arc<Daemon>>,
    Path(name): Path<String>,
    Json(text): Json<String>,
) -> Reply {
    joined_only(&daemon, &name)?;
    daemon
        .engine
        .set_room_ticker(&name, &text)
        .map_err(ApiError::from)?;
    Ok(empty(StatusCode::CREATED))
}

pub async fn add_member(
    State(daemon): State<Arc<Daemon>>,
    Path(name): Path<String>,
    Json(user): Json<String>,
) -> Reply {
    joined_only(&daemon, &name)?;
    daemon
        .engine
        .add_room_member(&name, &user)
        .map_err(ApiError::from)?;
    Ok(empty(StatusCode::CREATED))
}

pub async fn room_users(State(daemon): State<Arc<Daemon>>, Path(name): Path<String>) -> Reply {
    joined_only(&daemon, &name)?;
    Ok(json(
        &daemon
            .joined_room(&name)
            .users
            .iter()
            .map(|u| user_json(u))
            .collect::<Vec<_>>(),
    ))
}
