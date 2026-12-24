//! Runs a command for the model.

use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};

use super::files::{Kind, Target, outside};
use super::{Call, Failure, Output, Tool, arguments, fields};
use crate::job::Job;
use crate::permission::{Wish, has_ban};
use crate::session::message::{Content, Problem};
use crate::shell::ending::{Ending, capture};
use crate::shell::parse::{Opaque, Script, parse};
use crate::shell::{Info, Start, Status};

const TIMEOUT: u64 = 120_000;
const MAX_TIMEOUT: u64 = 600_000;
/// How long the user waits at most for a command that does not want to stop.
const STOPPING: Duration = Duration::from_millis(500);

const BACKGROUND: &str = "You will be notified automatically when the command finishes. The notification will include \
    the command's output. Unless the user explicitly asks otherwise, DO NOT poll for completion, even if you need the \
    final result to continue. Repeatedly sleeping and reading or searching the output file is polling, not useful \
    work. You may read the current output if it lets you do useful work now, but do not repeatedly check it while \
    waiting for the command to finish. Keep working on anything that does not depend on the result. If you have \
    nothing else to do, end your response; you will be resumed automatically when the command finishes.";

#[derive(Deserialize)]
#[serde(rename = "object")]
struct Input {
    command: String,
    workdir: Option<String>,
    timeout: Option<u64>,
    background: Option<bool>,
}

pub struct Shell;

#[async_trait]
impl Tool for Shell {
    fn name(&self) -> &'static str {
        "shell"
    }

    fn patience(&self) -> Duration {
        Duration::from_secs(5)
    }

    async fn run(&self, call: &Call<'_>, input: Value) -> Result<Output, Failure> {
        let Input { command, workdir, timeout, background } = arguments(self.name(), input)?;
        let (turn, engine) = (call.turn, &call.turn.engine);
        let folder = Target::new(turn, workdir.as_deref().unwrap_or("."), turn.here(), Kind::Folder);
        tokio::select! {
            biased;
            () = call.stop.cancelled() => {
                return Err(Failure::new("Command interrupted by the user before it started."));
            }
            approved = approve(call, &command, &folder) => approved?,
        }
        match folder.path.metadata() {
            Ok(info) if info.is_dir() => {}
            Ok(_) => {
                let text = format!("Working directory is not a directory: {}", folder.path.display());
                return Err(Problem::new("unknown", text).into());
            }
            Err(_) => {
                let text = format!("Working directory does not exist: {}", folder.path.display());
                return Err(Problem::new("unknown", text).into());
            }
        }
        let session = turn.log.session.to_string();
        let mut env: Vec<_> = [("AGENT", "1"), ("OPENCODE", "1"), ("OPENCODE_SESSION_ID", &session)]
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .to_vec();
        if std::env::var_os("AI_AGENT").is_none_or(|agent| agent.is_empty()) {
            env.push(("AI_AGENT".to_owned(), "opencode".to_owned()));
        }
        let background = background == Some(true);
        let mut metadata = fields(json!({"sessionID": session, "callID": call.id}));
        if background {
            metadata.insert("background".to_owned(), true.into());
        }
        let running = engine
            .shells
            .start(Start {
                command: command.clone(),
                cwd: folder.path,
                shell: turn.shell(),
                folder: engine.paths.data.join("shell").join(&turn.project.id),
                location: turn.log.location.clone(),
                metadata,
                base: engine.environment(&session),
                env,
            })
            .map_err(|_| Failure::new(format!("Unable to execute command: {command}")))?;
        let info = running.info();
        call.progress(fields(json!({"shellID": info.id}))).await?;
        let here = &turn.log.location;
        let job = Job::command(&session, &info);
        let limit = timeout.filter(|timeout| *timeout > 0);
        if background {
            // Here the limit is the end of the command, not of the wait for it.
            let limit = limit.map(Duration::from_millis);
            engine.detach(job, running, here.clone(), Some(here.clone()), limit).await?;
            return Ok(moved(&info, None));
        }

        let limit = Duration::from_millis(limit.unwrap_or(TIMEOUT).min(MAX_TIMEOUT));
        let sent_away = engine.jobs.wait_for(job, running.clone());
        let info = tokio::select! {
            info = running.finished() => info,
            () = call.stop.cancelled() => {
                engine.jobs.take(&info.id);
                running.stop();
                let info = tokio::time::timeout(STOPPING, running.finished()).await;
                return Err(interrupted(call, info.unwrap_or_else(|_| running.info())).await);
            }
            () = sent_away.cancelled() => return Ok(moved(&info, None)),
            () = tokio::time::sleep(limit) => {
                if let Some(awaited) = engine.jobs.take(&info.id) {
                    engine.detach(awaited.job, awaited.shell, here.clone(), Some(here.clone()), None).await?;
                }
                return Ok(moved(&info, Some(limit)));
            }
        };
        let Some(awaited) = engine.jobs.take(&info.id) else {
            // The user sent it to the background in the same moment.
            return Ok(moved(&info, None));
        };
        let ending = Ending::read(&info, None).await;
        let mut metadata = fields(json!({"status": "completed"}));
        metadata.extend(ending.metadata());
        let content =
            [Some(ending.text().to_owned()), ending.notice].into_iter().flatten().map(Content::text).collect();
        Ok(Output { content, metadata, after: vec![awaited.job.updated("completed")] })
    }
}

