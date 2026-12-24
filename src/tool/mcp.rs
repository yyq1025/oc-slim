//! The tools of tool servers, and those that read what the servers offer besides.

use std::sync::Arc;

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use rmcp::model::{ContentBlock, ResourceContents};
use serde::Deserialize;
use serde_json::{Value, json};

use super::output::Limits;
use super::{Call, Failure, Output, arguments, fields};
use crate::mcp::Offered;
use crate::permission::{Wish, never};
use crate::run::Turn;
use crate::session::message::{Content, Problem};

pub const LIST: &str = "opencode_list_mcp_resources";
pub const READ: &str = "opencode_read_mcp_resource";

/// A model can look at these.
const SEEN: [&str; 5] = ["image/png", "image/jpeg", "image/gif", "image/webp", "application/pdf"];

/// A tool that the model is meant to reach from a script.
pub enum Scripted {
    Offered(Arc<Offered>),
    List,
    Read,
}

impl Scripted {
    pub fn find(turn: &Turn, name: &str) -> Option<Self> {
        let found = match name {
            LIST => Self::List,
            READ => Self::Read,
            _ => Self::Offered(turn.offered.iter().find(|tool| tool.name() == name)?.clone()),
        };
        (!never(&turn.rules, name)).then_some(found)
    }

    /// How a script calls it.
    pub fn expression(&self) -> String {
        match self {
            Self::Offered(tool) => tool.expression(),
            Self::List => "tools.opencode.list_mcp_resources".to_owned(),
            Self::Read => "tools.opencode.read_mcp_resource".to_owned(),
        }
    }

    pub fn schema(&self) -> Value {
        let text = json!({"type": "string"});
        match self {
            Self::Offered(tool) => Value::Object((*tool.tool.input_schema).clone()),
            Self::List => json!({"type": "object", "properties": {"server": text}, "additionalProperties": false}),
            Self::Read => json!({
                "type": "object",
                "properties": {"server": text, "uri": text},
                "required": ["server", "uri"],
                "additionalProperties": false,
            }),
        }
    }

    pub async fn run(&self, call: &Call<'_>, input: Value, limits: &Limits) -> Result<Output, Failure> {
        match self {
            Self::Offered(tool) => run(tool, call, input, limits).await,
            Self::List => list(call, input).await,
            Self::Read => read(call, input).await,
        }
    }
}

fn joined(parts: impl Iterator<Item = String>) -> String {
    parts.collect::<Vec<_>>().join("\n")
}

/// Calls a tool of a server.
async fn run(tool: &Offered, call: &Call<'_>, input: Value, limits: &Limits) -> Result<Output, Failure> {
    let any = || vec!["*".to_owned()];
    let metadata = Some(json!({"input": input}));
    call.ask(Wish { action: &tool.name(), resources: any(), save: any(), metadata }).await?;
    let result = call.turn.place.call(tool, fields(input), &call.turn.log.session).await.map_err(Failure::new)?;
    if result.is_error == Some(true) {
        let texts = result.content.iter().filter_map(|part| Some(part.as_text()?.text.clone()));
        let text = joined(texts).trim().to_owned();
        return Err(Failure::new(match result.structured_content {
            _ if !text.is_empty() => text,
            Some(value) => value.to_string(),
            None => "MCP tool returned an error".to_owned(),
        }));
    }
    let mut output = Output::default();
    for part in result.content {
        output.content.extend(shown(part, limits).await?);
    }
    if output.content.is_empty() {
        output.content.push(Content::text(result.structured_content.unwrap_or_default().to_string()));
    }
    Ok(output)
}

/// The type without what may stand behind it.
fn essence(mime: &str) -> String {
    mime.split(';').next().unwrap_or_default().trim().to_lowercase()
}

fn is_text(mime: &str) -> bool {
    let names = ["json", "xml", "javascript", "x-javascript", "yaml", "x-yaml", "toml", "x-sh", "sql", "graphql"];
    let Some((kind, name)) = mime.split_once('/') else { return false };
    kind == "text"
        || (kind == "application" && names.contains(&name))
        || name.ends_with("+json")
        || name.ends_with("+xml")
}

