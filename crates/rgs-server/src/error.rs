// SPDX-License-Identifier: AGPL-3.0-or-later
//! Typed API errors. Every failure becomes a stable `code` plus an HTTP status; internal details
//! are logged (without secrets) and never sent to the client.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use rgs_protocol::api::{ConflictBody, ErrorBody, VersionInfo};

#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    #[error("bad request: {0}")]
    BadRequest(String),
    #[error("authentication required")]
    Unauthorized,
    #[error("invalid credentials")]
    InvalidCredentials,
    #[error("forbidden: {0}")]
    Forbidden(&'static str),
    #[error("CSRF token missing or invalid")]
    Csrf,
    #[error("not found")]
    NotFound,
    #[error("unit head moved")]
    Conflict { unit_id: i64, head: Box<VersionInfo> },
    #[error("refused: {0}")]
    Refused(&'static str, String),
    #[error("upload limit reached: {0}")]
    LimitReached(String),
    #[error("too many attempts, locked until {until}")]
    Locked { until: i64 },
    #[error("too many requests")]
    TooManyRequests,
    #[error("payload too large")]
    PayloadTooLarge,
    #[error("internal error: {0}")]
    Internal(String),
}

pub type ApiResult<T> = Result<T, ApiError>;

impl ApiError {
    pub fn internal(e: impl std::fmt::Display) -> Self {
        ApiError::Internal(e.to_string())
    }

    fn parts(&self) -> (StatusCode, &'static str) {
        match self {
            ApiError::BadRequest(_) => (StatusCode::BAD_REQUEST, "bad_request"),
            ApiError::Unauthorized => (StatusCode::UNAUTHORIZED, "unauthorized"),
            ApiError::InvalidCredentials => (StatusCode::UNAUTHORIZED, "invalid_credentials"),
            ApiError::Forbidden(_) => (StatusCode::FORBIDDEN, "forbidden"),
            ApiError::Csrf => (StatusCode::FORBIDDEN, "csrf_failed"),
            ApiError::NotFound => (StatusCode::NOT_FOUND, "not_found"),
            ApiError::Conflict { .. } => (StatusCode::CONFLICT, "conflict"),
            ApiError::Refused(code, _) => (StatusCode::CONFLICT, code),
            ApiError::LimitReached(_) => (StatusCode::INSUFFICIENT_STORAGE, "upload_limit_reached"),
            ApiError::Locked { .. } => (StatusCode::TOO_MANY_REQUESTS, "locked"),
            ApiError::TooManyRequests => (StatusCode::TOO_MANY_REQUESTS, "too_many_requests"),
            ApiError::PayloadTooLarge => (StatusCode::PAYLOAD_TOO_LARGE, "payload_too_large"),
            ApiError::Internal(_) => (StatusCode::INTERNAL_SERVER_ERROR, "internal"),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code) = self.parts();
        if let ApiError::Internal(detail) = &self {
            tracing::error!(%detail, "internal error");
        }
        match self {
            ApiError::Conflict { unit_id, head } => {
                (status, Json(ConflictBody { code: code.into(), message: "the unit's head is not the base version you sent".into(), unit_id, head: *head }))
                    .into_response()
            }
            other => {
                let message = match &other {
                    ApiError::Internal(_) => "internal server error".to_string(),
                    e => e.to_string(),
                };
                (status, Json(ErrorBody { code: code.into(), message })).into_response()
            }
        }
    }
}

impl From<rusqlite::Error> for ApiError {
    fn from(e: rusqlite::Error) -> Self {
        ApiError::Internal(format!("database: {e}"))
    }
}

impl From<std::io::Error> for ApiError {
    fn from(e: std::io::Error) -> Self {
        ApiError::Internal(format!("io: {e}"))
    }
}
