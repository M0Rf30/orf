// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The wishlist, the account's interests, recommendations and the port check.

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use orf_api::v1::{
    AddInterest, AddWish, InterestsInfo, ItemRelatedInfo, PortCheck, RecommendationsInfo,
    ScoredItem, SimilarUser, WishInfo, WishPatch,
};
use orf_core::Recommendation;
use orf_core::store::WishlistEntry;

use crate::daemon::Daemon;
use crate::error::{ApiError, NativeResult};

const RECOMMENDATIONS_TIMEOUT: Duration = Duration::from_secs(8);

fn wish(entry: WishlistEntry) -> WishInfo {
    WishInfo {
        query: entry.query,
        enabled: entry.enabled,
        added_at: entry.added_at,
        last_searched: entry.last_searched,
    }
}

async fn wish_named(daemon: &Daemon, query: String) -> NativeResult<WishInfo> {
    daemon
        .db(|store| store.wishlist())
        .await?
        .into_iter()
        .find(|entry| entry.query == query)
        .map(wish)
        .ok_or_else(|| ApiError::not_found(format!("{query} is not on the wishlist")).into())
}

pub async fn wishlist(State(daemon): State<Arc<Daemon>>) -> NativeResult<Json<Vec<WishInfo>>> {
    Ok(Json(
        daemon
            .db(|store| store.wishlist())
            .await?
            .into_iter()
            .map(wish)
            .collect(),
    ))
}

pub async fn add_wish(
    State(daemon): State<Arc<Daemon>>,
    Json(body): Json<AddWish>,
) -> NativeResult<(StatusCode, Json<WishInfo>)> {
    let query = body.query.trim().to_owned();
    if query.is_empty() {
        return Err(ApiError::bad_request("the query must not be blank").into());
    }
    let wanted = query.clone();
    daemon.db(move |store| store.add_wish(&wanted)).await?;
    Ok((StatusCode::CREATED, Json(wish_named(&daemon, query).await?)))
}

pub async fn set_wish(
    State(daemon): State<Arc<Daemon>>,
    Path(query): Path<String>,
    Json(body): Json<WishPatch>,
) -> NativeResult<Json<WishInfo>> {
    let wanted = query.clone();
    let found = daemon
        .db(move |store| store.set_wish_enabled(&wanted, body.enabled))
        .await?;
    if !found {
        return Err(ApiError::not_found(format!("{query} is not on the wishlist")).into());
    }
    Ok(Json(wish_named(&daemon, query).await?))
}

pub async fn remove_wish(
    State(daemon): State<Arc<Daemon>>,
    Path(query): Path<String>,
) -> NativeResult<StatusCode> {
    let wanted = query.clone();
    if !daemon.db(move |store| store.remove_wish(&wanted)).await? {
        return Err(ApiError::not_found(format!("{query} is not on the wishlist")).into());
    }
    Ok(StatusCode::NO_CONTENT)
}

fn interests(daemon: &Daemon) -> NativeResult<Json<InterestsInfo>> {
    let own = daemon.engine.own_interests().map_err(ApiError::from)?;
    Ok(Json(InterestsInfo {
        likes: own.likes,
        dislikes: own.hates,
    }))
}

pub async fn interests_of(State(daemon): State<Arc<Daemon>>) -> NativeResult<Json<InterestsInfo>> {
    interests(&daemon)
}

pub async fn add_interest(
    State(daemon): State<Arc<Daemon>>,
    Json(body): Json<AddInterest>,
) -> NativeResult<(StatusCode, Json<InterestsInfo>)> {
    let item = body.item.trim();
    if item.is_empty() {
        return Err(ApiError::bad_request("the item must not be blank").into());
    }
    if body.like {
        daemon.engine.add_interest(item)
    } else {
        daemon.engine.add_dislike(item)
    }
    .map_err(ApiError::from)?;
    Ok((StatusCode::CREATED, interests(&daemon)?))
}

pub async fn remove_interest(
    State(daemon): State<Arc<Daemon>>,
    Path((kind, item)): Path<(String, String)>,
) -> NativeResult<Json<InterestsInfo>> {
    match kind.as_str() {
        "likes" => daemon.engine.remove_interest(&item),
        "dislikes" => daemon.engine.remove_dislike(&item),
        _ => return Err(ApiError::bad_request("the kind is likes or dislikes").into()),
    }
    .map_err(ApiError::from)?;
    interests(&daemon)
}

fn scored(items: Vec<Recommendation>) -> Vec<ScoredItem> {
    items
        .into_iter()
        .map(|item| ScoredItem {
            item: item.item,
            score: item.rating,
        })
        .collect()
}

pub async fn recommendations(
    State(daemon): State<Arc<Daemon>>,
) -> NativeResult<Json<RecommendationsInfo>> {
    let found = daemon
        .engine
        .recommendations(RECOMMENDATIONS_TIMEOUT)
        .await?;
    Ok(Json(RecommendationsInfo {
        recommended: scored(found.recommended),
        unrecommended: scored(found.unrecommended),
        global: scored(found.global),
        similar_users: found
            .similar_users
            .into_iter()
            .map(|user| SimilarUser {
                user: user.username,
                weight: user.weight,
            })
            .collect(),
    }))
}

pub async fn item_related(
    State(daemon): State<Arc<Daemon>>,
    Path(item): Path<String>,
) -> NativeResult<Json<ItemRelatedInfo>> {
    let found = daemon
        .engine
        .item_insight(&item, RECOMMENDATIONS_TIMEOUT)
        .await?;
    Ok(Json(ItemRelatedInfo {
        item,
        recommendations: scored(found.recommendations),
        users: found.users,
    }))
}

pub async fn port_check(State(daemon): State<Arc<Daemon>>) -> NativeResult<Json<PortCheck>> {
    let engine = daemon.engine.clone();
    let probe = tokio::task::spawn_blocking(move || engine.probe_port_mapping())
        .await
        .map_err(|error| ApiError::internal(error.to_string()))?;
    Ok(Json(PortCheck {
        ok: probe.ok,
        via: probe.backend.to_owned(),
        external: probe.external,
        advice: probe.advice,
    }))
}
