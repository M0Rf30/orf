// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Who may use the API: API keys, signed login tokens (as a bearer token or a cookie with a
//! CSRF token), and a lockout for addresses that keep failing.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, Method, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, Mac};
use orf_api::v1::Role;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::daemon::Daemon;
use crate::error::{ApiError, Native, Slskd};
use crate::time;

pub const SESSION_COOKIE: &str = "orf_session";
pub const CSRF_COOKIE: &str = "orf_csrf";
pub const CSRF_HEADER: &str = "x-csrf-token";
pub const API_KEY_HEADER: &str = "x-api-key";

/// How a request proved who it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// Authentication is off.
    Anonymous,
    ApiKey,
    /// A bearer token.
    Token,
    /// The session cookie.
    Cookie,
}

#[derive(Debug, Clone)]
pub struct Identity {
    pub name: String,
    pub role: Role,
    pub source: Source,
}

impl Identity {
    /// Refuses unless the caller has at least `role`.
    pub fn require(&self, role: Role) -> Result<(), ApiError> {
        if self.role >= role {
            Ok(())
        } else {
            Err(ApiError::forbidden("this needs a higher role"))
        }
    }

    /// Refuses unless the caller logged in (not an API key) and is an administrator.
    pub fn require_login_admin(&self) -> Result<(), ApiError> {
        self.require(Role::Administrator)?;
        if matches!(self.source, Source::ApiKey) {
            return Err(ApiError::forbidden("this needs a login, not an API key"));
        }
        Ok(())
    }
}

struct Failures {
    count: u32,
    first_at: i64,
    locked_until: Option<i64>,
}

/// Failed logins per address.
#[derive(Default)]
pub struct Lockouts {
    map: Mutex<HashMap<IpAddr, Failures>>,
}

impl Lockouts {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<IpAddr, Failures>> {
        self.map.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Seconds left of a lockout, if the address is locked out.
    #[must_use]
    pub fn locked(&self, ip: IpAddr) -> Option<u64> {
        let now = time::now_secs();
        let map = self.map();
        let until = map.get(&ip)?.locked_until?;
        u64::try_from(until - now).ok().filter(|left| *left > 0)
    }

    /// Counts a failure; returns true when this one locks the address.
    pub fn fail(&self, ip: IpAddr, limit: u32, lockout_secs: u64) -> bool {
        if limit == 0 {
            return false;
        }
        let now = time::now_secs();
        let window = i64::try_from(lockout_secs).unwrap_or(i64::MAX);
        let mut map = self.map();
        map.retain(|_, entry| {
            entry
                .locked_until
                .map_or(now - entry.first_at < window, |until| until > now)
        });
        let entry = map.entry(ip).or_insert(Failures {
            count: 0,
            first_at: now,
            locked_until: None,
        });
        entry.count += 1;
        if entry.count >= limit {
            entry.locked_until = Some(now.saturating_add(window));
            return true;
        }
        false
    }

