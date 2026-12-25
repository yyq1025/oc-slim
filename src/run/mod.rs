//! The agent at work: takes the messages that wait, asks the model, runs its tools, and goes on until nothing is left.
//!
//! At most one execution runs for a session. What has to be done is written to the database first (the doorbell), so
//! that nothing is forgotten when the server dies in between.

mod ahead;
mod background;
mod compaction;
mod estimate;
mod fork;
mod generate;
mod goal;
mod guides;
mod instructions;
mod limits;
mod prompt;
mod relocate;
mod request;
mod rewind;
mod send;
mod sight;
mod slash;
mod step;
mod subagent;
mod title;
mod turn_diff;

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use opencode_ai as ai;
use rusqlite::{Connection, params};
use serde::Serialize;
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
use crate::job::{self, Jobs, Work};
use crate::lock::Locks;
use crate::mcp::{self, Offered, Servers};
use crate::model::{Catalog, Chosen, Models};
use crate::paths::Paths;
use crate::permission::{Permissions, judge, never};
use crate::project::{Location, Project, Projects};
use crate::session::change::{Place, Reason, StepEnd, Trigger, record};
use crate::session::inbox::{self, Delivery, Item, Next, Reach, Waiting};
use crate::session::message::{self, Problem, ToolState};
use crate::session::{self, Change, Effect, Rule, Session, Sessions};
use crate::shell::Shells;
use crate::snapshot::Snapshots;
use crate::terminal::Terminals;
use crate::tool::output::Room;
use crate::tool::{Definition, Tools};
use crate::websearch::{Choice, Search};
use ahead::Ahead;
pub use background::{Note, Wanted};
use compaction::{Cause, Context};
pub use estimate::Estimate;
use goal::Goals;
use limits::Limits;
pub use request::USER_AGENT;
pub use send::{Extras, MentionedAgent, NamedSkill, Send};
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
    pub sessions: Arc<Sessions>,
    pub permissions: Permissions,
    pub forms: Arc<Forms>,
    pub shells: Arc<Shells>,
    pub snapshots: Snapshots,
    pub tools: Tools,
    pub jobs: Jobs,
    pub models: Arc<Models>,
    pub search: Search,
    pub terminals: Terminals,
    /// Tool servers.
    pub servers: Arc<Servers>,
    /// Fetches pages. It does not follow redirects by itself.
    pub web: reqwest::Client,
    /// Instructions from the web.
    pages: guides::Pages,
    /// The variables that commands of a session see instead of those of the server.
    environments: Mutex<HashMap<String, Vec<(String, String)>>>,
    client: ai::Client,
    active: Mutex<HashMap<String, Active>>,
    /// Sessions whose title is being thought up.
    titles: Mutex<HashSet<String>>,
    ahead: Ahead,
    limits: Limits,
    goals: Goals,
    /// Sessions whose files are being taken back, or that go on from there.
    rewinding: Locks<String>,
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
    /// The parent of this subagent does not want to hear how it ends.
    silent: bool,
    /// The user wants it to stop, which counts even if the server stops right after.
    called_off: bool,
    /// Nobody works on it; it is only kept from being worked on.
    paused: bool,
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
#[derive(Clone)]
pub struct Turn {
    pub engine: Arc<Engine>,
    pub log: Log,
    pub stop: CancellationToken,
    pub session: Session,
    pub project: Project,
    repository: Option<Repository>,
    pub entries: Arc<Vec<Entry>>,
    pub agent: Agent,
    pub catalog: Arc<Catalog>,
    /// Whether the user lets the agent search the web, as far as anybody knows.
    can_search: bool,
    /// The tool servers here, and what they offer.
    pub place: Arc<mcp::Place>,
    pub offered: Vec<Arc<Offered>>,
    pub rules: Arc<[Rule]>,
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

fn rings(db: &Connection, session: &str) -> Result<bool> {
    Ok(db.prepare_cached("SELECT 1 FROM session_v2 WHERE id = ?1 AND doorbell = 1")?.exists([session])?)
}

/// Takes note of the doorbell. While files are rewound nobody hears it.
fn answer(write: &Write, session: &str) -> Result<bool> {
    let heard = write
        .execute("UPDATE session_v2 SET doorbell = 0 WHERE id = ?1 AND doorbell = 1 AND revert IS NULL", [session])?;
    Ok(heard > 0)
}

impl Engine {
    pub fn new(
        db: Database,
        bus: Bus,
        paths: Paths,
        config: Arc<Config>,
        sessions: Arc<Sessions>,
        models: Arc<Models>,
        search: Search,
    ) -> reqwest::Result<Arc<Self>> {
        let client = || reqwest::Client::builder().user_agent(USER_AGENT);
        let web = client().redirect(reqwest::redirect::Policy::none()).build()?;
        let plain = client().build()?;
        let forms = Arc::new(Forms::new(bus.clone()));
        let accounts = models.accounts.clone();
        let home = paths.home.clone();
        let servers = Servers::new(db.clone(), bus.clone(), config.clone(), forms.clone(), accounts, plain, home);
        let terminals = Terminals::new(&paths, bus.clone());
        Ok(Arc::new(Self {
            terminals,
            servers,
            forms,
            permissions: Permissions::new(db.clone(), bus.clone()),
            shells: Shells::new(bus.clone()),
            snapshots: Snapshots::new(&paths.data, &paths.home),
            tools: Tools::new(&paths),
            jobs: Jobs::default(),
            environments: Mutex::default(),
            client: ai::Client::default_http(),
            active: Mutex::default(),
            titles: Mutex::default(),
            ahead: Ahead::default(),
            limits: Limits::default(),
            goals: Goals::default(),
            rewinding: Locks::default(),
            deleting: Mutex::default(),
            shutdown: CancellationToken::new(),
            tasks: TaskTracker::new(),
            pages: guides::Pages::default(),
            db,
            bus,
            paths,
            config,
            models,
            search,
            web,
            projects: sessions.projects.clone(),
            sessions,
        }))
    }

