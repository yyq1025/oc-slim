//! Messages that wait until the agent takes them. A steering message joins the work at the next step; a queued one waits
//! until the work is done.

use rusqlite::{Connection, Row, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use serde_with::skip_serializing_none;

use super::Metadata;
use crate::error::Result;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Delivery {
    Steer,
    Queue,
}

/// What the user writes.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename = "object")]
pub struct Prompt {
    pub text: String,
    pub metadata: Option<Metadata>,
}

/// A message on its way into the conversation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Item {
    #[serde(rename = "type")]
    pub kind: String,
    pub payload: Value,
    pub delivery: Delivery,
}

#[derive(Debug, Clone, Serialize)]
pub struct Waiting {
    pub id: String,
    #[serde(rename = "sessionID")]
    pub session: String,
    pub time: Value,
    #[serde(flatten)]
    pub item: Item,
}

const COLUMNS: &str = "SELECT id, session_id, type, payload, delivery, time_created FROM session_inbox";

fn waiting(row: &Row) -> rusqlite::Result<Waiting> {
    let delivery = if row.get::<_, String>(4)? == "queue" { Delivery::Queue } else { Delivery::Steer };
    Ok(Waiting {
        id: row.get(0)?,
        session: row.get(1)?,
        item: Item { kind: row.get(2)?, payload: row.get(3)?, delivery },
        time: json!({"created": row.get::<_, i64>(5)?}),
    })
}

/// Everything that waits, oldest first.
pub fn list(db: &Connection, session: &str) -> Result<Vec<Waiting>> {
    let mut statement = db.prepare_cached(&format!("{COLUMNS} WHERE session_id = ?1 ORDER BY enqueued_seq"))?;
    Ok(statement.query_map([session], waiting)?.collect::<Result<_, _>>()?)
}

pub fn find(db: &Connection, id: &str) -> Result<Option<Waiting>> {
    let mut statement = db.prepare_cached(&format!("{COLUMNS} WHERE id = ?1"))?;
    Ok(statement.query_map([id], waiting)?.next().transpose()?)
}

/// What the agent takes next: everything that steers, or else, between turns, the oldest message in the queue.
pub fn next(db: &Connection, session: &str, between_turns: bool) -> Result<Vec<Waiting>> {
    let mut all = list(db, session)?;
    if all.iter().any(|waiting| waiting.item.delivery == Delivery::Steer) {
        all.retain(|waiting| waiting.item.delivery == Delivery::Steer);
        return Ok(all);
    }
    all.truncate(usize::from(between_turns));
    Ok(all)
}

pub(super) fn add(db: &Connection, session: &str, id: &str, item: &Item, seq: i64, now: i64) -> Result<()> {
    db.execute(
        "INSERT INTO session_inbox (id, session_id, type, payload, delivery, enqueued_seq, time_created)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![id, session, item.kind, item.payload, delivery(item.delivery), seq, now],
    )?;
    Ok(())
}

pub(super) fn deliver_as(db: &Connection, id: &str, wanted: Delivery) -> Result<()> {
    db.execute("UPDATE session_inbox SET delivery = ?2 WHERE id = ?1", params![id, delivery(wanted)])?;
    Ok(())
}

pub(super) fn remove(db: &Connection, id: &str) -> Result<()> {
    db.execute("DELETE FROM session_inbox WHERE id = ?1", [id])?;
    Ok(())
}

fn delivery(delivery: Delivery) -> &'static str {
    match delivery {
        Delivery::Steer => "steer",
        Delivery::Queue => "queue",
    }
}
