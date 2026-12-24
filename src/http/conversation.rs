//! Messages, the inbox, and what the agent waits for.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use serde::Deserialize;
use serde_json::{Value, json};

use super::input::{self, Id, Item, Query};
use crate::error::{Error, Result};
use crate::form::{Answer, New};
use crate::permission::Decision;
use crate::run::{Interrupted, Send};
use crate::session::inbox::{self, Delivery};
use crate::session::list::up_to_200;
use crate::session::message::{self, Cursor, Direction, Order};

const PAGE: i64 = 50;

pub async fn prompt(State(app): super::State, Id(id): Id, input::Json(send): input::Json<Send>) -> Result<Json<Value>> {
    Ok(Json(json!({"data": app.engine.send(&id, send).await?})))
}

#[derive(Deserialize)]
pub struct Interrupt {
    resume: Option<Flag>,
}

#[derive(Clone, Copy, PartialEq, Deserialize)]
#[serde(rename = r#""true" | "false""#, rename_all = "lowercase")]
enum Flag {
    True,
    False,
}

pub async fn interrupt(
    State(app): super::State,
    Id(id): Id,
    Query(query): Query<Interrupt>,
) -> Result<Json<Interrupted>> {
    Ok(Json(app.engine.interrupt(&id, query.resume == Some(Flag::True)).await?))
}

pub async fn active(State(app): super::State) -> Json<Value> {
    Json(json!({"data": app.engine.active()}))
}

pub async fn wait(State(app): super::State, Id(id): Id) -> Result<StatusCode> {
    app.engine.wait(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct Messages {
    order: Option<Order>,
    #[serde(default, deserialize_with = "up_to_200")]
    limit: Option<i64>,
    cursor: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
}

pub async fn messages(State(app): super::State, Id(id): Id, Query(query): Query<Messages>) -> Result<Json<Value>> {
    let cursor = match query.cursor.filter(|cursor| !cursor.is_empty()) {
        Some(_) if query.order.is_some() => {
            return Err(Error::Cursor("Cursor cannot be combined with order"));
        }
        Some(cursor) => {
            let bad = || Error::Cursor("Invalid cursor");
            let json = BASE64_URL_SAFE_NO_PAD.decode(cursor.trim_end_matches('=')).map_err(|_| bad())?;
            Some(serde_json::from_slice::<Cursor>(&json).map_err(|_| bad())?)
        }
        None => None,
    };
    let order = cursor.as_ref().map(|cursor| cursor.order).or(query.order).unwrap_or(Order::Desc);
    let limit = query.limit.unwrap_or(PAGE);
    app.sessions.get(&id).await?;
    let read =
        move |db: &rusqlite::Connection| message::page(db, &id, order, limit, query.kind.as_deref(), cursor.as_ref());
    let messages = app.engine.db.read(read).await?;
    let around = |message: Option<&Value>, direction| -> Result<Option<String>> {
        let Some(id) = message.and_then(|message| message["id"].as_str()) else { return Ok(None) };
        let cursor = Cursor { id: id.to_owned(), order, direction };
        Ok(Some(BASE64_URL_SAFE_NO_PAD.encode(serde_json::to_vec(&cursor)?)))
    };
    let mut neighbours = serde_json::Map::new();
    if let Some(previous) = around(messages.first(), Direction::Previous)? {
        neighbours.insert("previous".to_owned(), previous.into());
    }
    if let Some(next) = around(messages.last(), Direction::Next)? {
        neighbours.insert("next".to_owned(), next.into());
    }
    Ok(Json(json!({"data": messages, "cursor": neighbours})))
}

/// What the model has in front of it.
pub async fn context(State(app): super::State, Id(id): Id) -> Result<Json<Value>> {
    app.sessions.get(&id).await?;
    Ok(Json(json!({"data": app.engine.db.read(move |db| message::all(db, &id)).await?})))
}

pub async fn inbox(State(app): super::State, Id(id): Id) -> Result<Json<Value>> {
    app.sessions.get(&id).await?;
    Ok(Json(json!({"data": app.engine.db.read(move |db| inbox::list(db, &id)).await?})))
}

pub async fn withdraw(State(app): super::State, Id(id): Id, Item(message): Item) -> Result<StatusCode> {
    app.engine.withdraw(&id, message).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(rename = "object")]
pub struct Redeliver {
    delivery: Delivery,
}

pub async fn redeliver(
    State(app): super::State,
    Id(id): Id,
    Item(message): Item,
    input::Json(body): input::Json<Redeliver>,
) -> Result<StatusCode> {
    app.engine.redeliver(&id, message, body.delivery).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn permissions(State(app): super::State, Id(id): Id) -> Result<Json<Value>> {
    app.sessions.get(&id).await?;
    Ok(Json(json!({"data": app.engine.permissions.list(&id)})))
}

pub async fn permission(State(app): super::State, Id(id): Id, Item(request): Item) -> Result<Json<Value>> {
    app.sessions.get(&id).await?;
    Ok(Json(json!({"data": app.engine.permissions.find(&id, &request)?})))
}

#[derive(Deserialize)]
#[serde(rename = "object")]
pub struct Reply {
    decision: Decision,
    message: Option<String>,
}

pub async fn reply(
    State(app): super::State,
    Id(id): Id,
    Item(request): Item,
    input::Json(reply): input::Json<Reply>,
) -> Result<StatusCode> {
    app.sessions.get(&id).await?;
    app.engine.permissions.reply(&id, &request, reply.decision, reply.message).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn forms(State(app): super::State, Id(id): Id) -> Result<Json<Value>> {
    app.sessions.get(&id).await?;
    Ok(Json(json!({"data": app.engine.forms.list(Some(&id), None)})))
}

pub async fn create_form(
    State(app): super::State,
    Id(id): Id,
    input::Json(new): input::Json<New>,
) -> Result<Json<Value>> {
    let location = app.engine.log(&id).await?.location;
    Ok(Json(json!({"data": app.engine.forms.create(&id, location, new)?})))
}

pub async fn form(State(app): super::State, Id(id): Id, Item(form): Item) -> Result<Json<Value>> {
    app.sessions.get(&id).await?;
    Ok(Json(json!({"data": app.engine.forms.find(&id, &form)?})))
}

#[derive(Deserialize)]
#[serde(rename = "object")]
pub struct Filled {
    answer: Answer,
}

pub async fn answer_form(
    State(app): super::State,
    Id(id): Id,
    Item(form): Item,
    input::Json(filled): input::Json<Filled>,
) -> Result<StatusCode> {
    app.sessions.get(&id).await?;
    app.engine.forms.reply(&id, &form, Some(filled.answer))?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn dismiss_form(State(app): super::State, Id(id): Id, Item(form): Item) -> Result<StatusCode> {
    app.sessions.get(&id).await?;
    app.engine.forms.reply(&id, &form, None)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(rename = "object")]
pub struct Command {
    name: String,
}

/// Commands are not there yet, so none is ever found.
pub async fn command(
    State(app): super::State,
    Id(id): Id,
    input::Json(command): input::Json<Command>,
) -> Result<StatusCode> {
    app.sessions.get(&id).await?;
    Err(Error::CommandNotFound(command.name))
}
