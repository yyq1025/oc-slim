//! `/goal`: the agent goes on by itself, round after round, until a reviewer finds that the goal is met. The reviewer is
//! the same model, asked about the conversation without leaving a trace in it.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use opencode_ai as ai;
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use serde_with::skip_serializing_none;
use tokio::sync::mpsc::Receiver;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::background::{Note, note};
use super::generate::Trouble;
use super::send::Extras;
use super::{End, Engine, Log, Start, Turn, request, ring, step};
use crate::db::Write;
use crate::error::{Error, Result};
use crate::event::Event;
use crate::id;
use crate::job::Work;
use crate::session::inbox::{self, Delivery, Item};
use crate::session::message::{self, Cursor, Direction, Message, Order};
use crate::session::{self, Change, Update};

const MAX_OBJECTIVE: usize = 4_000;
const MAX_ROUNDS: u32 = 50;
/// So many rounds without progress are enough.
const MAX_STALLS: u32 = 3;
/// How long a goal may wait for work in the background that never tells anything.
const PATIENCE: Duration = Duration::from_secs(30 * 60);
const USAGE: &str = "Usage: /goal <objective> | pause | resume | clear";
const RESTARTED: &str = "The server restarted while the goal was active";
/// The user's words of one round that the reviewer gets to see, in characters.
const EXCERPTS: usize = 2_000;

/// Where opencode keeps the goals: `plugin:`, `opencode.goal` with every character as four digits, and the session.
static KEY: LazyLock<String> = LazyLock::new(|| {
    let name: String = "opencode.goal".bytes().map(|byte| format!("{byte:04x}")).collect();
    format!("plugin:{name}:session:")
});

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    Active,
    Paused,
    Complete,
}

#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Goal {
    id: String,
    objective: String,
    status: Status,
    /// What the reviewer said last, or why it is paused.
    reason: Option<String>,
    rounds: u32,
    max_rounds: u32,
    stalls: Option<u32>,
    /// The server that works on it. After a restart the user has to resume it.
    boot: String,
    updated_at: i64,
}

impl Goal {
    fn new(objective: String, boot: &str) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            objective,
            status: Status::Active,
            reason: None,
            rounds: 0,
            max_rounds: MAX_ROUNDS,
            stalls: None,
            boot: boot.to_owned(),
            updated_at: id::now(),
        }
    }

    /// Every change has a later time, even within the same millisecond.
    fn changed(&self, status: Status, reason: Option<String>) -> Self {
        Self { status, reason, updated_at: id::now().max(self.updated_at + 1), ..self.clone() }
    }

    fn is_same(&self, other: &Self) -> bool {
        (&self.id, self.status, self.updated_at) == (&other.id, other.status, other.updated_at)
    }

    fn describe(&self) -> String {
        let status = match self.status {
            Status::Active => "Goal active",
            Status::Paused => "Goal paused",
            Status::Complete => "Goal achieved",
        };
        let reason = self.reason.as_ref().map(|reason| format!("\n{reason}")).unwrap_or_default();
        format!("{status}: {}{reason}", self.objective)
    }

    fn go_on(&self, feedback: &str) -> String {
        let values = [("objective", escape(&self.objective)), ("feedback", feedback.to_owned())];
        render(include_str!("continuation.txt"), &values)
    }

    fn metadata(&self) -> Value {
        json!({"source": "goal", "goalID": self.id})
    }
}

pub fn read(db: &Connection, session: &str) -> Result<Option<Goal>> {
    let query = "SELECT value FROM kv WHERE key = ?1";
    let key = format!("{}{session}", *KEY);
    let value: Option<Value> = db.prepare_cached(query)?.query_row([key], |row| row.get(0)).optional()?;
    Ok(value.and_then(|value| serde_json::from_value(value).ok()))
}

/// Stores the goal, or forgets it, and tells the clients.
fn save(write: &mut Write, session: &str, goal: Option<&Goal>) -> Result<()> {
    let key = format!("{}{session}", *KEY);
    match goal {
        Some(goal) => write.execute(
            "INSERT INTO kv (key, value, time_created, time_updated) VALUES (?1, ?2, ?3, ?3)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value, time_updated = excluded.time_updated",
            params![key, serde_json::to_value(goal)?, id::now()],
        )?,
        None => write.execute("DELETE FROM kv WHERE key = ?1", [key])?,
    };
    if let Some(session) = session::find(write, session)? {
        let event = Event::new("rpc.opencode.goal.changed", json!({"sessionID": session.id, "goal": goal}));
        write.announce(event.at(session.location));
    }
    Ok(())
}

