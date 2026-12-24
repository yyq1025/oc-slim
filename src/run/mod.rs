//! The agent at work: takes the messages that wait, asks the model, runs its tools, and goes on until nothing is left.
//!
//! At most one execution runs for a session. What has to be done is written to the database first (the doorbell), so
//! that nothing is forgotten when the server dies in between.

mod instructions;
mod request;
mod step;
mod title;

use std::collections::HashMap;
use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use opencode_ai as ai;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::agent::{self, Agent};
use crate::config::{Config, Entry};
use crate::db::{Database, Write};
use crate::error::{Error, Result};
use crate::event::Bus;
use crate::form::Forms;
use crate::git::Repository;
use crate::id;
use crate::model::Catalog;
use crate::paths::Paths;
use crate::permission::Permissions;
use crate::project::{Location, Project, Projects};
use crate::session::change::{Reason, StepEnd, record};
use crate::session::inbox::{self, Delivery, Item, Prompt, Waiting};
use crate::session::message::{self, Problem};
use crate::session::{self, Change, Rule, Session, Sessions};
use crate::shell::Shells;
use crate::snapshot::Snapshots;
use crate::tool::{Definition, Tools};
use step::Outcome;

/// After this many crashes in a row a session is not continued any more. It may well be what crashes the server.
const MAX_RESUMES: i64 = 10;
/// How often a model that is cut off, or says nothing, is asked to go on.
const MAX_NUDGES: u32 = 2;
/// How long the work may take to come to an end when the server stops.
const FAREWELL: Duration = Duration::from_secs(4);

const RESTARTED: &str = "The server restarted while you were working. Continue from where you left off without \
    repeating completed work.";
const TOO_LONG: &str = "Your last response hit the output token limit (stop reason: length). Do not apologize, recap, \
    or repeat yourself. Break the remaining work into smaller pieces.";
const SILENT: &str = "Your previous response had no visible output. Continue and produce a visible response.";

/// Everything the agent works with.
pub struct Engine {
    pub db: Database,
    pub bus: Bus,
    pub paths: Paths,
    pub config: Arc<Config>,
    pub projects: Arc<Projects>,
    pub permissions: Permissions,
    pub forms: Forms,
    pub shells: Arc<Shells>,
    pub snapshots: Snapshots,
    pub tools: Tools,
    client: ai::Client,
    active: Mutex<HashMap<String, Active>>,
    /// Sessions whose title is being thought up.
    titles: Mutex<HashSet<String>>,
    /// Sessions that will be gone in a moment.
    deleting: Mutex<HashSet<String>>,
    shutdown: CancellationToken,
    tasks: TaskTracker,
}

/// A session that is being worked on.
struct Active {
    /// Stops the current execution.
    stop: CancellationToken,
    /// Something new came in the meantime, so have another look before going to rest.
    again: bool,
    finished: CancellationToken,
}

/// Where an execution begins.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Start {
    /// With the messages that wait.
    Fresh,
    /// In the middle of the work that was cut off.
    Continue,
}

/// Why an execution ends early.
enum End {
    Failed(Problem),
    Interrupted,
}

impl<E: Into<Error>> From<E> for End {
    fn from(error: E) -> Self {
        Self::Failed(error.into().into())
    }
}

/// Tells what happens in a session.
#[derive(Clone)]
pub struct Log {
    db: Database,
    pub session: Arc<str>,
    pub location: Location,
}

impl Log {
    pub fn record(&self, write: &mut Write, change: Change) -> Result<()> {
        // It may have been deleted since the work began.
        let exists = write.prepare_cached("SELECT 1 FROM session_v2 WHERE id = ?1")?.exists([&*self.session])?;
        if !exists {
            return Err(Error::SessionNotFound(self.session.to_string()));
        }
        let location = change.is_placed().then(|| self.location.clone());
        record(write, &self.session, location, change)
    }

    pub async fn tell(&self, change: Change) -> Result<()> {
        self.tell_all(vec![change]).await
    }

    /// Several changes that happen together or not at all.
    pub async fn tell_all(&self, changes: Vec<Change>) -> Result<()> {
        let log = self.clone();
        self.db.write(move |write| changes.into_iter().try_for_each(|change| log.record(write, change))).await
    }
}

