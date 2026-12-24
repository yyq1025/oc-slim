//! What there is in a folder: agents, models, commands that run, and approvals that were kept.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};

use super::App;
use super::input::{self, Here, Item, Query};
use crate::agent::{self, Agent};
use crate::error::{Error, Result};
use crate::model::Catalog;
use crate::permission::ChangeSaved;
use crate::project::Location;
use crate::shell;

/// The answers name the folder they are about.
fn at(location: &Location, data: impl Into<Value>) -> Json<Value> {
    Json(json!({"location": location, "data": data.into()}))
}

async fn all_agents(app: &Arc<App>, location: &Location) -> Result<Vec<Agent>> {
    let entries = app.config.entries(&location.directory).await?;
    Ok(agent::all(&entries, &app.engine.paths.home).into_values().collect())
}

pub async fn agents(State(app): super::State, Here(location): Here) -> Result<Json<Value>> {
    let agents = all_agents(&app, &location).await?;
    Ok(at(&location, agents.iter().map(Agent::shown).collect::<Vec<_>>()))
}

pub async fn agent(State(app): super::State, Here(location): Here, Item(id): Item) -> Result<Json<Value>> {
    let agents = all_agents(&app, &location).await?;
    let found = agents.iter().find(|agent| agent.id == id);
    Ok(at(&location, found.ok_or(Error::AgentNotFound(id))?.shown()))
}

pub async fn providers(State(app): super::State, Here(location): Here) -> Result<Json<Value>> {
    let entries = app.config.entries(&location.directory).await?;
    Ok(at(&location, Catalog::new(&entries).providers()))
}

pub async fn provider(State(app): super::State, Here(location): Here, Item(id): Item) -> Result<Json<Value>> {
    let entries = app.config.entries(&location.directory).await?;
    let found = Catalog::new(&entries).providers().into_iter().find(|provider| provider["id"] == id.as_str());
    Ok(at(&location, found.ok_or(Error::ProviderNotFound(id))?))
}

/// The commands that come with the server.
const COMMANDS: [(&str, &str); 3] = [
    ("init", "guided AGENTS.md setup"),
    ("review", "review changes [commit|branch|pr], defaults to uncommitted"),
    ("goal", "keep working until an objective is met [pause|resume|clear]"),
];

pub async fn commands(State(app): super::State, Here(location): Here) -> Result<Json<Value>> {
    app.config.entries(&location.directory).await?;
    Ok(at(&location, COMMANDS.map(|(name, description)| json!({"name": name, "description": description})).to_vec()))
}

/// There are no integrations yet.
pub async fn integrations(State(app): super::State, Here(location): Here) -> Result<Json<Value>> {
    app.config.entries(&location.directory).await?;
    Ok(at(&location, Vec::<Value>::new()))
}

pub async fn forms(State(app): super::State, Here(location): Here) -> Result<Json<Value>> {
    Ok(at(&location, serde_json::to_value(app.engine.forms.list(None, Some(&location)))?))
}

pub async fn shells(State(app): super::State, Here(location): Here) -> Result<Json<Value>> {
    Ok(at(&location, serde_json::to_value(app.engine.shells.running(&location))?))
}

pub async fn shell(State(app): super::State, Here(location): Here, Item(id): Item) -> Result<Json<Value>> {
    let found = app.engine.shells.find(&location, &id)?;
    Ok(at(&location, serde_json::to_value(found.info())?))
}

#[derive(Deserialize)]
pub struct Range {
    #[serde(default, deserialize_with = "crate::session::list::natural")]
    cursor: Option<i64>,
    #[serde(default, deserialize_with = "crate::session::list::positive")]
    limit: Option<i64>,
}

pub async fn output(
    State(app): super::State,
    Here(location): Here,
    Item(id): Item,
    Query(range): Query<Range>,
) -> Result<Json<Value>> {
    let file = app.engine.shells.find(&location, &id)?.info().file;
    let limit = range.limit.unwrap_or(64 * 1024).unsigned_abs();
    let piece = shell::piece(&file, range.cursor.unwrap_or(0).unsigned_abs(), limit).await?;
    Ok(at(&location, serde_json::to_value(piece)?))
}

pub async fn saved(State(app): super::State, Here(location): Here) -> Result<Json<Value>> {
    let project = app.engine.projects.resolve(&location.directory).await?;
    Ok(Json(json!({"data": app.engine.permissions.saved(&project.id).await?})))
}

pub async fn change_saved(
    State(app): super::State,
    Item(id): Item,
    input::Json(change): input::Json<ChangeSaved>,
) -> Result<Json<Value>> {
    Ok(Json(json!({"data": app.engine.permissions.change_saved(id, change).await?})))
}

pub async fn remove_saved(State(app): super::State, Item(id): Item) -> Result<StatusCode> {
    app.engine.permissions.remove_saved(id).await?;
    Ok(StatusCode::NO_CONTENT)
}
