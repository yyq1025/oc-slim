//! The HTTP interface. Paths, bodies and errors are those of opencode.

mod auth;
mod config;
mod conversation;
mod etag;
mod files;
mod history;
mod input;
mod place;
mod server;
mod session;
mod sites;

use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::http::header::CACHE_CONTROL;
use axum::http::{Extensions, HeaderMap, StatusCode, Version};
use axum::middleware::{from_fn, from_fn_with_state};
use axum::routing::{delete, get, patch, post, put};
use tokio_util::sync::CancellationToken;
use tower_http::compression::CompressionLayer;
use tower_http::compression::predicate::{DefaultPredicate, Predicate, SizeAbove};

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
    pub sessions: Arc<Sessions>,
    pub engine: Arc<Engine>,
    /// Ends the open event feeds when the server stops.
    pub stop: CancellationToken,
}

type State = axum::extract::State<Arc<App>>;

/// Smaller answers are not worth the trouble of packing them.
const WORTH_IT: SizeAbove = SizeAbove::new(1024);

/// Some answers have to arrive byte for byte.
fn may_change(_: StatusCode, _: Version, headers: &HeaderMap, _: &Extensions) -> bool {
    let rules = headers.get(CACHE_CONTROL).and_then(|rules| rules.to_str().ok());
    !rules.is_some_and(|rules| rules.contains("no-transform"))
}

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
        .route("/api/session/{id}/shell", post(conversation::shell))
        .route("/api/session/{id}/background", post(conversation::background))
        .route("/api/session/{id}/synthetic", post(conversation::synthetic))
        .route("/api/session/{id}/environment", put(conversation::environment))
        .route("/api/experimental/job", get(place::jobs))
        .route("/api/experimental/job/{item}/cancel", post(place::cancel_job))
        .route("/api/session/{id}/interrupt", post(conversation::interrupt))
        .route("/api/experimental/session/{id}/wait", post(conversation::wait))
        .route("/api/session/{id}/message", get(conversation::messages))
        .route("/api/session/{id}/message/{item}", get(conversation::message))
        .route("/api/session/{id}/context", get(conversation::context))
        .route("/api/session/{id}/fork", post(history::fork))
        .route("/api/session/{id}/move", post(history::relocate))
        .route("/api/session/{id}/compact", post(history::compact))
        .route("/api/session/{id}/revert", delete(history::unstage))
        .route("/api/session/{id}/revert/stage", post(history::stage))
        .route("/api/session/{id}/revert/commit", post(history::commit))
        .route("/api/session/{id}/diff", get(history::diff))
        .route("/api/session/{id}/generate", post(history::generate))
        .route("/api/experimental/session/{id}/instructions/entries", get(history::entries))
        .route(
            "/api/experimental/session/{id}/instructions/entries/{item}",
            put(history::put_entry).delete(history::remove_entry),
        )
        .route("/api/session/{id}/inbox", get(conversation::inbox))
        .route("/api/session/{id}/inbox/{item}", delete(conversation::withdraw).patch(conversation::redeliver))
        .route("/api/session/{id}/permission", get(conversation::permissions))
        .route("/api/session/{id}/permission/{item}", get(conversation::permission))
        .route("/api/session/{id}/permission/{item}/reply", post(conversation::reply))
        .route("/api/session/{id}/form", get(conversation::forms).post(conversation::create_form))
        .route("/api/session/{id}/form/{item}", get(conversation::form).delete(conversation::dismiss_form))
        .route("/api/session/{id}/form/{item}/reply", post(conversation::answer_form))
        .route("/api/location", get(place::here))
        .route("/api/project", get(place::projects))
        .route("/api/fs/list", get(files::list))
        .route(files::READ, get(files::read))
        .route(&format!("{}{{*path}}", files::READ), get(files::read))
        .route("/api/permission/request", get(place::requests))
        .route("/api/form", get(place::forms))
        .route("/api/permission/saved", get(place::saved))
        .route("/api/permission/saved/{item}", patch(place::change_saved).delete(place::remove_saved))
        .route("/api/agent", get(place::agents))
        .route("/api/agent/{item}", get(place::agent))
        .route("/api/provider", get(place::providers))
        .route("/api/provider/{item}", get(place::provider))
        .route("/api/command", get(place::commands))
        .route("/api/integration", get(place::integrations))
        .route("/api/shell", get(place::shells).post(place::start_shell))
        .route("/api/shell/{item}", get(place::shell).delete(place::remove_shell))
        .route("/api/shell/{item}/output", get(place::output))
        .fallback(not_found)
        .method_not_allowed_fallback(not_found)
        // From here on, each layer runs before the ones above it.
        .layer(from_fn_with_state(app.clone(), auth::password))
        .layer(CompressionLayer::new().compress_when(DefaultPredicate::new().and(WORTH_IT).and(may_change)))
        .layer(from_fn(sites::check))
        .with_state(app)
}
