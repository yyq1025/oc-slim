//! Messages the way opencode has stored them over time. Older ones are brought into today's shape whenever they are read;
//! the database keeps them as they are.

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Map, Value, json};

use crate::error::Result;

type Fields = Map<String, Value>;

/// Brings the data of a message into today's shape.
pub fn upgrade(kind: &str, data: &mut Value) {
    let Some(fields) = data.as_object_mut() else { return };
    if kind == "assistant" {
        rename(fields, "providerState", "native");
        fields.get_mut("content").and_then(Value::as_array_mut).into_iter().flatten().for_each(upgrade_part);
    }
    if kind == "compaction" {
        rename(fields, "providerState", "native");
        // The messages that a summary kept word for word.
        if let Some(Value::String(recent)) = fields.shift_remove("recent")
            && !recent.is_empty()
        {
            let metadata = fields.entry("metadata").or_insert_with(|| json!({}));
            if let Some(metadata) = metadata.as_object_mut() {
                metadata.entry("recent").or_insert(recent.into());
            }
        }
        if let Some(Value::Object(mut context)) = fields.shift_remove("providerContext") {
            let mut messages = context.shift_remove("messages").unwrap_or_default();
            let parts = messages.as_array_mut().into_iter().flatten().filter_map(|message| message.get_mut("content"));
            parts.filter_map(Value::as_array_mut).flatten().for_each(upgrade_media);
            fields.insert("native".to_owned(), json!({"messages": messages}));
        }
    }
}

/// The same for a part of an answer.
pub fn upgrade_part(part: &mut Value) {
    let Some(fields) = part.as_object_mut() else { return };
    match fields.get("type").and_then(Value::as_str) {
        Some("text" | "reasoning") => rename(fields, "state", "native"),
        // The `state` of a tool is something else: how far it is.
        Some("tool") => {
            rename(fields, "providerState", "native");
            if let Some(Value::Object(result)) = fields.shift_remove("providerResultState") {
                let native = fields.entry("native").or_insert_with(|| json!({}));
                if !native.is_object() {
                    *native = json!({});
                }
                native.as_object_mut().into_iter().for_each(|native| native.extend(result.clone()));
            }
        }
        _ => {}
    }
}

fn upgrade_media(part: &mut Value) {
    let Some(fields) = part.as_object_mut() else { return };
    let old = fields.get("type").is_some_and(|kind| kind == "media") && !fields.contains_key("media");
    if old && fields.get("data").is_some_and(Value::is_string) {
        let (data, kind) = (fields.shift_remove("data"), fields.shift_remove("mediaType"));
        fields.insert("media".to_owned(), json!({"source": {"type": "base64", "data": data, "mediaType": kind}}));
    }
}

/// Older messages of a provider's own summary have another name for what only the provider understands.
pub fn upgrade_native(message: &mut Value) {
    let rename = |value: Option<&mut Value>| {
        if let Some(fields) = value.and_then(Value::as_object_mut) {
            rename(fields, "providerMetadata", "native");
        }
    };
    for part in message.get_mut("content").and_then(Value::as_array_mut).into_iter().flatten() {
        rename(part.get_mut("media"));
        rename(Some(part));
    }
    rename(Some(message));
}

/// Gives a field its new name. If both are there, the new one counts.
fn rename(fields: &mut Fields, from: &str, to: &str) {
    if let Some(value) = fields.shift_remove(from) {
        fields.entry(to).or_insert(value);
    }
}

/// Puts files into a message that are stored outside of it. opencode does that with its setting `media_blob`.
pub fn restore(db: &Connection, message: &mut Value) -> Result<()> {
    for file in message.get_mut("files").and_then(Value::as_array_mut).into_iter().flatten() {
        let Some(hash) = reference(file) else { continue };
        let found = load(db, &hash)?;
        let missing = found.is_none().then(|| unavailable(file));
        let Some(fields) = file.as_object_mut() else { continue };
        fields.shift_remove("uri");
        if missing.is_some() {
            fields.insert("mime".to_owned(), "text/plain".into());
        }
        let data = found.or(missing.map(String::into_bytes)).unwrap_or_default();
        fields.insert("data".to_owned(), BASE64_STANDARD.encode(data).into());
    }
    let parts = message.get_mut("content").and_then(Value::as_array_mut).into_iter().flatten();
    let results = parts.filter_map(|part| part.pointer_mut("/state/content")?.as_array_mut());
    for item in results.flatten() {
        let Some(hash) = reference(item) else { continue };
        match load(db, &hash)? {
            Some(data) => {
                let mime = item["mime"].as_str().unwrap_or_default();
                item["uri"] = format!("data:{mime};base64,{}", BASE64_STANDARD.encode(data)).into();
            }
            None => *item = json!({"type": "text", "text": unavailable(item)}),
        }
    }
    Ok(())
}

/// The hash that a file stands for.
fn reference(file: &Value) -> Option<String> {
    let hash = file.get("uri")?.as_str()?.strip_prefix("media:")?;
    let valid = hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit());
    valid.then(|| hash.to_owned())
}

/// Older files are in the database itself, newer ones in a folder next to it.
fn load(db: &Connection, hash: &str) -> Result<Option<Vec<u8>>> {
    let query = "SELECT media_file(hash) FROM blob_v2 WHERE hash = ?1 LIMIT 1";
    let outside: Option<Option<Vec<u8>>> = db.prepare_cached(query)?.query_row([hash], |row| row.get(0)).optional()?;
    if let Some(Some(data)) = outside {
        return Ok(Some(data));
    }
    let query = "SELECT data FROM blob WHERE hash = ?1";
    Ok(db.prepare_cached(query)?.query_row([hash], |row| row.get(0)).optional()?)
}

fn unavailable(file: &Value) -> String {
    let mime = file["mime"].as_str().unwrap_or_default();
    match file["name"].as_str() {
        Some(name) => format!("[media unavailable: {name} ({mime})]"),
        None => format!("[media unavailable: {mime}]"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn older_shapes() {
        let mut answer = json!({"providerState": {"a": 1}, "content": [
            {"type": "text", "text": "hi", "state": {"b": 2}},
            {"type": "reasoning", "text": "", "state": {"b": 2}, "native": {"c": 3}},
            {"type": "tool", "state": {"status": "completed"}, "providerState": {"d": 4}, "providerResultState": {"e": 5}},
        ]});
        upgrade("assistant", &mut answer);
        assert_eq!(
            answer,
            json!({"native": {"a": 1}, "content": [
                {"type": "text", "text": "hi", "native": {"b": 2}},
                {"type": "reasoning", "text": "", "native": {"c": 3}},
                {"type": "tool", "state": {"status": "completed"}, "native": {"d": 4, "e": 5}},
            ]})
        );

        let mut summary = json!({"summary": "s", "recent": "r", "providerContext": {"messages": [
            {"role": "user", "content": [{"type": "media", "mediaType": "image/png", "data": "AA=="}]},
        ]}});
        upgrade("compaction", &mut summary);
        let source = json!({"type": "base64", "data": "AA==", "mediaType": "image/png"});
        let messages = json!([{"role": "user", "content": [{"type": "media", "media": {"source": source}}]}]);
        let wanted = json!({"summary": "s", "metadata": {"recent": "r"}, "native": {"messages": messages}});
        assert_eq!(summary, wanted);
    }
}
