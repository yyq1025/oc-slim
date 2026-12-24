//! Reads the parts of a request and refuses what does not fit.

use axum::extract::{FromRequest, FromRequestParts, RawPathParams, Request};
use axum::http::request::Parts;
use axum::http::{HeaderMap, header};
use percent_encoding::percent_decode_str;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::App;
use crate::error::Error;
use crate::input::{Mismatch, read, read_query};
use crate::project::Location;
use crate::session::{MessageId, SessionId};
use std::sync::Arc;

const MAX_BODY: usize = 64 * 1024 * 1024;

async fn parameter<S: Send + Sync>(parts: &mut Parts, state: &S, name: &str) -> Result<String, Error> {
    let path = RawPathParams::from_request_parts(parts, state).await;
    let path = path.map_err(|error| Error::Refused(error.body_text()))?;
    let found = path.iter().find(|(key, _)| *key == name);
    found.map(|(_, value)| value.to_owned()).ok_or_else(|| Error::Refused(format!("Missing {name}")))
}

/// The session ID in the path.
pub struct Id(pub String);

impl<S: Send + Sync> FromRequestParts<S> for Id {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Error> {
        #[derive(Deserialize)]
        struct Params {
            #[serde(rename = "sessionID")]
            id: SessionId,
        }
        let id = parameter(parts, state, "id").await?;
        let params: Params =
            read(json!({"sessionID": id})).map_err(|problem| Error::Input { problem, kind: "Params" })?;
        Ok(Self(params.id.0))
    }
}

/// The ID of a message in the path.
pub struct Message(pub String);

impl<S: Send + Sync> FromRequestParts<S> for Message {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Error> {
        #[derive(Deserialize)]
        struct Params {
            #[serde(rename = "messageID")]
            id: MessageId,
        }
        let id = parameter(parts, state, "item").await?;
        let params: Params =
            read(json!({"messageID": id})).map_err(|problem| Error::Input { problem, kind: "Params" })?;
        Ok(Self(params.id.0))
    }
}

/// The ID of anything else in the path.
pub struct Item(pub String);

impl<S: Send + Sync> FromRequestParts<S> for Item {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Error> {
        Ok(Self(parameter(parts, state, "item").await?))
    }
}

pub struct Query<T>(pub T);

impl<S: Sync, T: DeserializeOwned> FromRequestParts<S> for Query<T> {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Error> {
        let query = parts.uri.query().unwrap_or_default();
        read_query(query).map(Self).map_err(|problem| Error::Input { problem, kind: "Query" })
    }
}

/// Yes or no in a query.
#[derive(Clone, Copy, PartialEq, Deserialize)]
#[serde(rename = r#""true" | "false""#, rename_all = "lowercase")]
pub enum Flag {
    True,
    False,
}

pub struct Json<T>(pub T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for Json<T> {
    type Rejection = Error;

    async fn from_request(request: Request, _: &S) -> Result<Self, Error> {
        if let Some(kind) = text(request.headers(), header::CONTENT_TYPE.as_str())
            && kind.split(';').next().map(str::trim) != Some("application/json")
        {
            return Err(Error::ContentType(kind.to_owned()));
        }
        let refuse = |problem| Error::Input { problem, kind: "Payload" };
        let bytes = axum::body::to_bytes(request.into_body(), MAX_BODY).await;
        let bytes = bytes.map_err(|error| Error::Refused(error.to_string()))?;
        let value = match bytes.is_empty() {
            true => Value::Null,
            false => {
                serde_json::from_slice(&bytes).map_err(|_| refuse(Mismatch::other("Expected a valid JSON body")))?
            }
        };
        read(value).map(Self).map_err(refuse)
    }
}

/// The folder a request is about.
pub struct Here(pub Location);

impl FromRequestParts<Arc<App>> for Here {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, app: &Arc<App>) -> Result<Self, Error> {
        #[derive(Deserialize)]
        struct Place {
            #[serde(rename = "location[directory]")]
            directory: Option<String>,
        }
        let Query(place) = Query::<Place>::from_request_parts(parts, app).await?;
        let from_header = || {
            let encoded = text(&parts.headers, "x-opencode-directory")?;
            Some(percent_decode_str(encoded).decode_utf8_lossy().into_owned())
        };
        Ok(Self(match place.directory.or_else(from_header) {
            Some(directory) => Location::new(app.here.join(directory)),
            None => Location::new(&app.here),
        }))
    }
}

fn text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok()
}
