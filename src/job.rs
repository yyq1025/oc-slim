//! Work that goes on beside a conversation: commands in the background and subagents. The session that started it is
//! told once it is over. Until then it has a row in the database, so that it is not forgotten when the server dies.

use std::sync::Mutex;

use indexmap::IndexMap;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_util::sync::{CancellationToken, DropGuard};

use crate::error::Result;
use crate::event::Event;
use crate::id;
use crate::shell::{Info, Running};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Work {
    Shell {
        #[serde(rename = "shellID")]
        shell: String,
        command: String,
    },
    Subagent {
        #[serde(rename = "childSessionID")]
        child: String,
        agent: String,
        description: String,
    },
}

#[derive(Debug, Clone)]
pub struct Job {
    /// That of the command, or of the session of the subagent.
    pub id: String,
    /// The session that is told how it ended.
    pub session: String,
    /// The ID of the message that will tell it.
    pub notice: String,
    pub started: i64,
    pub work: Work,
}

/// How a job looks to clients.
#[serde_with::skip_serializing_none]
#[derive(Serialize)]
struct Shown<'a> {
    id: &'a str,
    #[serde(rename = "sessionID")]
    session: &'a str,
    status: &'a str,
    title: &'a str,
    time: Value,
    #[serde(flatten)]
    work: &'a Work,
}

impl Job {
    pub fn command(session: &str, info: &Info) -> Self {
        let work = Work::Shell { shell: info.id.clone(), command: info.command.clone() };
        Self::new(info.id.clone(), session, info.time.started, work)
    }

    pub fn subagent(session: &str, child: &str, agent: &str, description: &str) -> Self {
        let work =
            Work::Subagent { child: child.to_owned(), agent: agent.to_owned(), description: description.to_owned() };
        Self::new(child.to_owned(), session, id::now(), work)
    }

    fn new(id: String, session: &str, started: i64, work: Work) -> Self {
        Self { id, session: session.to_owned(), notice: id::ascending("msg"), started, work }
    }

    pub fn kind(&self) -> &'static str {
        match self.work {
            Work::Shell { .. } => "shell",
            Work::Subagent { .. } => "subagent",
        }
    }

    pub fn title(&self) -> &str {
        match &self.work {
            Work::Shell { command, .. } => command,
            Work::Subagent { description, .. } => description,
        }
    }

    pub fn shown(&self, status: &str, completed: Option<i64>) -> Value {
        let time = match completed {
            Some(completed) => json!({"started": self.started, "completed": completed}),
            None => json!({"started": self.started}),
        };
        let (id, session, title) = (&*self.id, &*self.session, self.title());
        serde_json::to_value(Shown { id, session, status, title, time, work: &self.work }).unwrap_or_default()
    }

    /// Tells clients what became of it.
    pub fn updated(&self, status: &str) -> Event {
        let completed = (status != "running").then(id::now);
        Event::new("experimental.job.updated", json!({"info": self.shown(status, completed)}))
    }

    pub fn save(&self, db: &Connection) -> Result<()> {
        let child = match &self.work {
            Work::Subagent { child, .. } => Some(child),
            Work::Shell { .. } => None,
        };
        // Older rows of opencode keep the owner here, too.
        let mut recovery = serde_json::to_value(&self.work)?;
        recovery[if child.is_some() { "parentSessionID" } else { "sessionID" }] = self.session.as_str().into();
        db.execute(
            "INSERT INTO job (notification_id, id, session_id, child_session_id, kind, title, status, recovery,
                              time_created, time_updated)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'running', ?7, ?8, ?8)",
            params![self.notice, self.id, self.session, child, self.kind(), self.title(), recovery, self.started],
        )?;
        Ok(())
    }

    pub fn forget(&self, db: &Connection) -> Result<()> {
        db.execute("DELETE FROM job WHERE notification_id = ?1", [&self.notice])?;
        Ok(())
    }
}

/// What the last server had not finished, or not told yet. It may have been opencode, which has more kinds of work.
#[derive(Debug, Clone)]
pub struct Left {
    pub id: String,
    pub session: String,
    pub notice: String,
    started: i64,
    status: String,
    output: Option<String>,
    error: Option<String>,
    work: Value,
}

/// What the session is told of it.
pub struct Told {
    pub text: String,
    pub description: String,
    pub metadata: Value,
}