/// What the agent needs to know for one request. Settings may change between two of them.
pub struct Turn {
    pub engine: Arc<Engine>,
    pub log: Log,
    pub stop: CancellationToken,
    session: Session,
    pub project: Project,
    repository: Option<Repository>,
    entries: Arc<Vec<Entry>>,
    pub agent: Agent,
    catalog: Catalog,
    pub rules: Arc<[Rule]>,
}

#[derive(Debug, Deserialize)]
#[serde(rename = "object")]
pub struct Send {
    id: Option<String>,
    text: String,
    metadata: Option<session::Metadata>,
    delivery: Option<Delivery>,
    /// Whether the agent should start working on it. It does unless told otherwise.
    resume: Option<bool>,
    files: Option<Vec<Value>>,
    agents: Option<Vec<Value>>,
    skills: Option<Vec<Value>>,
}

#[derive(Debug, Serialize)]
pub struct Interrupted {
    interrupted: bool,
}

/// The doorbell of a session says that there is something to do.
fn ring(write: &Write, session: &str, on: bool) -> Result<bool> {
    let rang =
        write.execute("UPDATE session_v2 SET doorbell = ?2 WHERE id = ?1 AND doorbell <> ?2", params![session, on])?;
    Ok(rang > 0)
}

impl Engine {
    pub fn new(db: Database, bus: Bus, paths: Paths, config: Arc<Config>, projects: Arc<Projects>) -> Arc<Self> {
        Arc::new(Self {
            permissions: Permissions::new(db.clone(), bus.clone()),
            forms: Forms::new(bus.clone()),
            shells: Shells::new(bus.clone()),
            snapshots: Snapshots::new(&paths.data, &paths.home),
            tools: Tools::new(&paths),
            client: ai::Client::default_http(),
            active: Mutex::default(),
            titles: Mutex::default(),
            deleting: Mutex::default(),
            shutdown: CancellationToken::new(),
            tasks: TaskTracker::new(),
            db,
            bus,
            paths,
            config,
            projects,
        })
    }

    pub async fn log(&self, id: &str) -> Result<Log> {
        if self.deleting.lock().unwrap().contains(id) {
            return Err(Error::SessionNotFound(id.to_owned()));
        }
        let session = id.to_owned();
        let location = self.db.read(move |db| Ok(session::get(db, &session)?.location)).await?;
        Ok(Log { db: self.db.clone(), session: id.into(), location })
    }

    /// Puts a message into the inbox and wakes the agent. Sending the same ID twice does nothing the second time.
    pub async fn send(self: &Arc<Self>, session: &str, send: Send) -> Result<Waiting> {
        for (name, list) in [("files", &send.files), ("agents", &send.agents), ("skills", &send.skills)] {
            if list.as_ref().is_some_and(|list| !list.is_empty()) {
                return Err(Error::Refused(format!("Messages with {name} are not supported yet")));
            }
        }
        let log = self.log(session).await?;
        let id = send.id.unwrap_or_else(|| id::ascending("msg"));
        let prompt = Prompt { text: send.text, metadata: send.metadata };
        let payload = serde_json::to_value(prompt)?;
        let item = Item { kind: "user".to_owned(), payload, delivery: send.delivery.unwrap_or(Delivery::Steer) };
        let wake = send.resume != Some(false);
        let waiting = self
            .db
            .write(move |write| {
                if let Some(known) = known(write, &log.session, &id)? {
                    return Ok(known);
                }
                log.record(write, Change::Enqueued { id: id.clone(), item })?;
                if wake {
                    ring(write, &log.session, true)?;
                }
                inbox::find(write, &id)?.ok_or_else(|| anyhow::anyhow!("the message is gone").into())
            })
            .await?;
        if wake {
            self.poke(session, Start::Fresh);
        }
        Ok(waiting)
    }

    pub async fn withdraw(&self, session: &str, id: String) -> Result<()> {
        let log = self.log(session).await?;
        self.db
            .write(move |write| match inbox::find(write, &id)? {
                Some(waiting) if *waiting.session == *log.session => log.record(write, Change::Cancelled { id }),
                _ => Ok(()),
            })
            .await
    }

