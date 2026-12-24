//! Runs a command for the model.

use std::path::Path;
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};

use super::files::{Kind, Target, outside};
use super::output::{MAX_BYTES, MAX_LINES, ends};
use super::{Call, Failure, Output, Tool, arguments, fields};
use crate::event::Event;
use crate::permission::{Wish, has_ban};
use crate::session::message::{Content, Problem};
use crate::shell::parse::{Opaque, Script, parse};
use crate::shell::{Info, Start, Status};

const TIMEOUT: u64 = 120_000;
const MAX_TIMEOUT: u64 = 600_000;
/// How long the user waits at most for a command that does not want to stop.
const STOPPING: Duration = Duration::from_millis(500);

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
        if background == Some(true) {
            return Err(Failure::new("Commands cannot run in the background yet."));
        }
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
        let running = engine
            .shells
            .start(Start {
                command: command.clone(),
                cwd: folder.path,
                shell: turn.shell(),
                folder: engine.paths.data.join("shell").join(&turn.project.id),
                location: turn.log.location.clone(),
                metadata: fields(json!({"sessionID": session, "callID": call.id})),
                env,
            })
            .map_err(|_| Failure::new(format!("Unable to execute command: {command}")))?;
        call.progress(fields(json!({"shellID": running.info().id}))).await?;

        let limit = Duration::from_millis(timeout.filter(|timeout| *timeout > 0).unwrap_or(TIMEOUT).min(MAX_TIMEOUT));
        let (info, timed_out) = tokio::select! {
            info = running.finished() => (info, false),
            () = call.stop.cancelled() => {
                running.stop();
                let info = tokio::time::timeout(STOPPING, running.finished()).await;
                return Err(interrupted(call, info.unwrap_or_else(|_| running.info())).await);
            }
            () = tokio::time::sleep(limit) => {
                running.stop();
                (running.finished().await, true)
            }
        };
        let (shown, truncated) = capture(&info.file).await;
        let mut metadata = fields(json!({"status": "completed", "truncated": truncated}));
        metadata.extend(info.exit.map(|exit| ("exit".to_owned(), exit.into())));
        metadata.extend(info.signal.map(|signal| ("signal".to_owned(), signal.into())));
        let notice = match (timed_out, info.exit) {
            (true, _) => {
                metadata.insert("timeout".to_owned(), true.into());
                Some(format!(
                    "Command timed out after {} seconds. If it needs longer and isn't waiting for input, rerun with a \
                     larger timeout.\nExit code: {}",
                    limit.as_secs_f64(),
                    code(&info)
                ))
            }
            (false, Some(0)) => None,
            _ => Some(format!("Exit code: {}", code(&info))),
        };
        let shown = match (shown.is_empty(), info.exit) {
            (false, _) => shown,
            (true, Some(0)) => "(no output, exit code 0)".to_owned(),
            (true, _) => "(no output)".to_owned(),
        };
        let content = [Some(shown), notice].into_iter().flatten().map(Content::text).collect();
        Ok(Output { content, metadata, after: vec![job(call, &info, "completed")] })
    }
}

fn code(info: &Info) -> String {
    match (info.exit, info.signal) {
        (Some(exit), _) => exit.to_string(),
        (None, Some(name)) => match name.parse::<nix::sys::signal::Signal>() {
            Ok(signal) => format!("{} ({name})", 128 + signal as i32),
            Err(_) => "unknown".to_owned(),
        },
        (None, None) => "unknown".to_owned(),
    }
}

fn job(call: &Call<'_>, info: &Info, status: &str) -> Event {
    let info = json!({
        "kind": "shell",
        "id": info.id,
        "sessionID": &*call.turn.log.session,
        "status": status,
        "title": info.command,
        "time": info.time,
        "shellID": info.id,
        "command": info.command,
    });
    Event::new("experimental.job.updated", json!({"info": info}))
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
    call.turn.engine.bus.publish(job(call, &info, "completed").at(call.turn.log.location.clone()));
    let message = if shown.is_empty() { notice.clone() } else { format!("{shown}\n\n{notice}") };
    Failure::new(message)
        .with("interrupted", true)
        .with("truncated", truncated)
        .with("shellID", info.id)
        .with("notice", notice)
}

/// What a command printed, or its start and end if that is a lot.
async fn capture(file: &Path) -> (String, bool) {
    let path = file.to_owned();
    let read = tokio::task::spawn_blocking(move || read_ends(&path)).await;
    match read {
        Ok(Ok(found)) => found,
        _ => ("Shell command output is no longer available.".to_owned(), false),
    }
}

fn read_ends(path: &Path) -> std::io::Result<(String, bool)> {
    use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path)?;
    let size = file.metadata()?.len();
    let edge = MAX_BYTES as u64;
    let mut head = vec![];
    file.by_ref().take(edge + 4).read_to_end(&mut head)?;
    let mut lines = 0;
    let mut last = b'\n';
    file.seek(SeekFrom::Start(0))?;
    let mut input = BufReader::with_capacity(1 << 16, file.by_ref().take(size));
    loop {
        let bytes = input.fill_buf()?;
        let Some(end) = bytes.last() else { break };
        last = *end;
        lines += bytes.iter().filter(|byte| **byte == b'\n').count();
        let used = bytes.len();
        input.consume(used);
    }
    lines += usize::from(last != b'\n');
    if size <= edge && lines <= MAX_LINES {
        return Ok((String::from_utf8_lossy(&head).into_owned(), false));
    }
    let from = size.saturating_sub(edge + 4);
    file.seek(SeekFrom::Start(from))?;
    let mut tail = vec![];
    file.take(size - from).read_to_end(&mut tail)?;
    let ends = ends(&head, &tail, from as usize, size as usize, MAX_BYTES, MAX_LINES);
    Ok((ends.show(Some(lines), &format!("full output saved to {}", path.display())), true))
}
