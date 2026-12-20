// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json, http::Extensions};
use orf_api::v1::{LoginRequest, SessionInfo, TokenResponse};

use crate::auth::{self, CSRF_COOKIE, Identity, SESSION_COOKIE};
use crate::daemon::Daemon;
use crate::error::{ApiError, NativeResult};

pub async fn info(State(daemon): State<Arc<Daemon>>) -> Json<SessionInfo> {
    Json(daemon.session_info().await)
}

/// A `Set-Cookie` value; `Secure` when the client reached the daemon over TLS. The cookie is
/// scoped to the URL base, so it does not reach other apps on the same host.
fn cookie_header(
    base: &str,
    name: &str,
    value: &str,
    max_age: i64,
    http_only: bool,
    secure: bool,
) -> Option<HeaderValue> {
    let http_only = if http_only { "; HttpOnly" } else { "" };
    let secure = if secure { "; Secure" } else { "" };
    HeaderValue::from_str(&format!(
        "{name}={value}; Path={base}/; SameSite=Strict; Max-Age={max_age}{http_only}{secure}"
    ))
    .ok()
}

/// Logs in. The token comes back in the body, and as a cookie with its CSRF token in a second
/// cookie a page's script reads and sends back in `X-CSRF-Token`.
pub async fn login(
    State(daemon): State<Arc<Daemon>>,
    extensions: Extensions,
    Json(request): Json<LoginRequest>,
) -> NativeResult<Response> {
    let ip = auth::client_ip(&extensions);
    let (token, role) = auth::login(&daemon, ip, &request.username, &request.password)?;
    let ttl = i64::try_from(daemon.settings.auth.jwt_ttl_ms / 1000).unwrap_or(i64::MAX);
    let csrf = auth::csrf_for(&daemon, &token.token);
    let secure = auth::is_secure(&extensions);
    let base = daemon.settings.base();
    let body = TokenResponse {
        token: token.token.clone(),
        token_type: "Bearer".to_owned(),
        issued_at: token.issued_ms / 1000,
        expires_at: token.expires_ms / 1000,
        name: request.username,
        role,
    };
    let mut response = Json(body).into_response();
    let headers = response.headers_mut();
    for value in [
        cookie_header(base, SESSION_COOKIE, &token.token, ttl, true, secure),
        cookie_header(base, CSRF_COOKIE, &csrf, ttl, false, secure),
    ]
    .into_iter()
    .flatten()
    {
        headers.append(header::SET_COOKIE, value);
    }
    Ok(response)
}

/// Ends the login: the cookies go, and the token stops working, wherever it was copied to.
pub async fn logout(
    State(daemon): State<Arc<Daemon>>,
    Extension(identity): Extension<Identity>,
    extensions: Extensions,
) -> Response {
    if let Some(session) = &identity.session {
        daemon.revoked.revoke(session);
    }
    let secure = auth::is_secure(&extensions);
    let base = daemon.settings.base();
    let mut response = StatusCode::NO_CONTENT.into_response();
    let headers: &mut HeaderMap = response.headers_mut();
    for value in [
        cookie_header(base, SESSION_COOKIE, "", 0, true, secure),
        cookie_header(base, CSRF_COOKIE, "", 0, false, secure),
    ]
    .into_iter()
    .flatten()
    {
        headers.append(header::SET_COOKIE, value);
    }
    response
}

pub async fn connect(State(daemon): State<Arc<Daemon>>) -> NativeResult<Json<SessionInfo>> {
    if !daemon.engine.is_connected() {
        daemon.engine.connect().await.map_err(ApiError::from)?;
    }
    Ok(Json(daemon.session_info().await))
}

/// Ends the session. It stays down until `connect` is called.
pub async fn disconnect(State(daemon): State<Arc<Daemon>>) -> StatusCode {
    daemon.engine.shutdown().await;
    StatusCode::NO_CONTENT
}