/// Oldest first.
pub fn left_behind(db: &Connection) -> Result<Vec<Left>> {
    let mut statement = db.prepare(
        "SELECT id, session_id, notification_id, time_created, status, output, error, recovery FROM job
         ORDER BY time_created, notification_id",
    )?;
    let rows = statement.query_map([], |row| {
        Ok(Left {
            id: row.get(0)?,
            session: row.get(1)?,
            notice: row.get(2)?,
            started: row.get(3)?,
            status: row.get(4)?,
            output: row.get(5)?,
            error: row.get(6)?,
            work: row.get(7)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

impl Left {
    /// The subagent, if it has to go on.
    pub fn subagent(&self) -> Option<Job> {
        let work = serde_json::from_value(self.work.clone()).ok()?;
        let runs = self.status == "running" && matches!(work, Work::Subagent { .. });
        let (id, session, notice) = (self.id.clone(), self.session.clone(), self.notice.clone());
        runs.then_some(Job { id, session, notice, started: self.started, work })
    }

    pub fn is_subagent(&self) -> bool {
        self.work["kind"] == "subagent"
    }

    /// How it ended. What still ran when the server stopped counts as cancelled. Nothing for work nobody knows.
    pub fn told(&self) -> Option<Told> {
        let work = |key: &str| self.work[key].as_str().unwrap_or_default();
        let runs = self.status == "running";
        let state = if runs { "cancelled" } else { &self.status };
        let said = |running: &str, completed: &str, failed: &str, cancelled: &str| {
            let (said, usual) = match self.status.as_str() {
                "running" => (&None, running),
                "completed" => (&self.output, completed),
                "error" => (&self.error, failed),
                _ => (&None, cancelled),
            };
            said.clone().unwrap_or_else(|| usual.to_owned())
        };
        let id = &self.id;
        let (kind, path) = (work("kind"), work("path"));
        let mut attributes = format!("kind=\"{kind}\" id=\"{id}\" state=\"{state}\"");
        let (body, description, metadata) = match kind {
            "shell" => {
                let command = work("command");
                attributes += &format!(" command=\"{command}\"");
                let restarted = "Command cancelled because the server restarted";
                (
                    said(restarted, "Command completed", "Command failed", "Command cancelled"),
                    command,
                    json!({"source": "shell", "shellID": work("shellID"), "jobID": id, "state": state}),
                )
            }
            "codemode" => {
                let known = self.output.clone().or(self.error.clone()).unwrap_or_else(|| state.to_owned());
                let body = if runs { "Interrupted by server restart.".to_owned() } else { known };
                (body, "Script", json!({"source": "codemode", "jobID": id, "state": state}))
            }
            "image" => {
                let body = said(
                    &format!("Image request for {path} was cancelled because the server restarted."),
                    &format!("Image request finished. Saved image: {path} ({}).", work("model")),
                    &format!("Image request failed for {path}."),
                    &format!("Image request for {path} was cancelled."),
                );
                let metadata = json!({"source": "generate_image", "jobID": id, "state": state, "path": path});
                (body, "Image generation", metadata)
            }
            "video" => {
                let lost = "couldn't be saved after the server restarted: an unexpected recovery error.";
                let body = said(
                    &format!("Video request for {path} {lost}"),
                    &format!("Video request finished. Saved video: {path}."),
                    &format!("Video request failed for {path}."),
                    &format!("Video request for {path} was cancelled."),
                );
                let metadata = json!({"source": "generate_video", "jobID": id, "state": state, "path": path});
                (body, "Video generation", metadata)
            }
            "subagent" => {
                let (child, title, agent) = (work("childSessionID"), work("description"), work("agent"));
                let any = self.output.as_ref().or(self.error.as_ref()).map_or("Subagent cancelled", String::as_str);
                let nothing = "Subagent completed without a text response.";
                let mut body = said(any, nothing, "Subagent failed", any);
                let running: Vec<_> = self.work["outstanding"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|work| line(work, child))
                    .collect();
                if !running.is_empty() {
                    body = format!("{body}\n\nBackground work still running:\n{}", running.join("\n"));
                }
                let shown = if state == "completed" && !running.is_empty() { "running" } else { state };
                attributes =
                    format!("kind=\"subagent\" sessionID=\"{child}\" state=\"{shown}\" description=\"{title}\"");
                (body, title, json!({"source": "subagent", "childID": child, "agent": agent, "state": state}))
            }
            _ => return None,
        };
        Some(Told { text: result(&attributes, &body), description: description.to_owned(), metadata })
    }
}

/// Work of opencode in one line, and where it runs unless that is `owner`.
pub fn line(work: &Value, owner: &str) -> Option<String> {
    let text = |key: &str| Some(work[key].as_str()?.split_whitespace().collect::<Vec<_>>().join(" "));
    let place = match work["sessionID"].as_str() {
        Some(session) if session != owner => format!(", in {session}"),
        _ => String::new(),
    };
    Some(match work["kind"].as_str()? {
        "codemode" => format!("- Code Mode script ({}{place})", text("jobID")?),
        "shell" => format!("- shell ({}{place}): {}", text("shellID")?, text("command")?),
        "image" => format!("- image ({}{place}): {}", text("model")?, text("path")?),
        "video" => format!("- video ({}{place})", text("path")?),
        "subagent" => {
            format!("- subagent ({}, sessionID: {}): {}", text("agent")?, text("childSessionID")?, text("description")?)
        }
        _ => return None,
    })
}

/// The way results of background work are written for the model.
pub fn result(attributes: &str, body: &str) -> String {
    format!("<background-result {attributes}>\n{body}\n</background-result>")
}

struct Entry {
    job: Job,
    /// The command, if it is one.
    shell: Option<Running>,
    /// Somebody wants it to end.
    cancelled: bool,
    over: CancellationToken,
}

/// A command that a tool is waiting for.
pub struct Awaited {
    pub job: Job,
    pub shell: Running,
    /// Tells the tool not to wait any longer.
    pub moved: CancellationToken,
}

/// A job that is over. Whoever waits for its end goes on when this is dropped, which is when everybody was told.
pub struct Finished {
    pub job: Job,
    /// Whether somebody wanted it to end.
    pub cancelled: bool,
    _over: DropGuard,
}

#[derive(Default)]
pub struct Jobs {
    running: Mutex<IndexMap<String, Entry>>,
    awaited: Mutex<IndexMap<String, Awaited>>,
}

impl Jobs {
    pub fn add(&self, job: Job, shell: Option<Running>) {
        let entry = Entry { job: job.clone(), shell, cancelled: false, over: CancellationToken::new() };
        self.running.lock().unwrap().insert(job.id, entry);
    }

    pub fn is_running(&self, id: &str) -> bool {
        self.running.lock().unwrap().contains_key(id)
    }

    /// Whether somebody wants it to end.
    pub fn is_cancelled(&self, id: &str) -> bool {
        self.running.lock().unwrap().get(id).is_some_and(|entry| entry.cancelled)
    }

    /// Takes a job out because it is over.
    pub fn finish(&self, id: &str) -> Option<Finished> {
        let entry = self.running.lock().unwrap().shift_remove(id)?;
        Some(Finished { job: entry.job, cancelled: entry.cancelled, _over: entry.over.drop_guard() })
    }

    /// Asks a job to end. Returns it, and what is cancelled once the job is over.
    pub fn cancel(&self, id: &str) -> Option<(Job, CancellationToken)> {
        let mut running = self.running.lock().unwrap();
        let entry = running.get_mut(id)?;
        entry.cancelled = true;
        if let Some(shell) = &entry.shell {
            shell.stop();
        }
        Some((entry.job.clone(), entry.over.clone()))
    }

    /// Ends a job without a word to anybody.
    pub fn drop(&self, id: &str) -> Option<Job> {
        let entry = self.running.lock().unwrap().shift_remove(id)?;
        if let Some(shell) = &entry.shell {
            shell.stop();
        }
        entry.over.cancel();
        Some(entry.job)
    }

    pub fn list(&self) -> Vec<Job> {
        self.running.lock().unwrap().values().map(|entry| entry.job.clone()).collect()
    }

    pub fn wait_for(&self, job: Job, shell: Running) -> CancellationToken {
        let moved = CancellationToken::new();
        let awaited = Awaited { job: job.clone(), shell, moved: moved.clone() };
        self.awaited.lock().unwrap().insert(job.id, awaited);
        moved
    }

    /// Whoever takes it decides what becomes of it. The others come too late.
    pub fn take(&self, id: &str) -> Option<Awaited> {
        self.awaited.lock().unwrap().shift_remove(id)
    }

    pub fn take_all(&self, session: &str) -> Vec<Awaited> {
        let mut awaited = self.awaited.lock().unwrap();
        let ids: Vec<_> = awaited.values().filter(|a| a.job.session == session).map(|a| a.job.id.clone()).collect();
        ids.iter().filter_map(|id| awaited.shift_remove(id)).collect()
    }
}
