// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! The HTTP server: both APIs, `/metrics`, the web UI, CORS, under the configured URL base.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use tokio::net::TcpListener;

use crate::daemon::Daemon;
use crate::error::Slskd;
use crate::settings::ServerSettings;
use crate::{auth, metrics, native, slskd, stream, subsonic, web};

async fn prometheus(State(daemon): State<Arc<Daemon>>, request: Request) -> Response {
    let ip = auth::client_ip(request.extensions());
    if let Err(error) = auth::basic_auth(&daemon, ip, request.headers()) {
        let mut response = Slskd(error).into_response();
        if response.status() == StatusCode::UNAUTHORIZED {
            response.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                HeaderValue::from_static("Basic realm=\"orf\""),
            );
        }
        return response;
    }
    match metrics::collect(&daemon).await {
        Ok(all) => {
            let mut response = metrics::prometheus(&all).into_response();
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/plain; version=0.0.4; charset=utf-8"),
            );
            response
        }
        Err(error) => Slskd(error).into_response(),
    }
}

/// Which origin a response answers to.
enum Allowed {
    /// A page of an origin that is listed: it may send credentials.
    Listed(String),
    /// Every origin is allowed: none may send credentials.
    Any,
}

/// Answers the browser's cross-origin rules for the configured origins, and works out who the
/// client is for everything below.
async fn outer(State(daemon): State<Arc<Daemon>>, mut request: Request, next: Next) -> Response {
    let peer = auth::resolve_peer(
        &daemon.settings.trusted_proxies,
        request.extensions(),
        request.headers(),
    );
    request.extensions_mut().insert(peer);
    let configured = &daemon.settings.cors_allowed_origins;
    let wildcard = configured.iter().any(|a| a == "*");
    let origin = request
        .headers()
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok());
    let allowed = origin.and_then(|origin| {
        if configured.iter().any(|a| a == origin) {
            Some(Allowed::Listed(origin.to_owned()))
        } else {
            wildcard.then_some(Allowed::Any)
        }
    });
    let preflight = allowed.is_some() && request.method() == Method::OPTIONS;
    // A page on a public origin reaching a daemon on a private address asks for this on top
    // (Private Network Access).
    let private_network = preflight
        && request
            .headers()
            .get("access-control-request-private-network")
            .is_some_and(|value| value == "true");
    let mut response = if preflight {
        StatusCode::NO_CONTENT.into_response()
    } else {
        next.run(request).await
    };
    let headers: &mut HeaderMap = response.headers_mut();
    // With origins listed, whether the answer carries CORS headers depends on the request's.
    if !configured.is_empty() && !wildcard {
        headers.append(header::VARY, HeaderValue::from_static("Origin"));
    }
    match allowed {
        Some(Allowed::Listed(origin)) => {
            if let Ok(value) = HeaderValue::from_str(&origin) {
                headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, value);
                headers.insert(
                    header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
                    HeaderValue::from_static("true"),
                );
                if wildcard {
                    headers.append(header::VARY, HeaderValue::from_static("Origin"));
                }
            }
        }
        Some(Allowed::Any) => {
            headers.insert(
                header::ACCESS_CONTROL_ALLOW_ORIGIN,
                HeaderValue::from_static("*"),
            );
        }
        None => return response,
    }
    // What a page of another origin may read of the answer, for playback and paging.
    headers.insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static(
            "content-range, accept-ranges, content-length, retry-after, x-orf-progressive, x-total-count",
        ),
    );
    if preflight {
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET, POST, PUT, PATCH, DELETE, OPTIONS"),
        );
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static("authorization, content-type, x-api-key, x-csrf-token"),
        );
        if private_network {
            headers.insert(
                "access-control-allow-private-network",
                HeaderValue::from_static("true"),
            );
        }
    }
    response
}

/// Everything the daemon serves.
pub fn app(daemon: &Arc<Daemon>) -> Router {
    let mut inner = Router::new()
        .nest("/api/orf/v1", native::router(daemon))
        .nest("/api/v0", slskd::router(daemon))
        .nest("/rest", subsonic::router(daemon))
        .merge(stream::router(daemon))
        .merge(crate::relay::hub_routes(daemon));
    let metrics_settings = &daemon.settings.metrics;
    if metrics_settings.enabled {
        let url = if metrics_settings.url.starts_with('/') {
            metrics_settings.url.clone()
        } else {
            format!("/{}", metrics_settings.url)
        };
        inner = inner.merge(
            Router::new()
                .route(&url, get(prometheus))
                .with_state(daemon.clone()),
        );
    }
    // The UI answers whatever no route did.
    let inner = inner.fallback(web::serve);
    let base = daemon.settings.base();
    let routed = if base.is_empty() {
        inner
    } else {
        // `nest` answers `/base/…` but not `/base/`, the address a proxy or a bookmark often
        // has; that is the UI's front page. `/base` itself redirects there, since the page's
        // assets are relative and would otherwise resolve against the host root.
        let slashed = format!("{base}/");
        let target = slashed.clone();
        Router::new()
            .route(&slashed, get(web::serve))
            .route(
                base,
                get(move |uri: axum::http::Uri| {
                    let location = match uri.query() {
                        Some(query) => format!("{target}?{query}"),
                        None => target.clone(),
                    };
                    async move { axum::response::Redirect::permanent(&location) }
                }),
            )
            .nest(base, inner)
    };
    routed.layer(axum::middleware::from_fn_with_state(daemon.clone(), outer))
}

/// Takes the address the settings name, so a port in use is known before anything starts.
pub async fn bind(settings: &ServerSettings) -> std::io::Result<TcpListener> {
    if settings.https.is_some() {
        tracing::warn!("an HTTPS listener is not built in; put a reverse proxy in front for TLS");
    }
    let address = SocketAddr::new(
        settings
            .http_ip
            .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
        settings.http_port,
    );
    let listener = TcpListener::bind(address).await?;
    tracing::info!(%address, "the HTTP API is listening");
    Ok(listener)
}

/// Serves on `listener` until the daemon is told to stop.
pub async fn serve(daemon: Arc<Daemon>, listener: TcpListener) -> std::io::Result<()> {
    let app = app(&daemon);
    let stop = daemon.clone();
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move { stop.stopped().await })
    .await
}
