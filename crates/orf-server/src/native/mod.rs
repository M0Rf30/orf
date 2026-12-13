// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The native API, `/api/orf/v1`. `openapi.yaml` is its source of truth: a test holds the
//! routes below and the spec to each other.

mod automation;
mod chat;
mod integrations;
mod now_playing;
mod scripts;
mod search;
mod session;
mod settings;
mod shares;
mod social;
mod streams;
mod transfers;
mod users;
mod ws;

use std::sync::Arc;

use axum::Router;
use axum::http::{StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::{delete, get, patch, post, put};

use crate::daemon::Daemon;
use crate::routes::RouteSet;

/// The spec the routes are checked against, served at `/openapi.yaml`.
pub const OPENAPI: &str = include_str!("../../openapi.yaml");

fn routes() -> RouteSet {
    RouteSet::new()
        .add("get", "/session", get(session::info))
        .add("post", "/session/connect", post(session::connect))
        .add("post", "/session/disconnect", post(session::disconnect))
        .add("post", "/session/logout", post(session::logout))
        .add("get", "/searches", get(search::list))
        .add("post", "/searches", post(search::start))
        .add("get", "/searches/{id}", get(search::one))
        .add("delete", "/searches/{id}", delete(search::remove))
        .add("get", "/searches/{id}/responses", get(search::responses))
        .add("post", "/searches/{id}/cancel", post(search::cancel))
        .add("get", "/transfers/downloads", get(transfers::downloads))
        .add("post", "/transfers/downloads", post(transfers::enqueue))
        .add("get", "/transfers/uploads", get(transfers::uploads))
        .add("get", "/transfers/{id}", get(transfers::one))
        .add("delete", "/transfers/{id}", delete(transfers::cancel))
        .add("post", "/transfers/{id}/retry", post(transfers::retry))
        .add("post", "/transfers/{id}/pause", post(transfers::pause))
        .add("post", "/transfers/{id}/resume", post(transfers::resume))
        .add("post", "/transfers/batch", post(transfers::batch))
        .add(
            "get",
            "/transfers/uploads/queue",
            get(transfers::upload_queue),
        )
        .add(
            "post",
            "/transfers/uploads/queue/pause",
            post(transfers::pause_uploads),
        )
        .add(
            "post",
            "/transfers/uploads/queue/resume",
            post(transfers::resume_uploads),
        )
        .add(
            "delete",
            "/transfers/{direction}/succeeded",
            delete(transfers::clear_succeeded),
        )
        .add(
            "delete",
            "/transfers/{direction}/failed",
            delete(transfers::clear_failed),
        )
        .add(
            "delete",
            "/transfers/{direction}/finished",
            delete(transfers::clear),
        )
        .add("get", "/streams", get(streams::list))
        .add("post", "/streams", post(streams::start))
        .add("get", "/streams/{id}", get(streams::one))
        .add("delete", "/streams/{id}", delete(streams::cancel))
        .add("post", "/streams/{id}/keep", post(streams::keep))
        .add("get", "/shares", get(shares::status))
        .add("post", "/shares/rescan", post(shares::rescan))
        .add("post", "/shares/roots", post(shares::add_root))
        .add(
            "delete",
            "/shares/roots/{name}",
            delete(shares::remove_root),
        )
        .add("get", "/users/{user}/status", get(users::status))
        .add("get", "/users/{user}/endpoint", get(users::endpoint))
        .add("get", "/users/{user}/info", get(users::info))
        .add("get", "/users/{user}/browse", get(users::browse))
        .add("post", "/users/{user}/directory", post(users::directory))
        .add("get", "/messages", get(chat::conversations))
        .add("get", "/messages/{user}", get(chat::messages))
        .add("post", "/messages/{user}", post(chat::send))
        .add("delete", "/messages/{user}", delete(chat::delete))
        .add("put", "/messages/{user}/read", put(chat::acknowledge))
        .add("get", "/rooms", get(chat::available))
        .add("get", "/rooms/joined", get(chat::joined))
        .add("post", "/rooms/joined/{room}", post(chat::join))
        .add("delete", "/rooms/joined/{room}", delete(chat::leave))
        .add(
            "get",
            "/rooms/joined/{room}/messages",
            get(chat::room_messages),
        )
        .add("post", "/rooms/joined/{room}/messages", post(chat::say))
        .add("get", "/buddies", get(users::buddies))
        .add("post", "/buddies", post(users::add_buddy))
        .add("delete", "/buddies/{value}", delete(users::remove_buddy))
        .add("patch", "/buddies/{value}", patch(users::patch_buddy))
        .add("get", "/bans", get(users::bans))
        .add("post", "/bans", post(users::add_ban))
        .add("delete", "/bans/{value}", delete(users::remove_ban))
        .add("get", "/ignores", get(users::ignores))
        .add("post", "/ignores", post(users::add_ignore))
        .add("delete", "/ignores/{value}", delete(users::remove_ignore))
        .add("get", "/wishlist", get(social::wishlist))
        .add("post", "/wishlist", post(social::add_wish))
        .add("patch", "/wishlist/{query}", patch(social::set_wish))
        .add("delete", "/wishlist/{query}", delete(social::remove_wish))
        .add("get", "/interests", get(social::interests_of))
        .add("post", "/interests", post(social::add_interest))
        .add(
            "delete",
            "/interests/{kind}/{item}",
            delete(social::remove_interest),
        )
        .add("get", "/recommendations", get(social::recommendations))
        .add("get", "/recommendations/{item}", get(social::item_related))
        .add("post", "/session/port-check", post(social::port_check))
        .add("get", "/automation/status", get(automation::status))
        .add("get", "/automation/wants", get(automation::wants))
        .add("post", "/automation/wants", post(automation::add_want))
        .add(
            "patch",
            "/automation/wants/{id}",
            patch(automation::set_want),
        )
        .add(
            "delete",
            "/automation/wants/{id}",
            delete(automation::remove_want),
        )
        .add("get", "/automation/jobs", get(automation::jobs))
        .add("get", "/automation/jobs/{id}", get(automation::job))
        .add(
            "delete",
            "/automation/jobs/{id}",
            delete(automation::remove_job),
        )
        .add(
            "post",
            "/automation/jobs/{id}/retry",
            post(automation::retry),
        )
        .add(
            "post",
            "/automation/jobs/{id}/cancel",
            post(automation::cancel),
        )
        .add("post", "/automation/jobs/{id}/skip", post(automation::skip))
        .add(
            "get",
            "/automation/musicbrainz/releases",
            get(automation::releases),
        )
        .add(
            "get",
            "/automation/musicbrainz/artists",
            get(automation::artists),
        )
        .add("get", "/scripts", get(scripts::list))
        .add("post", "/scripts/reload", post(scripts::reload))
        .add("patch", "/scripts/{name}", patch(scripts::set))
        .add("get", "/settings", get(settings::show))
        .add("patch", "/settings", patch(settings::change))
        .add("get", "/integrations", get(integrations::show))
        .add("put", "/integrations", put(integrations::replace))
        .add(
            "get",
            "/integrations/deliveries",
            get(integrations::deliveries),
        )
        .add(
            "post",
            "/integrations/webhooks/test",
            post(integrations::test),
        )
        .add("post", "/now-playing/preview", post(now_playing::preview))
        .add("post", "/now-playing/say", post(now_playing::say))
        .add("get", "/events", get(settings::events))
        .add("get", "/ws", get(ws::upgrade))
}

/// Every (method, path) the authenticated part of the API serves.
#[must_use]
pub fn route_table() -> Vec<(&'static str, &'static str)> {
    let mut table = routes().into_table();
    table.extend(PUBLIC);
    table
}

/// The routes that need no credentials.
const PUBLIC: [(&str, &str); 2] = [("post", "/session/login"), ("get", "/openapi.yaml")];

async fn openapi() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "application/yaml")], OPENAPI)
}

