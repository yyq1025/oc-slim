//! Every change of a session is an event. This is the only place that writes sessions to the database.

use rusqlite::params;
use serde::Serialize;
use serde_json::{Map, Value, json, to_value};
use serde_with::skip_serializing_none;

use super::{AgentId, Metadata, Model, Rules};
use crate::db::Write;
use crate::error::Result;
use crate::event::Event;
use crate::project::Location;

#[skip_serializing_none]
#[derive(Debug, Serialize)]
#[serde(tag = "type", content = "data")]
pub enum Change {
    #[serde(rename = "session.created")]
    Created(Box<Created>),
    #[serde(rename = "session.renamed")]
    Renamed { title: String },
    #[serde(rename = "session.metadata.updated")]
    Metadata { metadata: Metadata },
    #[serde(rename = "session.permissions")]
    Permissions { permissions: Rules },
    #[serde(rename = "session.archived")]
    Archived {},
    #[serde(rename = "session.unarchived")]
    Unarchived {},
    #[serde(rename = "session.agent.selected")]
    Agent { agent: AgentId, previous: Option<AgentId> },
    #[serde(rename = "session.model.selected")]
    Model { model: Model, previous: Option<Model> },
    #[serde(rename = "session.viewed")]
    Viewed { idle: i64 },
    #[serde(rename = "session.deleted")]
    Deleted {},
}

#[skip_serializing_none]
#[derive(Debug, Serialize)]
pub struct Created {
    pub slug: String,
    pub version: &'static str,
    #[serde(rename = "projectID")]
    pub project: String,
    #[serde(rename = "parentID")]
    pub parent: Option<String>,
    pub location: Location,
    pub subpath: String,
    pub title: Option<String>,
    pub agent: Option<AgentId>,
    pub metadata: Option<Metadata>,
    pub permissions: Option<Rules>,
    pub model: Option<Model>,
}

/// Announces `change` and stores what follows from it.
pub fn record(write: &mut Write, id: &str, location: Option<Location>, change: Change) -> Result<()> {
    let version = if matches!(change, Change::Deleted {}) { 2 } else { 1 };
    let mut body = to_value(&change)?;
    let mut data = Map::from_iter([("sessionID".to_owned(), Value::from(id))]);
    if let Value::Object(fields) = body["data"].take() {
        data.extend(fields);
    }
    let event = Event { location, ..Event::new(body["type"].as_str().unwrap_or_default(), data.into()) };
    let (event_id, now) = (event.id.clone(), event.created);
    let seq = write.record(id, version, event)?;

    match change {
        Change::Created(new) => {
            write.execute(
                "INSERT INTO session_v2 (id, project_id, parent_id, slug, directory, path, title, version, metadata,
                                         permission, agent, model, time_created, time_updated)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?13)",
                params![
                    id,
                    new.project,
                    new.parent,
                    new.slug,
                    new.location.directory,
                    new.subpath,
                    new.title,
                    new.version,
                    column(&new.metadata)?,
                    column(&new.permissions)?,
                    new.agent.map(|agent| agent.0),
                    column(&new.model)?,
                    now,
                ],
            )?;
        }
        Change::Renamed { title } => set(write, id, "title", title, now)?,
        Change::Metadata { metadata } => set(write, id, "metadata", to_value(metadata)?, now)?,
        Change::Permissions { permissions } => set(write, id, "permission", to_value(permissions)?, now)?,
        Change::Archived {} => set(write, id, "time_archived", now, now)?,
        Change::Unarchived {} => set(write, id, "time_archived", None::<i64>, now)?,
        Change::Agent { agent, previous } => {
            set(write, id, "agent", &agent.0, now)?;
            let data = json!({"agent": agent, "previous": previous});
            add_message(write, id, "agent-switched", &event_id, seq, now, data)?;
        }
        Change::Model { model, previous } => {
            set(write, id, "model", to_value(&model)?, now)?;
            let data = json!({"model": model, "previous": previous});
            add_message(write, id, "model-switched", &event_id, seq, now, data)?;
        }
        Change::Viewed { idle } => {
            write.execute("UPDATE session_v2 SET time_viewed = ?2 WHERE id = ?1", params![id, idle])?;
        }
        Change::Deleted {} => {
            write.execute("DELETE FROM session_v2 WHERE id = ?1", [id])?;
            write.execute("DELETE FROM event_sequence WHERE aggregate_id = ?1", [id])?;
        }
    }
    Ok(())
}

fn set(write: &Write, id: &str, field: &str, value: impl rusqlite::ToSql, now: i64) -> Result<()> {
    write.execute(
        &format!("UPDATE session_v2 SET {field} = ?2, time_updated = ?3 WHERE id = ?1"),
        params![id, value, now],
    )?;
    Ok(())
}

/// A line in the conversation that comes from an event and takes over its ID.
fn add_message(
    write: &Write,
    session: &str,
    kind: &str,
    event: &str,
    seq: i64,
    now: i64,
    mut data: Value,
) -> Result<()> {
    if let Some(fields) = data.as_object_mut() {
        fields.retain(|_, value| !value.is_null());
        fields.shift_insert(0, "time".to_owned(), json!({"created": now}));
    }
    write.execute(
        "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data)
         VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6)",
        params![event.replacen("evt", "msg", 1), session, kind, seq, now, data],
    )?;
    Ok(())
}

fn column(value: &Option<impl Serialize>) -> Result<Option<Value>> {
    Ok(value.as_ref().map(to_value).transpose()?)
}