    pub async fn redeliver(self: &Arc<Self>, session: &str, id: String, delivery: Delivery) -> Result<()> {
        let log = self.log(session).await?;
        let changed = self.db.write(move |write| match inbox::find(write, &id)? {
            Some(waiting) if *waiting.session == *log.session => {
                if waiting.item.delivery == delivery {
                    return Ok(false);
                }
                log.record(write, Change::DeliveryChanged { id, delivery })?;
                Ok(true)
            }
            _ => {
                let name = if delivery == Delivery::Steer { "steer" } else { "queue" };
                let message = format!("Pending input cannot change to {name}: {id}");
                Err(Error::Conflict { message, resource: id })
            }
        });
        if changed.await? {
            self.poke(session, Start::Fresh);
        }
        Ok(())
    }

    /// Makes sure that somebody looks at the session.
    fn poke(self: &Arc<Self>, session: &str, start: Start) {
        let mut active = self.active.lock().unwrap();
        if let Some(active) = active.get_mut(session) {
            active.again = true;
            return;
        }
        if self.shutdown.is_cancelled() {
            return;
        }
        let stop = self.shutdown.child_token();
        let entry = Active { stop: stop.clone(), again: false, finished: CancellationToken::new() };
        active.insert(session.to_owned(), entry);
        self.tasks.spawn(self.clone().work(session.to_owned(), stop, start));
    }

    async fn work(self: Arc<Self>, session: String, mut stop: CancellationToken, mut start: Start) {
        loop {
            if let Err(error) = self.execute(&session, &stop, start).await {
                // A deleted session has nothing more to tell.
                if !matches!(error, Error::SessionNotFound(_)) {
                    tracing::error!(session, "{error:?}");
                }
            }
            let mut active = self.active.lock().unwrap();
            let Some(entry) = active.get_mut(&session) else { return };
            if !entry.again || self.shutdown.is_cancelled() {
                entry.finished.cancel();
                active.remove(&session);
                return;
            }
            entry.again = false;
            entry.stop = self.shutdown.child_token();
            (stop, start) = (entry.stop.clone(), Start::Fresh);
        }
    }

    /// One execution, from the first word to the last.
    async fn execute(self: &Arc<Self>, session: &str, stop: &CancellationToken, start: Start) -> Result<()> {
        let log = self.log(session).await?;
        let begin = log.clone();
        let begun = self.db.write(move |write| {
            if !ring(write, &begin.session, false)? && start == Start::Fresh {
                return Ok(false);
            }
            begin.record(write, Change::Started {})?;
            Ok(true)
        });
        if !begun.await? {
            return Ok(());
        }
        let end = match self.drain(&log, stop, start).await {
            Ok(()) => Change::Succeeded {},
            Err(End::Failed(error)) => Change::Failed { error },
            Err(End::Interrupted) => {
                let reason = if self.shutdown.is_cancelled() { Reason::Shutdown } else { Reason::User };
                Change::Interrupted { reason }
            }
        };
        log.tell(end).await
    }

    /// Works until no message waits any more.
    async fn drain(self: &Arc<Self>, log: &Log, stop: &CancellationToken, start: Start) -> Result<(), End> {
        self.settle(log).await?;
        // The number of the next request in this turn; nothing between two turns.
        let mut step = (start == Start::Continue).then_some(1);
        let mut nudges = step::Nudges::default();
        loop {
            let between = step.is_none();
            let session = log.session.clone();
            let waits = self.db.read(move |db| Ok(!inbox::next(db, &session, between)?.is_empty())).await?;
            if between && !waits {
                let session = log.session.clone();
                match self.db.write(move |write| ring(write, &session, false)).await? {
                    true => continue,
                    false => return Ok(()),
                }
            }
            let turn = self.turn(log, stop).await?;
            let parts = instructions::read(&turn)?;
            let promote = log.clone();
            let deliver = self.db.write(move |write| {
                instructions::update(write, &promote, &parts)?;
                let waiting = inbox::next(write, &promote.session, between)?;
                waiting
                    .iter()
                    .try_for_each(|waiting| promote.record(write, Change::Delivered { id: waiting.id.clone() }))?;
                Ok(waiting.len())
            });
            if deliver.await? > 0 {
                step = Some(1);
                nudges = step::Nudges::default();
                self.name(&turn);
            }
            let Some(number) = step else { continue };
            step = match step::run(&turn, number, &mut nudges).await? {
                Outcome::GoOn => Some(number + 1),
                Outcome::Done => None,
            };
        }
    }