    pub fn clear(&self, ip: IpAddr) {
        self.map().remove(&ip);
    }
}

type HmacSha256 = Hmac<Sha256>;

fn sign(key: &str, data: &str) -> Vec<u8> {
    // HMAC takes a key of any length.
    let Ok(mut mac) = HmacSha256::new_from_slice(key.as_bytes()) else {
        return Vec::new();
    };
    mac.update(data.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

fn same(left: &str, right: &str) -> bool {
    let (left, right) = (
        Sha256::digest(left.as_bytes()),
        Sha256::digest(right.as_bytes()),
    );
    left.ct_eq(&right).into()
}

/// A signed login token (HS256).
pub struct Token {
    pub token: String,
    pub issued_ms: i64,
    pub expires_ms: i64,
}

#[must_use]
pub fn issue_token(daemon: &Daemon, name: &str, role: Role) -> Token {
    let auth = &daemon.settings.auth;
    let issued_ms = time::now_ms();
    let ttl = i64::try_from(auth.jwt_ttl_ms).unwrap_or(i64::MAX);
    let expires_ms = issued_ms.saturating_add(ttl);
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#);
    let claims = json!({
        "name": name,
        "role": match role {
            Role::ReadOnly => "readonly",
            Role::ReadWrite => "readwrite",
            Role::Administrator => "administrator",
        },
        "iat": issued_ms / 1000,
        "nbf": issued_ms / 1000,
        "exp": expires_ms / 1000,
        "iss": "orf",
    });
    let body = URL_SAFE_NO_PAD.encode(claims.to_string());
    let signing = format!("{header}.{body}");
    let signature = URL_SAFE_NO_PAD.encode(sign(&auth.jwt_key, &signing));
    Token {
        token: format!("{signing}.{signature}"),
        issued_ms,
        expires_ms,
    }
}

fn verify_token(daemon: &Daemon, token: &str) -> Option<Identity> {
    let mut parts = token.split('.');
    let (header, body, signature) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let expected = sign(&daemon.settings.auth.jwt_key, &format!("{header}.{body}"));
    let given = URL_SAFE_NO_PAD.decode(signature).ok()?;
    if expected.is_empty() || !bool::from(expected.ct_eq(&given)) {
        return None;
    }
    let claims: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(body).ok()?).ok()?;
    let now = time::now_secs();
    if claims.get("exp")?.as_i64()? <= now || claims.get("nbf")?.as_i64()? > now + 60 {
        return None;
    }
    let role = match claims.get("role")?.as_str()? {
        "readonly" => Role::ReadOnly,
        "readwrite" => Role::ReadWrite,
        "administrator" => Role::Administrator,
        _ => return None,
    };
    Some(Identity {
        name: claims.get("name")?.as_str()?.to_owned(),
        role,
        source: Source::Token,
    })
}

/// The CSRF token that goes with a session token.
#[must_use]
pub fn csrf_for(daemon: &Daemon, token: &str) -> String {
    URL_SAFE_NO_PAD.encode(sign(
        &daemon.settings.auth.jwt_key,
        &format!("csrf:{token}"),
    ))
}

/// Checks a username and password; on success a token of the administrator.
pub fn login(
    daemon: &Daemon,
    ip: IpAddr,
    username: &str,
    password: &str,
) -> Result<(Token, Role), ApiError> {
    let auth = &daemon.settings.auth;
    if let Some(left) = daemon.lockouts.locked(ip) {
        return Err(ApiError::too_many("too many failed logins", Some(left)));
    }
    // Both are compared, so the answer does not tell which one was wrong.
    let user_ok = same(username, &auth.username);
    let password_ok = same(password, &auth.password);
    if !(user_ok && password_ok) {
        if daemon
            .lockouts
            .fail(ip, auth.max_failed_logins, auth.lockout_secs)
        {
            tracing::warn!(%ip, "too many failed logins; the address is locked out");
        }
        return Err(ApiError::unauthorized("invalid credentials"));
    }
    daemon.lockouts.clear(ip);
    Ok((
        issue_token(daemon, &auth.username, Role::Administrator),
        Role::Administrator,
    ))
}

fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|line| line.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find_map(|(key, value)| (key == name).then_some(value))
}

fn query_param(query: Option<&str>, name: &str) -> Option<String> {
    query?
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find_map(|(key, value)| (key == name).then(|| percent_decode(value)))
}

pub(crate) fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        match byte {
            b'%' => {
                let pair = text
                    .get(at + 1..at + 3)
                    .and_then(|hex| u8::from_str_radix(hex, 16).ok());
                if let Some(value) = pair {
                    out.push(value);
                    at += 3;
                    continue;
                }
                out.push(byte);
            }
            b'+' => out.push(b' '),
            other => out.push(other),
        }
        at += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Works out who is calling, or why not.
pub fn authenticate(daemon: &Daemon, ip: IpAddr, request: &Request) -> Result<Identity, ApiError> {
    let auth = &daemon.settings.auth;
    if auth.disabled {
        return Ok(Identity {
            name: "anonymous".to_owned(),
            role: Role::Administrator,
            source: Source::Anonymous,
        });
    }
    if let Some(left) = daemon.lockouts.locked(ip) {
        return Err(ApiError::too_many("too many failed attempts", Some(left)));
    }
    let headers = request.headers();
    let live = request.uri().path().ends_with("/ws");
    let query = request.uri().query();
    let fail = |message: &str| {
        daemon
            .lockouts
            .fail(ip, auth.max_failed_logins, auth.lockout_secs);
        ApiError::unauthorized(message.to_owned())
    };

    let key = headers
        .get(API_KEY_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
        .or_else(|| live.then(|| query_param(query, "api_key")).flatten());
    if let Some(key) = key {
        // Every key is compared, whichever matches, so timing does not tell how close a guess is.
        let found = auth.api_keys.iter().fold(None, |found, entry| {
            if same(&key, &entry.key) {
                Some(entry)
            } else {
                found
            }
        });
        let Some(entry) = found else {
            return Err(fail("invalid API key"));
        };
        if !entry.cidrs.iter().any(|net| net.contains(&ip)) {
            return Err(fail("this API key may not be used from this address"));
        }
        return Ok(Identity {
            name: entry.name.clone(),
            role: entry.role,
            source: Source::ApiKey,
        });
    }

    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| {
            value
                .strip_prefix("Bearer ")
                .or_else(|| value.strip_prefix("bearer "))
        })
        .map(str::trim)
        .map(str::to_owned)
        .or_else(|| live.then(|| query_param(query, "token")).flatten());
    if let Some(token) = bearer {
        return verify_token(daemon, &token).ok_or_else(|| fail("the token is invalid or expired"));
    }

    if let Some(token) = cookie(headers, SESSION_COOKIE) {
        let mut identity =
            verify_token(daemon, token).ok_or_else(|| fail("the session is invalid or expired"))?;
        identity.source = Source::Cookie;
        // A cookie rides along with any request a page makes, so a request that changes
        // something must also carry the CSRF token the login handed to the page's own script.
        if !matches!(
            *request.method(),
            Method::GET | Method::HEAD | Method::OPTIONS
        ) {
            let given = headers
                .get(CSRF_HEADER)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default();
            if !same(given, &csrf_for(daemon, token)) {
                return Err(ApiError::forbidden("the CSRF token is missing or wrong"));
            }
        }
        return Ok(identity);
    }
    Err(ApiError::unauthorized("authentication is required"))
}

/// Who a Subsonic request is: its `apiKey`, or its user with a token (`t` and `s`, the MD5 of the
/// password and the salt) or the password itself (`p`, plain or as `enc:` and hex). The
/// daemon has one account, the one `/api/orf/v1/session/login` takes.
pub fn authenticate_subsonic(
    daemon: &Daemon,
    ip: IpAddr,
    params: &[(String, String)],
) -> Result<Identity, ApiError> {
    use md5::{Digest as _, Md5};

    let auth = &daemon.settings.auth;
    if auth.disabled {
        return Ok(Identity {
            name: "anonymous".to_owned(),
            role: Role::Administrator,
            source: Source::Anonymous,
        });
    }
    if let Some(left) = daemon.lockouts.locked(ip) {
        return Err(ApiError::too_many("too many failed attempts", Some(left)));
    }
    let param = |name: &str| {
        params
            .iter()
            .find_map(|(key, value)| (key == name).then_some(value.as_str()))
    };
    let fail = |message: &str| {
        daemon
            .lockouts
            .fail(ip, auth.max_failed_logins, auth.lockout_secs);
        ApiError::unauthorized(message.to_owned())
    };
    if let Some(key) = param("apiKey") {
        let found = auth.api_keys.iter().fold(None, |found, entry| {
            if same(key, &entry.key) {
                Some(entry)
            } else {
                found
            }
        });
        let Some(entry) = found else {
            return Err(fail("invalid API key"));
        };
        if !entry.cidrs.iter().any(|net| net.contains(&ip)) {
            return Err(fail("this API key may not be used from this address"));
        }
        return Ok(Identity {
            name: entry.name.clone(),
            role: entry.role,
            source: Source::ApiKey,
        });
    }
    let user_ok = param("u").is_some_and(|user| same(user, &auth.username));
    let password_ok = match (param("t"), param("s"), param("p")) {
        (Some(token), Some(salt), _) => {
            let digest = Md5::digest(format!("{}{salt}", auth.password).as_bytes());
            let expected: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
            same(&token.to_ascii_lowercase(), &expected)
        }
        (_, _, Some(password)) => {
            let plain = password
                .strip_prefix("enc:")
                .and_then(|hex| {
                    let bytes: Option<Vec<u8>> = (0..hex.len())
                        .step_by(2)
                        .map(|at| u8::from_str_radix(hex.get(at..at + 2)?, 16).ok())
                        .collect();
                    String::from_utf8(bytes?).ok()
                })
                .unwrap_or_else(|| password.to_owned());
            same(&plain, &auth.password)
        }
        _ => false,
    };
    if user_ok && password_ok {
        daemon.lockouts.clear(ip);
        return Ok(Identity {
            name: auth.username.clone(),
            role: Role::Administrator,
            source: Source::Token,
        });
    }
    Err(fail("wrong username or password"))
}

/// What a method may do: reading needs any role, the rest `ReadWrite`.
fn check_method(identity: &Identity, method: &Method) -> Result<(), ApiError> {
    if matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
        Ok(())
    } else {
        identity.require(Role::ReadWrite)
    }
}

