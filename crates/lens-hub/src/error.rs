use std::fmt;
use std::io;

use lenscore::LensError;

/// Unified error type for `lens-hub` discovery, persistence, HTTP server, and client.
#[derive(Debug)]
pub enum HubError {
    Io(io::Error),
    Json(serde_json::Error),
    Lens(LensError),
    NotFound(String),
    Unauthorized(String),
    BadRequest(String),
    Conflict(String),
    Http { status: u16, message: String },
    Protocol(String),
    Discovery(String),
}

impl HubError {
    /// Maps a domain/hub error into its canonical HTTP status code.
    pub fn status_code(&self) -> u16 {
        match self {
            Self::Unauthorized(_) => 401,
            Self::NotFound(_) => 404,
            Self::BadRequest(_) => 400,
            Self::Conflict(_) => 409,
            Self::Lens(LensError::InvalidTransition { .. }) => 409,
            Self::Lens(LensError::EmptyComment | LensError::InvalidTargetBounds) => 400,
            Self::Http { status, .. } => *status,
            Self::Json(_) => 400,
            Self::Io(_) | Self::Protocol(_) | Self::Discovery(_) => 500,
        }
    }

    /// Stable machine-readable error code string for JSON error responses.
    pub fn error_code(&self) -> &'static str {
        match self {
            Self::Unauthorized(_) => "unauthorized",
            Self::NotFound(_) => "not_found",
            Self::BadRequest(_) => "bad_request",
            Self::Conflict(_) => "conflict",
            Self::Lens(LensError::InvalidTransition { .. }) => "invalid_transition",
            Self::Lens(LensError::EmptyComment) => "empty_comment",
            Self::Lens(LensError::InvalidTargetBounds) => "invalid_target_bounds",
            Self::Json(_) => "invalid_json",
            Self::Http { .. } => "http_error",
            Self::Protocol(_) => "protocol_error",
            Self::Discovery(_) => "discovery_error",
            Self::Io(_) => "io_error",
        }
    }
}

impl fmt::Display for HubError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "io error: {err}"),
            Self::Json(err) => write!(f, "json error: {err}"),
            Self::Lens(err) => write!(f, "{err}"),
            Self::NotFound(msg) => write!(f, "not found: {msg}"),
            Self::Unauthorized(msg) => write!(f, "unauthorized: {msg}"),
            Self::BadRequest(msg) => write!(f, "bad request: {msg}"),
            Self::Conflict(msg) => write!(f, "conflict: {msg}"),
            Self::Http { status, message } => write!(f, "http {status}: {message}"),
            Self::Protocol(msg) => write!(f, "protocol error: {msg}"),
            Self::Discovery(msg) => write!(f, "hub discovery failed: {msg}"),
        }
    }
}

impl std::error::Error for HubError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Json(err) => Some(err),
            Self::Lens(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for HubError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<serde_json::Error> for HubError {
    fn from(value: serde_json::Error) -> Self {
        Self::Json(value)
    }
}

impl From<LensError> for HubError {
    fn from(value: LensError) -> Self {
        Self::Lens(value)
    }
}

impl From<HubError> for io::Error {
    fn from(value: HubError) -> Self {
        match value {
            HubError::Io(err) => err,
            other => io::Error::other(other.to_string()),
        }
    }
}
