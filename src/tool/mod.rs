//! The tools of the agent. Each one checks its input, asks for approval and then acts.

pub mod files;
mod output;
mod patch;
mod question;
mod read;
mod search;
mod shell;
mod write;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::event::Event;
use crate::input;
use crate::paths::Paths;
use crate::permission::{Asker, Refusal, Source, Wish, never};
use crate::run::Turn;
use crate::session::message::{Content, Native, Problem};
use crate::session::{Change, Rule};

const INTERRUPTED: &str = "Tool execution interrupted";
const HOUR: Duration = Duration::from_secs(60 * 60);

/// Something the agent can do.
#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &'static str;

    async fn run(&self, call: &Call<'_>, input: Value) -> Result<Output, Failure>;

    /// How long the tool may take to tidy up when it is stopped. Without that it is dropped where it is.
    fn patience(&self) -> Duration {
        Duration::ZERO
    }
}

/// What the model is told about a tool.
#[derive(Debug, Clone, Deserialize)]
pub struct Definition {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Debug, Default)]
pub struct Output {
    pub content: Vec<Content>,
    pub metadata: Native,
    /// Told right after the result.
    pub after: Vec<Event>,
}

impl Output {
    fn text(text: impl Into<String>) -> Self {
        Self { content: vec![Content::text(text)], ..Self::default() }
    }

    fn with(mut self, key: &str, value: impl Into<Value>) -> Self {
        self.metadata.insert(key.to_owned(), value.into());
        self
    }
}

#[derive(Debug)]
pub struct Failure {
    pub problem: Problem,
    pub content: Vec<Content>,
    pub metadata: Native,
    /// The user does not want the agent to go on.
    pub declined: bool,
}

impl Failure {
    pub fn new(message: impl Into<String>) -> Self {
        Problem::new("tool.execution", message).into()
    }

    fn with(mut self, key: &str, value: impl Into<Value>) -> Self {
        self.metadata.insert(key.to_owned(), value.into());
        self
    }
}

impl From<Problem> for Failure {
    fn from(problem: Problem) -> Self {
        Self { problem, content: vec![], metadata: Native::new(), declined: false }
    }
}

impl From<crate::error::Error> for Failure {
    fn from(error: crate::error::Error) -> Self {
        Problem::from(error).into()
    }
}

impl From<Refusal> for Failure {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::Forbidden(action) => {
                Problem::new("permission.rejected", format!("Permission denied: {action}")).into()
            }
            Refusal::Rejected(why) => Problem::new("permission.rejected", why).into(),
            Refusal::Declined => Self { declined: true, ..Problem::aborted("The user declined this tool call").into() },
            Refusal::Cancelled => Problem::aborted(INTERRUPTED).into(),
        }
    }
}

/// A tool call of the model.
pub struct Call<'a> {
    pub turn: &'a Turn,
    message: String,
    id: String,
    stop: CancellationToken,
    asker: Asker,
    progress: Mutex<Native>,
}

impl<'a> Call<'a> {
    pub fn new(turn: &'a Turn, message: String, id: String, stop: CancellationToken) -> Self {
        let asker = Asker {
            session: turn.log.session.to_string(),
            project: turn.project.id.clone(),
            location: turn.log.location.clone(),
            rules: turn.rules.clone(),
            source: Source { kind: "tool", message: message.clone(), call: id.clone() },
        };
        Self { turn, message, id, stop, asker, progress: Mutex::default() }
    }

    /// Returns once the user or the rules allow it.
    async fn ask(&self, wish: Wish<'_>) -> Result<(), Failure> {
        Ok(self.turn.engine.permissions.ask(&self.asker, wish).await??)
    }

    /// Whether it would be allowed without asking.
    async fn may(&self, action: &str, resource: &str) -> bool {
        let wish = Wish { action, resources: vec![resource.to_owned()], ..Wish::default() };
        let effect = self.turn.engine.permissions.judge(&self.asker, &wish).await;
        effect.is_ok_and(|effect| effect == crate::session::Effect::Allow)
    }

    /// Lets the user see how far the tool is. If it fails, this stays with the failure.
    async fn progress(&self, metadata: Native) -> Result<(), Failure> {
        self.progress.lock().unwrap().extend(metadata.clone());
        let change = Change::ToolProgress { message: self.message.clone(), id: self.id.clone(), metadata };
        Ok(self.turn.log.tell(change).await?)
    }
}

