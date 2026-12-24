mod account;
mod agent;
mod attachment;
mod command;
mod config;
mod db;
mod error;
mod event;
mod find;
mod form;
mod git;
mod http;
mod id;
mod input;
mod job;
mod launch;
mod lists;
mod lock;
mod markdown;
mod mcp;
mod media;
mod model;
mod page;
mod paths;
mod permission;
mod project;
mod run;
mod script;
mod service;
mod session;
mod shell;
mod skill;
mod snapshot;
mod sort;
mod terminal;
mod tool;
mod vcs;
mod watch;
mod websearch;

use std::env;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use clap::{Args, Parser, Subcommand};
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio_util::sync::CancellationToken;
use tracing_subscriber::EnvFilter;

use crate::account::store::Store;
use crate::config::Config;
use crate::db::Database;
use crate::event::Bus;
use crate::find::Finder;
use crate::http::App;
use crate::lists::Lists;
use crate::model::Models;
use crate::paths::{Identity, Paths, setting};
use crate::project::Projects;
use crate::service::Registration;
use crate::session::Sessions;
use crate::watch::Watcher;
use crate::websearch::Search;

/// How long requests may take to finish once the server is told to stop.
const PATIENCE: Duration = Duration::from_secs(5);

/// A small agent server with the HTTP interface of opencode.
#[derive(Parser)]
#[command(version, args_conflicts_with_subcommands = true)]
struct Options {
    #[command(subcommand)]
    task: Option<Task>,
    #[command(flatten)]
    serve: Serve,
}

#[derive(Subcommand)]
enum Task {
    /// Open the terminal interface of the installed opencode, best with --as-opencode. Starts oc-slim in the background if
    /// it is not running.
    Tui {
        /// Experimental: take the place of the opencode server, with its settings, accounts and sessions.
        #[arg(long)]
        as_opencode: bool,
        /// With --as-opencode: also if opencode is working on something.
        #[arg(long, requires = "as_opencode")]
        force: bool,
        /// Passed on to opencode.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        rest: Vec<String>,
    },
    /// Stop the running oc-slim. Work that is cut off goes on with the next `oc-slim tui`.
    Stop,
}

#[derive(Args)]
struct Serve {
    /// 127.0.0.1, or what is set for the server of opencode with --as-opencode.
    #[arg(long)]
    hostname: Option<String>,
    /// 4096, or the port of opencode with --as-opencode.
    #[arg(long)]
    port: Option<u16>,
    /// Experimental: take the place of the opencode server, with its settings, accounts and sessions.
    #[arg(long)]
    as_opencode: bool,
    /// With --as-opencode: also if opencode is working on something.
    #[arg(long, requires = "as_opencode")]
    force: bool,
    /// Continue what the last exit cut off. Only for the one server that uses the database.
    #[arg(long)]
    resume: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    let Options { task, serve: options } = Options::parse();
    let level = EnvFilter::try_from_env("OC_SLIM_LOG").unwrap_or_else(|_| EnvFilter::new("warn"));
    tracing_subscriber::fmt().with_env_filter(level).with_writer(std::io::stderr).init();
    // Fails only if there is one already. The SDK uses the same.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = || reqwest::Client::builder().user_agent(run::USER_AGENT);

    let nearby = client().no_proxy().build()?;
    let identity = |as_opencode| if as_opencode { Identity::Opencode } else { Identity::Own };
    match task {
        Some(Task::Tui { as_opencode, force, rest }) => {
            return launch::tui(identity(as_opencode), force, &rest, &nearby).await;
        }
        Some(Task::Stop) => return launch::stop(&nearby).await,
        None => {}
    }

