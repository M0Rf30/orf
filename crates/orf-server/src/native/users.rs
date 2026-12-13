// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use orf_api::SharedListing;
use orf_api::v1::{
    AddListEntry, BuddyDetails, BuddyPatch, DirectoryRequest, ListEntryInfo, RemoteDirectory,
    UserEndpoint, UserProfile, UserStatus,
};
use orf_core::store::{ListKind, UserEntry};

use crate::daemon::Daemon;
use crate::error::{ApiError, NativeResult};
use orf_hooks::time;

const STATUS_TIMEOUT: Duration = Duration::from_secs(15);
const BROWSE_TIMEOUT: Duration = Duration::from_secs(90);
const DIRECTORY_TIMEOUT: Duration = Duration::from_secs(30);

pub async fn status(
    State(daemon): State<Arc<Daemon>>,
    Path(user): Path<String>,
) -> NativeResult<Json<UserStatus>> {
    Ok(Json(
        daemon.engine.user_status(&user, STATUS_TIMEOUT).await?,
    ))
}

/// The protocol library does not tell where a peer is, so there is nothing to answer with.
pub async fn endpoint(Path(user): Path<String>) -> NativeResult<Json<UserEndpoint>> {
    Err(ApiError::new(
        StatusCode::NOT_IMPLEMENTED,
        format!("the address of {user} is not available"),
    )
    .into())
}

pub async fn info(
    State(daemon): State<Arc<Daemon>>,
    Path(user): Path<String>,
) -> NativeResult<Json<UserProfile>> {
    Ok(Json(
        daemon.engine.peer_profile(&user, STATUS_TIMEOUT).await?,
    ))
}

pub async fn browse(
    State(daemon): State<Arc<Daemon>>,
    Path(user): Path<String>,
) -> NativeResult<Json<SharedListing>> {
    Ok(Json(daemon.engine.browse(&user, BROWSE_TIMEOUT).await?))
}

pub async fn directory(
    State(daemon): State<Arc<Daemon>>,
    Path(user): Path<String>,
    Json(request): Json<DirectoryRequest>,
) -> NativeResult<Json<Vec<RemoteDirectory>>> {
    Ok(Json(
        daemon
            .engine
            .folder_contents(&user, &request.directory, DIRECTORY_TIMEOUT)
            .await?,
    ))
}

fn details(user: &UserEntry) -> BuddyDetails {
    BuddyDetails {
        trusted: user.trusted,
        notify: user.notify,
        prioritized: user.prioritized,
        country: user.country.clone(),
        last_seen: user.last_seen,
    }
}

pub async fn patch_buddy(
    State(daemon): State<Arc<Daemon>>,
    Path(value): Path<String>,
    Json(patch): Json<BuddyPatch>,
) -> NativeResult<Json<ListEntryInfo>> {
    let name = value.clone();
    let user = daemon
        .db(move |store| {
            let Some(mut user) = store.user(&name)?.filter(|user| user.buddy) else {
                return Ok(None);
            };
            if let Some(note) = patch.note {
                user.note = note;
            }
            user.trusted = patch.trusted.unwrap_or(user.trusted);
            user.notify = patch.notify.unwrap_or(user.notify);
            user.prioritized = patch.prioritized.unwrap_or(user.prioritized);
            store.save_user(&user)?;
            Ok(Some(user))
        })
        .await?
        .ok_or_else(|| ApiError::not_found(format!("{value} is not a buddy")))?;
    daemon
        .engine
        .refresh_lists()
        .await
        .map_err(ApiError::from)?;
    Ok(Json(ListEntryInfo {
        added_at: user.last_seen.unwrap_or(0),
        buddy: Some(details(&user)),
        value: user.username,
        reason: user.note,
    }))
}

#[derive(Clone, Copy)]
enum Board {
    Buddies,
    Bans,
    Ignores,
}