    pub async fn log(&self, id: &str) -> Result<Log> {
        if self.deleting.lock().unwrap().contains(id) {
            return Err(Error::SessionNotFound(id.to_owned()));
        }
        let session = id.to_owned();
        let location = self.db.read(move |db| Ok(session::get(db, &session)?.location)).await?;
        Ok(Log { db: self.db.clone(), session: id.into(), location })
    }

    /// Makes sure that somebody looks at the session.
    fn poke(self: &Arc<Self>, session: &str, start: Start) {
        let mut active = self.active.lock().unwrap();
        if let Some(active) = active.get_mut(session) {
            active.again = true;
            return;
        }
        if self.shutdown.is_cancelled() || self.deleting.lock().unwrap().contains(session) {
            return;
        }
        let stop = self.shutdown.child_token();
        let entry = Active {
            stop: stop.clone(),
            again: false,
            silent: false,
            called_off: false,
            paused: false,
            finished: CancellationToken::new(),
        };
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
            (entry.again, entry.silent, entry.called_off) = (false, false, false);
            entry.stop = self.shutdown.child_token();
            (stop, start) = (entry.stop.clone(), Start::Fresh);
        }
    }

    /// One execution, from the first word to the last.
    async fn execute(self: &Arc<Self>, session: &str, stop: &CancellationToken, start: Start) -> Result<()> {
        let log = self.log(session).await?;
        let (begin, stopped) = (log.clone(), stop.clone());
        let begun = self.db.write(move |write| {
            // What rang after a stop is for the next execution. Old work goes on without it, and so does not take what
            // has rung in the meantime away from the next. If it was stopped it still has to begin, to be over for good.
            if start == Start::Fresh && (stopped.is_cancelled() || !answer(write, &begin.session)?) {
                return Ok(None);
            }
            begin.record(write, Change::Started {})?;
            Ok(Some(write.last_number(&begin.session)?))
        });
        let Some(begun) = begun.await? else { return self.give_up(&log).await };
        let reach = if start == Start::Fresh { Reach::All } else { Reach::Tasks };
        let head = move |db: &Connection, session: &str| Ok(inbox::next(db, session, reach)?.head().map(str::to_owned));
        let id = log.session.clone();
        let before = self.db.read(move |db| head(db, &id)).await?;
        let end = match self.drain(&log, stop, start).await {
            Ok(()) => Change::Succeeded {},
            Err(End::Failed(error)) => {
                // What still waits must not be forgotten, unless it is what has just failed.
                let (id, stop) = (log.session.clone(), stop.clone());
                let left = self.db.write(move |write| {
                    if stop.is_cancelled() {
                        return Ok(false);
                    }
                    if inbox::next(write, &id, Reach::All)?.head().is_none() {
                        ring(write, &id, false)?;
                        return Ok(false);
                    }
                    let after = head(write, &id)?;
                    if after.is_some() && after != before {
                        ring(write, &id, true)?;
                    }
                    // It may also have rung all the time, while old work went on.
                    rings(write, &id)
                });
                if left.await? {
                    self.poke(session, Start::Fresh);
                }
                Change::Failed { error }
            }
            Err(End::Interrupted) => {
                let called_off = self.active.lock().unwrap().get(session).is_some_and(|active| active.called_off);
                let reason = if self.shutdown.is_cancelled() && !called_off { Reason::Shutdown } else { Reason::User };
                Change::Interrupted { reason }
            }
        };
        self.finish(&log, end, begun).await
    }

