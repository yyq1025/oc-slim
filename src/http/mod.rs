//! The HTTP interface. Paths, bodies and errors are those of opencode.

mod auth;
mod config;
mod conversation;
mod etag;
mod input;
mod place;
mod server;
mod session;
mod sites;

use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::http::StatusCode;
use axum::middleware::{from_fn, from_fn_with_state};
use axum::routing::{delete, get, patch, post};
use tokio_util::sync::CancellationToken;
use tower_http::compression::CompressionLayer;

use crate::config::Config;
use crate::event::Bus;
use crate::run::Engine;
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
    pub engine: Arc<Engine>,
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
        .route("/api/session/active", get(conversation::active))
        .route("/api/session/{id}", get(session::read).patch(session::update).delete(session::delete))
        .route("/api/session/{id}/agent", post(session::agent))
        .route("/api/session/{id}/model", post(session::model))
        .route("/api/session/{id}/view", post(session::view))
        .route("/api/session/{id}/prompt", post(conversation::prompt))
        .route("/api/session/{id}/command", post(conversation::command))
        .route("/api/session/{id}/interrupt", post(conversation::interrupt))
        .route("/api/experimental/session/{id}/wait", post(conversation::wait))
        .route("/api/session/{id}/message", get(conversation::messages))
        .route("/api/session/{id}/context", get(conversation::context))
        .route("/api/session/{id}/inbox", get(conversation::inbox))
        .route("/api/session/{id}/inbox/{item}", delete(conversation::withdraw).patch(conversation::redeliver))
        .route("/api/session/{id}/permission", get(conversation::permissions))
        .route("/api/session/{id}/permission/{item}", get(conversation::permission))
        .route("/api/session/{id}/permission/{item}/reply", post(conversation::reply))
        .route("/api/session/{id}/form", get(conversation::forms).post(conversation::create_form))
        .route("/api/session/{id}/form/{item}", get(conversation::form).delete(conversation::dismiss_form))
        .route("/api/session/{id}/form/{item}/reply", post(conversation::answer_form))
        .route("/api/form", get(place::forms))
        .route("/api/permission/saved", get(place::saved))
        .route("/api/permission/saved/{item}", patch(place::change_saved).delete(place::remove_saved))
        .route("/api/agent", get(place::agents))
        .route("/api/agent/{item}", get(place::agent))
        .route("/api/provider", get(place::providers))
        .route("/api/provider/{item}", get(place::provider))
        .route("/api/command", get(place::commands))
        .route("/api/integration", get(place::integrations))
        .route("/api/shell", get(place::shells))
        .route("/api/shell/{item}", get(place::shell))
        .route("/api/shell/{item}/output", get(place::output))
        .fallback(not_found)
        .method_not_allowed_fallback(not_found)
        // From here on, each layer runs before the ones above it.
        .layer(from_fn_with_state(app.clone(), auth::password))
        .layer(CompressionLayer::new())
        .layer(from_fn(sites::check))
        .with_state(app)
}