/// Reads the arguments, or tells the model what is wrong with them.
fn arguments<T: DeserializeOwned>(name: &str, value: Value) -> Result<T, Failure> {
    let given = serde_json::to_string_pretty(&value).unwrap_or_default();
    input::read(value).map_err(|mismatch| {
        Failure::new(format!(
            "Invalid arguments for tool \"{name}\":\n{}\n\nArguments provided:\n{given}\n\nUpdate the arguments and \
             call the tool again.",
            mismatch.as_line()
        ))
    })
}

pub struct Tools {
    tools: Vec<Box<dyn Tool>>,
    definitions: Vec<Definition>,
    limits: output::Limits,
}

impl Tools {
    pub fn new(paths: &Paths) -> Self {
        let locks = Arc::new(Locks::default());
        let later = ["skill", "subagent", "webfetch", "websearch", "execute"];
        let mut tools: Vec<Box<dyn Tool>> = vec![
            Box::new(write::Edit { locks: locks.clone() }),
            Box::new(write::Write { locks }),
            Box::new(search::Glob),
            Box::new(search::Grep),
            Box::new(question::Question),
            Box::new(read::Read),
            Box::new(shell::Shell),
        ];
        tools.extend(later.map(|name| Box::new(Later(name)) as Box<dyn Tool>));
        let definitions = serde_json::from_str(include_str!("definitions.json")).expect("the file is part of the code");
        let folder = paths.data.join("tool-output");
        sweep([folder.clone(), paths.data.join("shell")]);
        Self { tools, definitions, limits: output::Limits { folder } }
    }

    /// The tools the agent may use under these rules.
    pub fn definitions(&self, rules: &[Rule], shell: &Path) -> Vec<Definition> {
        let system = if cfg!(target_os = "macos") { "macOS" } else { "Linux" };
        let year = chrono::Local::now().format("%Y").to_string();
        let fill = |text: &str| {
            text.replace("${OS}", system).replace("${SHELL}", crate::shell::name(shell)).replace("${YEAR}", &year)
        };
        let allowed = self.definitions.iter().filter(|tool| !never(rules, action(&tool.name)));
        allowed.map(|tool| Definition { description: fill(&tool.description), ..tool.clone() }).collect()
    }

    pub async fn run(&self, name: &str, call: &Call<'_>, input: Value) -> Result<Output, Failure> {
        let tool = self.tools.iter().find(|tool| tool.name() == name);
        let tool = tool.ok_or_else(|| Failure::new(format!("The {name} tool is not available yet.")))?;
        let stopped = async {
            call.stop.cancelled().await;
            tokio::time::sleep(tool.patience()).await;
        };
        let result = tokio::select! {
            biased;
            result = tool.run(call, input) => result,
            () = stopped => Err(Problem::aborted(INTERRUPTED).into()),
        };
        match result {
            Ok(output) => Ok(self.limits.apply(output).await),
            Err(mut failure) => {
                let mut metadata = std::mem::take(&mut *call.progress.lock().unwrap());
                metadata.extend(failure.metadata);
                failure.metadata = metadata;
                Err(failure)
            }
        }
    }
}

fn fields(value: Value) -> Native {
    match value {
        Value::Object(fields) => fields,
        _ => Native::new(),
    }
}

/// The action that rules use for a tool.
fn action(tool: &str) -> &str {
    if tool == "write" { "edit" } else { tool }
}

/// Clears away old output, now and then every hour.
fn sweep(folders: [PathBuf; 2]) {
    std::thread::spawn(move || {
        loop {
            let [outputs, shells] = &folders;
            output::sweep(outputs);
            // The output of commands is kept apart for each project.
            let projects = std::fs::read_dir(shells).into_iter().flatten().flatten();
            projects.for_each(|project| output::sweep(&project.path()));
            std::thread::sleep(HOUR);
        }
    });
}

/// A tool the model knows of but that does nothing yet.
struct Later(&'static str);

#[async_trait]
impl Tool for Later {
    fn name(&self) -> &'static str {
        self.0
    }

    async fn run(&self, _: &Call<'_>, _: Value) -> Result<Output, Failure> {
        Err(Failure::new(format!("The {} tool is not available yet.", self.0)))
    }
}

/// Lets only one tool at a time change a file.
#[derive(Default)]
struct Locks(Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>);

impl Locks {
    async fn lock(&self, path: &Path) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self.0.lock().unwrap();
            locks.retain(|_, lock| Arc::strong_count(lock) > 1);
            locks.entry(crate::git::real(path)).or_default().clone()
        };
        lock.lock_owned().await
    }
}
