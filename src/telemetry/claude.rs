use super::{
    SessionFailure, StopReason, TokenCounts, TurnState,
    event::{Block, Fact, TextBlock},
};
use crate::util::read_dir_utf8_paths;
use anyhow::{Context, Result};
use camino::Utf8Path;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;

pub(super) fn subagents(path: &Utf8Path) -> Result<Vec<String>> {
    read_dir_utf8_paths(&path.with_extension("").join("subagents"))?
        .into_iter()
        .filter(|path| path.extension() == Some("jsonl"))
        .map(|path| super::read_transcript(&path))
        .collect()
}

// Claude Code 2.1.296 qDn supplies a message ID across content fragments.
// model_refusal_no_fallback accompanies the assistant error carrying the text.
#[derive(Deserialize)]
struct ClaudeMessage {
    usage: Option<ClaudeCounters>,
    stop_reason: Option<String>,
}
#[derive(Deserialize)]
struct ClaudeCounters {
    #[serde(flatten)]
    counts: TokenCounts,
    output_tokens_details: Option<ClaudeDetails>,
}
#[derive(Deserialize)]
struct ClaudeDetails {
    thinking_tokens: u64,
}

pub(super) fn assistant(
    line: Value,
    id: Option<&str>,
    blocks: &[Block],
    at: Option<DateTime<Utc>>,
) -> Result<Fact> {
    #[derive(Deserialize)]
    struct Frame {
        message: ClaudeMessage,
        #[serde(default, rename = "isApiErrorMessage")]
        api_error: bool,
    }
    let Frame { message, api_error } = serde_json::from_value(line)?;
    let reason = message.stop_reason.as_deref();
    let state = if api_error || reason == Some("refusal") {
        let text = blocks
            .iter()
            .find_map(|block| match block.content.as_ref()? {
                TextBlock::Text { text } => Some(text.clone()),
                TextBlock::ToolUse { .. } | TextBlock::CommandOutcome { .. } => None,
            });
        TurnState::Idle(StopReason::Error(SessionFailure {
            at: at.context("missing Claude failure timestamp")?,
            message: text
                .unwrap_or_else(|| "provider refusal or error (no message recorded)".into()),
        }))
    } else {
        match reason {
            None | Some("tool_use") => TurnState::Running,
            Some("max_tokens") => TurnState::Idle(StopReason::MaxTokens),
            Some(_) => TurnState::Idle(StopReason::EndTurn),
        }
    };
    Ok(Fact::Assistant {
        billing_id: Some(id.context("missing Claude message ID")?.to_owned()),
        complete: api_error || reason.is_some(),
        state: Some(state),
        usage: message.usage.map(|usage| {
            (
                usage.counts,
                usage.output_tokens_details.map(|d| d.thinking_tokens),
            )
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::telemetry::{event::Family, session};
    #[test]
    fn claude_structured_error_frame_supplies_refusal_text() {
        let body = r#"{"type":"assistant","timestamp":"2026-10-01T00:00:00Z","isApiErrorMessage":true,"message":{"id":"refused","stop_reason":"refusal","content":[{"type":"text","text":"Provider declined"}]}}"#;
        let record = session(Family::Claude, &format!("{body}\n"), &[]).unwrap();
        assert!(record.usage.is_none());
        assert!(matches!(record.turn.map(|turn| turn.state),
            Some(TurnState::Idle(StopReason::Error(failure))) if failure.message == "Provider declined"));
    }
    #[test]
    fn background_events_preserve_ended_turn_and_prompt_timestamp() {
        let start =
            r#"{"type":"user","timestamp":"2026-10-13T19:00:00Z","message":{"content":"build"}}"#;
        let structured_start = start.replace(r#""build""#, r#"[{"type":"text","text":"build"}]"#);
        let ended = r#"{"type":"assistant","timestamp":"2026-10-13T19:00:35Z","message":{"id":"a","stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}"#;
        let boundary = r#"{"type":"system","subtype":"compact_boundary"}"#;
        let summary = r#"{"type":"user","timestamp":"2026-10-13T19:00:40Z","isCompactSummary":true,"message":{"content":"This session is being continued from a previous conversation…"}}"#;
        let completed = r#"{"type":"queue-operation","operation":"enqueue","timestamp":"2026-10-13T19:00:33.090Z","content":"<task-notification><task-id>binqo6ddq</task-id><status>completed</status></task-notification>"}"#;
        let removed = r#"{"type":"queue-operation","operation":"remove","timestamp":"2026-10-13T19:00:34.208Z","reason":"absorbed_mid_turn"}"#;
        let result = r#"{"type":"user","timestamp":"2026-10-13T19:00:32.647Z","message":{"content":[{"type":"tool_result"}]},"toolUseResult":{"backgroundTaskId":"binqo6ddq"}}"#;
        let interrupted = r#"{"type":"user","timestamp":"2026-10-13T19:00:40Z","message":{"content":[{"type":"text","text":"[Request interrupted by user]"}]}}"#;
        let hook = summary.replace("isCompactSummary", "isMeta");
        let reminder = start.replace("build", "<system-reminder>hook</system-reminder>");
        for (body, expected) in [
            (
                format!("{start}\n{ended}\n{hook}\n{reminder}\n{result}\n"),
                StopReason::EndTurn,
            ),
            (
                format!("{start}\n{ended}\n{boundary}\n{summary}\n"),
                StopReason::EndTurn,
            ),
            (
                format!("{structured_start}\n{completed}\n{removed}\n{result}\n{ended}\n"),
                StopReason::EndTurn,
            ),
            (
                format!("{structured_start}\n{interrupted}\n"),
                StopReason::Cancelled,
            ),
        ] {
            let turn = session(Family::Claude, &body, &[]).unwrap().turn.unwrap();
            assert_eq!(turn.state, TurnState::Idle(expected), "{body}");
            assert_eq!(
                turn.started_at.unwrap().to_rfc3339(),
                "2026-10-13T19:00:00+00:00",
                "{body}"
            );
        }
    }
}
