//! Runs the commands of the user: prompts with a name.

use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;

use futures_util::{StreamExt, TryStreamExt, stream};
use tokio::process::Command as Process;

use super::send::Extras;
use super::{Engine, Log, shell_of};
use crate::agent;
use crate::command::{self, Command};
use crate::config::Entry;
use crate::config::settings::Mode;
use crate::error::{Error, Result};
use crate::id;
use crate::job::Job;
use crate::session::inbox::Delivery;
use crate::session::{AgentId, Model, New};

/// How many of the shell commands in one template run at the same time.
const AT_ONCE: usize = 2;

impl Engine {
    pub async fn run_slash(
        self: &Arc<Self>,
        session: &str,
        name: &str,
        text: &str,
        extras: Extras,
        delivery: Delivery,
    ) -> Result<()> {
        let log = self.log(session).await?;
        let here = &log.location.directory;
        let entries = self.config.entries(here).await?;
        let project = self.projects.resolve(here).await?;
        let commands = command::all(&entries, &project.directory);
        let command = commands.get(name).ok_or_else(|| Error::CommandNotFound(name.to_owned()))?;
        let run = self.start_slash(&log, &entries, command, text, extras, delivery);
        run.await.map_err(|error| match error {
            // These say best themselves what is wrong.
            Error::Field { .. } | Error::Command { .. } | Error::SessionNotFound(_) => error,
            error => Error::Command { name: name.to_owned(), message: error.to_string() },
        })
    }

    async fn start_slash(
        self: &Arc<Self>,
        log: &Log,
        entries: &[Entry],
        command: &Command,
        text: &str,
        extras: Extras,
        delivery: Delivery,
    ) -> Result<()> {
        let Some(template) = &command.template else {
            let message = format!("The command /{} is not available yet.", command.name);
            return Err(Error::Command { name: command.name.clone(), message });
        };
        if !command.trusted {
            // Those that come with the server only know `$ARGUMENTS`, and hash marks and dollars stay what they are.
            let text = match template.contains("$ARGUMENTS") {
                true => template.replace("$ARGUMENTS", text.trim()),
                false => format!("{template}\n\n{}", text.trim()).trim().to_owned(),
            };
            let message = self.compose(log, text, None, extras).await?;
            self.enqueue(log.clone(), id::ascending("msg"), message, delivery, true).await?;
            return Ok(());
        }
        let agents = agent::all(entries, &self.paths.home);
        let agent = command.agent.as_ref().and_then(|id| agents.get(id));
        let own = command.model.as_ref().map(|model| Model {
            id: model.model.clone(),
            provider: model.provider.clone(),
            variant: model.variant.clone(),
        });
        let model = own.or_else(|| agent?.model.clone());
        let text = self.fill_in(log, entries, command::fill(template, text)).await?;

        if command.subagent.unwrap_or(agent.is_some_and(|agent| agent.mode == Mode::Subagent)) {
            let parent = self.sessions.get(&log.session).await?;
            let wanted = command.agent.clone().or(parent.agent.map(|agent| agent.0));
            let agent = match &wanted {
                Some(id) => agents.get(id),
                None => agent::default(entries, &agents),
            };
            let agent = agent.ok_or_else(|| Error::AgentNotFound(wanted.unwrap_or_default()))?;
            let title = command.description.clone().unwrap_or_else(|| command.name.clone());
            let model = model.or_else(|| agent.model.clone()).or(parent.model);
            let new = New::child(&log.session, title.clone(), agent.id.clone(), model);
            let child = self.sessions.create(new, log.location.clone()).await?;
            let text = format!("You are a subagent spawned by another session.\n{text}");
            let message = self.compose(log, text, None, extras).await?;
            return self.assign(Job::subagent(&log.session, &child.id, &agent.id, &title), message).await;
        }
        if let Some(agent) = &command.agent {
            self.sessions
                .select_agent(log.session.to_string(), AgentId(agent.clone()), Some(log.location.clone()))
                .await?;
        }
        if let Some(model) = model {
            self.sessions.select_model(log.session.to_string(), model, Some(log.location.clone())).await?;
        }
        let message = self.compose(log, text, None, extras).await?;
        self.enqueue(log.clone(), id::ascending("msg"), message, delivery, true).await?;
        Ok(())
    }

    /// Runs the shell commands in a text and puts their output in their place.
    async fn fill_in(&self, log: &Log, entries: &[Entry], text: String) -> Result<String> {
        let shell = shell_of(entries);
        let run = |source: &str| {
            let mut process = Process::new(&shell);
            process.args(["-c", source]).current_dir(Path::new(&log.location.directory)).stdin(Stdio::null());
            async move {
                let output = process.kill_on_drop(true).output().await.map_err(anyhow::Error::from)?;
                let both = [output.stdout, output.stderr].concat();
                Ok::<_, Error>(String::from_utf8_lossy(&both).into_owned())
            }
        };
        let parts = command::shell_parts();
        let work: Vec<_> =
            parts.captures_iter(&text).map(|found| run(found.get(1).map_or("", |part| part.as_str()))).collect();
        let outputs: Vec<String> = stream::iter(work).buffered(AT_ONCE).try_collect().await?;
        let mut outputs = outputs.into_iter();
        Ok(parts.replace_all(&text, |_: &regex::Captures| outputs.next().unwrap_or_default()).into_owned())
    }
}
