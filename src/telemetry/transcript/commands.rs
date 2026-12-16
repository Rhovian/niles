use super::TextBlock;
use serde_json::Value;
use std::collections::HashMap;

// serde_json 1.0.154 projects one JSON value at a time. Concurrent tool results
// arrive out of order in later records. Retain only command titles until then.
// https://docs.rs/serde_json/1.0.154/serde_json/value/index.html
#[derive(Default)]
pub(super) struct Commands {
    calls: HashMap<String, String>,
    running: HashMap<String, String>,
    polls: HashMap<String, String>,
    early: HashMap<String, (usize, bool)>,
}

impl Commands {
    // Claude Code 2.1.312 tool_use, pi-ai 1.2.0 dist/types.d.ts ToolCall.
    pub(super) fn start(&mut self, id: Option<&Value>, name: &str, input: &Value) {
        let Some(id) = id.and_then(Value::as_str) else {
            return;
        };
        let title = match name {
            "Bash" | "bash" => input.get("command").and_then(Value::as_str),
            "exec_command" => input.get("cmd").and_then(Value::as_str),
            "write_stdin" => {
                if let Some(session) = input.get("session_id").and_then(Value::as_u64) {
                    // Polls may overlap. Only terminal output consumes a session title.
                    self.polls.insert(id.to_owned(), session.to_string());
                }
                return;
            }
            _ => return,
        };
        if let Some(first) = title.and_then(|s| s.lines().next()) {
            self.calls.insert(id.to_owned(), first.to_owned());
        }
    }

    pub(super) fn finish(&mut self, id: &Value, failed: bool) -> Option<TextBlock> {
        let title = self.calls.remove(id.as_str()?)?;
        Some(TextBlock::CommandOutcome { title, failed })
    }

    // Claude Code 2.1.312 acknowledges a background launch with a task id.
    // The terminal task-notification is a queue envelope, not a tool result.
    pub(super) fn claude_background(
        &mut self,
        line: &Value,
        number: usize,
    ) -> Option<(usize, String, bool)> {
        match line.get("type")?.as_str()? {
            "user"
                if line.get("isMeta") != Some(&Value::Bool(true))
                    && line.get("isCompactSummary") != Some(&Value::Bool(true)) =>
            {
                let session = line.pointer("/toolUseResult/backgroundTaskId")?.as_str()?;
                let id = line
                    .pointer("/message/content")?
                    .as_array()?
                    .iter()
                    .find_map(|b| b.get("tool_use_id"))?;
                let title = self.calls.remove(id.as_str()?)?;
                if let Some((at, failed)) = self.early.remove(session) {
                    return Some((at, title, failed));
                }
                self.running.insert(session.into(), title);
                return None;
            }
            "queue-operation" if line.get("operation")?.as_str()? == "enqueue" => {}
            _ => return None,
        }
        let content = line
            .get("content")?
            .as_str()?
            .strip_prefix("<task-notification>")?;
        let (_, rest) = content.split_once("<task-id>")?;
        let (id, rest) = rest.split_once("</task-id>")?;
        let status = rest.split_once("<status>")?.1.split_once("</status>")?.0;
        let failed = match status {
            "completed" => false,
            "failed" | "killed" => true,
            _ => return None,
        };
        let Some(title) = self.running.remove(id) else {
            // Claude can enqueue completion before the launch acknowledgement.
            if !self.calls.is_empty() {
                self.early.insert(id.into(), (number, failed));
            }
            return None;
        };
        Some((number, title, failed))
    }

    // exec_command_end is transient. Read only the durable result header; output
    // itself can contain forged status lines, secrets or arbitrary tool payloads.
    // https://github.com/openai/codex/blob/rust-v0.172.0/codex-rs/rollout/src/policy.rs
    // https://github.com/openai/codex/blob/rust-v0.172.0/codex-rs/core/src/tools/context.rs#L528-L550
    pub(super) fn codex_result(&mut self, payload: &Value) -> Option<TextBlock> {
        let id = payload.get("call_id")?.as_str()?;
        let command = self.calls.remove(id);
        let poll = self.polls.remove(id);
        let header = payload.get("output")?.as_str()?.split_once("Output:")?.0;
        if let Some(code) = header
            .lines()
            .find_map(|s| s.strip_prefix("Process exited with code "))
            && let Ok(code) = code.parse::<i32>()
        {
            return Some(TextBlock::CommandOutcome {
                title: command.or_else(|| self.running.remove(&poll?))?,
                failed: code != 0,
            });
        }
        if let Some(session) = header
            .lines()
            .find_map(|s| s.strip_prefix("Process running with session ID "))
        {
            self.running.insert(session.into(), command?);
        }
        None
    }
}
