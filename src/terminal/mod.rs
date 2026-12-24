//! Terminals that the user opens beside a session.

pub mod daemon;

use std::path::Path;

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use serde_with::skip_serializing_none;

use crate::error::{Error, Result};
use crate::event::{Bus, Event};
use crate::paths::Paths;
use daemon::{Answer, Daemon, Frames, Lifecycle, Process, Role, Trouble};

const START: &str = "pty_persistent_";
/// If nobody says how large the window is.
const USUAL: Size = Size { cols: 80, rows: 24 };

#[skip_serializing_none]
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Info {
    pub id: String,
    pub title: String,
    pub command: String,
    pub args: Vec<String>,
    pub cwd: String,
    pub status: &'static str,
    pub pid: u32,
    pub exit_code: Option<i64>,
    #[serde(rename = "sessionID")]
    pub session: String,
    #[serialize_always]
    pub user_title: Option<String>,
    #[serialize_always]
    pub foreground_process: Option<String>,
    pub size: Size,
    pub output: Range,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename = "object")]
pub struct Size {
    #[serde(deserialize_with = "crate::input::positive")]
    pub cols: u16,
    #[serde(deserialize_with = "crate::input::positive")]
    pub rows: u16,
}

/// The part of the output that is still there, in bytes from the start.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct Range {
    head: u64,
    tail: u64,
}

#[derive(Debug, Serialize)]
pub struct Snapshot {
    info: Info,
    text: String,
    /// Draws the whole screen again, in base64.
    checkpoint: String,
    cursor: Cursor,
}

#[derive(Debug, Serialize)]
struct Cursor {
    x: u32,
    y: u32,
}

pub struct New {
    pub command: String,
    pub args: Vec<String>,
    pub cwd: String,
    pub title: String,
    pub env: std::collections::BTreeMap<String, String>,
    pub size: Option<Size>,
}

/// How somebody wants to watch a terminal.
pub struct Wish {
    pub attachment: String,
    pub cursor: u64,
    pub role: Role,
    pub takeover: bool,
}

/// Somebody who watches a terminal. What happens comes as frames.
pub struct Attached {
    pub info: Info,
    pub role: Role,
    pub generation: u64,
    pub replay: Value,
    pub end: u64,
    /// What there was before, in base64.
    pub past: String,
    pub frames: Frames,
}

pub struct Terminals {
    daemon: Daemon,
    bus: Bus,
}

impl From<Trouble> for Error {
    fn from(trouble: Trouble) -> Self {
        Self::Unavailable { message: trouble.to_string(), service: "opencode-pty" }
    }
}

fn unexpected() -> Error {
    Trouble::Down("unexpected answer of opencode-pty".to_owned()).into()
}

fn number(id: &str) -> Result<u64> {
    let number = id.strip_prefix(START).and_then(|number| number.parse().ok()).filter(|number| *number > 0);
    number.ok_or_else(|| Error::TerminalNotFound(id.to_owned()))
}

impl Info {
    fn new(process: Process) -> Result<Self> {
        let screen = process.pty.ok_or_else(unexpected)?;
        let mut command = process.command.into_iter();
        let (status, exit_code) = match process.lifecycle {
            Lifecycle::Running => ("running", None),
            Lifecycle::Exited { exit_code } => ("exited", exit_code),
            Lifecycle::Failed => ("exited", None),
        };
        Ok(Self {
            id: format!("{START}{}", process.id),
            title: screen.title,
            command: command.next().unwrap_or_default(),
            args: command.collect(),
            cwd: process.cwd,
            status,
            pid: process.pid.unwrap_or_default(),
            exit_code,
            session: process.group_id,
            user_title: screen.user_title,
            foreground_process: screen.foreground_process,
            size: Size { cols: screen.cols, rows: screen.rows },
            output: Range { head: process.output_head, tail: process.output_tail },
        })
    }
}

impl Terminals {
    pub fn new(paths: &Paths, bus: Bus) -> Self {
        Self { daemon: Daemon::new(paths), bus }
    }

