//! Everything a request can fail with, and how that looks to the client.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use crate::input::Mismatch;

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{problem}")]
    Input { problem: Mismatch, kind: &'static str },
    #[error("{0}")]
    Refused(String),
    #[error("Invalid cursor")]
    Cursor,
    #[error("Session not found: {0}")]
    SessionNotFound(String),
    #[error("Location not found: {0}")]
    LocationNotFound(String),
    #[error("Unsupported content-type: {0}")]
    ContentType(String),
    /// Our own fault. The client only gets a number that is also in the log.
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

macro_rules! internal {
    ($($error:ty),*) => {$(
        impl From<$error> for Error {
            fn from(error: $error) -> Self {
                Self::Internal(error.into())
            }
        }
    )*};
}
internal!(rusqlite::Error, serde_json::Error, std::io::Error);

impl From<tokio_rusqlite::Error<Error>> for Error {
    fn from(error: tokio_rusqlite::Error<Error>) -> Self {
        match error {
            tokio_rusqlite::Error::Error(error) => error,
            _ => Self::Internal(anyhow::anyhow!("the database is closed")),
        }
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let message = self.to_string();
        let (status, body): (StatusCode, Value) = match self {
            Self::Input { kind, .. } => {
                (StatusCode::BAD_REQUEST, json!({"_tag": "InvalidRequestError", "message": message, "kind": kind}))
            }
            Self::Refused(_) => (StatusCode::BAD_REQUEST, json!({"_tag": "InvalidRequestError", "message": message})),
            Self::Cursor => (StatusCode::BAD_REQUEST, json!({"_tag": "InvalidCursorError", "message": message})),
            Self::SessionNotFound(id) => {
                (StatusCode::NOT_FOUND, json!({"_tag": "SessionNotFoundError", "sessionID": id, "message": message}))
            }
            Self::LocationNotFound(directory) => (
                StatusCode::NOT_FOUND,
                json!({"_tag": "LocationNotFoundError", "location": {"directory": directory}, "message": message}),
            ),
            Self::ContentType(_) => return (StatusCode::UNSUPPORTED_MEDIA_TYPE, message).into_response(),
            Self::Internal(error) => {
                let reference = format!("err_{:08x}", rand::random::<u32>());
                tracing::error!(%reference, "{error:?}");
                let message = "Server failed to handle the request. Check server logs for details.";
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    json!({"_tag": "UnknownError", "message": message, "ref": reference}),
                )
            }
        };
        (status, Json(body)).into_response()
    }
}
