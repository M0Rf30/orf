// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! One error for every handler, rendered in the dialect of the API that raised it: JSON
//! `{"error": …}` for the native API, a plain-text body (as ASP.NET writes it) for slskd's.

use axum::Json;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use orf_api::v1::ApiErrorBody;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError {
    pub status: StatusCode,
    pub message: String,
    /// Seconds to wait, for a 429.
    pub retry_after: Option<u64>,
}

impl ApiError {
    #[must_use]
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            retry_after: None,
        }
    }

    #[must_use]
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    #[must_use]
    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, message)
    }

    #[must_use]
    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, message)
    }

    #[must_use]
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, message)
    }

    #[must_use]
    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, message)
    }

    #[must_use]
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, message)
    }

    #[must_use]
    pub fn too_many(message: impl Into<String>, retry_after: Option<u64>) -> Self {
        Self {
            status: StatusCode::TOO_MANY_REQUESTS,
            message: message.into(),
            retry_after,
        }
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.status, self.message)
    }
}

impl std::error::Error for ApiError {}

impl From<orf_core::Error> for ApiError {
    fn from(error: orf_core::Error) -> Self {
        use orf_core::Error as E;
        let status = match &error {
            E::NotConnected | E::SessionLost(_) | E::Connection(_) => {
                StatusCode::SERVICE_UNAVAILABLE
            }
            E::Timeout(_) => StatusCode::GATEWAY_TIMEOUT,
            E::NotShared { .. } => StatusCode::NOT_FOUND,
            E::Filtered { .. } => StatusCode::BAD_REQUEST,
            E::Transfer(_) | E::Cancelled => StatusCode::CONFLICT,
            E::LoginRejected(_) => StatusCode::BAD_GATEWAY,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Self::new(status, error.to_string())
    }
}

impl From<orf_core::StoreError> for ApiError {
    fn from(error: orf_core::StoreError) -> Self {
        Self::internal(error.to_string())
    }
}

impl From<orf_automation::Error> for ApiError {
    fn from(error: orf_automation::Error) -> Self {
        use orf_automation::Error as E;
        let status = match &error {
            E::NotFound(_) => StatusCode::NOT_FOUND,
            E::Invalid(_) => StatusCode::BAD_REQUEST,
            E::MusicBrainz(_) | E::Service(_) => StatusCode::BAD_GATEWAY,
            E::Store(_) | E::Task(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Self::new(status, error.to_string())
    }
}

impl From<orf_script::Error> for ApiError {
    fn from(error: orf_script::Error) -> Self {
        match error {
            orf_script::Error::NotFound(_) => Self::not_found(error.to_string()),
        }
    }
}

impl From<tokio::task::JoinError> for ApiError {
    fn from(error: tokio::task::JoinError) -> Self {
        Self::internal(format!("a background task failed: {error}"))
    }
}

fn with_retry(mut response: Response, retry_after: Option<u64>) -> Response {
    if let Some(secs) = retry_after
        && let Ok(value) = HeaderValue::from_str(&secs.to_string())
    {
        response.headers_mut().insert(header::RETRY_AFTER, value);
    }
    response
}

/// The native API's error: JSON.
#[derive(Debug)]
pub struct Native(pub ApiError);

impl<E: Into<ApiError>> From<E> for Native {
    fn from(error: E) -> Self {
        Self(error.into())
    }
}

impl IntoResponse for Native {
    fn into_response(self) -> Response {
        let ApiError {
            status,
            message,
            retry_after,
        } = self.0;
        with_retry(
            (status, Json(ApiErrorBody { error: message })).into_response(),
            retry_after,
        )
    }
}

/// slskd's error: the message as text.
#[derive(Debug)]
pub struct Slskd(pub ApiError);

impl<E: Into<ApiError>> From<E> for Slskd {
    fn from(error: E) -> Self {
        Self(error.into())
    }
}

impl IntoResponse for Slskd {
    fn into_response(self) -> Response {
        let ApiError {
            status,
            message,
            retry_after,
        } = self.0;
        let body = if message.is_empty() {
            Response::builder()
                .status(status)
                .body(axum::body::Body::empty())
                .unwrap_or_default()
        } else {
            (status, message).into_response()
        };
        with_retry(body, retry_after)
    }
}

pub type NativeResult<T> = Result<T, Native>;
pub type SlskdResult<T> = Result<T, Slskd>;
