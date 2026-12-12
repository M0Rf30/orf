// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! slskd's `/api/v0`, for the tools written against it. The JSON follows slskd's C# types
//! (see `dto`), the status codes and the roles its controllers ask for.

mod application;
pub mod dto;
mod files;
mod messaging;
mod options;
mod search;
mod shares;
mod telemetry;
mod transfers;
mod users;

use std::sync::Arc;

use axum::Router;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::daemon::Daemon;
use crate::error::{ApiError, SlskdResult};
use crate::routes::RouteSet;

pub type Reply = SlskdResult<Response>;

/// A `200` with a JSON body.
pub fn json<T: Serialize>(value: &T) -> Response {
    axum::Json(value).into_response()
}

pub fn empty(status: StatusCode) -> Response {
    status.into_response()
}

/// A GUID as the path wrote it, normalised to the lowercase form the ids use.
pub fn guid(text: &str) -> Result<String, ApiError> {
    Uuid::parse_str(text.trim())
        .map(|id| id.to_string())
        .map_err(|_| ApiError::bad_request(""))
}

/// A query boolean the way ASP.NET reads it: `true` or `false` in any case.
pub fn lenient_bool<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    let text = String::deserialize(deserializer)?;
    match text.trim().to_ascii_lowercase().as_str() {
        "true" | "1" => Ok(true),
        "false" | "0" | "" => Ok(false),
        other => Err(serde::de::Error::custom(format!(
            "'{other}' is not a boolean"
        ))),
    }
}

