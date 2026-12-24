//! Terminals beside a session. A client watches one over a WebSocket: text frames tell what happens, all others are
//! output. What it sends is typed into the terminal.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::ws::{CloseFrame, Message, WebSocket, close_code};
use axum::extract::{Request, State, WebSocketUpgrade};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::App;
use super::input::{self, Here, Id, Terminal};
use super::sites::may_connect;
use crate::error::{Error, Result};
use crate::input::given;
use crate::terminal::daemon::Role;
use crate::terminal::{Attached, New, News, Size, Wish};

const TICKET_HEADER: &str = "x-opencode-ticket";
/// How long a ticket can be used.
const VALID: Duration = Duration::from_secs(60);
/// Proxies hang up when nothing is said for long.
const QUIET: Duration = Duration::from_secs(20);
const UNAVAILABLE: u16 = 4404;

/// Lets a browser open one terminal once. It cannot send a password along with a WebSocket.
#[derive(Default)]
pub struct Tickets(Mutex<HashMap<String, (String, Instant)>>);

impl Tickets {
    fn issue(&self, terminal: &str) -> String {
        let mut tickets = self.0.lock().unwrap();
        tickets.retain(|_, (_, since)| since.elapsed() < VALID);
        let ticket = Uuid::new_v4().to_string();
        tickets.insert(ticket.clone(), (terminal.to_owned(), Instant::now()));
        ticket
    }

    fn redeem(&self, ticket: &str, terminal: &str) -> bool {
        let mut tickets = self.0.lock().unwrap();
        let fits = |(own, since): &(String, Instant)| own == terminal && since.elapsed() < VALID;
        tickets.get(ticket).is_some_and(fits) && tickets.remove(ticket).is_some()
    }
}

/// Whether the ticket in the address stands for the password. It is checked when the terminal is opened.
pub fn has_ticket(request: &Request) -> bool {
    let terminal = request.uri().path().strip_prefix("/api/experimental/persistent-pty/");
    let opens = terminal.and_then(|path| path.strip_suffix("/connect")).is_some_and(|id| !id.contains('/'));
    opens && request.method() == Method::GET && Wanted::read(request.uri().query()).get("ticket").is_some()
}

/// The query of the address. A field counts if it is there once and not empty.
struct Wanted(Vec<(String, String)>);

impl Wanted {
    fn read(query: Option<&str>) -> Self {
        Self(url::form_urlencoded::parse(query.unwrap_or_default().as_bytes()).into_owned().collect())
    }

    fn get(&self, key: &str) -> Option<&str> {
        let mut found = self.0.iter().filter(|(name, _)| name == key).map(|(_, value)| value.as_str());
        let value = found.next().filter(|value| !value.is_empty())?;
        found.next().is_none().then_some(value)
    }
}

pub async fn list(State(app): super::State, Id(session): Id) -> Result<Json<Value>> {
    Ok(Json(json!({"data": app.engine.terminals.list(&session).await?})))
}

#[derive(Deserialize)]
#[serde(rename = "object")]
pub struct Create {
    command: Option<String>,
    args: Vec<String>,
    cwd: Option<String>,
    title: String,
    env: BTreeMap<String, String>,
    size: Option<Size>,
}

pub async fn create(
    State(app): super::State,
    Id(session): Id,
    Here(here): Here,
    input::Json(create): input::Json<Create>,
) -> Result<Json<Value>> {
    let command = match create.command {
        Some(command) => command,
        None => {
            let location = app.sessions.get(&session).await.map_or(here, |session| session.location);
            let entries = app.config.entries(&location.directory).await?;
            crate::run::shell_of(&entries).to_string_lossy().into_owned()
        }
    };
    let new = New {
        command,
        args: create.args,
        cwd: Path::new("/").join(create.cwd.unwrap_or_default()).to_string_lossy().into_owned(),
        title: create.title,
        env: create.env,
        size: create.size,
    };
    Ok(Json(json!({"data": app.engine.terminals.create(&session, new).await?})))
}

#[derive(Deserialize)]
#[serde(rename = "object")]
pub struct Update {
    #[serde(rename = "attachmentID")]
    attachment: Option<String>,
    size: Option<Size>,
    #[serde(default, deserialize_with = "given")]
    title: Option<Option<String>>,
}

pub async fn update(
    State(app): super::State,
    Terminal(id): Terminal,
    input::Json(update): input::Json<Update>,
) -> Result<Json<Value>> {
    let terminals = &app.engine.terminals;
    if let Some(size) = update.size {
        terminals.resize(&id, size, update.attachment).await?;
    }
    let info = match update.title {
        Some(title) => terminals.rename(&id, title).await?,
        None => terminals.get(&id).await?,
    };
    Ok(Json(json!({"data": info})))
}

pub async fn snapshot(State(app): super::State, Terminal(id): Terminal) -> Result<Json<Value>> {
    Ok(Json(json!({"data": app.engine.terminals.snapshot(&id).await?})))
}

