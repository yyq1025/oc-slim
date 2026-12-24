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
mod session;
mod shell;
mod skill;
mod snapshot;
mod sort;
mod terminal;
mod tool;
mod vcs;
mod websearch;

use std::env;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use clap::Parser;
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
use crate::model::Models;
use crate::paths::{Paths, setting};
use crate::project::Projects;
use crate::session::Sessions;
use crate::websearch::Search;

/// How long requests may take to finish once the server is told to stop.
const PATIENCE: Duration = Duration::from_secs(5);

/// A small agent server with the HTTP interface of opencode.
#[derive(Parser)]
#[command(version)]
struct Options {
    #[arg(long, default_value = "127.0.0.1")]
    hostname: IpAddr,
    #[arg(long, default_value_t = 4096)]
    port: u16,
    /// Continue what the last exit cut off. Only for the one server that uses the database.
    #[arg(long)]
    resume: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    let options = Options::parse();
    let level = EnvFilter::try_from_env("OC_SLIM_LOG").unwrap_or_else(|_| EnvFilter::new("warn"));
    tracing_subscriber::fmt().with_env_filter(level).with_writer(std::io::stderr).init();
    let paths = Paths::from_env()?;
    std::fs::create_dir_all(&paths.tmp)?;
    let given = setting("SERVER_PASSWORD");
    let password = given.clone().unwrap_or_else(|| BASE64_URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>()));
    let bus = Bus::default();
    let db = Database::open(&paths.database, bus.clone()).await?;
    let projects = Arc::new(Projects::new(db.clone()));
    let listener = TcpListener::bind((options.hostname, options.port)).await.context("cannot listen")?;
    let address = format!("http://{}", listener.local_addr()?);
    let stop = CancellationToken::new();
    let config = Config::new(paths.clone(), projects.clone(), bus.clone())?;
    let sessions = Arc::new(Sessions::new(db.clone(), projects));
    let accounts = Arc::new(Store::open(db.clone()).await?);
    // Fails only if there is one already. The SDK uses the same.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = || reqwest::Client::builder().user_agent(run::USER_AGENT);
    let search = Search::new(client().build()?, db.clone(), accounts.clone());
    let models = Arc::new(Models::new(&paths, db.clone(), bus.clone(), accounts, client().build()?));
    if setting("DISABLE_MODELS_FETCH").is_none() {
        tokio::spawn(models.clone().follow(stop.clone()));
    }
    let engine =
        run::Engine::new(db.clone(), bus.clone(), paths.clone(), config.clone(), sessions.clone(), models, search)?;
    let app = App {
        password,
        here: env::current_dir()?,
        tmp: paths.tmp.clone(),
        address: address.clone(),
        config,
        engine: engine.clone(),
        finder: Finder::default(),
        tickets: Default::default(),
        branches: vcs::Watch::new(bus.clone())?,
        bus,
        sessions,
        stop: stop.clone(),
    };

    if options.resume {
        engine.resume().await.context("cannot continue the last work")?;
    }

    println!("server listening on {address}");
    if given.is_none() {
        println!("server password {}", app.password);
    }
    let mut terminate = signal(SignalKind::terminate())?;
    let farewell = tokio::spawn({
        let stop = stop.clone();
        async move {
            tokio::select! {
                _ = terminate.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
            stop.cancel();
            engine.close().await;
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
    if stop.is_cancelled() {
        farewell.await?;
    }
    db.close().await;
    Ok(())
}