/// What the model gets to see of a part of the result.
async fn shown(part: ContentBlock, limits: &Limits) -> Result<Option<Content>, Failure> {
    let (data, mime, label) = match part {
        ContentBlock::Text(text) => return Ok(Some(Content::text(text.text))),
        ContentBlock::ResourceLink(link) => return Ok(Some(Content::text(link.uri))),
        ContentBlock::Image(image) => (image.data, image.mime_type, None),
        ContentBlock::Audio(audio) => (audio.data, audio.mime_type, None),
        ContentBlock::Resource(embedded) => match embedded.resource {
            ResourceContents::TextResourceContents { text, .. } => return Ok(Some(Content::text(text))),
            ResourceContents::BlobResourceContents { uri, mime_type: Some(mime), blob, .. } => (blob, mime, Some(uri)),
            ResourceContents::BlobResourceContents { uri, .. } => return Ok(Some(Content::text(uri))),
            _ => return Ok(None),
        },
        _ => return Ok(None),
    };
    let kind = essence(&mime);
    if SEEN.contains(&kind.as_str()) {
        return Ok(Some(Content::File { uri: format!("data:{kind};base64,{data}"), mime: kind, name: None }));
    }
    let label = label.unwrap_or_else(|| "content".to_owned());
    let bytes = BASE64_STANDARD.decode(&data).map_err(|_| Failure::new("The server sent data that is not base64"))?;
    if is_text(&kind) {
        let text = String::from_utf8_lossy(&bytes);
        return Ok(Some(Content::text(format!("[Resource {label} ({mime})]\n{text}"))));
    }
    let ending = mime_guess::get_mime_extensions_str(&kind).and_then(|endings| endings.first());
    let file =
        limits.keep(&bytes, ending.copied()).await.map_err(anyhow::Error::from).map_err(crate::error::Error::from)?;
    let size = bytes.len();
    Ok(Some(Content::text(format!("[Binary resource {label} ({mime}, {size} bytes) saved to {}]", file.display()))))
}

#[derive(Deserialize)]
#[serde(rename = "object")]
struct Which {
    server: Option<String>,
}

async fn list(call: &Call<'_>, input: Value) -> Result<Output, Failure> {
    let Which { server } = arguments(LIST, input)?;
    let place = &call.turn.place;
    let servers = server.clone().map_or_else(|| place.names(), |server| vec![server]);
    call.ask(Wish { action: LIST, resources: servers.clone(), save: servers, metadata: Some(json!({})) }).await?;
    let mut found = place.resources(server.as_deref()).await;
    found.leave_out_pages();
    Ok(Output::text(json!(found).to_string()))
}

#[derive(Deserialize)]
#[serde(rename = "object")]
struct Address {
    server: String,
    uri: String,
}

async fn read(call: &Call<'_>, input: Value) -> Result<Output, Failure> {
    let Address { server, uri } = arguments(READ, input)?;
    let wish = Wish {
        action: READ,
        resources: vec![format!("{server}:{uri}")],
        save: vec![format!("{server}:*")],
        metadata: Some(json!({"server": server, "uri": uri})),
    };
    call.ask(wish).await?;
    let found = call.turn.place.read(&server, &uri).await;
    let found = found.map_err(|error| Problem::new("unknown", error))?;
    let (mut content, mut plain, mut has_file) = (vec![], vec![], false);
    for part in found.contents {
        match part {
            ResourceContents::TextResourceContents { uri, mime_type, text, .. } => {
                content.push(Content::text(format!("[Resource {uri}]\n{text}")));
                let mut shown = json!({"type": "text", "uri": uri, "text": text});
                shown
                    .as_object_mut()
                    .zip(mime_type)
                    .map(|(shown, mime)| shown.insert("mimeType".to_owned(), mime.into()));
                plain.push(shown);
            }
            ResourceContents::BlobResourceContents { uri, mime_type, blob, .. } => {
                let mime = mime_type.as_deref().map(essence).filter(|mime| SEEN.contains(&mime.as_str()));
                if let Some(mime) = mime {
                    has_file = true;
                    content.push(Content::text(format!("[Resource {uri} ({mime})]")));
                    content.push(Content::File { uri: format!("data:{mime};base64,{blob}"), mime, name: None });
                }
                let mut shown = json!({"type": "blob", "uri": uri, "blob": blob});
                shown
                    .as_object_mut()
                    .zip(mime_type)
                    .map(|(shown, mime)| shown.insert("mimeType".to_owned(), mime.into()));
                plain.push(shown);
            }
            _ => {}
        }
    }
    if !has_file {
        content = vec![Content::text(json!({"server": server, "uri": uri, "contents": plain}).to_string())];
    }
    Ok(Output { content, ..Output::default() })
}