    /// Works until no message waits any more.
    async fn drain(self: &Arc<Self>, log: &Log, stop: &CancellationToken, start: Start) -> Result<(), End> {
        self.settle(log).await?;
        // The session may move while it works.
        let mut log = log.clone();
        // The number of the next request in this turn; nothing between two turns.
        let mut step = (start == Start::Continue).then_some(1);
        let mut entering = true;
        // Whether the model has had a part in it.
        let mut worked = false;
        let mut nudges = step::Nudges::default();
        loop {
            if stop.is_cancelled() {
                return Err(End::Interrupted);
            }
            let reach = match step {
                None => Reach::All,
                Some(_) if entering => Reach::Tasks,
                Some(_) => Reach::None,
            };
            let session = log.session.clone();
            match self.db.read(move |db| inbox::next(db, &session, reach)).await? {
                Next::Task(task) => {
                    self.do_task(&mut log, stop, task).await?;
                    continue;
                }
                Next::Nothing if step.is_none() => {
                    let (session, stopped) = (log.session.clone(), stop.clone());
                    // After a stop it rings for somebody else.
                    let quiet = move |write: &mut Write| Ok(stopped.is_cancelled() || ring(write, &session, false)?);
                    if self.db.write(quiet).await? {
                        continue;
                    }
                    let session = log.session.clone();
                    let is_empty = async || {
                        let session = session.clone();
                        self.db.read(move |db| Ok(inbox::list(db, &session)?.is_empty())).await
                    };
                    if !worked || !is_empty().await? {
                        return Ok(());
                    }
                    self.pursue(&log, stop).await?;
                    if is_empty().await? {
                        return Ok(());
                    }
                    continue;
                }
                _ => {}
            }
            // Tool servers and pages can take their time.
            let prepare = async {
                let turn = self.turn(&log, stop).await?;
                self.remind(&turn).await?;
                let parts = instructions::read(&turn).await?;
                Ok::<_, End>((turn, parts))
            };
            let (turn, parts) = stop.run_until_cancelled(prepare).await.unwrap_or(Err(End::Interrupted))?;
            let (promote, stopped) = (log.clone(), stop.clone());
            let deliver = self.db.write(move |write| {
                // What waits is not lost by a stop.
                if stopped.is_cancelled() {
                    return Ok(false);
                }
                instructions::update(write, &promote, &parts)?;
                let Next::Messages(waiting) = inbox::next(write, &promote.session, reach)? else { return Ok(false) };
                waiting
                    .iter()
                    .try_for_each(|waiting| promote.record(write, Change::Delivered { id: waiting.id.clone() }))?;
                Ok(true)
            });
            if deliver.await? {
                step = Some(1);
                nudges = step::Nudges::default();
                self.name(&turn);
            }
            let Some(number) = step.filter(|_| !stop.is_cancelled()) else { continue };
            entering = false;
            step = match step::run(&turn, number, &mut nudges).await? {
                Outcome::GoOn => Some(number + 1),
                Outcome::Done => None,
            };
            worked = true;
        }
    }

