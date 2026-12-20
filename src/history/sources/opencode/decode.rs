//! `session_message` records into transcript events.
//!
//! A user record carries `text`; an assistant record its `content` items
//! (text, reasoning, tool), which newer OpenCode versions keep in
//! `session_part` rows instead. A tool item holds the call and its result,
//! so it becomes a call in the assistant message and a result in a user
//! message after it. Compaction summaries are notes; system and synthetic
//! records are context OpenCode injected; the rest is bookkeeping.

use super::db::{Record, Session};
use crate::history::ParseError;
use crate::history::model::{
    ConversationKey, Event, EventKind, ExecutionMode, HeadStatus, Message, Origin, Part,
    Relationship, Revision, Role, Segment, SessionMeta, SourceKind, Transcript, Usage, Visibility,
};
use crate::history::sources::LastActivity;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;
use std::path::PathBuf;

#[derive(Default, Deserialize)]
struct Data {
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    content: Vec<Value>,
    #[serde(default)]
    model: Option<Model>,
    #[serde(default)]
    agent: Option<Value>,
    #[serde(default)]
    tokens: Option<Tokens>,
}

#[derive(Deserialize)]
struct Model {
    id: String,
}

#[derive(Default, Deserialize)]
struct Tokens {
    #[serde(default)]
    input: u64,
    #[serde(default)]
    output: u64,
    #[serde(default)]
    reasoning: u64,
    #[serde(default)]
    cache: Cache,
}

#[derive(Default, Deserialize)]
struct Cache {
    #[serde(default)]
    read: u64,
    #[serde(default)]
    write: u64,
}

/// Decodes the records of `session`, whose own artifact is `path`.
pub fn decode(
    key: ConversationKey,
    path: PathBuf,
    session: &Session,
    records: Vec<Record>,
    events: &mut dyn FnMut(Event),
) -> Transcript {
    let mut activity = LastActivity::default();
    let mut diagnostics = Vec::new();
    let mut model = session
        .model
        .as_deref()
        .and_then(|model| serde_json::from_str::<Model>(model).ok())
        .map(|model| model.id);
    let count = records.len();
    for (index, record) in records.into_iter().enumerate() {
        let origin = Origin {
            segment: 0,
            line: u32::try_from(index + 1).unwrap_or(u32::MAX),
        };
        let timestamp = DateTime::<Utc>::from_timestamp_millis(record.created_ms);
        let data: Data = match serde_json::from_str(&record.data) {
            Ok(data) => data,
            Err(error) => {
                diagnostics.push(ParseError {
                    line_number: index + 1,
                    line_content: record.data,
                    error_message: format!("malformed OpenCode {} record: {error}", record.kind),
                    context_before: Vec::new(),
                    context_after: Vec::new(),
                });
                continue;
            }
        };
        let mut emit = |visibility, kind| {
            let event = Event {
                origin,
                timestamp,
                visibility,
                kind,
            };
            activity.observe(&event);
            events(event);
        };
        match record.kind.as_str() {
            "user" => emit(
                Visibility::Dialogue,
                message(Role::User, text_parts(data.text)),
            ),
            "system" | "synthetic" => emit(
                Visibility::Injected,
                message(Role::User, text_parts(data.text)),
            ),
            "assistant" => {
                if let Some(id) = data.model.as_ref().map(|model| model.id.clone()) {
                    model = Some(id);
                }
                let content = if data.content.is_empty() {
                    record
                        .parts
                        .iter()
                        .filter_map(|part| serde_json::from_str(part).ok())
                        .collect()
                } else {
                    data.content
                };
                let mut usage = data.tokens.map(|tokens| Usage {
                    input: tokens.input,
                    output: tokens.output + tokens.reasoning,
                    cache_creation: tokens.cache.write,
                    cache_read: tokens.cache.read,
                });
                for (role, parts) in assistant_messages(content) {
                    let mut message = plain_message(role, parts);
                    if role == Role::Assistant {
                        message.model.clone_from(&model);
                        message.usage = usage.take();
                    }
                    emit(Visibility::Dialogue, EventKind::Message(message));
                }
            }
            "compaction" => emit(
                Visibility::Dialogue,
                EventKind::Note {
                    label: "Compaction".to_owned(),
                    text: data.summary.unwrap_or_default(),
                    searchable: true,
                    usage: None,
                },
            ),
            "model-switched" => emit(
                Visibility::Dialogue,
                note("Model", data.model.map(|model| model.id)),
            ),
            "agent-switched" => emit(
                Visibility::Dialogue,
                note(
                    "Agent",
                    data.agent
                        .and_then(|agent| agent.as_str().map(str::to_owned)),
                ),
            ),
            _ => emit(Visibility::Dialogue, EventKind::Other),
        }
    }
    let updated_ms = session.updated_ms;
    let updated_at = activity
        .at()
        .or_else(|| DateTime::<Utc>::from_timestamp_millis(updated_ms));
    let segments = vec![Segment {
        artifact: path,
        start: 0,
        end: u64::try_from(session.last_seq).unwrap_or(0),
        inherited: false,
    }];
    let relationship = match &session.parent_id {
        Some(parent) => Relationship::Child {
            parent: parent.clone(),
        },
        None => Relationship::Root,
    };
    Transcript {
        revision: Revision::of(SourceKind::OpenCode, &segments, &[updated_ms]),
        key,
        source: SourceKind::OpenCode,
        head: HeadStatus::Current,
        mode: ExecutionMode::Interactive,
        relationship,
        meta: SessionMeta {
            session_id: session.id.clone(),
            cwd: session.directory.clone(),
            cwds: session.directory.iter().cloned().collect(),
            project: session.directory.clone(),
            model,
            summary: session.title.clone(),
            custom_title: None,
            updated_at,
        },
        segments,
        events: Vec::new(),
        records: count,
        diagnostics,
    }
}

