//! Turns the conversation into a request for the model.

use opencode_ai as ai;
use serde_json::{Value, json};

use super::Turn;
use crate::model::Chosen;
use crate::session::message::{Assistant, Content, Message, Native, Part, ToolPart, ToolState};
use crate::tool::Definition;

/// Characters in a token, roughly.
const TOKEN: u64 = 4;

const LAST_STEP: &str =
    "This is your last step: tools won't run. Reply with what you did, what's left, and what to do next.";

/// The start of the system prompt, with advice for the tools that are there.
fn base(tools: &[Definition]) -> String {
    const SHELL: &str = "- Prefer dedicated tools over shell commands; fall back to the shell when a tool cannot do \
        what you need.\n- Do not chain shell commands with separators like `echo \"====\";` or `printf '---'`; the \
        output becomes noisy in a way that makes the user's side of the conversation worse.";
    const WRITE: &str = "- Use the write tool to create files or completely replace their content. Prefer using the \
        edit tool for targeted changes.";
    const EDIT: &str = "- Use the edit tool for targeted changes to existing text files. It replaces the exact text \
        in `oldString` with `newString`, and the values must differ. By default, `oldString` must occur exactly \
        once. If it occurs multiple times, include more surrounding context to make it unique or set `replaceAll` to \
        true to replace every occurrence.";
    let advice = [("shell", SHELL), ("write", WRITE), ("edit", EDIT)];
    let useful = advice.iter().filter(|(name, _)| tools.iter().any(|tool| tool.name == *name));
    let useful: Vec<_> = useful.map(|(_, advice)| *advice).collect();
    include_str!("../agent/prompt/system.txt").trim_end().replace("${OPENCODE_TOOL_GUIDANCE}", &useful.join("\n"))
}

pub fn build(
    turn: &Turn,
    model: &Chosen,
    tools: &[Definition],
    instructions: &str,
    history: &[(String, Message)],
    last: bool,
) -> ai::Request {
    let reference = &model.reference;
    let system = format!(
        "{}\n\n# Your Model\n- Name: {}\n- Provider ID: {}\n- Model ID: {}\n{instructions}",
        turn.agent.system.clone().unwrap_or_else(|| base(tools)),
        model.name,
        reference.provider,
        reference.id,
    );
    let mut messages = messages(history, model);
    if last {
        messages.push(ai::Message::assistant_text(LAST_STEP));
    }
    let input = input_tokens(history, system.len());
    let definitions = tools
        .iter()
        .map(|tool| ai::ToolDefinition::new(tool.name.as_str(), tool.description.as_str(), tool.parameters.clone()));
    let request = ai::Request::messages(model.handle.clone(), messages)
        .system(system)
        .tools(definitions)
        .max_tokens(model.room(input));
    finish(request, turn, model)
}

/// A request without tools or a conversation.
pub fn aside(turn: &Turn, model: &Chosen, system: Option<&str>, text: &str) -> ai::Request {
    let request = ai::Request::messages(model.handle.clone(), vec![ai::Message::user(text)]);
    finish(system.into_iter().fold(request, |request, system| request.system(system)), turn, model)
}

/// What every request carries: how hard to think, and the headers that let a provider reuse its work.
fn finish(request: ai::Request, turn: &Turn, model: &Chosen) -> ai::Request {
    let session = turn.log.session.as_ref();
    let mut http = model.http.clone();
    for name in ["x-opencode-session-id", "x-session-affinity", "X-Session-Id", "x-opencode-session"] {
        http = http.header(name, session);
    }
    if let Some(parent) = &turn.session.parent {
        http = http.header("x-opencode-parent-session-id", parent).header("x-parent-session-id", parent);
    }
    let agent = concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION"));
    http = http.header("x-opencode-project", &turn.session.project).header("User-Agent", agent);
    for (name, value) in turn.agent.request.headers.iter().flatten() {
        http = http.header(name, value);
    }
    if let Some(body) = crate::agent::body(&turn.agent) {
        http = http.body(body);
    }
    let request = request.http(http);
    match &model.effort {
        Some(effort) => request.reasoning_effort(effort.as_str()),
        None => request,
    }
}

/// About how much the model has to read: what it counted last time and an estimate of everything since.
fn input_tokens(history: &[(String, Message)], system: usize) -> u64 {
    let counted = history.iter().enumerate().rev().find_map(|(index, (_, message))| match message {
        Message::Assistant(answer) => {
            let tokens = answer.tokens.as_ref()?;
            let sum = tokens.input + tokens.output + tokens.reasoning + tokens.cache.read + tokens.cache.write;
            (sum > 0).then_some((index + 1, sum as u64))
        }
        _ => None,
    });
    let (since, counted) = counted.unwrap_or((0, system as u64 / TOKEN));
    counted + history[since..].iter().map(|(_, message)| size(message) as u64 / TOKEN).sum::<u64>()
}

fn size(message: &Message) -> usize {
    match message {
        Message::User { text } | Message::Synthetic { text } | Message::System { text } => text.len(),
        Message::Assistant(answer) => serde_json::to_string(&answer.content).map_or(0, |text| text.len()),
        Message::Other => 0,
    }
}

