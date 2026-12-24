//! The HTTP interface. Paths, bodies and errors are those of opencode.

mod auth;
mod config;
mod etag;
mod input;
mod server;
mod session;
mod sites;

use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::http::StatusCode;
use axum::middleware::{from_fn, from_fn_with_state};
use axum::routing::{get, patch, post};
use tokio_util::sync::CancellationToken;
use tower_http::compression::CompressionLayer;

use crate::config::Config;
use crate::event::Bus;
use crate::session::Sessions;

pub struct App {
    pub password: String,
    /// The folder a request means when it names none.
    pub here: PathBuf,
    pub tmp: PathBuf,
    pub address: String,
    pub bus: Bus,
    pub config: Arc<Config>,
    pub sessions: Sessions,
    /// Ends the open event feeds when the server stops.
    pub stop: CancellationToken,
}

type State = axum::extract::State<Arc<App>>;

pub fn router(app: Arc<App>) -> Router {
    let not_found = || async { StatusCode::NOT_FOUND };
    let settings = Router::new().route("/api/config", get(config::read)).layer(from_fn(etag::unchanged));
    Router::new()
        .merge(settings)
        .route("/api/experimental/config", patch(config::update))
        .route("/api/info", get(server::info))
        .route("/api/event", get(server::events))
        .route("/api/session", get(session::list).post(session::create))
        .route("/api/session/active", get(session::active))
        .route("/api/session/{id}", get(session::read).patch(session::update).delete(session::delete))
        .route("/api/session/{id}/agent", post(session::agent))
        .route("/api/session/{id}/model", post(session::model))
        .route("/api/session/{id}/view", post(session::view))
        .fallback(not_found)
        .method_not_allowed_fallback(not_found)
        // From here on, each layer runs before the ones above it.
        .layer(from_fn_with_state(app.clone(), auth::password))
        .layer(CompressionLayer::new())
        .layer(from_fn(sites::check))
        .with_state(app)
}