/// The messages of an assistant record's `content`: text and reasoning in
/// order, each tool call closing an assistant message and its result
/// following as a user message.
fn assistant_messages(content: Vec<Value>) -> Vec<(Role, Vec<Part>)> {
    let mut messages = Vec::new();
    let mut parts = Vec::new();
    for item in content {
        let text = || {
            item.get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        match item.get("type").and_then(Value::as_str) {
            Some("text") => parts.push(Part::Text(text())),
            Some("reasoning") => parts.push(Part::Thinking(text())),
            Some("tool") => {
                let id = item
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let state = item.get("state");
                parts.push(Part::ToolCall {
                    id: id.clone(),
                    name: item
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("tool")
                        .to_owned(),
                    input: state
                        .and_then(|state| state.get("input"))
                        .cloned()
                        .unwrap_or(Value::Null),
                });
                messages.push((Role::Assistant, std::mem::take(&mut parts)));
                messages.push((
                    Role::User,
                    vec![Part::ToolResult {
                        call_id: id,
                        output: state.map(tool_output),
                    }],
                ));
            }
            _ => parts.push(Part::Other),
        }
    }
    if !parts.is_empty() {
        messages.push((Role::Assistant, parts));
    }
    messages
}

/// A tool's result as the shared model renders it: its text blocks, else
/// its error message.
fn tool_output(state: &Value) -> Value {
    if let Some(Value::Array(items)) = state.get("content") {
        return Value::Array(
            items
                .iter()
                .filter_map(|item| {
                    let text = item.get("text").and_then(Value::as_str)?;
                    Some(serde_json::json!({ "type": "text", "text": text }))
                })
                .collect(),
        );
    }
    state
        .get("error")
        .and_then(|error| error.get("message"))
        .cloned()
        .unwrap_or(Value::Null)
}

fn text_parts(text: Option<String>) -> Vec<Part> {
    text.map(Part::Text).into_iter().collect()
}

fn note(label: &str, text: Option<String>) -> EventKind {
    match text {
        Some(text) => EventKind::Note {
            label: label.to_owned(),
            text,
            searchable: false,
            usage: None,
        },
        None => EventKind::Other,
    }
}

fn message(role: Role, parts: Vec<Part>) -> EventKind {
    EventKind::Message(plain_message(role, parts))
}

fn plain_message(role: Role, parts: Vec<Part>) -> Message {
    Message {
        role,
        id: None,
        parts,
        model: None,
        usage: None,
        parent_tool_use_id: None,
    }
}
