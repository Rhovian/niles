//! Normalize provider records before selecting display, activity or usage.
mod commands;
use super::{
    StopReason, TurnState, claude, codex,
    event::{Block, Event, Fact, Family, Origin, References, TextBlock, TextRole, TextTurn},
    pi,
};
use crate::watch;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
pub(super) use commands::Commands;
use serde::Deserialize;
use serde_json::Value;

// serde_json 1.0.154 decodes JSON values, not provider-specific display projections:
// https://docs.rs/serde_json/1.0.154/serde_json/value/index.html
// Claude Code 2.1.296 and pi-ai 1.2.0 dist/types.d.ts define these content blocks.
// Unknown/malformed block shapes are deliberately omitted; they never gate telemetry.
impl Event {
    fn message(
        &mut self,
        family: Family,
        role: TextRole,
        content: Value,
        mut commands: Option<&mut Commands>,
    ) {
        match content {
            Value::String(text) => self.text(family, role, text),
            Value::Array(blocks) => {
                for mut value in blocks {
                    match value.get("type").and_then(Value::as_str) {
                        None | Some("text" | "input_text" | "output_text") => {
                            if let Value::String(text) = take_optional(&mut value, "text") {
                                self.text(family, role, text);
                            }
                        }
                        Some("tool_use" | "toolCall") => {
                            let input = if let Some(input) = value.get_mut("input") {
                                input.take()
                            } else {
                                take_optional(&mut value, "arguments")
                            };
                            if let Some(name) = value.get("name").and_then(Value::as_str) {
                                let id = value.get("id").and_then(Value::as_str);
                                if role == TextRole::Assistant
                                    && let Some(commands) = commands.as_deref_mut()
                                {
                                    commands.start(id, name, &input);
                                }
                                self.call(id, name, input);
                            }
                        }
                        Some("image")
                            if !matches!(family, Family::Codex) && role == TextRole::User =>
                        {
                            self.fact = Ok(Fact::Start)
                        }
                        Some("tool_result") if matches!(family, Family::Claude) => {
                            let id = value.get("tool_use_id").and_then(Value::as_str);
                            let outcome = if let Some(task) = &self.refs.task {
                                if let (Some(c), Some(id)) = (commands.as_deref_mut(), id) {
                                    self.background = c.launch(task, id);
                                }
                                None
                            } else if role == TextRole::User {
                                if matches!(self.fact, Ok(Fact::None)) {
                                    self.fact = Ok(Fact::State(TurnState::Running));
                                }
                                commands
                                    .as_deref_mut()
                                    .and_then(|c| c.finish(id?, value.get("is_error")?.as_bool()?))
                            } else {
                                None
                            };
                            self.result(id, outcome);
                        }
                        Some(_) => continue,
                    }
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::Object(_) => (),
        }
    }

    fn text(&mut self, family: Family, role: TextRole, text: String) {
        if text.is_empty() && !matches!(family, Family::Acp) {
            return;
        }
        let origin = if role != TextRole::User {
            Origin::Recorded(role)
        } else if injected(&text)
            || matches!(family, Family::Codex) && text.starts_with("# AGENTS.md instructions")
        {
            if matches!(family, Family::Claude)
                && matches!(
                    text.trim(),
                    "[Request interrupted by user]" | "[Request interrupted by user for tool use]"
                )
            {
                self.fact = Ok(Fact::State(TurnState::Idle(StopReason::Cancelled)));
            }
            Origin::TextMarker
        } else {
            if matches!(family, Family::Claude | Family::Pi) && !text.trim().is_empty() {
                self.fact = Ok(Fact::Start);
            }
            Origin::Recorded(role)
        };
        self.blocks.push(Block {
            origin,
            content: Some(TextBlock::Text { text }),
        });
    }

    fn call(&mut self, id: Option<&str>, name: &str, input: Value) {
        self.blocks.push(Block {
            origin: Origin::Call(id.map(str::to_owned)),
            content: Some(TextBlock::ToolUse {
                name: name.to_owned(),
                input,
            }),
        });
    }

    fn result(&mut self, id: Option<&str>, content: Option<TextBlock>) {
        self.blocks.push(Block {
            origin: Origin::Result(id.map(str::to_owned)),
            content,
        });
    }
}

// Provider user-role envelopes also carry CLI-generated context, not operator input.
// Codex protocol is pinned below; Claude Code 2.1.312 uses isMeta for hook messages.
fn injected(text: &str) -> bool {
    let text = text.trim();
    watch::is_nudge(text)
        || [
            "[Request interrupted by user",
            "<command-name>",
            "<local-command-stdout>",
            "<local-command-caveat>",
            "<environment_context>",
            "<system-reminder>",
            "<task-notification>",
        ]
        .iter()
        .any(|prefix| text.starts_with(prefix))
}

const MISSING_FIELD: Value = Value::Null;

fn take_optional(value: &mut Value, key: &str) -> Value {
    value.get_mut(key).map_or(MISSING_FIELD, Value::take)
}

// Model-produced function arguments need not be JSON. Preserve malformed input verbatim.
fn arguments(value: Value) -> Value {
    match value {
        Value::String(raw) => match serde_json::from_str(&raw) {
            Ok(value) => value,
            Err(_) => Value::String(raw),
        },
        value @ (Value::Null
        | Value::Bool(_)
        | Value::Number(_)
        | Value::Array(_)
        | Value::Object(_)) => value,
    }
}

// Claude Code 2.1.312 uuid/parentUuid, Pi 1.7.0 session-manager.js
// entry IDs and Codex rollout payload IDs are distinct from tool call IDs.
fn references(family: Family, line: &Value) -> References {
    let id = |path: &str| {
        line.pointer(path)
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let (record, parent, message) = match family {
        Family::Claude => (id("/uuid"), id("/parentUuid"), id("/message/id")),
        Family::Pi => (id("/id"), id("/parentId"), id("/message/id")),
        Family::Codex => (id("/id"), id("/parent_id"), id("/payload/id")),
        Family::Acp => (None, None, None),
    };
    References {
        record,
        parent,
        message,
        turn: if matches!(family, Family::Codex) {
            id("/payload/turn_id")
        } else {
            None
        },
        ..References::default()
    }
}

/// One-based source lines include non-display records and exclude torn appends.
pub(super) fn records(family: Family, body: &str) -> impl Iterator<Item = Result<(usize, Event)>> {
    let mut commands = Commands::default();
    let lines = body
        .split_inclusive('\n')
        .filter(|line| line.ends_with('\n'));
    (1..).zip(lines).map(move |(number, line)| {
        let value = serde_json::from_str(line)?;
        let event = record(family, value, Some((&mut commands, number)))?;
        Ok((number, event))
    })
}

// Durable response_item records avoid duplicate event_msg mirrors.
// https://github.com/openai/codex/blob/092d3acd6bec3e3a14bdc7e7a2810ab628ab759d/codex-rs/protocol/src/models.rs
pub(super) fn record(
    family: Family,
    mut line: Value,
    mut tracking: Option<(&mut Commands, usize)>,
) -> Result<Event> {
    let mut event = Event {
        at: None,
        blocks: Vec::new(),
        refs: references(family, &line),
        fact: Ok(Fact::None),
        background: None,
    };
    if matches!(family, Family::Acp) {
        let turn: TextTurn = serde_json::from_value(line)?;
        event.at = turn.timestamp;
        match turn.content {
            TextBlock::Text { text } => event.text(family, turn.role, text),
            TextBlock::ToolUse { .. } | TextBlock::CommandOutcome { .. } => {
                event.blocks.push(Block {
                    origin: Origin::Recorded(turn.role),
                    content: Some(turn.content),
                })
            }
        }
        return Ok(event);
    }
    let at = line
        .get("timestamp")
        .map(Option::<DateTime<Utc>>::deserialize)
        .transpose()?
        .flatten();
    event.at = at;
    let Some(kind) = line.get("type").and_then(Value::as_str) else {
        event.fact = Err(anyhow::anyhow!("missing provider record type"));
        return Ok(event);
    };
    let commands = tracking.as_mut().map(|(c, _)| &mut **c);
    match (family, kind) {
        (Family::Claude, "system")
            if matches!(
                line.get("subtype").and_then(Value::as_str),
                Some("model_refusal_fallback" | "api_retry")
            ) =>
        {
            event.fact = Ok(Fact::State(TurnState::Running));
        }
        (Family::Claude, "queue-operation") => {
            if let Some((c, n)) = tracking {
                event.background = c.claude_background(&line, n, &mut event.refs);
            }
        }
        (Family::Claude, "user" | "assistant") => {
            if line
                .get("isCompactSummary")
                .map(bool::deserialize)
                .transpose()?
                == Some(true)
            {
                return Ok(event);
            }
            let mut role = TextRole::parse(kind).context("Claude message role")?;
            if role == TextRole::User {
                if line.get("isMeta").map(bool::deserialize).transpose()? == Some(true) {
                    role = TextRole::Injected;
                } else if let Some(task) = line
                    .pointer("/toolUseResult/backgroundTaskId")
                    .and_then(Value::as_str)
                {
                    role = TextRole::Injected;
                    event.refs.task = Some(task.to_owned());
                }
            }
            let content = line
                .get_mut("message")
                .map_or(MISSING_FIELD, |m| take_optional(m, "content"));
            event.message(family, role, content, commands);
            if role == TextRole::Assistant {
                event.fact =
                    claude::assistant(line, event.refs.message.as_deref(), &event.blocks, at);
            }
        }
        (Family::Pi, "message") => {
            let message = line.get_mut("message").context("missing Pi message")?;
            let role = message.get("role").and_then(Value::as_str);
            let message_role_missing = role.is_none();
            if role == Some("toolResult") {
                event.fact = Ok(Fact::State(TurnState::Running));
                let id = message.get("toolCallId").and_then(Value::as_str);
                let outcome =
                    commands.and_then(|c| c.finish(id?, message.get("isError")?.as_bool()?));
                event.result(id, outcome);
            } else if let Some(role) = role.and_then(TextRole::parse) {
                if role == TextRole::User && message.get("content").is_none() {
                    event.fact = Ok(Fact::Start);
                }
                event.message(family, role, take_optional(message, "content"), commands);
                if role == TextRole::Assistant {
                    event.fact = pi::assistant(line, event.refs.record.as_deref(), at);
                }
            }
            if at.is_none() || message_role_missing {
                event.fact = Err(anyhow::anyhow!("missing Pi message timestamp or role"));
            }
        }
        (Family::Codex, "event_msg") => {
            event.fact = codex::event(take_optional(&mut line, "payload"), at)
        }
        (Family::Codex, "response_item") => {
            let mut payload = take_optional(&mut line, "payload");
            match payload.get("type").and_then(Value::as_str) {
                Some("message") => {
                    if let Some(role) = payload
                        .get("role")
                        .and_then(Value::as_str)
                        .and_then(TextRole::parse)
                    {
                        event.message(
                            family,
                            role,
                            take_optional(&mut payload, "content"),
                            commands,
                        );
                    }
                }
                Some(kind @ ("function_call" | "custom_tool_call")) => {
                    let function = kind == "function_call";
                    let input = if function {
                        arguments(take_optional(&mut payload, "arguments"))
                    } else {
                        take_optional(&mut payload, "input")
                    };
                    if let Some(name) = payload.get("name").and_then(Value::as_str) {
                        let id = payload.get("call_id").and_then(Value::as_str);
                        if function && let Some(c) = commands {
                            c.start(id, name, &input);
                        }
                        event.call(id, name, input);
                    }
                }
                Some(kind @ ("function_call_output" | "custom_tool_call_output")) => {
                    let id = payload.get("call_id").and_then(Value::as_str);
                    let outcome = if kind == "function_call_output" {
                        commands.and_then(|c| c.codex_result(id?, &payload, &mut event.refs))
                    } else {
                        None
                    };
                    event.result(id, outcome);
                }
                _ => return Ok(event),
            }
        }
        _ => return Ok(event),
    }
    Ok(event)
}
