//! Opens the terminal interface of the installed opencode. The server behind it runs in the background, is started when
//! it is not there yet, and stays when the interface is closed.

use std::fs::{self, File, OpenOptions};
use std::io::ErrorKind;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use tokio::time::{Instant, sleep};

use crate::paths::{Identity, OPENCODE, Paths};
use crate::service::{self, Info};

/// How long the server may take to answer. It may have to wait for the one of opencode to end.
const START: Duration = Duration::from_secs(30);

/// Said whenever the server works with conversations of its own.
pub fn recommend() {
    eprintln!(
        "Tip: use --as-opencode to work with your opencode sessions, also from plain `opencode`.\n\
         Server plugins of opencode do not run.\n"
    );
}

/// Said whenever the server works with the conversations of opencode.
pub fn warn(paths: &Paths) {
    eprintln!(
        "Experimental: oc-slim now stands in for opencode, and reads and writes your real opencode sessions.\n\
         Until it stops, `opencode` in any folder uses it. Do not open the desktop app of opencode meanwhile.\n\
         Server plugins of opencode do not run. `oc-slim stop` puts opencode back.\n\
         No backup is made. To make one yourself:\n  \
         sqlite3 '{}' \"VACUUM INTO 'opencode-backup.db'\"\n",
        paths.database.display()
    );
}

/// Replaces this program with opencode's, which gets `rest`.
pub async fn tui(identity: Identity, force: bool, rest: &[String], client: &reqwest::Client) -> Result<()> {
    let paths = Paths::from_env(identity)?;
    let installed = version()?;
    let mut opencode = Command::new("opencode");
    match identity {
        Identity::Own => {
            recommend();
            let info = server(identity, &paths, force, client).await?;
            opencode.args(["--server", &info.url]);
            opencode.envs(info.password.map(|password| ("OPENCODE_PASSWORD", password)));
        }
        // It finds the server by itself.
        Identity::Opencode => {
            // Any other would put its own server back at once.
            ensure!(installed == OPENCODE, "this works with opencode {OPENCODE} only, and {installed} is installed");
            server(identity, &paths, force, client).await?;
        }
    }
    Err(opencode.args(rest).exec()).context("cannot start opencode")
}

/// Which opencode is installed.
fn version() -> Result<String> {
    let output = match Command::new("opencode").arg("--version").stdin(Stdio::null()).output() {
        Err(error) if error.kind() == ErrorKind::NotFound => {
            bail!("opencode is not installed, or not on the PATH. oc-slim uses its interface: https://opencode.ai")
        }
        output => output.context("cannot start opencode")?,
    };
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(text.split_whitespace().last().unwrap_or("an unknown version").trim_start_matches('v').to_owned())
}

/// The running server, or a new one in the background.
async fn server(identity: Identity, paths: &Paths, force: bool, client: &reqwest::Client) -> Result<Info> {
    if let Some(info) = service::find(&paths.entry, client).await {
        return Ok(info);
    }
    fs::create_dir_all(paths.entry.parent().context("no state folder")?)?;
    // Of two interfaces that open at the same moment, one starts the server and the other one waits for it.
    let lock = File::create(paths.entry.with_extension("lock"))?;
    lock.lock()?;
    if let Some(info) = service::find(&paths.entry, client).await {
        return Ok(info);
    }

    // Only for the user, as the password may be in it.
    let log = paths.entry.with_extension("log");
    let output = OpenOptions::new().create(true).write(true).truncate(true).mode(0o600).open(&log)?;
    let mut command = Command::new(std::env::current_exe()?);
    match identity {
        // Nobody has to know the port, and another program may have the usual one.
        Identity::Own => command.args(["--resume", "--port", "0"]),
        Identity::Opencode => command.arg("--as-opencode").args(force.then_some("--force")),
    };
    let mut child = command
        .stdin(Stdio::null())
        .stdout(output.try_clone()?)
        .stderr(output)
        // Ctrl+C in the interface, and closing its window, are not meant for the server.
        .process_group(0)
        .spawn()
        .context("cannot start the server")?;
    let deadline = Instant::now() + START;
    loop {
        if let Some(info) = service::find(&paths.entry, client).await {
            if identity == Identity::Opencode {
                warn(paths);
            }
            return Ok(info);
        }
        if child.try_wait()?.is_some() {
            bail!("the server did not start:\n{}", fs::read_to_string(&log).unwrap_or_default().trim());
        }
        if Instant::now() > deadline {
            child.kill()?;
            bail!("the server does not answer. {} says why", log.display());
        }
        sleep(Duration::from_millis(20)).await;
    }
}

/// Ends the servers of this program, however they were started.
pub async fn stop(client: &reqwest::Client) -> Result<()> {
    let mut found = false;
    for identity in [Identity::Own, Identity::Opencode] {
        if !service::stop(&Paths::from_env(identity)?.entry, client).await? {
            continue;
        }
        found = true;
        match identity {
            Identity::Own => println!("oc-slim has stopped"),
            Identity::Opencode => println!("oc-slim has stopped, and opencode is itself again"),
        }
    }
    if !found {
        println!("oc-slim is not running");
    }
    Ok(())
}