fn routes() -> RouteSet {
    RouteSet::new()
        // application
        .add("get", "/application", get(application::state))
        .add("delete", "/application", delete(application::shutdown))
        .add("put", "/application", put(application::restart))
        .add("get", "/application/version", get(application::version))
        .add(
            "get",
            "/application/version/latest",
            get(application::latest),
        )
        // session and server
        .add("get", "/session", get(application::check))
        .add("get", "/server", get(application::server))
        .add("put", "/server", put(application::connect))
        .add("delete", "/server", delete(application::disconnect))
        // options
        .add("get", "/options", get(options::current))
        .add("patch", "/options", axum::routing::patch(options::overlay))
        .add("get", "/options/startup", get(options::startup))
        .add("get", "/options/debug", get(options::debug))
        .add("get", "/options/yaml/location", get(options::yaml_location))
        .add("get", "/options/yaml", get(options::yaml))
        .add("put", "/options/yaml", put(options::update_yaml))
        .add(
            "post",
            "/options/yaml/validate",
            post(options::validate_yaml),
        )
        // logs and events
        .add("get", "/logs/live", get(application::live_logs))
        .add("get", "/logs/files", get(application::log_files))
        .add("get", "/logs/files/{filename}", get(application::log_file))
        .add("get", "/events", get(application::events))
        .add("post", "/events/{kind}", post(application::raise_event))
        // searches
        .add("get", "/searches", get(search::list))
        .add("post", "/searches", post(search::start))
        .add("get", "/searches/{id}", get(search::one))
        .add("put", "/searches/{id}", put(search::cancel))
        .add("delete", "/searches/{id}", delete(search::remove))
        .add("get", "/searches/{id}/responses", get(search::responses))
        // transfers
        .add("get", "/transfers/downloads", get(transfers::downloads))
        .add(
            "post",
            "/transfers/downloads/batches",
            post(transfers::enqueue_batch),
        )
        .add(
            "get",
            "/transfers/downloads/batches/{id}",
            get(transfers::batch),
        )
        .add(
            "delete",
            "/transfers/downloads/all/completed",
            delete(transfers::clear_downloads),
        )
        .add(
            "get",
            "/transfers/downloads/{username}",
            get(transfers::downloads_of),
        )
        .add(
            "post",
            "/transfers/downloads/{username}",
            post(transfers::enqueue),
        )
        .add(
            "get",
            "/transfers/downloads/{username}/{id}",
            get(transfers::download),
        )
        .add(
            "delete",
            "/transfers/downloads/{username}/{id}",
            delete(transfers::cancel_download),
        )
        .add(
            "get",
            "/transfers/downloads/{username}/{id}/position",
            get(transfers::position),
        )
        .add("get", "/transfers/uploads", get(transfers::uploads))
        .add(
            "delete",
            "/transfers/uploads/all/completed",
            delete(transfers::clear_uploads),
        )
        .add(
            "get",
            "/transfers/uploads/{username}",
            get(transfers::uploads_of),
        )
        .add(
            "get",
            "/transfers/uploads/{username}/{id}",
            get(transfers::upload),
        )
        .add(
            "delete",
            "/transfers/uploads/{username}/{id}",
            delete(transfers::cancel_upload),
        )
        // users
        .add("get", "/users/{username}/endpoint", get(users::endpoint))
        .add("get", "/users/{username}/browse", get(users::browse))
        .add(
            "get",
            "/users/{username}/browse/status",
            get(users::browse_status),
        )
        .add(
            "post",
            "/users/{username}/directory",
            post(users::directory),
        )
        .add("get", "/users/{username}/info", get(users::info))
        .add("get", "/users/{username}/status", get(users::status))
        // conversations and rooms
        .add("get", "/conversations", get(messaging::conversations))
        .add(
            "get",
            "/conversations/{username}",
            get(messaging::conversation),
        )
        .add(
            "put",
            "/conversations/{username}",
            put(messaging::acknowledge_all),
        )
        .add("post", "/conversations/{username}", post(messaging::send))
        .add(
            "delete",
            "/conversations/{username}",
            delete(messaging::close),
        )
        .add(
            "put",
            "/conversations/{username}/{id}",
            put(messaging::acknowledge),
        )
        .add(
            "get",
            "/conversations/{username}/messages",
            get(messaging::messages),
        )
        .add("get", "/rooms/available", get(messaging::available))
        .add("get", "/rooms/joined", get(messaging::joined))
        .add("post", "/rooms/joined", post(messaging::join))
        .add("get", "/rooms/joined/{room}", get(messaging::room))
        .add("delete", "/rooms/joined/{room}", delete(messaging::leave))
        .add(
            "get",
            "/rooms/joined/{room}/messages",
            get(messaging::room_messages),
        )
        .add(
            "post",
            "/rooms/joined/{room}/messages",
            post(messaging::say),
        )
        .add(
            "post",
            "/rooms/joined/{room}/ticker",
            post(messaging::ticker),
        )
        .add(
            "post",
            "/rooms/joined/{room}/members",
            post(messaging::add_member),
        )
        .add(
            "get",
            "/rooms/joined/{room}/users",
            get(messaging::room_users),
        )
        // relay
        .add("put", "/relay/agent", put(crate::relay::connect_agent))
        .add(
            "delete",
            "/relay/agent",
            delete(crate::relay::disconnect_agent),
        )
        .add(
            "get",
            "/relay/controller/downloads/{token}",
            get(crate::relay::download_file),
        )
        .add(
            "post",
            "/relay/controller/files/{token}",
            post(crate::relay::upload_file),
        )
        .add(
            "post",
            "/relay/controller/shares/{token}",
            post(crate::relay::upload_shares),
        )
        // shares
        .add("get", "/shares", get(shares::list))
        .add("put", "/shares", put(shares::rescan))
        .add("delete", "/shares", delete(shares::cancel_scan))
        .add("get", "/shares/contents", get(shares::contents))
        .add("get", "/shares/{id}", get(shares::one))
        .add("get", "/shares/{id}/contents", get(shares::contents_of))
        // files
        .add("get", "/files/{area}/directories", get(files::list_root))
        .add("get", "/files/{area}/directories/{path}", get(files::list))
        .add(
            "delete",
            "/files/{area}/directories/{path}",
            delete(files::delete_directory),
        )
        .add(
            "delete",
            "/files/{area}/files/{path}",
            delete(files::delete_file),
        )
        // telemetry
        .add("get", "/telemetry/metrics", get(telemetry::metrics))
        .add("get", "/telemetry/metrics/kpis", get(telemetry::kpis))
        .add(
            "get",
            "/telemetry/reports/transfers/summary",
            get(telemetry::summary),
        )
        .add(
            "get",
            "/telemetry/reports/transfers/histogram",
            get(telemetry::histogram),
        )
        .add(
            "get",
            "/telemetry/reports/transfers/leaderboard",
            get(telemetry::leaderboard),
        )
        .add(
            "get",
            "/telemetry/reports/transfers/users/{username}",
            get(telemetry::user),
        )
        .add(
            "get",
            "/telemetry/reports/transfers/exceptions",
            get(telemetry::exceptions),
        )
        .add(
            "get",
            "/telemetry/reports/transfers/exceptions/pareto",
            get(telemetry::pareto),
        )
        .add(
            "get",
            "/telemetry/reports/transfers/directories",
            get(telemetry::directories),
        )
}

/// The routes behind the credentials check.
const PUBLIC: [(&str, &str); 2] = [("get", "/session/enabled"), ("post", "/session")];

/// Every (method, path) `/api/v0` serves.
#[must_use]
pub fn route_table() -> Vec<(&'static str, &'static str)> {
    let mut table = routes().into_table();
    table.extend(PUBLIC);
    table
}

/// The router for `/api/v0`.
pub fn router(daemon: &Arc<Daemon>) -> Router {
    let protected = routes()
        .into_router()
        .layer(axum::middleware::from_fn_with_state(
            daemon.clone(),
            crate::auth::slskd_layer,
        ));
    Router::new()
        .route("/session/enabled", get(application::enabled))
        .route("/session", post(application::login))
        .merge(protected)
        .with_state(daemon.clone())
}