/// The address a request came from; loopback when the server was not told (in tests).
#[must_use]
pub fn client_ip(extensions: &axum::http::Extensions) -> IpAddr {
    extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map_or(IpAddr::from([127, 0, 0, 1]), |info| info.0.ip())
}

async fn gate(daemon: &Daemon, mut request: Request) -> Result<Request, ApiError> {
    let ip = client_ip(request.extensions());
    daemon
        .http_requests
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let identity = authenticate(daemon, ip, &request)?;
    check_method(&identity, request.method())?;
    request.extensions_mut().insert(identity);
    Ok(request)
}

/// The middleware of the native API.
pub async fn native_layer(
    State(daemon): State<Arc<Daemon>>,
    request: Request,
    next: Next,
) -> Response {
    match gate(&daemon, request).await {
        Ok(request) => next.run(request).await,
        Err(error) => Native(error).into_response(),
    }
}

/// The middleware of the slskd API.
pub async fn slskd_layer(
    State(daemon): State<Arc<Daemon>>,
    request: Request,
    next: Next,
) -> Response {
    match gate(&daemon, request).await {
        Ok(request) => next.run(request).await,
        Err(error) => Slskd(error).into_response(),
    }
}

/// `Authorization: Basic` for `/metrics`.
pub fn basic_auth(daemon: &Daemon, ip: IpAddr, headers: &HeaderMap) -> Result<(), ApiError> {
    let metrics = &daemon.settings.metrics;
    if metrics.auth_disabled {
        return Ok(());
    }
    if let Some(left) = daemon.lockouts.locked(ip) {
        return Err(ApiError::too_many("too many failed attempts", Some(left)));
    }
    let credentials = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Basic "))
        .and_then(|encoded| {
            base64::engine::general_purpose::STANDARD
                .decode(encoded.trim())
                .ok()
        })
        .and_then(|bytes| String::from_utf8(bytes).ok());
    let ok = credentials
        .as_deref()
        .and_then(|text| text.split_once(':'))
        .is_some_and(|(user, password)| {
            let user_ok = same(user, &metrics.username);
            let password_ok = same(password, &metrics.password);
            user_ok && password_ok
        });
    if ok {
        daemon.lockouts.clear(ip);
        Ok(())
    } else {
        let auth = &daemon.settings.auth;
        if credentials.is_some() {
            daemon
                .lockouts
                .fail(ip, auth.max_failed_logins, auth.lockout_secs);
        }
        Err(ApiError::unauthorized("metrics need basic authentication"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookies_are_found_among_others() {
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, "a=1; orf_session=tok; b=2".parse().unwrap());
        assert_eq!(cookie(&headers, SESSION_COOKIE), Some("tok"));
        assert_eq!(cookie(&headers, "missing"), None);
    }

    #[test]
    fn query_values_are_decoded() {
        assert_eq!(
            query_param(Some("x=1&api_key=a%2Bb+c"), "api_key").as_deref(),
            Some("a+b c")
        );
    }

    #[test]
    fn lockouts_trip_at_the_limit_and_clear_on_success() {
        let lockouts = Lockouts::default();
        let ip: IpAddr = "10.0.0.1".parse().unwrap();
        assert!(!lockouts.fail(ip, 3, 60));
        assert!(!lockouts.fail(ip, 3, 60));
        assert!(lockouts.fail(ip, 3, 60));
        assert!(lockouts.locked(ip).is_some());
        lockouts.clear(ip);
        assert!(lockouts.locked(ip).is_none());
        assert!(!lockouts.fail(ip, 0, 60), "a limit of zero never locks");
    }
}