async fn entries(daemon: &Daemon, board: Board) -> NativeResult<Json<Vec<ListEntryInfo>>> {
    let list = match board {
        Board::Buddies => daemon
            .db(|store| store.users(true))
            .await?
            .into_iter()
            .map(|user| ListEntryInfo {
                added_at: user.last_seen.unwrap_or(0),
                buddy: Some(details(&user)),
                value: user.username,
                reason: user.note,
            })
            .collect(),
        Board::Bans | Board::Ignores => {
            let kind = if matches!(board, Board::Bans) {
                ListKind::BannedUsers
            } else {
                ListKind::IgnoredUsers
            };
            daemon
                .db(move |store| store.list_entries(kind))
                .await?
                .into_iter()
                .map(|entry| ListEntryInfo {
                    value: entry.value,
                    reason: entry.reason,
                    added_at: entry.added_at,
                    buddy: None,
                })
                .collect()
        }
    };
    Ok(Json(list))
}

async fn add(
    daemon: &Daemon,
    board: Board,
    entry: AddListEntry,
) -> NativeResult<(StatusCode, Json<ListEntryInfo>)> {
    let value = entry.value.trim().to_owned();
    if value.is_empty() {
        return Err(ApiError::bad_request("the value must not be blank").into());
    }
    let given = entry.reason;
    let at = time::now_secs();
    let (name, note) = (value.clone(), given.clone().unwrap_or_default());
    let kept = daemon
        .db(move |store| match board {
            Board::Buddies => {
                let mut user = store
                    .user(&name)?
                    .unwrap_or_else(|| UserEntry::buddy(&name));
                user.buddy = true;
                // Adding someone again without a reason keeps the note they have.
                if given.is_some() {
                    user.note = note;
                }
                let kept = user.note.clone();
                store.save_user(&user)?;
                Ok(kept)
            }
            Board::Bans => store
                .add_list_entry(ListKind::BannedUsers, &name, &note, at)
                .map(|()| note),
            Board::Ignores => store
                .add_list_entry(ListKind::IgnoredUsers, &name, &note, at)
                .map(|()| note),
        })
        .await?;
    let reason = kept;
    daemon
        .engine
        .refresh_lists()
        .await
        .map_err(ApiError::from)?;
    if matches!(board, Board::Buddies) {
        // Offline is fine: the watch is renewed at the next login.
        let _ = daemon.engine.watch_user(&value);
    }
    Ok((
        StatusCode::CREATED,
        Json(ListEntryInfo {
            value,
            reason,
            added_at: at,
            buddy: matches!(board, Board::Buddies).then(BuddyDetails::default),
        }),
    ))
}

async fn remove(daemon: &Daemon, board: Board, value: String) -> NativeResult<StatusCode> {
    let name = value.clone();
    let found = daemon
        .db(move |store| match board {
            Board::Buddies => store.delete_user(&name),
            Board::Bans => store.remove_list_entry(ListKind::BannedUsers, &name),
            Board::Ignores => store.remove_list_entry(ListKind::IgnoredUsers, &name),
        })
        .await?;
    if !found {
        return Err(ApiError::not_found(format!("{value} is not on the list")).into());
    }
    daemon
        .engine
        .refresh_lists()
        .await
        .map_err(ApiError::from)?;
    Ok(StatusCode::NO_CONTENT)
}

macro_rules! list_routes {
    ($board:expr, $list:ident, $add:ident, $remove:ident) => {
        pub async fn $list(
            State(daemon): State<Arc<Daemon>>,
        ) -> NativeResult<Json<Vec<ListEntryInfo>>> {
            entries(&daemon, $board).await
        }

        pub async fn $add(
            State(daemon): State<Arc<Daemon>>,
            Json(entry): Json<AddListEntry>,
        ) -> NativeResult<(StatusCode, Json<ListEntryInfo>)> {
            add(&daemon, $board, entry).await
        }

        pub async fn $remove(
            State(daemon): State<Arc<Daemon>>,
            Path(value): Path<String>,
        ) -> NativeResult<StatusCode> {
            remove(&daemon, $board, value).await
        }
    };
}

list_routes!(Board::Buddies, buddies, add_buddy, remove_buddy);
list_routes!(Board::Bans, bans, add_ban, remove_ban);
list_routes!(Board::Ignores, ignores, add_ignore, remove_ignore);
