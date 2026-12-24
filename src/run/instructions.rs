//! What the model is told before the conversation: the rules of the project, the date, the folder it works in.
//!
//! The system prompt keeps the first version of each part, so that the provider can reuse what it has read. Whatever
//! changes later is told in the conversation.

use std::path::Path;

use indexmap::IndexMap;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::{Log, Turn};
use crate::config::Entry;
use crate::db::Write;
use crate::error::Result;
use crate::permission::judge;
use crate::session::{Change, Effect};

/// Larger files are certainly not instructions.
const MAX_FILE: u64 = 512 * 1024;
const NAMES: [&str; 2] = ["AGENTS.md", "CLAUDE.md"];

const CODE_MODE: &str = "core/codemode";
const SKILLS: &str = "core/skill-guidance";
const FILES: &str = "core/instructions";
const DATE: &str = "core/date";
const ENVIRONMENT: &str = "core/environment";
const TEMPORARY: &str = "core/temp-dir";
const AGENT: &str = "core/agent";
/// In the order they are told.
const ORDER: [&str; 7] = [CODE_MODE, SKILLS, FILES, DATE, ENVIRONMENT, TEMPORARY, AGENT];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct File {
    path: String,
    content: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Skill {
    id: String,
    name: String,
    description: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Role {
    id: String,
    active: String,
    inactive: String,
    changed: String,
}

type Parts = IndexMap<&'static str, Value>;

/// Every part as it is right now.
pub fn read(turn: &Turn) -> Result<Parts> {
    let mut parts = Parts::new();
    parts.insert(
        CODE_MODE,
        json!({
            "header": include_str!("../agent/prompt/codemode.txt").trim_end(),
            "blocks": [{
                "_tag": "namespace",
                "path": ["opencode"],
                "text": "- opencode // Tools for reading MCP resources.",
            }],
        }),
    );
    let mut skills: Vec<Skill> = serde_json::from_str(include_str!("../agent/skills.json"))?;
    skills.retain(|skill| judge(&turn.rules, &[], "skill", std::slice::from_ref(&skill.id)) != Effect::Deny);
    if !skills.is_empty() {
        parts.insert(SKILLS, serde_json::to_value(skills)?);
    }
    let files = files(turn);
    if !files.is_empty() {
        parts.insert(FILES, serde_json::to_value(files)?);
    }
    parts.insert(DATE, chrono::Local::now().format("%a %b %d %Y").to_string().into());
    let git = if turn.repository.is_some() { "yes" } else { "no" };
    let platform = if cfg!(target_os = "macos") { "darwin" } else { std::env::consts::OS };
    let environment = format!(
        "<env>\n  Working directory: {}\n  Workspace root folder: {}\n  Is directory a git repo: {git}\n  Platform: \
         {platform}\n</env>",
        turn.log.location.directory,
        turn.project.directory.display(),
    );
    parts.insert(ENVIRONMENT, environment.into());
    parts.insert(TEMPORARY, turn.engine.paths.tmp.to_string_lossy().into());
    if let Some(notice) = &turn.agent.notice {
        let role = Role {
            id: turn.agent.id.clone(),
            active: notice.selected.clone(),
            inactive: notice.unselected.clone(),
            changed: notice.selected.clone(),
        };
        parts.insert(AGENT, serde_json::to_value(role)?);
    }
    Ok(parts)
}

/// The user's own instructions, and those of the project from the working folder upwards.
fn files(turn: &Turn) -> Vec<File> {
    let paths = &turn.engine.paths;
    let global = [paths.config.join("AGENTS.md"), paths.home.join(".claude/CLAUDE.md")];
    let mut files: Vec<File> = global.iter().find_map(|path| file(path)).into_iter().collect();
    let here = crate::git::real(Path::new(&turn.log.location.directory));
    let project = crate::git::real(&turn.project.directory);
    if here.starts_with(&project) {
        let top = if here.starts_with(&paths.home) { &paths.home } else { &project };
        for folder in here.ancestors().take_while(|folder| folder.starts_with(top)) {
            files.extend(NAMES.iter().find_map(|name| file(&folder.join(name))));
        }
    }
    let named = turn.entries.iter().filter_map(|entry| match entry {
        Entry::Document { info, .. } => info.instructions.as_ref(),
        Entry::Directory { .. } => None,
    });
    for name in named.flatten() {
        let path = match name.strip_prefix("~/") {
            Some(rest) => paths.home.join(rest),
            None => here.join(name),
        };
        if !files.iter().any(|known| Path::new(&known.path) == path) {
            files.extend(file(&path));
        }
    }
    files
}

fn file(path: &Path) -> Option<File> {
    if !path.metadata().is_ok_and(|info| info.is_file() && info.len() <= MAX_FILE) {
        return None;
    }
    let content = String::from_utf8_lossy(&std::fs::read(path).ok()?).into_owned();
    Some(File { path: path.to_string_lossy().into_owned(), content })
}

fn list(files: &[File]) -> String {
    let one = |file: &File| format!("Instructions from: {}\n{}", file.path, file.content);
    files.iter().map(one).collect::<Vec<_>>().join("\n\n")
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

/// How a part reads in the system prompt.
fn initial(key: &str, value: &Value) -> Result<String> {
    Ok(match key {
        CODE_MODE => {
            let blocks: Vec<_> =
                value["blocks"].as_array().into_iter().flatten().map(|block| text(&block["text"])).collect();
            format!(
                "{}\n\n## Namespaces\n\nA namespace is not a tool. Call `search({{ namespace }})` to find its \
                 tools.\n{}",
                text(&value["header"]),
                blocks.join("\n"),
            )
        }
        SKILLS => {
            let skills: Vec<Skill> = serde_json::from_value(value.clone())?;
            let entry = |skill: Skill| {
                let Skill { id, name, description } = skill;
                format!(
                    "  <skill>\n    <id>{id}</id>\n    <name>{name}</name>\n    <description>{description}\
                     </description>\n  </skill>\n"
                )
            };
            format!(
                "{}\n<available_skills>\n{}</available_skills>",
                include_str!("../agent/prompt/skills.txt").trim_end(),
                skills.into_iter().map(entry).collect::<String>(),
            )
        }
        FILES => list(&serde_json::from_value::<Vec<File>>(value.clone())?),
        DATE => format!("Today's date: {}", text(value)),
        ENVIRONMENT => {
            format!("Here is some useful information about the environment you are running in:\n{}", text(value))
        }
        TEMPORARY => format!(
            "Prefer {} over generic system temporary directories such as /tmp; it is pre-created and approved for \
             external access.",
            text(value)
        ),
        AGENT => text(&value["active"]).to_owned(),
        _ => String::new(),
    })
}

/// How the change of a part is told. Some changes are not worth a word.
fn changed(key: &str, old: Option<&Value>, new: Option<&Value>) -> Result<Option<String>> {
    let Some(new) = new else {
        let gone = match key {
            SKILLS => "Skill guidance is no longer available. Do not use any previously listed skill.".to_owned(),
            FILES => "Previously loaded instructions no longer apply.".to_owned(),
            AGENT => old.map(|old| text(&old["inactive"]).to_owned()).unwrap_or_default(),
            _ => return Ok(None),
        };
        return Ok(Some(gone));
    };
    let Some(old) = old else { return initial(key, new).map(Some) };
    Ok(match key {
        SKILLS => Some(format!(
            "The available skills have changed. This list supersedes the previous available skills list.\n{}",
            initial(key, new)?
        )),
        FILES => {
            files_changed(&serde_json::from_value::<Vec<File>>(old.clone())?, serde_json::from_value(new.clone())?)
        }
        DATE => Some(format!("Today's date is now: {}", text(new))),
        ENVIRONMENT => Some(format!("The environment you are running in is now:\n{}", text(new))),
        AGENT => {
            let (old, new): (Role, Role) = (serde_json::from_value(old.clone())?, serde_json::from_value(new.clone())?);
            match (old.id == new.id, old.active == new.active) {
                (false, _) => Some(format!("{}\n\n{}", old.inactive, new.active)),
                (true, true) => None,
                (true, false) => Some(new.changed),
            }
        }
        _ => Some(initial(key, new)?),
    })
}

fn files_changed(old: &[File], new: Vec<File>) -> Option<String> {
    let find = |files: &[File], path: &str| files.iter().find(|file| file.path == path).cloned();
    let gone = old.iter().filter(|file| find(&new, &file.path).is_none());
    let mut parts: Vec<_> = gone.map(|file| format!("The instructions from {} no longer apply.", file.path)).collect();
    let (known, added): (Vec<_>, Vec<_>) = new.iter().partition(|file| find(old, &file.path).is_some());
    parts.extend(
        added.into_iter().map(|file| format!("New instructions apply from:\n{}", list(std::slice::from_ref(file)))),
    );
    for file in known {
        let before = find(old, &file.path)?;
        if before.content == file.content {
            continue;
        }
        let diff = similar::TextDiff::from_lines(&before.content, &file.content).unified_diff().to_string();
        let diff =
            format!("The instructions from {} changed. Here's the diff:\n```diff\n{}\n```", file.path, diff.trim_end());
        let whole = format!("The instructions changed:\n{}", list(std::slice::from_ref(file)));
        parts.push(if diff.len() < whole.len() { diff } else { whole });
    }
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

/// The same value always gets the same hash, in whatever order its fields come.
fn hash(value: &Value) -> String {
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Object(fields) => {
                let mut fields: Vec<_> = fields.iter().map(|(key, value)| (key.clone(), sorted(value))).collect();
                fields.sort_by(|(a, _), (b, _)| a.cmp(b));
                fields.into_iter().collect()
            }
            Value::Array(items) => items.iter().map(sorted).collect(),
            other => other.clone(),
        }
    }
    let digest = Sha256::digest(sorted(value).to_string());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn state(db: &Connection, session: &str, column: &str) -> Result<Option<Map<String, Value>>> {
    let query = format!("SELECT {column} FROM instruction_state WHERE session_id = ?1");
    let found: Option<Value> = db.prepare_cached(&query)?.query_row([session], |row| row.get(0)).optional()?;
    Ok(found.map(serde_json::from_value).transpose()?)
}

fn blob(db: &Connection, hash: &Value) -> Result<Value> {
    let mut statement = db.prepare_cached("SELECT value FROM instruction_blob WHERE hash = ?1")?;
    Ok(statement.query_row([text(hash)], |row| row.get(0))?)
}

/// Compares the parts with what the model knows, and tells what is new.
pub fn update(write: &mut Write, log: &Log, parts: &Parts) -> Result<()> {
    let known = state(write, &log.session, "current_values")?;
    let initial = known.is_none();
    let known = known.unwrap_or_default();
    let mut delta = Map::new();
    let mut texts = vec![];
    for key in ORDER {
        let (old, new) = (known.get(key), parts.get(key));
        let hash = new.map(hash);
        if old.map(text) == hash.as_deref() {
            continue;
        }
        if let (Some(new), Some(hash)) = (new, &hash) {
            write
                .prepare_cached("INSERT INTO instruction_blob (hash, value) VALUES (?1, ?2) ON CONFLICT DO NOTHING")?
                .execute(params![hash, json_column(new)])?;
        }
        if !initial {
            let old = old.map(|old| blob(write, old)).transpose()?;
            texts.extend(changed(key, old.as_ref(), new)?);
        }
        delta.insert(key.to_owned(), hash.map_or_else(|| "removed".into(), Value::from));
    }
    if delta.is_empty() && !initial {
        return Ok(());
    }
    let text = (!texts.is_empty()).then(|| texts.join("\n\n"));
    log.record(write, Change::Instructions { delta, text, initial })
}

/// JSON for a column. A bare string would otherwise be stored without its quotes.
fn json_column(value: &Value) -> String {
    value.to_string()
}

/// The parts of the system prompt as they were first told.
pub fn system(db: &Connection, session: &str) -> Result<String> {
    let first = state(db, session, "initial_values")?.unwrap_or_default();
    let parts: Result<Vec<_>> = ORDER
        .iter()
        .filter_map(|key| first.get(*key).filter(|hash| !hash.is_null()).map(|hash| (key, hash)))
        .map(|(key, hash)| initial(key, &blob(db, hash)?))
        .collect();
    Ok(parts?.join("\n\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_ignore_the_order_of_fields() {
        assert_eq!(hash(&json!({"a": 1, "b": [{"c": 2, "d": 3}]})), hash(&json!({"b": [{"d": 3, "c": 2}], "a": 1})));
    }

    #[test]
    fn small_changes_are_told_as_a_diff() {
        let file = |content: String| File { path: "/a".to_owned(), content };
        let long = "line\n".repeat(40);
        let text = files_changed(&[file(long.clone())], vec![file(format!("{long}more\n"))]).unwrap();
        assert!(text.starts_with("The instructions from /a changed.") && text.contains("+more"));
        assert_eq!(files_changed(&[file(long.clone())], vec![file(long)]), None);
    }
}