    /// Asks about a terminal that exists.
    async fn ask(&self, id: &str, op: &str, mut request: Value) -> Result<(Answer, Frames)> {
        request["op"] = op.into();
        request["id"] = number(id)?.into();
        match self.daemon.ask(request, false).await {
            Ok(Some(answer)) => Ok(answer),
            Ok(None) => Err(Error::TerminalNotFound(id.to_owned())),
            Err(trouble) => Err(trouble.into()),
        }
    }

    async fn tell(&self, id: &str, op: &str, request: Value) -> Result<()> {
        match self.ask(id, op, request).await?.0 {
            Answer::Ok => Ok(()),
            _ => Err(unexpected()),
        }
    }

    pub async fn list(&self, session: &str) -> Result<Vec<Info>> {
        let list = json!({"op": "list", "mode": "pty"});
        let Some((answer, _)) = self.daemon.ask(list, false).await? else { return Ok(vec![]) };
        let Answer::Processes { processes } = answer else { return Err(unexpected()) };
        processes.into_iter().filter(|process| process.group_id == session).map(Info::new).collect()
    }

    pub async fn get(&self, id: &str) -> Result<Info> {
        let request = json!({"op": "get", "id": number(id)?});
        match self.daemon.ask(request, false).await {
            Ok(Some((Answer::Process { process }, _))) if process.pty.is_some() => Info::new(process),
            Ok(Some((Answer::Process { .. }, _)) | None) | Err(Trouble::Refused(_)) => {
                Err(Error::TerminalNotFound(id.to_owned()))
            }
            Ok(_) => Err(unexpected()),
            Err(trouble) => Err(trouble.into()),
        }
    }

    pub async fn create(&self, session: &str, new: New) -> Result<Info> {
        // The program would quietly use the home folder instead.
        if !Path::new(&new.cwd).is_dir() {
            let message = format!("cwd is not a directory: {}", new.cwd);
            return Err(Error::Invalid { message, kind: Some("invalid_cwd"), field: Some("cwd") });
        }
        let size = new.size.unwrap_or(USUAL);
        let create = json!({
            "op": "create_pty",
            "program": new.command,
            "args": new.args,
            "cwd": new.cwd,
            "title": new.title,
            "group_id": session,
            "env": new.env,
            "cols": size.cols,
            "rows": size.rows,
        });
        let Some((Answer::Created { process }, _)) = self.daemon.ask(create, true).await? else {
            return Err(unexpected());
        };
        let info = Info::new(process)?;
        self.bus.publish(Event::new("persistent-pty.added", json!({"sessionID": session, "terminal": info})));
        Ok(info)
    }

    pub async fn resize(&self, id: &str, size: Size, attachment: Option<String>) -> Result<()> {
        self.get(id).await?;
        self.tell(id, "resize", json!({"attachment_id": attachment, "cols": size.cols, "rows": size.rows})).await
    }

    /// Without a title the one that the shell gives counts again.
    pub async fn rename(&self, id: &str, title: Option<String>) -> Result<Info> {
        self.get(id).await?;
        self.tell(id, "rename", json!({"title": title})).await?;
        let info = self.get(id).await?;
        let about = json!({"sessionID": info.session, "terminal": info});
        self.bus.publish(Event::new("persistent-pty.updated", about));
        Ok(info)
    }

    pub async fn snapshot(&self, id: &str) -> Result<Snapshot> {
        self.get(id).await?;
        let (answer, _) = self.ask(id, "snapshot", json!({})).await?;
        let Answer::Snapshot { process, text, checkpoint_base64, cursor_x, cursor_y } = answer else {
            return Err(unexpected());
        };
        let cursor = Cursor { x: cursor_x, y: cursor_y };
        Ok(Snapshot { info: Info::new(process)?, text, checkpoint: checkpoint_base64, cursor })
    }

    pub async fn remove(&self, id: &str) -> Result<()> {
        let session = self.get(id).await?.session;
        self.tell(id, "terminate", json!({})).await?;
        self.bus.publish(Event::new("persistent-pty.removed", json!({"sessionID": session, "ptyID": id})));
        Ok(())
    }