fn messages(history: &[(String, Message)], model: &Chosen) -> Vec<ai::Message> {
    let one = |(_, message): &(String, Message)| match message {
        Message::User { text } | Message::Synthetic { text } => vec![ai::Message::user(text)],
        Message::System { text } => vec![ai::Message::system(text)],
        Message::Assistant(answer) => self::answer(answer, model),
        Message::Other => vec![],
    };
    history.iter().flat_map(one).collect()
}

fn is_local(tool: &ToolPart) -> bool {
    tool.executed != Some(true)
}

fn ran(tool: &ToolPart) -> bool {
    tool.time.ran.is_some() || matches!(tool.state, ToolState::Completed { .. })
}

/// An answer and the results of its tools. Of an answer that was cut off, only what the model can go on from is kept.
fn answer(answer: &Assistant, model: &Chosen) -> Vec<ai::Message> {
    let same_model = answer.model.provider == model.reference.provider && answer.model.id == model.reference.id;
    let key = model.handle.metadata_key().to_owned();
    let native = |native: &Option<Native>| {
        native.clone().filter(|_| same_model).map(|native| ai::NativeMetadata::from([(key.clone(), native)]))
    };
    let failed = answer.error.as_ref().is_some_and(|error| error.kind != "aborted");
    let cut = answer.error.is_some() || answer.finish.is_none();
    let kept = match failed {
        true => {
            let last = |part: &Part| matches!(part, Part::Tool(tool) if is_local(tool) && ran(tool));
            &answer.content[..answer.content.iter().rposition(last).map_or(0, |last| last + 1)]
        }
        false => &answer.content[..],
    };
    let worth = |part: &&Part| match part {
        Part::Tool(tool) if cut => {
            let told = matches!(&tool.state, ToolState::Error { error, .. } if error.kind.starts_with("tool.input"));
            ran(tool) || told
        }
        Part::Text { text, .. } if cut => !text.trim().is_empty(),
        Part::Text { text, .. } => !text.is_empty(),
        _ => true,
    };
    let mut parts: Vec<_> = kept.iter().filter(worth).collect();
    // Providers refuse reasoning that leads to nothing.
    while cut && matches!(parts.last(), Some(Part::Reasoning { .. })) {
        parts.pop();
    }

    let mut content: Vec<ai::AssistantContentPart> = vec![];
    let mut results = vec![];
    for part in parts {
        match part {
            Part::Text { text, native: extra } => {
                let part = ai::TextPart::new(text);
                content.push(ai::AssistantContentPart::Text(match native(extra).filter(|_| !cut) {
                    Some(native) => part.native(native),
                    None => part,
                }));
            }
            Part::Reasoning { text, native: extra, .. } => {
                let part = ai::ReasoningPart::new(text);
                let part = match native(extra) {
                    Some(native) => part.native(native),
                    None if text.is_empty() => continue,
                    None => part,
                };
                content.push(ai::AssistantContentPart::Reasoning(part));
            }
            Part::Tool(tool) => {
                let call = ai::ToolCallPart::new(tool.id.as_str(), tool.name.as_str(), input(tool))
                    .provider_executed(!is_local(tool));
                let extra = native(&tool.native);
                content.push(ai::AssistantContentPart::ToolCall(match extra.clone() {
                    Some(native) => call.native(native),
                    None => call,
                }));
                let Some(result) = result(&tool.state) else { continue };
                let result = ai::ToolResultPart::new(tool.id.as_str(), tool.name.as_str(), result);
                let result = match extra {
                    Some(native) => result.native(native),
                    None => result,
                };
                match is_local(tool) {
                    true => results.push(ai::Message::tool(result)),
                    false => content.push(ai::AssistantContentPart::ToolResult(result.provider_executed(true))),
                }
            }
        }
    }
    let mut messages = vec![];
    if !content.is_empty() {
        messages.push(ai::Message::assistant_parts(content));
    }
    messages.extend(results);
    messages
}

fn input(tool: &ToolPart) -> Value {
    match &tool.state {
        ToolState::Streaming { input } => serde_json::from_str(input).unwrap_or_else(|_| input.as_str().into()),
        ToolState::Running { input, .. } | ToolState::Completed { input, .. } | ToolState::Error { input, .. } => {
            input.clone()
        }
    }
}

fn result(state: &ToolState) -> Option<ai::ToolResultValue> {
    match state {
        ToolState::Streaming { .. } | ToolState::Running { .. } => None,
        ToolState::Completed { content, .. } => Some(match content.as_slice() {
            [Content::Text { text }] => ai::ToolResultValue::text(text),
            parts => ai::ToolResultValue::content(parts.iter().map(part).collect::<Vec<_>>()),
        }),
        ToolState::Error { error, content, .. } => Some(ai::ToolResultValue::error(
            json!({"error": error, "content": content.as_deref().unwrap_or_default()}).to_string(),
        )),
    }
}

fn part(content: &Content) -> ai::ToolResultContentPart {
    match content {
        Content::Text { text } => ai::ToolResultContentPart::Text { text: text.clone() },
        Content::File { uri, mime, name } => ai::ToolResultContentPart::File {
            uri: Some(uri.clone()),
            data: None,
            mime: mime.clone(),
            filename: name.clone(),
        },
    }
}
