use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};

use super::input::{self, Id, Query};
use crate::error::Result;
use crate::project::Location;
use crate::session::{AgentId, Filter, Model, New, Page, Paging, Update};

pub async fn list(
    State(app): super::State,
    Query(filter): Query<Filter>,
    Query(paging): Query<Paging>,
) -> Result<Json<Page>> {
    Ok(Json(app.sessions.list(filter, paging).await?))
}

pub async fn create(State(app): super::State, input::Json(new): input::Json<New>) -> Result<Json<Value>> {
    let session = app.sessions.create(new, Location::new(&app.here)).await?;
    Ok(Json(json!({"data": session})))
}

pub async fn read(State(app): super::State, Id(id): Id) -> Result<Json<Value>> {
    Ok(Json(json!({"data": app.sessions.get(&id).await?})))
}

pub async fn update(
    State(app): super::State,
    Id(id): Id,
    input::Json(update): input::Json<Update>,
) -> Result<StatusCode> {
    // An empty title asks for a new one.
    let think = update.title.as_deref() == Some("");
    app.sessions.update(id.clone(), update).await?;
    if think {
        app.engine.think_of_title(&id).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

pub async fn delete(State(app): super::State, Id(id): Id) -> Result<StatusCode> {
    app.engine.delete(&app.sessions, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(rename = "object")]
pub struct Agent {
    agent: AgentId,
}

pub async fn agent(State(app): super::State, Id(id): Id, input::Json(body): input::Json<Agent>) -> Result<StatusCode> {
    app.sessions.select_agent(id, body.agent).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(rename = "object")]
pub struct Choice {
    model: Model,
}

pub async fn model(State(app): super::State, Id(id): Id, input::Json(body): input::Json<Choice>) -> Result<StatusCode> {
    app.sessions.select_model(id, body.model).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(rename = "object")]
pub struct View {
    idle: i64,
}

pub async fn view(State(app): super::State, Id(id): Id, input::Json(body): input::Json<View>) -> Result<StatusCode> {
    app.sessions.view(id, body.idle).await?;
    Ok(StatusCode::NO_CONTENT)
}