    /// Closes the terminals of a session that is gone.
    pub async fn remove_all(&self, session: &str) {
        let terminals = match self.list(session).await {
            Ok(terminals) => terminals,
            Err(error) => return tracing::warn!(session, %error, "cannot list the terminals of a deleted session"),
        };
        for terminal in terminals {
            match self.remove(&terminal.id).await {
                Ok(()) | Err(Error::TerminalNotFound(_)) => {}
                Err(error) => tracing::warn!(id = terminal.id, %error, "cannot close a terminal"),
            }
        }
    }

    pub async fn attach(&self, id: &str, wish: &Wish) -> Result<Attached> {
        self.get(id).await?;
        let subscribe = json!({
            "offset": wish.cursor,
            "attachment_id": wish.attachment,
            "role": wish.role,
            "takeover": wish.takeover,
        });
        let (answer, frames) = self.ask(id, "subscribe", subscribe).await?;
        let Answer::Attached {
            process,
            role,
            generation,
            requested_offset,
            available_offset,
            end_offset,
            truncated,
            replay_base64,
        } = answer
        else {
            return Err(unexpected());
        };
        let replay = json!({
            "requestedOffset": requested_offset,
            "availableOffset": available_offset,
            "endOffset": end_offset,
            "truncated": truncated,
        });
        Ok(Attached {
            info: Info::new(process)?,
            role,
            generation,
            replay,
            end: end_offset,
            past: replay_base64,
            frames,
        })
    }

    /// Whoever types gets the control, and the terminal gets the size of their window.
    pub async fn input(&self, id: &str, attachment: &str, size: Size, data: &[u8]) -> Result<()> {
        use base64::Engine;
        let data = base64::prelude::BASE64_STANDARD.encode(data);
        let (cols, rows) = (size.cols, size.rows);
        let input = json!({"attachment_id": attachment, "cols": cols, "rows": rows, "data_base64": data});
        self.tell(id, "input", input).await
    }

    pub async fn control(&self, id: &str, attachment: &str, size: Size) -> Result<()> {
        let control = json!({"attachment_id": attachment, "cols": size.cols, "rows": size.rows});
        self.tell(id, "control", control).await
    }

    pub async fn close(&self) {
        self.daemon.close().await;
    }
}

/// Something that happens in a terminal.
pub enum News {
    Output(bytes::Bytes),
    /// As the clients get it.
    Told(Value),
    /// Its program ended.
    Ended(Value),
}

impl Attached {
    /// Nothing when there is no more to come.
    pub async fn next(&mut self) -> Option<News> {
        loop {
            let frame = self.frames.next().await?.ok()?;
            // Output comes with its place in front: where it starts and where it ends.
            if frame.first() == Some(&0) {
                return Some(News::Output(frame.freeze().slice(17..)));
            }
            let told = match daemon::read(&frame).ok()? {
                Answer::Resized { cols, rows, generation, checkpoint_base64 } => json!({
                    "type": "resized",
                    "cols": cols,
                    "rows": rows,
                    "generation": generation,
                    "checkpoint": checkpoint_base64,
                }),
                Answer::ControllerChanged { attachment_id, generation } => {
                    let mut told = json!({"type": "controller_changed", "generation": generation});
                    if let Some(id) = attachment_id {
                        told["attachmentID"] = id.into();
                    }
                    told
                }
                Answer::TitleChanged { title } => json!({"type": "title_changed", "title": title}),
                Answer::ForegroundProcessChanged { process } => {
                    json!({"type": "foreground_process_changed", "process": process})
                }
                Answer::Exited { exit_code, final_offset } => {
                    let mut told = json!({"type": "exited", "finalOffset": final_offset});
                    if let Some(code) = exit_code {
                        told["exitCode"] = code.into();
                    }
                    return Some(News::Ended(told));
                }
                _ => continue,
            };
            return Some(News::Told(told));
        }
    }
}