pub async fn remove(State(app): super::State, Terminal(id): Terminal) -> Result<StatusCode> {
    app.engine.terminals.remove(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn ticket(State(app): super::State, Terminal(id): Terminal, headers: HeaderMap) -> Result<Json<Value>> {
    // Other web sites cannot send this header without asking first.
    if headers.get(TICKET_HEADER).is_none_or(|value| value != "1") || !may_connect(&headers) {
        return Err(Error::Forbidden("Invalid persistent PTY connect token request"));
    }
    app.engine.terminals.get(&id).await?;
    Ok(Json(json!({"data": {"ticket": app.tickets.issue(&id), "expires_in": VALID.as_secs()}})))
}

pub async fn connect(
    State(app): super::State,
    Terminal(id): Terminal,
    upgrade: WebSocketUpgrade,
    request: Request,
) -> Response {
    let wanted = Wanted::read(request.uri().query());
    if !may_connect(request.headers()) || wanted.get("ticket").is_some_and(|ticket| !app.tickets.redeem(ticket, &id)) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(cursor) = wanted.get("cursor").unwrap_or("0").parse() else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let observes = wanted.get("role") == Some("observer");
    let wish = Wish {
        attachment: wanted.get("attachment_id").map_or_else(|| Uuid::new_v4().to_string(), str::to_owned),
        cursor,
        role: if observes { Role::Observer } else { Role::Controller },
        takeover: wanted.get("takeover") == Some("true"),
    };
    let framed = wanted.get("input_protocol") == Some("1");
    upgrade.on_upgrade(move |socket| watch(app, id, wish, framed, socket))
}

async fn watch(app: Arc<App>, id: String, wish: Wish, framed: bool, mut socket: WebSocket) {
    let mut close = CloseFrame { code: close_code::NORMAL, reason: "".into() };
    match app.engine.terminals.attach(&id, &wish).await {
        // Fails only when the client is gone.
        Ok(attached) => drop(follow(&app, &id, &wish, framed, attached, &mut socket).await),
        Err(_) => close = CloseFrame { code: UNAVAILABLE, reason: "terminal unavailable".into() },
    }
    let _ = socket.send(Message::Close(Some(close))).await;
}

async fn follow(
    app: &Arc<App>,
    id: &str,
    wish: &Wish,
    framed: bool,
    mut attached: Attached,
    socket: &mut WebSocket,
) -> Result<(), axum::Error> {
    let text = |value: Value| Message::text(value.to_string());
    let hello = json!({
        "type": "attached",
        "attachmentID": wish.attachment,
        "inputProtocol": u8::from(framed),
        "info": attached.info,
        "role": attached.role,
        "generation": attached.generation,
        "replay": attached.replay,
    });
    socket.send(text(hello)).await?;
    let past = BASE64_STANDARD.decode(&attached.past).unwrap_or_default();
    if !past.is_empty() {
        socket.send(Message::binary(past)).await?;
    }
    socket.send(text(json!({"type": "replay_complete", "endOffset": attached.end}))).await?;
    let mut last = tokio::time::Instant::now();
    loop {
        let message = tokio::select! {
            news = attached.next() => match news {
                Some(News::Output(bytes)) => Message::Binary(bytes),
                Some(News::Told(told)) => text(told),
                Some(News::Ended(told)) => {
                    let (app, id) = (app.clone(), id.to_owned());
                    // Somebody has seen it end, so it can go.
                    tokio::spawn(async move { app.engine.terminals.remove(&id).await });
                    return socket.send(text(told)).await;
                }
                None => return Ok(()),
            },
            message = socket.recv() => {
                match message.transpose()? {
                    Some(Message::Text(text)) => typed(app, id, wish, framed, attached.info.size, text.as_bytes()).await,
                    Some(Message::Binary(data)) => typed(app, id, wish, framed, attached.info.size, &data).await,
                    Some(Message::Close(_)) | None => return Ok(()),
                    Some(_) => {}
                }
                continue;
            }
            () = tokio::time::sleep_until(last + QUIET) => text(json!({"type": "keepalive"})),
            () = app.stop.cancelled() => return Ok(()),
        };
        socket.send(message).await?;
        last = tokio::time::Instant::now();
    }
}

/// Passes on what the client typed. In front of it may stand what it is and how large the window is: the first byte is
/// 1 for input and 0 for the size alone, then come columns and rows.
async fn typed(app: &App, id: &str, wish: &Wish, framed: bool, size: Size, data: &[u8]) {
    let terminals = &app.engine.terminals;
    let result = match data {
        _ if !framed => terminals.input(id, &wish.attachment, size, data).await,
        [kind @ (0 | 1), c1, c2, r1, r2, data @ ..] => {
            let size = Size { cols: u16::from_be_bytes([*c1, *c2]), rows: u16::from_be_bytes([*r1, *r2]) };
            match kind {
                _ if size.cols == 0 || size.rows == 0 => return,
                0 => terminals.control(id, &wish.attachment, size).await,
                _ => terminals.input(id, &wish.attachment, size, data).await,
            }
        }
        _ => return,
    };
    if let Err(error) = result {
        tracing::debug!(id, %error, "input was lost");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ticket_opens_one_terminal_once() {
        let tickets = Tickets::default();
        let ticket = tickets.issue("a");
        assert!(!tickets.redeem(&ticket, "b"));
        assert!(tickets.redeem(&ticket, "a"));
        assert!(!tickets.redeem(&ticket, "a"));
    }

    #[test]
    fn fields_that_come_twice_do_not_count() {
        let wanted = Wanted::read(Some("a=1&b=1&b=2&c="));
        assert_eq!([wanted.get("a"), wanted.get("b"), wanted.get("c")], [Some("1"), None, None]);
    }
}