    /// Reads everything a request depends on.
    async fn turn(self: &Arc<Self>, log: &Log, stop: &CancellationToken) -> Result<Turn, End> {
        let id = log.session.clone();
        let session = self.db.read(move |db| session::get(db, &id)).await?;
        let entries = self.config.entries(&log.location.directory).await?;
        let project = self.projects.resolve(&log.location.directory).await?;
        let agents = agent::all(&entries, &self.paths.home);
        let wanted = session.agent.as_ref().map(|agent| agent.0.as_str());
        let found = match wanted {
            Some(id) => agents.get(id),
            None => agent::default(&entries, &agents),
        };
        let agent = found.cloned().ok_or_else(|| {
            End::Failed(Problem::new("unknown", format!("Agent not found: {:?}", wanted.unwrap_or("default"))))
        })?;
        let own = session.permissions.iter().flat_map(|rules| &rules.0);
        Ok(Turn {
            rules: agent.permissions.iter().chain(own).cloned().collect(),
            repository: self.projects.repository(&project),
            catalog: Catalog::new(&entries),
            engine: self.clone(),
            log: log.clone(),
            stop: stop.clone(),
            session,
            project,
            entries,
            agent,
        })
    }

    /// Closes what an earlier execution left open when it was cut off.
    async fn settle(&self, log: &Log) -> Result<()> {
        let log = log.clone();
        let settle = move |write: &mut Write| {
            for (message, tool) in message::unsettled(write, &log.session)? {
                let error = Problem::aborted(format!("Tool execution interrupted: {}", tool.name));
                let executed = tool.executed == Some(true);
                let failed = Change::ToolFailed {
                    message,
                    id: tool.id,
                    error,
                    content: None,
                    metadata: None,
                    executed,
                    native: None,
                };
                log.record(write, failed)?;
            }
            if let Some((message, answer)) = message::latest_assistant(write, &log.session)?
                && answer.time.completed.is_none()
            {
                let error = Some(Problem::aborted("Step interrupted"));
                log.record(write, Change::StepFailed(Box::new(StepEnd { message, error, ..StepEnd::default() })))?;
            }
            Ok(())
        };
        self.db.write(settle).await
    }

    /// Stops the work on a session. With `resume` it goes on at once with the messages that wait.
    pub async fn interrupt(self: &Arc<Self>, session: &str, resume: bool) -> Result<Interrupted> {
        let id = self.log(session).await?.session;
        let more = self
            .db
            .write(move |write| {
                let more = resume && !inbox::list(write, &id)?.is_empty();
                ring(write, &id, more)?;
                Ok(more)
            })
            .await?;
        let interrupted = match self.active.lock().unwrap().get(session) {
            Some(active) if !active.stop.is_cancelled() => {
                active.stop.cancel();
                true
            }
            _ => false,
        };
        if more {
            self.poke(session, Start::Fresh);
        }
        Ok(Interrupted { interrupted })
    }

    /// Deletes a session and those that were started from it. The work on them is stopped first, and new messages are
    /// refused from then on, so that nothing is written about a session that is gone.
    pub async fn delete(self: &Arc<Self>, sessions: &Sessions, id: String) -> Result<()> {
        sessions.get(&id).await?;
        let family = sessions.family(&id).await?;
        self.deleting.lock().unwrap().extend(family.iter().cloned());
        for id in &family {
            if let Some(active) = self.active.lock().unwrap().get(id) {
                active.stop.cancel();
            }
        }
        for id in &family {
            let _ = tokio::time::timeout(FAREWELL, self.rest(id)).await;
            self.permissions.reject_all(id);
            self.forms.dismiss_all(id);
        }
        let deleted = sessions.delete(id).await;
        self.deleting.lock().unwrap().retain(|id| !family.contains(id));
        deleted
    }