/// The router for `/api/orf/v1` (not yet nested under the prefix).
pub fn router(daemon: &Arc<Daemon>) -> Router {
    let protected = routes()
        .into_router()
        .layer(axum::middleware::from_fn_with_state(
            daemon.clone(),
            crate::auth::native_layer,
        ));
    Router::new()
        .route("/session/login", post(session::login))
        .route("/openapi.yaml", get(openapi))
        .merge(protected)
        .with_state(daemon.clone())
        .fallback(|| async { (StatusCode::NOT_FOUND, "not found") })
        .layer(axum::middleware::from_fn(json_errors))
}

/// The most of a plain-text error that is taken into its message.
const ERROR_TEXT_MAX: usize = 4096;

/// Turns the errors the framework makes itself (a body or parameter that does not parse, a wrong
/// method, an unknown path) into `{"error": "..."}`, as every other error of this API is.
async fn json_errors(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let response = next.run(request).await;
    let status = response.status();
    let is_json = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("application/json"));
    if !(status.is_client_error() || status.is_server_error()) || is_json {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, ERROR_TEXT_MAX)
        .await
        .unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes).trim().to_owned();
    let message = if text.is_empty() {
        status.canonical_reason().unwrap_or("error").to_owned()
    } else {
        text
    };
    parts.headers.remove(header::CONTENT_TYPE);
    parts.headers.remove(header::CONTENT_LENGTH);
    let mut response = (
        status,
        axum::Json(orf_api::v1::ApiErrorBody { error: message }),
    )
        .into_response();
    // Allow, Retry-After, WWW-Authenticate and the like stay.
    response.headers_mut().extend(parts.headers);
    response
}