    /// Does something between two steps that the model has no part in.
    async fn do_task(self: &Arc<Self>, log: &mut Log, stop: &CancellationToken, task: Waiting) -> Result<(), End> {
        let place = match task.item.kind.as_str() {
            inbox::MOVE => Some(serde_json::from_value::<Place>(task.item.payload).map_err(Error::from)?),
            _ => None,
        };
        let next = match &place {
            Some(place) => Change::Moved(place.clone()),
            None => Change::CompactionStarted { reason: Trigger::Manual, input: Some(task.id.clone()) },
        };
        let (begin, id) = (log.clone(), task.id.clone());
        let begun = self.db.write(move |write| {
            // It may have been withdrawn in the meantime.
            if inbox::find(write, &id)?.is_none() {
                return Ok(false);
            }
            begin.record(write, Change::Delivered { id })?;
            begin.record(write, next)?;
            Ok(true)
        });
        if !begun.await? {
            return Ok(());
        }
        if let Some(place) = place {
            log.location = place.location;
            return Ok(());
        }
        // A summary that fails does not keep the other messages waiting.
        match self.summarise(log, stop, Cause::Wanted(task.id)).await {
            Err(End::Failed(_)) => Ok(()),
            result => result,
        }
    }

    async fn summarise(self: &Arc<Self>, log: &Log, stop: &CancellationToken, cause: Cause) -> Result<(), End> {
        let read = async {
            let turn = self.turn(log, stop).await?;
            let model = step::model(&turn)?;
            let (parts, session, reader) = (instructions::read(&turn).await?, log.session.clone(), model.reader());
            let read = self.db.read(move |db| instructions::preview(db, &session, &parts, &reader));
            let (system, _, history) = read.await?;
            Ok::<_, End>((turn, model, system, history))
        };
        let (turn, model, system, history) = match read.await {
            Ok(read) => read,
            Err(end) => {
                compaction::give_up(log, &cause, &end, None).await?;
                return Err(end);
            }
        };
        let tools = self.definitions(&turn, &model);
        let context = Context { turn: &turn, model: &model, tools: &tools, system: &system, history: &history };
        compaction::run(&context, cause).await
    }

