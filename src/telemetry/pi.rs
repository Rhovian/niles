use super::{SessionFailure, StopReason, TokenCounts, TurnState, event::Fact};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;

// pi-ai 1.2.0 AssistantMessage.stopReason/errorMessage in dist/types.d.ts.
// pi-coding-agent session-manager.js assigns IDs to journal entries.
pub(super) fn assistant(line: Value, id: Option<&str>, at: Option<DateTime<Utc>>) -> Result<Fact> {
    #[derive(Deserialize)]
    struct Entry {
        message: Assistant,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Assistant {
        usage: Option<TokenCounts>,
        stop_reason: String,
        error_message: Option<String>,
    }
    let Entry { message } = serde_json::from_value(line)?;
    let reason = message.stop_reason.as_str();
    let state = match reason {
        "stop" => Some(TurnState::Idle(StopReason::EndTurn)),
        "length" => Some(TurnState::Idle(StopReason::MaxTokens)),
        "aborted" => Some(TurnState::Idle(StopReason::Cancelled)),
        "pending" | "toolUse" | "deferred" => Some(TurnState::Running),
        "error" => Some(TurnState::Idle(StopReason::Error(SessionFailure {
            at: at.context("missing Pi failure timestamp")?,
            message: message
                .error_message
                .unwrap_or_else(|| "provider error (no message recorded)".into()),
        }))),
        _ => None,
    };
    Ok(Fact::Assistant {
        billing_id: id.map(str::to_owned),
        complete: !matches!(reason, "pending" | "deferred"),
        state,
        usage: message.usage.map(|counts| (counts, None)),
    })
}
