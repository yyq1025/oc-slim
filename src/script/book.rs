//! Keeps the books on a script: which tools it called and which files it changed.

use std::sync::Mutex;

use serde::Serialize;
use serde_json::{Map, Value};
use serde_with::skip_serializing_none;
use tokio::sync::Notify;

use crate::session::message::{Content, Native};

/// The longest text shown of the input of a call, and what is left of it once there was a lot to show.
const LONG: usize = 16_000;
const SHORT: usize = 200;
const BUDGET: usize = 1_000_000;
const MAX_FILES: usize = 50;
const MAX_PATCHES: usize = 200_000;

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Running,
    Completed,
    Error,
    Interrupted,
}

/// A call that a script made.
#[skip_serializing_none]
#[derive(Debug, Clone, Serialize)]
pub struct Row {
    pub tool: String,
    pub status: Status,
    pub input: Option<Value>,
    pub metadata: Option<Value>,
}

#[derive(Default)]
struct Pages {
    rows: Vec<Row>,
    /// How much of the budget is used.
    shown: usize,
    files: Vec<Value>,
    patches: usize,
    /// Pictures and the like that the calls returned.
    pictures: Vec<(usize, Content)>,
}

#[derive(Default)]
pub struct Book {
    pages: Mutex<Pages>,
    pub changed: Notify,
}

/// How JavaScript measures a text.
pub fn length(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The first `limit` characters, if there are more.
pub fn head(text: &str, limit: usize) -> Option<&str> {
    let mut seen = 0;
    let (end, _) = text.char_indices().find(|(_, c)| {
        seen += c.len_utf16();
        seen > limit
    })?;
    Some(&text[..end])
}

/// An input as an object, unless there is nothing to show.
fn shown(input: &Value) -> Option<Value> {
    match input {
        Value::Null => None,
        Value::Object(fields) => (!fields.is_empty()).then(|| input.clone()),
        other => Some(Map::from_iter([("input".to_owned(), other.clone())]).into()),
    }
}

impl Pages {
    fn cap(&mut self, value: &mut Value) {
        match value {
            Value::String(text) => {
                let limit = if self.shown < BUDGET { LONG } else { SHORT };
                let size = length(text);
                self.shown += size.min(limit);
                if let Some(start) = head(text, limit) {
                    *text = format!("{start}… [{} more chars]", size - limit);
                }
            }
            Value::Array(items) => items.iter_mut().for_each(|item| self.cap(item)),
            Value::Object(fields) => fields.values_mut().for_each(|field| self.cap(field)),
            _ => {}
        }
    }
}

impl Book {
    /// Opens a row. Returns its number.
    pub fn begin(&self, tool: &str, input: &Value) -> usize {
        let mut pages = self.pages.lock().unwrap();
        let mut input = shown(input);
        if let Some(input) = &mut input {
            pages.cap(input);
        }
        pages.rows.push(Row { tool: tool.to_owned(), status: Status::Running, input, metadata: None });
        self.changed.notify_one();
        pages.rows.len() - 1
    }

    pub fn end(&self, row: usize, status: Status) {
        self.pages.lock().unwrap().rows[row].status = status;
        self.changed.notify_one();
    }

    /// Adds what the tool says about the call. Clients read it together with the whole input.
    pub fn describe(&self, row: usize, input: &Value, metadata: &Native) {
        let metadata: Native = metadata
            .iter()
            .filter(|(key, _)| *key != "files")
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        if metadata.is_empty() {
            return;
        }
        let (input, metadata) = (shown(input), Value::from(metadata));
        let size = length(&metadata.to_string()) + input.as_ref().map_or(2, |input| length(&input.to_string()));
        let mut pages = self.pages.lock().unwrap();
        if pages.shown + size > BUDGET {
            return;
        }
        pages.shown += size;
        let row = &mut pages.rows[row];
        row.input = input.or(row.input.take());
        row.metadata = Some(metadata);
    }

    /// Takes down the change of a file. Of very many or very long ones only the counts are kept, or nothing.
    pub fn change(&self, mut file: Value) {
        let mut pages = self.pages.lock().unwrap();
        if pages.files.len() >= MAX_FILES {
            return;
        }
        let size = file["patch"].as_str().map_or(0, str::len);
        if pages.patches + size > MAX_PATCHES {
            file.as_object_mut().map(|file| file.shift_remove("patch"));
        } else {
            pages.patches += size;
        }
        pages.files.push(file);
        self.changed.notify_one();
    }

    pub fn keep(&self, row: usize, content: Vec<Content>) {
        let is_picture = |part: &Content| match part {
            Content::File { uri, mime, .. } => uri.starts_with(&format!("data:{mime};base64,")),
            Content::Text { .. } => false,
        };
        let pictures = content.into_iter().filter(is_picture).map(|part| (row, part));
        self.pages.lock().unwrap().pictures.extend(pictures);
    }

    /// Nothing goes on after the end of the script.
    pub fn close(&self) {
        let mut pages = self.pages.lock().unwrap();
        pages
            .rows
            .iter_mut()
            .filter(|row| row.status == Status::Running)
            .for_each(|row| row.status = Status::Interrupted);
    }

    pub fn rows(&self) -> Vec<Row> {
        self.pages.lock().unwrap().rows.clone()
    }

    /// What clients see of the script.
    pub fn metadata(&self) -> Native {
        let pages = self.pages.lock().unwrap();
        let rows = serde_json::to_value(&pages.rows).unwrap_or_default();
        let mut metadata = Native::from_iter([("toolCalls".to_owned(), rows)]);
        if !pages.files.is_empty() {
            metadata.insert("files".to_owned(), pages.files.clone().into());
        }
        metadata
    }

    /// In the order in which the calls were made.
    pub fn pictures(&self) -> Vec<Content> {
        let mut pictures = std::mem::take(&mut self.pages.lock().unwrap().pictures);
        pictures.sort_by_key(|(row, _)| *row);
        pictures.into_iter().map(|(_, part)| part).collect()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn long_inputs_are_cut() {
        let book = Book::default();
        book.begin("a", &json!({"text": "é".repeat(LONG + 5)}));
        book.begin("b", &json!([1]));
        book.begin("c", &json!({}));
        let rows = book.rows();
        assert!(rows[0].input.as_ref().unwrap()["text"].as_str().unwrap().ends_with("é… [5 more chars]"));
        assert_eq!(rows[1].input, Some(json!({"input": [1]})));
        assert_eq!(rows[2].input, None);
    }

    #[test]
    fn many_changes_keep_their_counts() {
        let book = Book::default();
        let file = |size| json!({"file": "a", "additions": 1, "patch": "x".repeat(size)});
        [150_000, 60_000, 40_000].into_iter().for_each(|size| book.change(file(size)));
        let files = &book.metadata()["files"];
        assert!(files[0]["patch"].is_string() && files[1]["patch"].is_null() && files[2]["patch"].is_string());
        assert_eq!(files[1], json!({"file": "a", "additions": 1}));
    }
}