    /// The sessions that are being worked on.
    pub fn active(&self) -> Value {
        let active = self.active.lock().unwrap();
        active.keys().map(|id| (id.clone(), json!({"type": "running"}))).collect()
    }

    /// Returns when nobody works on the session any more.
    pub async fn wait(&self, session: &str) -> Result<()> {
        self.log(session).await?;
        self.rest(session).await;
        Ok(())
    }

    async fn rest(&self, session: &str) {
        loop {
            let finished = self.active.lock().unwrap().get(session).map(|active| active.finished.clone());
            match finished {
                Some(finished) => finished.cancelled().await,
                None => return,
            }
        }
    }

    /// Continues what the last server left behind.
    pub async fn resume(self: &Arc<Self>) -> Result<()> {
        let found = self.db.read(|db| {
            let mut statement = db.prepare(
                "SELECT id, time_suspended IS NOT NULL, resume_attempts FROM session_v2
                 WHERE time_suspended IS NOT NULL OR doorbell = 1",
            )?;
            let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
            Ok(rows.collect::<Result<Vec<(String, bool, i64)>, _>>()?)
        });
        for (id, claimed, attempts) in found.await? {
            if !claimed {
                self.poke(&id, Start::Fresh);
                continue;
            }
            let log = self.log(&id).await?;
            let given_up = attempts >= MAX_RESUMES;
            if given_up {
                self.settle(&log).await?;
            }
            let write = move |write: &mut Write| {
                if given_up {
                    ring(write, &log.session, false)?;
                    let error =
                        Problem::aborted("Execution was interrupted repeatedly and will not be resumed automatically.");
                    return log.record(write, Change::Failed { error });
                }
                write.execute(
                    "UPDATE session_v2 SET resume_attempts = resume_attempts + 1 WHERE id = ?1",
                    [&*log.session],
                )?;
                let (text, description) = (RESTARTED.to_owned(), Some("Continuing after restart".to_owned()));
                log.record(write, Change::Synthetic { text, description, metadata: Some(json!({"notice": "restart"})) })
            };
            self.db.write(write).await?;
            if !given_up {
                self.poke(&id, Start::Continue);
            }
        }
        Ok(())
    }

    /// Stops everything. The sessions keep their claim, so that the next server goes on with them.
    pub async fn close(&self) {
        self.shutdown.cancel();
        self.tasks.close();
        if tokio::time::timeout(FAREWELL, self.tasks.wait()).await.is_err() {
            tracing::warn!("some work did not end in time");
        }
        self.shells.stop_all();
    }

    fn definitions(&self, turn: &Turn) -> Vec<Definition> {
        self.tools.definitions(&turn.rules, &turn.shell())
    }
}

/// A message with this ID that waits or was delivered already.
fn known(write: &Write, session: &str, id: &str) -> Result<Option<Waiting>> {
    if let Some(waiting) = inbox::find(write, id)? {
        return match waiting.session == session {
            true => Ok(Some(waiting)),
            false => Err(Error::Conflict {
                message: format!("Prompt message ID conflicts with an existing durable record: {id}"),
                resource: id.to_owned(),
            }),
        };
    }
    message::delivered(write, session, id)
}

impl Turn {
    /// The shell for commands.
    pub fn shell(&self) -> std::path::PathBuf {
        let named = self.entries.iter().rev().find_map(|entry| match entry {
            Entry::Document { info, .. } => info.shell.as_deref(),
            Entry::Directory { .. } => None,
        });
        crate::shell::choose(named)
    }

    fn takes_snapshots(&self) -> bool {
        let wanted = self.entries.iter().rev().find_map(|entry| match entry {
            Entry::Document { info, .. } => info.snapshots,
            Entry::Directory { .. } => None,
        });
        wanted.unwrap_or(true)
    }

    pub fn here(&self) -> &Path {
        Path::new(&self.log.location.directory)
    }
}