    /// Asks for a summary of the conversation. Sending the same ID twice does nothing the second time.
    /// One that waits already is enough.
    pub async fn compact(self: &Arc<Self>, session: &str, id: Option<String>, delivery: Delivery) -> Result<Waiting> {
        let log = self.log(session).await?;
        let id = id.unwrap_or_else(|| id::ascending("msg"));
        let item = Item { kind: inbox::COMPACTION.to_owned(), payload: json!({}), delivery };
        let _turn = self.rewinding.lock(session.to_owned()).await;
        let waiting = self.db.write(move |write| {
            if let Some(known) = send::known(write, &log.session, &id, inbox::COMPACTION, "Compaction input")? {
                return Ok(known);
            }
            rewind::commit(write, &log)?;
            let waiting = inbox::list(write, &log.session)?;
            if let Some(waiting) = waiting.into_iter().find(|waiting| waiting.item.kind == inbox::COMPACTION) {
                ring(write, &log.session, true)?;
                return Ok(waiting);
            }
            record(write, &log.session, None, Change::Enqueued { id: id.clone(), item })?;
            ring(write, &log.session, true)?;
            inbox::find(write, &id)?.ok_or_else(|| anyhow::anyhow!("the request is gone").into())
        });
        let waiting = waiting.await?;
        self.poke(session, Start::Fresh);
        Ok(waiting)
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
        let rules: Arc<[Rule]> = agent.permissions.iter().chain(own).cloned().collect();
        let place = self.servers.at(&log.location).await?;
        place.settle().await;
        let mut offered = place.tools();
        offered.retain(|tool| !never(&rules, &tool.name()));
        Ok(Turn {
            rules,
            repository: self.projects.repository(&project),
            catalog: Arc::new(self.models.catalog(&entries).await?),
            can_search: self.search.choice(&entries).await? != Some(Choice::Off),
            offered,
            place,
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
            for (message, tools) in message::unfinished(write, &log.session)? {
                for tool in tools {
                    let metadata = match tool.state {
                        ToolState::Running { metadata, .. } if !metadata.is_empty() => Some(metadata),
                        _ => None,
                    };
                    let child = metadata.as_ref().filter(|_| tool.name == "subagent");
                    let child = child.and_then(|metadata| metadata.get("sessionID")?.as_str());
                    let child = child.map(|child| format!(" (sessionID: {child})")).unwrap_or_default();
                    let error = Problem::aborted(format!("Tool execution interrupted: {}{child}", tool.name));
                    let failed = Change::ToolFailed {
                        message: message.clone(),
                        id: tool.id,
                        error,
                        content: None,
                        metadata,
                        executed: tool.executed == Some(true),
                        native: None,
                    };
                    log.record(write, failed)?;
                }
                let error = Some(Problem::aborted("Step interrupted"));
                log.record(write, Change::StepFailed(Box::new(StepEnd { message, error, ..StepEnd::default() })))?;
            }
            for (id, reason) in message::unfinished_summaries(write, &log.session)? {
                let error = Problem::new("compaction.interrupted", "Compaction was interrupted");
                let input = Some(id);
                log.record(write, Change::CompactionFailed { reason, input, error, cost: None, tokens: None })?;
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
                // Plain messages in the queue wait until the user goes on.
                let more = resume && inbox::next(write, &id, Reach::Tasks)?.head().is_some();
                ring(write, &id, more)?;
                Ok(more)
            })
            .await?;
        let interrupted = match self.active.lock().unwrap().get_mut(session) {
            Some(active) if !active.paused && !active.stop.is_cancelled() => {
                active.called_off = true;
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
    pub async fn delete(self: &Arc<Self>, id: String) -> Result<()> {
        self.sessions.get(&id).await?;
        let family = self.sessions.family(&id).await?;
        self.deleting.lock().unwrap().extend(family.iter().cloned());
        for id in &family {
            if let Some(active) = self.active.lock().unwrap().get(id) {
                active.stop.cancel();
            }
        }
        for id in &family {
            let _ = tokio::time::timeout(FAREWELL, self.rest(id)).await;
        }
        for job in self.jobs.list().iter().filter(|job| family.contains(&job.session)) {
            match job.work {
                Work::Shell { .. } => {
                    let _ = tokio::time::timeout(FAREWELL, self.cancel_job(&job.id, false)).await;
                }
                Work::Subagent { .. } => {
                    // Whatever is left of it goes with the session.
                    if let Err(error) = self.drop_job(&job.id).await {
                        tracing::warn!("could not end {}: {error}", job.id);
                    }
                }
            }
        }
        for id in &family {
            self.permissions.reject_all(id);
            self.forms.dismiss_all(id);
            self.environments.lock().unwrap().remove(id);
            self.ahead.take(id);
            self.search.forget(id);
        }
        let deleted = self.sessions.delete(id).await;
        self.deleting.lock().unwrap().retain(|id| !family.contains(id));
        if deleted.is_ok() {
            for id in &family {
                self.terminals.remove_all(id).await;
            }
        }
        deleted
    }

    /// Whatever comes of the work on this subagent, its parent is not told.
    fn silence(&self, session: &str) {
        if let Some(active) = self.active.lock().unwrap().get_mut(session) {
            active.silent = true;
        }
    }

    fn is_silent(&self, session: &str) -> bool {
        self.active.lock().unwrap().get(session).is_some_and(|active| active.silent)
    }

    /// The sessions that are being worked on.
    pub fn active(&self) -> Value {
        let active = self.active.lock().unwrap();
        let working = active.iter().filter(|(_, active)| !active.paused);
        working.map(|(id, _)| (id.clone(), json!({"type": "running"}))).collect()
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
        let mut subagents = vec![];
        for left in self.db.read(job::left_behind).await? {
            let Some(job) = left.subagent() else {
                self.tell_of(left).await?;
                continue;
            };
            if self.sessions.get(&job.id).await.is_err() || self.sessions.get(&job.session).await.is_err() {
                self.db.write(move |write| job.forget(write)).await?;
                continue;
            }
            subagents.push(job.id.clone());
            self.jobs.add(job, None);
        }
        let found = self.db.read(|db| {
            let mut statement = db.prepare(
                "SELECT id, time_suspended IS NOT NULL, resume_attempts FROM session_v2
                 WHERE time_suspended IS NOT NULL OR doorbell = 1 OR id IN (SELECT child_session_id FROM job)",
            )?;
            let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
            Ok(rows.collect::<Result<Vec<(String, bool, i64)>, _>>()?)
        });
        let mut found = found.await?;
        found.sort_by_key(|(id, ..)| !subagents.contains(id));
        for (id, claimed, attempts) in found {
            // Somebody waits for the result of a subagent, even if it was cut off before its first word.
            let claimed = claimed || subagents.contains(&id);
            if !claimed {
                self.poke(&id, Start::Fresh);
                continue;
            }
            let log = self.log(&id).await?;
            if attempts >= MAX_RESUMES {
                self.settle(&log).await?;
                let bell = id.clone();
                self.db.write(move |write| ring(write, &bell, false)).await?;
                let error =
                    Problem::aborted("Execution was interrupted repeatedly and will not be resumed automatically.");
                self.finish(&log, Change::Failed { error }, 0).await?;
                continue;
            }
            let write = move |write: &mut Write| {
                write.execute(
                    "UPDATE session_v2 SET resume_attempts = resume_attempts + 1 WHERE id = ?1",
                    [&*log.session],
                )?;
                let (text, description) = (RESTARTED.to_owned(), Some("Continuing after restart".to_owned()));
                log.record(write, Change::Synthetic { text, description, metadata: Some(json!({"notice": "restart"})) })
            };
            self.db.write(write).await?;
            self.poke(&id, Start::Continue);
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
        self.terminals.close().await;
        self.servers.close().await;
    }

    fn definitions(&self, turn: &Turn, model: &Chosen) -> Vec<Definition> {
        let mut tools = self.tools.definitions(&turn.rules, &turn.shell());
        tools.extend(turn.offered.iter().filter(|tool| tool.direct).map(|tool| Definition {
            name: tool.name(),
            description: tool.tool.description.as_deref().unwrap_or_default().to_owned(),
            parameters: Value::Object((*tool.tool.input_schema).clone()),
            freeform: None,
        }));
        tools.sort_by(|a, b| (a.name == "execute", &a.name).cmp(&(b.name == "execute", &b.name)));
        tools.retain(|tool| match tool.name.as_str() {
            "websearch" => turn.can_search,
            "patch" => model.patches,
            "edit" | "write" => !model.patches,
            _ => true,
        });
        let Some(tool) = tools.iter_mut().find(|tool| tool.name == "subagent") else { return tools };
        let mut agents: Vec<_> = agent::all(&turn.entries, &self.paths.home).into_values().collect();
        agents.retain(|agent| {
            let resource = std::slice::from_ref(&agent.id);
            agent.mode != crate::config::settings::Mode::Primary
                && !agent.hidden
                && judge(&turn.rules, &[], "subagent", resource) != Effect::Deny
        });
        agents.sort_by(|a, b| crate::sort::by_name(&a.id, &b.id));
        if !agents.is_empty() {
            tool.description.push_str("\n\nAvailable subagents:");
        }
        for agent in agents {
            let usual = "This subagent should only be called when explicitly requested.";
            let description = agent.description.as_deref().unwrap_or(usual);
            tool.description.push_str(&format!("\n- {}: {description}", agent.id));
        }
        tools
    }
}

impl Turn {
    /// The shell for commands.
    pub fn shell(&self) -> std::path::PathBuf {
        shell_of(&self.entries)
    }

    /// How much of an output the model gets.
    pub fn room(&self) -> Room {
        Room::of(&self.entries)
    }

    /// A setting that may still change its name or go away.
    pub fn experimental(&self, name: &str) -> Option<&Value> {
        self.entries.iter().rev().find_map(|entry| match entry {
            Entry::Document { info, .. } => info.experimental.as_ref()?.get(name),
            Entry::Directory { .. } => None,
        })
    }

    fn takes_snapshots(&self) -> bool {
        rewind::is_wanted(&self.entries)
    }

    pub fn here(&self) -> &Path {
        Path::new(&self.log.location.directory)
    }
}

/// The shell these settings ask for.
pub fn shell_of(entries: &[Entry]) -> std::path::PathBuf {
    let named = entries.iter().rev().find_map(|entry| match entry {
        Entry::Document { info, .. } => info.shell.as_deref(),
        Entry::Directory { .. } => None,
    });
    crate::shell::choose(named)
}