/// What the model hears about a command that goes on without it.
fn moved(info: &Info, limit: Option<Duration>) -> Output {
    let pid = info.pid.map(|pid| format!("PID: {pid}\n")).unwrap_or_default();
    let mut text = format!(
        "Command moved to the background (shell ID: {}).\n{pid}Output is streaming to: {}",
        info.id,
        info.file.display()
    );
    if let Some(limit) = limit {
        text.push_str(&format!(
            "\n\nThe command did not finish within its timeout of {} seconds and was moved to the background. Do not \
             start another copy while it is running.",
            limit.as_secs_f64()
        ));
    }
    let mut metadata = fields(json!({"status": "running", "truncated": false, "shellID": info.id}));
    metadata.extend(info.pid.map(|pid| ("pid".to_owned(), pid.into())));
    Output { content: vec![Content::text(text), Content::text(BACKGROUND)], metadata, after: vec![] }
}

/// Asks for the folders outside the project first, then for every command in the script.
async fn approve(call: &Call<'_>, command: &str, folder: &Target) -> Result<(), Failure> {
    let turn = call.turn;
    let script = match parse(command, &turn.engine.paths.home) {
        Ok(script) => script,
        Err(reason) => return approve_whole(call, command, reason).await,
    };
    let Script { commands, folders } = script;
    let mut targets = vec![folder.clone()];
    targets.extend(folders.iter().map(|place| Target::new(turn, place, &folder.path, Kind::Folder)));
    if let Some(wish) = outside(&targets) {
        call.ask(wish).await?;
    }
    if commands.is_empty() {
        return Ok(());
    }
    let (resources, save) = commands.into_iter().map(|command| (command.text, command.pattern)).unzip();
    call.ask(Wish { action: "shell", resources, save, metadata: None }).await
}

/// Nobody can tell what this script does, so it is approved as a whole or not at all.
async fn approve_whole(call: &Call<'_>, command: &str, reason: Opaque) -> Result<(), Failure> {
    if has_ban(&call.turn.rules, "shell") {
        return Err(Failure::new(format!(
            "Portable shell scanner cannot analyze command: {reason}. A shell deny rule is configured and the command \
             cannot be checked against it; rewrite it without eval or other dynamic execution."
        )));
    }
    let anywhere = Wish { action: "external_directory", resources: vec!["*".to_owned()], ..Wish::default() };
    call.ask(anywhere).await?;
    let metadata = Some(json!({"reason": reason.to_string()}));
    call.ask(Wish { action: "shell", resources: vec![command.to_owned()], save: vec![], metadata }).await
}

async fn interrupted(call: &Call<'_>, info: Info) -> Failure {
    let still = if info.status == Status::Running { "; it is still being stopped" } else { "" };
    let stopped = format!("Command interrupted by the user (shell ID: {}){still}.", info.id);
    let (shown, truncated) = capture(&info.file).await;
    let (shown, notice) = match (shown.as_str(), truncated) {
        (_, true) => (shown, stopped),
        ("", false) => (shown, format!("[no output; output file: {}]\n\n{stopped}", info.file.display())),
        (text, false) => (
            text.strip_suffix('\n').unwrap_or(text).to_owned(),
            format!("[full output saved to {}]\n\n{stopped}", info.file.display()),
        ),
    };
    call.turn
        .engine
        .bus
        .publish(Job::command(&call.turn.log.session, &info).updated("completed").at(call.turn.log.location.clone()));
    let message = if shown.is_empty() { notice.clone() } else { format!("{shown}\n\n{notice}") };
    Failure::new(message)
        .with("interrupted", true)
        .with("truncated", truncated)
        .with("shellID", info.id)
        .with("notice", notice)
}
