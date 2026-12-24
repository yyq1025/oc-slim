//! Lets clients on this computer find the server. As with opencode, a file in the state folder says where it listens and
//! what its password is. Taking the place of opencode means ending the server named there and putting our name in.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use serde_with::skip_serializing_none;
use tokio::time::{Instant, sleep};

/// What opencode gives its server to answer, and to end.
const ANSWER: Duration = Duration::from_secs(2);
const END: Duration = Duration::from_millis(11_500);
/// How often the server looks whether the file still names it.
const LOOK: Duration = Duration::from_secs(5);

/// The port of opencode. Its own servers do not start while one answers there.
const PORT: u16 = 0xC0DE;

#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Info {
    id: Option<String>,
    version: Option<String>,
    pub url: String,
    pid: i32,
    pub password: Option<String>,
}

fn read(file: &Path) -> Option<Info> {
    serde_json::from_slice(&fs::read(file).ok()?).ok()
}

/// How the user has set up the server of opencode.
#[derive(Debug, Deserialize)]
pub struct Settings {
    #[serde(default = "local")]
    pub hostname: String,
    #[serde(default = "port")]
    pub port: u16,
    pub password: Option<String>,
}

fn local() -> String {
    "127.0.0.1".to_owned()
}

fn port() -> u16 {
    PORT
}

impl Settings {
    pub fn read(config: &Path) -> Result<Self> {
        let file = config.join("service.json");
        let text = match fs::read_to_string(&file) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => "{}".to_owned(),
            text => text.with_context(|| format!("cannot read {}", file.display()))?,
        };
        serde_json::from_str(&text).with_context(|| format!("{} is broken", file.display()))
    }
}

/// The entry of this server. It disappears together with the value.
pub struct Registration {
    file: PathBuf,
    info: Info,
}

impl Registration {
    pub fn new(file: &Path, version: &str, url: &str, password: &str) -> Result<Self> {
        let id = uuid::Uuid::new_v4().to_string();
        let info = Info {
            version: Some(version.to_owned()),
            url: url.to_owned(),
            pid: std::process::id().try_into()?,
            password: Some(password.to_owned()),
            id: Some(id.clone()),
        };
        fs::create_dir_all(file.parent().context("no state folder")?)?;
        // Readers see either the old entry or the new one. Only the user may read the password.
        let draft = file.with_extension(format!("json.{id}.tmp"));
        let mut open = OpenOptions::new().create_new(true).write(true).mode(0o600).open(&draft)?;
        open.write_all(&serde_json::to_vec(&info)?)?;
        fs::rename(&draft, file)?;
        Ok(Self { file: file.to_owned(), info })
    }

    fn stands(&self) -> bool {
        read(&self.file).as_ref() == Some(&self.info)
    }

    /// Waits until another server has taken over.
    pub async fn replaced(&self) {
        while self.stands() {
            sleep(LOOK).await;
        }
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        if self.stands() {
            // The next server replaces the entry anyway.
            let _ = fs::remove_file(&self.file);
        }
    }
}

async fn ask(info: &Info, client: &reqwest::Client, path: &str) -> reqwest::Result<Value> {
    let request = client.get(format!("{}{path}", info.url)).basic_auth("opencode", info.password.as_ref());
    request.timeout(ANSWER).send().await?.error_for_status()?.json().await
}

/// The server that `file` names, if it is still there. Its number may belong to any other program by now, so it has to
/// answer for itself.
pub async fn find(file: &Path, client: &reqwest::Client) -> Option<Info> {
    let info = read(file)?;
    let about = ask(&info, client, "/api/info").await.ok()?;
    (about["pid"] == info.pid).then_some(info)
}

/// Asks a server to end, and waits until it has or `is_gone` says so.
async fn end(info: &Info, is_gone: impl Fn() -> bool) -> Result<()> {
    let pid = Pid::from_raw(info.pid);
    kill(pid, Signal::SIGTERM).context("cannot stop the server")?;
    let deadline = Instant::now() + END;
    while !is_gone() && kill(pid, None).is_ok() {
        ensure!(Instant::now() <= deadline, "the server (process {pid}) does not stop");
        sleep(Duration::from_millis(20)).await;
    }
    Ok(())
}

/// Ends our own server that `file` names. Tells whether there was one.
pub async fn stop(file: &Path, client: &reqwest::Client) -> Result<bool> {
    let Some(info) = find(file, client).await else { return Ok(false) };
    // The entry goes last. An open interface may have started the server, and then its process stays in the list.
    end(&info, || read(file).as_ref() != Some(&info)).await?;
    Ok(true)
}

/// Ends the server that `file` names. Nothing happens while it still works on something, unless `force` is set.
pub async fn take_over(file: &Path, client: &reqwest::Client, force: bool) -> Result<()> {
    let Some(info) = find(file, client).await else {
        if let Some(info) = read(file) {
            tracing::warn!(pid = info.pid, "the registered server does not answer; it is left alone");
        }
        return Ok(());
    };
    if !force {
        let active =
            ask(&info, client, "/api/session/active").await.context("cannot tell whether opencode is working")?;
        let busy = active["data"].as_object().map_or(0, Map::len);
        ensure!(busy == 0, "opencode is working on {busy} session(s). Wait, or use --force to interrupt them");
    }
    end(&info, || false).await.context("opencode still runs, so its database was not touched")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_entry_belongs_to_one_server() {
        let folder = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let file = folder.join("state/service.json");
        let first = Registration::new(&file, "1", "http://127.0.0.1:1", "a").unwrap();
        assert!(first.stands());
        let second = Registration::new(&file, "1", "http://127.0.0.1:2", "b").unwrap();
        first.replaced().await;
        drop(first);
        assert!(second.stands());
        drop(second);
        assert!(!file.exists());
        fs::remove_dir_all(folder).unwrap();
    }
}