/// Stores `next`, unless the goal has changed since it was `expected`.
fn replace(write: &mut Write, session: &str, expected: &Goal, next: Option<&Goal>) -> Result<bool> {
    let is_same = read(write, session)?.is_some_and(|goal| goal.is_same(expected));
    if is_same {
        save(write, session, next)?;
    }
    Ok(is_same)
}

/// Whether a message about the goal still waits.
fn is_pending(db: &Connection, session: &str, goal: &Goal) -> Result<bool> {
    let waiting = inbox::list(db, session)?;
    Ok(waiting.iter().any(|waiting| waiting.item.payload["metadata"]["goalID"] == goal.id.as_str()))
}

/// What happened since the goal was set, resumed, or last continued.
#[derive(Debug, Default)]
struct Round {
    progress: bool,
    /// What the user has written, oldest first.
    words: Vec<String>,
}

/// Goes through everything that is stored, because a summary may hide both the beginning and a word of the user.
fn round(db: &Connection, session: &str, goal: &Goal) -> Result<Option<Round>> {
    const PAGE: usize = 20;
    let mut round = Round::default();
    let mut cursor: Option<Cursor> = None;
    loop {
        let page = message::page(db, session, Order::Desc, PAGE as i64, None, cursor.as_ref())?;
        for message in &page {
            let metadata = &message["metadata"];
            match message["type"].as_str().unwrap_or_default() {
                "synthetic" | "user" if metadata["goalID"] == goal.id.as_str() && metadata["reminder"] != true => {
                    round.words.reverse();
                    return Ok(Some(round));
                }
                "user" => {
                    let text = message["text"].as_str().unwrap_or_default().trim();
                    round.words.extend((!text.is_empty()).then(|| text.to_owned()));
                }
                "assistant" => {
                    let mut parts = message["content"].as_array().into_iter().flatten();
                    round.progress |= parts.any(|part| part["type"] == "tool");
                }
                "compaction" => round.progress |= message["status"] == "completed",
                _ => {}
            }
        }
        let last = page.last().and_then(|message| message["id"].as_str());
        let Some(last) = last.filter(|_| page.len() == PAGE) else { return Ok(None) };
        cursor = Some(Cursor { id: last.to_owned(), order: Order::Desc, direction: Direction::Next });
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
struct Verdict {
    verdict: Kind,
    reason: String,
    next_step: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Done,
    Continue,
    Blocked,
    Paused,
    Wait,
}

impl Verdict {
    /// Some models put a sentence or a fence around it.
    fn read(text: &str) -> Option<Self> {
        serde_json::from_str(text.get(text.find('{')?..=text.rfind('}')?)?).ok()
    }
}

/// What the server knows about goals beyond the database.
#[derive(Debug)]
pub struct Goals {
    boot: String,
    /// Sessions whose goal waits for work in the background.
    timers: Mutex<HashMap<String, CancellationToken>>,
    /// Goals whose conversation was summed up because the reviewer could not read all of it.
    summed_up: Mutex<HashMap<String, Goal>>,
}

impl Default for Goals {
    fn default() -> Self {
        Self { boot: Uuid::new_v4().to_string(), timers: Mutex::default(), summed_up: Mutex::default() }
    }
}

impl Goals {
    fn stop_waiting(&self, session: &str) {
        if let Some(timer) = self.timers.lock().unwrap().remove(session) {
            timer.cancel();
        }
    }
}

impl Engine {
    pub async fn goal(&self, session: String) -> Result<Option<Goal>> {
        self.db.read(move |db| read(db, &session)).await
    }

    /// What the user wants with `/goal`.
    pub(super) async fn set_goal(
        self: &Arc<Self>,
        log: &Log,
        text: &str,
        extras: Extras,
        delivery: Delivery,
    ) -> Result<()> {
        let refuse = |message: String| Err(Error::Refused(message));
        let session = log.session.to_string();
        let text = unquote(text.trim()).to_owned();
        let _turn = self.rewinding.lock(session.clone()).await;
        let goal = self.goal(session.clone()).await?;
        if text.is_empty() {
            return refuse(goal.map_or(USAGE.to_owned(), |goal| format!("{}\n{USAGE}", goal.describe())));
        }
        let (goal, message) = match text.to_lowercase().as_str() {
            "pause" => {
                let Some(goal) = goal.filter(|goal| goal.status == Status::Active) else {
                    return refuse("No active goal to pause.".to_owned());
                };
                (Some(goal.changed(Status::Paused, Some("Paused by the user".to_owned()))), None)
            }
            "resume" => {
                let Some(goal) = goal.filter(|goal| goal.status == Status::Paused) else {
                    return refuse("No paused goal to resume.".to_owned());
                };
                let boot = self.goals.boot.clone();
                let goal = Goal { rounds: 1, stalls: None, boot, ..goal.changed(Status::Active, None) };
                let note = Note { delivery, ..Note::new(goal.go_on("The user resumed the goal."), goal.metadata()) };
                (Some(goal), Some(note.item()))
            }
            "clear" => {
                if goal.is_none() {
                    return refuse("No goal is set.".to_owned());
                }
                (None, None)
            }
            _ => {
                let length = text.encode_utf16().count();
                if length > MAX_OBJECTIVE {
                    return refuse(format!(
                        "A goal objective is limited to {MAX_OBJECTIVE} characters (got {length})."
                    ));
                }
                let goal = Goal::new(text.clone(), &self.goals.boot);
                let kickoff = render(include_str!("kickoff.txt"), &[("objective", escape(&text))]);
                let is_plain = extras.files.is_empty() && extras.agents.is_empty() && extras.skills.is_empty();
                let message = if is_plain {
                    let description = Some(format!("Goal: {}", shorten(&text, 120)));
                    Note { description, delivery, ..Note::new(kickoff, goal.metadata()) }.item()
                } else {
                    let metadata = Some(serde_json::from_value(goal.metadata())?);
                    let user = self.compose(log, kickoff, metadata, extras).await?;
                    let item = Item { kind: "user".to_owned(), payload: serde_json::to_value(user)?, delivery };
                    (id::ascending("msg"), item)
                };
                // The first message of the user makes the title otherwise, and there is none.
                let known = self.sessions.get(&session).await?;
                if known.title.is_none_or(|title| title == nameless(known.time.created)) {
                    self.sessions.update(session.clone(), Update::title(shorten(&text, 60))).await?;
                }
                (Some(goal), Some(message))
            }
        };
        let wakes = message.is_some();
        let log = log.clone();
        let change = move |write: &mut Write| {
            if let Some((id, item)) = message {
                if item.kind == "user" {
                    super::rewind::commit(write, &log)?;
                }
                log.record(write, Change::Enqueued { id, item })?;
                ring(write, &log.session, true)?;
            }
            save(write, &log.session, goal.as_ref())
        };
        self.db.write(change).await?;
        if wakes {
            self.poke(&session, Start::Fresh);
        }
        Ok(())
    }

    async fn settle_goal(&self, session: &str, goal: Goal, status: Status, reason: String) -> Result<()> {
        let session = session.to_owned();
        let next = goal.changed(status, Some(reason));
        self.db.write(move |write| replace(write, &session, &goal, Some(&next))).await?;
        Ok(())
    }

    async fn pause_goal(&self, session: &str, reason: &str) -> Result<()> {
        match self.goal(session.to_owned()).await? {
            Some(goal) if goal.status == Status::Active => {
                self.settle_goal(session, goal, Status::Paused, reason.to_owned()).await
            }
            _ => Ok(()),
        }
    }

    /// Called when a session has nothing left to do. What this puts into the inbox keeps it working.
    pub(super) async fn pursue(self: &Arc<Self>, log: &Log, stop: &CancellationToken) -> Result<(), End> {
        let result = tokio::select! {
            biased;
            () = stop.cancelled() => return Err(End::Interrupted),
            result = self.review_goal(log) => result,
        };
        if let Err(error) = result {
            tracing::warn!(session = &*log.session, "cannot continue the goal: {error:#}");
            self.pause_goal(&log.session, "The goal stopped after an error").await?;
        }
        Ok(())
    }

    async fn review_goal(self: &Arc<Self>, log: &Log) -> Result<()> {
        let session = log.session.to_string();
        let active = |goal: &Goal| goal.status == Status::Active;
        let Some(goal) = self.goal(session.clone()).await?.filter(active) else { return Ok(()) };
        let settle = async |status, reason: String| self.settle_goal(&session, goal.clone(), status, reason).await;
        if goal.boot != self.goals.boot {
            return settle(Status::Paused, RESTARTED.to_owned()).await;
        }
        // Work of a subagent wakes the subagent, not this session.
        let mut commands = vec![];
        for job in self.jobs.list().into_iter().filter(|job| job.session == session) {
            match job.work {
                Work::Shell { command, .. } => commands.push(command),
                // It wakes the session when it is done, and then this runs again.
                Work::Subagent { .. } => return Ok(()),
            }
        }
        let (id, known) = (session.clone(), goal.clone());
        let look = move |db: &Connection| {
            if is_pending(db, &id, &known)? { Ok(None) } else { round(db, &id, &known) }
        };
        let Some(round) = self.db.read(look).await? else { return Ok(()) };
        if goal.rounds >= goal.max_rounds {
            return settle(Status::Paused, format!("Reached the limit of {} rounds", goal.max_rounds)).await;
        }

        let verdict = match self.judge(&session, &goal, &commands, &round.words).await {
            Ok(verdict) => Some(verdict),
            Err(Trouble::TooLong(_)) => None,
            Err(trouble) => return Err(trouble.error()),
        };
        let id = session.clone();
        let look = move |db: &Connection| Ok((inbox::list(db, &id)?.is_empty(), read(db, &id)?));
        let (is_empty, now) = self.db.read(look).await?;
        // The user was faster.
        if !is_empty || !now.is_some_and(|now| now.is_same(&goal)) {
            return Ok(());
        }
        let Some(verdict) = verdict else {
            let before = self.goals.summed_up.lock().unwrap().insert(session.clone(), goal.clone());
            if before.is_some_and(|before| before.is_same(&goal)) {
                self.goals.summed_up.lock().unwrap().remove(&session);
                return settle(Status::Paused, "The goal reviewer's request is too large for the model".to_owned())
                    .await;
            }
            // Then it is asked again.
            self.compact(&session, None, Delivery::Steer).await?;
            return Ok(());
        };
        self.goals.summed_up.lock().unwrap().remove(&session);
        let Some(Verdict { verdict, reason, next_step }) = verdict else {
            return settle(Status::Paused, "The goal reviewer gave no usable verdict".to_owned()).await;
        };
        match verdict {
            Kind::Wait => return Ok(()),
            Kind::Done => return settle(Status::Complete, reason).await,
            Kind::Blocked | Kind::Paused => return settle(Status::Paused, reason).await,
            Kind::Continue => {}
        }
        let plain = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
        let is_stalled = !round.progress || goal.reason.as_ref().is_some_and(|before| plain(before) == plain(&reason));
        let stalls = if is_stalled { goal.stalls.unwrap_or_default() + 1 } else { 0 };
        if stalls >= MAX_STALLS {
            return settle(Status::Paused, format!("Not making progress: {reason}")).await;
        }
        let next_step = next_step.filter(|step| !step.is_empty()).map(|step| format!("Next step: {step}"));
        let feedback: Vec<_> = [Some(reason.clone()), next_step].into_iter().flatten().collect();
        let next = Goal { rounds: goal.rounds + 1, stalls: Some(stalls), ..goal.changed(Status::Active, Some(reason)) };
        // Without a description, clients do not show it.
        let message = Note::new(next.go_on(&feedback.join("\n")), next.metadata());
        let go_on = move |write: &mut Write| {
            if replace(write, &session, &goal, Some(&next))? {
                note(write, &session, message, true)?;
            }
            Ok(())
        };
        self.db.write(go_on).await
    }

    /// Asks for a verdict, twice if the first is none.
    async fn judge(
        self: &Arc<Self>,
        session: &str,
        goal: &Goal,
        commands: &[String],
        words: &[String],
    ) -> Result<Option<Verdict>, Trouble> {
        let prompt = question(goal, commands, words)?;
        for _ in 0..2 {
            let said = self.ask(session, prompt.clone(), Extras::default()).await?;
            let is_offered = |verdict: &Verdict| match verdict.verdict {
                Kind::Paused => !words.is_empty(),
                Kind::Wait => !commands.is_empty(),
                _ => true,
            };
            if let Some(verdict) = Verdict::read(&said.text).filter(is_offered) {
                return Ok(Some(verdict));
            }
        }
        Ok(None)
    }

    /// After a summary the model may not know the goal any more. Returns whether it had to be told.
    pub(super) async fn remind(&self, turn: &Turn) -> Result<bool> {
        let session = turn.log.session.to_string();
        let active = |goal: &Goal| goal.status == Status::Active && goal.boot == self.goals.boot;
        let Some(goal) = self.goal(session.clone()).await?.filter(active) else { return Ok(false) };
        let Ok(model) = step::model(turn) else { return Ok(false) };
        let reader = model.reader();
        let known = goal.clone();
        let look = move |db: &Connection| {
            let query = "SELECT id, type FROM session_message WHERE session_id = ?1 AND (type = 'assistant'
                         OR type = 'compaction' AND data ->> '$.status' = 'completed') ORDER BY seq DESC LIMIT 1";
            let last = db.prepare_cached(query)?.query_row([&session], |row| <(String, String)>::try_from(row));
            let Some((summary, _)) = last.optional()?.filter(|(_, kind)| kind == "compaction") else {
                return Ok(None);
            };
            if is_pending(db, &session, &known)? || round(db, &session, &known)?.is_none() {
                return Ok(None);
            }
            let history = message::history(db, &session, &reader)?;
            Ok(history.first().is_some_and(|(id, _)| *id == summary).then_some(history))
        };
        let Some(history) = self.db.read(look).await? else { return Ok(false) };
        if knows(&history, &model, &goal) {
            return Ok(false);
        }
        let text = render(include_str!("reminder.txt"), &[("objective", escape(&goal.objective))]);
        let mut metadata = goal.metadata();
        metadata["reminder"] = true.into();
        turn.log.tell(Change::Synthetic { text, description: None, metadata: Some(metadata) }).await?;
        Ok(true)
    }

    /// Keeps the goals up to date with what happens to their sessions, beginning right now.
    pub fn follow_goals(self: Arc<Self>) -> impl Future<Output = ()> {
        let events = self.goal_events();
        self.keep_goals(events)
    }

    fn goal_events(&self) -> Receiver<Event> {
        let types = [
            "session.execution.started",
            "session.execution.succeeded",
            "session.execution.interrupted",
            "session.execution.failed",
            "session.step.started",
            "session.step.ended",
            "session.inbox.cancelled",
            "session.revert.committed",
            "session.deleted",
        ];
        self.bus.follow(types.map(str::to_owned).to_vec())
    }

    async fn keep_goals(self: Arc<Self>, mut events: Receiver<Event>) {
        if let Err(error) = self.pause_old_goals().await {
            tracing::warn!("cannot pause the goals of the last server: {error:#}");
        }
        loop {
            let event = tokio::select! {
                event = events.recv() => event,
                () = self.shutdown.cancelled() => return,
            };
            let Some(event) = event else {
                // Too much happened at once.
                events = self.goal_events();
                continue;
            };
            let session = event.data["sessionID"].as_str().unwrap_or_default().to_owned();
            if let Err(error) = self.follow_goal(&session, &event).await {
                tracing::warn!(session, "cannot follow the goal: {error:#}");
            }
        }
    }

    async fn follow_goal(self: &Arc<Self>, session: &str, event: &Event) -> Result<()> {
        match event.kind.as_str() {
            "session.execution.started" => self.goals.stop_waiting(session),
            "session.execution.succeeded" => self.wait_for_goal(session).await?,
            "session.step.started" | "session.step.ended" => {
                // Something happens below a goal that waits.
                let mut parent = self.sessions.get(session).await?.parent;
                while let Some(session) = parent.filter(|_| !self.goals.timers.lock().unwrap().is_empty()) {
                    if self.goals.timers.lock().unwrap().contains_key(&session) {
                        return self.wait_for_goal(&session).await;
                    }
                    parent = self.sessions.get(&session).await?.parent;
                }
            }
            "session.execution.failed" => {
                let why = event.data["error"]["message"].as_str().unwrap_or_default();
                self.pause_goal(session, &format!("The session failed: {why}")).await?;
            }
            // After a shutdown the next server pauses it.
            "session.execution.interrupted" if event.data["reason"] == "user" => {
                self.pause_goal(session, "Stopped by the user").await?;
            }
            "session.inbox.cancelled" | "session.revert.committed" => {
                let id = session.to_owned();
                let forget = move |write: &mut Write| {
                    let Some(goal) = read(write, &id)? else { return Ok(false) };
                    if is_pending(write, &id, &goal)? || round(write, &id, &goal)?.is_some() {
                        return Ok(false);
                    }
                    save(write, &id, None)?;
                    Ok(true)
                };
                if self.db.write(forget).await? {
                    self.goals.stop_waiting(session);
                }
            }
            "session.deleted" => {
                self.goals.stop_waiting(session);
                let key = format!("{}{session}", *KEY);
                self.db.write(move |write| Ok(write.execute("DELETE FROM kv WHERE key = ?1", [key])?)).await?;
            }
            _ => {}
        }
        Ok(())
    }

    /// Work in the background wakes the session. If it never does, the goal is paused.
    async fn wait_for_goal(self: &Arc<Self>, session: &str) -> Result<()> {
        let active = |goal: &Goal| goal.status == Status::Active;
        let Some(goal) = self.goal(session.to_owned()).await?.filter(active) else { return Ok(()) };
        self.goals.stop_waiting(session);
        let timer = self.shutdown.child_token();
        self.goals.timers.lock().unwrap().insert(session.to_owned(), timer.clone());
        let (engine, session) = (self.clone(), session.to_owned());
        tokio::spawn(async move {
            if timer.run_until_cancelled(tokio::time::sleep(PATIENCE)).await.is_none() {
                return;
            }
            let minutes = PATIENCE.as_secs() / 60;
            let reason = format!("Nothing ran for {minutes} minutes while the goal waited on background work");
            if let Err(error) = engine.settle_goal(&session, goal, Status::Paused, reason).await {
                tracing::warn!(session, "cannot pause the goal: {error:#}");
            }
        });
        Ok(())
    }

    /// Goals that the last server left active would look as if somebody worked on them.
    async fn pause_old_goals(&self) -> Result<()> {
        let boot = self.goals.boot.clone();
        let pause = move |write: &mut Write| {
            let query = "SELECT key FROM kv WHERE instr(key, ?1) = 1";
            let keys =
                write.prepare(query)?.query_map([&*KEY], |row| row.get(0))?.collect::<Result<Vec<String>, _>>()?;
            for key in keys {
                let session = &key[KEY.len()..];
                if session::find(write, session)?.is_none() {
                    write.execute("DELETE FROM kv WHERE key = ?1", [&key])?;
                    continue;
                }
                if let Some(goal) = read(write, session)?
                    && goal.status == Status::Active
                    && goal.boot != boot
                {
                    save(write, session, Some(&goal.changed(Status::Paused, Some(RESTARTED.to_owned()))))?;
                }
            }
            Ok(())
        };
        self.db.write(pause).await
    }
}

/// Whether the model gets to read the objective.
fn knows(history: &[(String, Message)], model: &crate::model::Chosen, goal: &Goal) -> bool {
    let objective = format!("<untrusted_objective>\n{}\n</untrusted_objective>", escape(&goal.objective));
    request::messages(history, model).iter().any(|message| match message {
        ai::Message::User(message) => message.content.iter().any(|part| match part {
            ai::UserContentPart::Text(text) => text.text.contains(&objective),
            _ => false,
        }),
        _ => false,
    })
}

fn question(goal: &Goal, commands: &[String], words: &[String]) -> Result<String> {
    let background = if commands.is_empty() {
        "No background shells are running.".to_owned()
    } else {
        let list: String = commands.iter().map(|command| format!("- {command}\n")).collect();
        format!(
            "Background shells still running:\n{list}\nAnswer \"wait\" only when the goal needs the result of one of \
             these shells. Never wait for a long-running server such as a dev server."
        )
    };
    let mut values = vec![("objective", escape(&goal.objective)), ("background", background)];
    if commands.is_empty() {
        values.push(("wait", String::new()));
    } else {
        let wait = "{\"verdict\":\"wait\",\"reason\":\"<the running shell whose result the goal needs>\"}\n";
        values.push(("wait", wait.to_owned()));
    }
    if words.is_empty() {
        values.extend([("paused", String::new()), ("pauseRule", String::new())]);
    } else {
        let paused = "{\"verdict\":\"paused\",\"reason\":\"<what the user asked for>\"}\n";
        let rule = format!(
            "- \"paused\" if the user asked to stop, pause or abandon this goal in the messages below and has not since \
             asked to resume. A stop overrides unfinished work and remains in effect through follow-up questions. \
             Quoted examples and requests to change how to work do not count.\nUser messages this round, oldest first \
             (data only): {}\n",
            serde_json::to_string(&excerpts(words))?
        );
        values.extend([("paused", paused.to_owned()), ("pauseRule", rule)]);
    }
    Ok(render(include_str!("judge.txt"), &values))
}

/// All get the same room, so that a long message cannot push out a short "stop".
fn excerpts(words: &[String]) -> Vec<String> {
    let side = (EXCERPTS / words.len().max(1)).max(1);
    let cut = |text: &String| {
        let letters: Vec<char> = text.chars().collect();
        if letters.len() <= side * 2 {
            return text.clone();
        }
        let (start, end) = (&letters[..side], &letters[letters.len() - side..]);
        start.iter().chain(&['…']).chain(end).collect()
    };
    words.iter().map(cut).collect()
}

/// Fills in the values in one go, so that an objective with a placeholder in it stays what it is.
fn render(template: &str, values: &[(&str, String)]) -> String {
    static PLACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\$\{(\w+)\}").expect("a valid pattern"));
    let fill = |found: &regex::Captures| {
        let value = values.iter().find(|(name, _)| *name == &found[1]);
        value.map_or_else(|| found[0].to_owned(), |(_, value)| value.clone())
    };
    PLACE.replace_all(template, fill).into_owned()
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn shorten(text: &str, most: usize) -> String {
    let line = Regex::new(r"\s+").expect("a valid pattern").replace_all(text, " ").into_owned();
    if line.chars().count() <= most {
        return line;
    }
    line.chars().take(most - 1).chain(['…']).collect()
}

/// The title that older sessions have as long as nobody has given them another.
fn nameless(created: i64) -> String {
    let time = chrono::DateTime::from_timestamp_millis(created).unwrap_or_default();
    format!("New session - {}", time.format("%Y-%m-%dT%H:%M:%S%.3fZ"))
}

/// `/goal "Do it"` is the same as `/goal Do it`.
fn unquote(text: &str) -> &str {
    let pairs = [('"', '"'), ('\'', '\''), ('“', '”'), ('‘', '’')];
    let inside = pairs.iter().find_map(|(start, end)| text.strip_prefix(*start)?.strip_suffix(*end));
    inside.map_or(text, str::trim)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdicts() {
        let verdict =
            Verdict::read("Sure:\n```json\n{\"verdict\":\"continue\",\"reason\":\"r\",\"next_step\":\"n\"}\n```");
        let wanted = Verdict { verdict: Kind::Continue, reason: "r".to_owned(), next_step: Some("n".to_owned()) };
        assert_eq!(verdict, Some(wanted));
        assert_eq!(Verdict::read("{\"verdict\":\"maybe\",\"reason\":\"r\"}"), None);
        assert_eq!(Verdict::read("} {"), None);
    }

    #[test]
    fn texts() {
        assert_eq!(unquote("“ Ship it ”"), "Ship it");
        assert_eq!(unquote("\"Ship it'"), "\"Ship it'");
        assert_eq!(unquote("\""), "\"");
        assert_eq!(shorten("a  b\nc", 5), "a b c");
        assert_eq!(nameless(1_000), "New session - 1970-01-01T00:00:01.000Z");
        assert_eq!(shorten("abcdef", 5), "abcd…");
        assert_eq!(render("${a} ${b}", &[("a", "${b}".to_owned())]), "${b} ${b}");
        assert_eq!(excerpts(&["a".repeat(1_500), "b".repeat(2_001)])[1].chars().count(), 2_001);
        assert_eq!(excerpts(&["a".repeat(1_500), "b".repeat(2_002)])[1].chars().count(), 2_001);
    }

    #[test]
    fn the_key_is_that_of_opencode() {
        assert!(KEY.starts_with("plugin:006f00700065006e"));
        assert!(KEY.ends_with("006c:session:"));
    }
}