    let identity = identity(options.as_opencode);
    let paths = Paths::from_env(identity)?;
    let (mut hostname, mut port, mut given) = ("127.0.0.1".to_owned(), 4096, setting("SERVER_PASSWORD"));
    if options.as_opencode {
        let settings = service::Settings::read(&paths.config)?;
        (hostname, port, given) = (settings.hostname, settings.port, settings.password);
        // Before anything is ended, so that opencode keeps running if we cannot do its work.
        db::check_opencode(&paths.database)?;
        service::take_over(&paths.registration, &nearby, options.force).await?;
        launch::warn(&paths);
    } else {
        launch::recommend();
    }
    let place = (options.hostname.unwrap_or(hostname), options.port.unwrap_or(port));
    std::fs::create_dir_all(&paths.tmp)?;
    std::fs::create_dir_all(&paths.own)?;
    let password = given.clone().unwrap_or_else(|| BASE64_URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>()));
    let listener = TcpListener::bind(place).await.context("cannot listen")?;
    let address = format!("http://{}", listener.local_addr()?);
    // Clients that find us from here on have to wait until we answer, but do not start a server of their own.
    let register = |file| Registration::new(file, identity.version(), &address, &password);
    let registration = register(&paths.registration)?;
    let entry = options.as_opencode.then(|| register(&paths.entry)).transpose()?;
    let bus = Bus::default();
    let db = Database::open(&paths, identity, bus.clone()).await?;
    let projects = Arc::new(Projects::new(db.clone()));
    let stop = CancellationToken::new();
    let watcher = Watcher::new()?;
    let config = Config::new(paths.clone(), projects.clone(), bus.clone(), watcher.clone())?;
    let lists = Lists::new(paths.clone(), bus.clone(), config.clone(), watcher);
    let sessions = Arc::new(Sessions::new(db.clone(), projects));
    let accounts = Arc::new(Store::open(db.clone()).await?);
    let search = Search::new(client().build()?, db.clone(), accounts.clone());
    let models = Arc::new(Models::new(&paths, db.clone(), bus.clone(), accounts, client().build()?));
    tokio::spawn(models.clone().follow_workspace(stop.clone()));
    if setting("DISABLE_MODELS_FETCH").is_none() {
        tokio::spawn(models.clone().follow(stop.clone()));
    }
    let engine =
        run::Engine::new(db.clone(), bus.clone(), paths.clone(), config.clone(), sessions.clone(), models, search)?;
    let app = App {
        version: identity.version(),
        password,
        here: env::current_dir()?,
        tmp: paths.tmp.clone(),
        address: address.clone(),
        config,
        lists,
        engine: engine.clone(),
        finder: Finder::default(),
        tickets: Default::default(),
        branches: vcs::Watch::new(bus.clone())?,
        bus,
        sessions,
        stop: stop.clone(),
    };

    // Nobody else uses the database of opencode now, and opencode itself continues its work at the start too.
    if options.resume || options.as_opencode {
        engine.resume().await.context("cannot continue the last work")?;
    }

    println!("server listening on {address}");
    if given.is_none() && !options.as_opencode {
        println!("server password {}", app.password);
    }
    let mut terminate = signal(SignalKind::terminate())?;
    let farewell = tokio::spawn({
        let stop = stop.clone();
        async move {
            let replaced = async {
                registration.replaced().await;
                tracing::warn!("another server has taken over");
            };
            tokio::select! {
                () = replaced, if options.as_opencode => {}
                _ = terminate.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
            stop.cancel();
            engine.close().await;
            registration
        }
    });
    let serve =
        axum::serve(listener, http::router(Arc::new(app))).with_graceful_shutdown(stop.clone().cancelled_owned());
    let late = async {
        stop.cancelled().await;
        tokio::time::sleep(PATIENCE).await;
    };
    tokio::select! {
        result = serve => result?,
        () = late => tracing::warn!("some requests did not finish in time"),
    }
    // The entry goes last. Until then, clients wait for us instead of starting another server.
    let registration = if stop.is_cancelled() { Some(farewell.await?) } else { None };
    db.close().await;
    drop((registration, entry));
    Ok(())
}
