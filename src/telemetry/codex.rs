use super::transcript::{Catalog, Opening};
use super::{SessionFailure, StopReason, TurnState, Usage, event::Fact};
use crate::store::{self, Publication};
use crate::util::open_regular_file;
use anyhow::{Context, Result, ensure};
use camino::{Utf8Path, Utf8PathBuf};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs::File;
use std::io::{Error, ErrorKind};
use uuid::Uuid;

// Codex can publish the plain rollout and unlink .zst after the directory listing.
// https://github.com/openai/codex/blob/rust-v0.164.0/codex-rs/rollout/src/compression.rs
pub(super) fn open_rollout(path: &Utf8Path) -> Result<(&Utf8Path, File)> {
    let file = open_regular_file(path);
    if let Err(error) = &file
        && let Some(plain) = path.as_str().strip_suffix(".zst")
        && error
            .downcast_ref::<Error>()
            .is_some_and(|e| e.kind() == ErrorKind::NotFound)
    {
        let plain = Utf8Path::new(plain);
        return Ok((plain, open_regular_file(plain)?));
    }
    Ok((path, file?))
}

// Codex indexes threads, not Niles launch generations. Save the provider
// identity only after unique discovery. Compression changes the representation.
// https://github.com/openai/codex/blob/rust-v0.172.0/codex-rs/rollout/src/recorder.rs
#[derive(Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Pin {
    pub id: Uuid,
    day: NaiveDate,
    name: String,
}

impl Pin {
    pub fn location(opening: &Opening, dir: &Utf8Path) -> Option<Utf8PathBuf> {
        match opening {
            Opening::Lead(_) => Some(dir.join("codex-thread.json")),
            Opening::Worker(Some(id), _) => Some(dir.join(format!("codex-{id}.json"))),
            Opening::Worker(None, _) => None,
        }
    }

    pub fn plain(&self, home: &Utf8Path) -> Result<Utf8PathBuf> {
        ensure!(
            Utf8Path::new(&self.name).file_name() == Some(self.name.as_str())
                && self.name.starts_with("rollout-")
                && self.name.ends_with(".jsonl"),
            "invalid Codex rollout name"
        );
        Ok(home
            .join(format!(".codex/sessions/{}", self.day.format("%Y/%m/%d")))
            .join(&self.name))
    }

    pub fn path(&self, home: &Utf8Path) -> Result<Utf8PathBuf> {
        let path = self.plain(home)?;
        if path.try_exists()? {
            return Ok(path);
        }
        let cold = path.with_extension("jsonl.zst");
        if !cold.try_exists()? {
            return Err(Error::new(
                ErrorKind::NotFound,
                format!("pinned Codex transcript missing: {path} or {cold}"),
            )
            .into());
        }
        Ok(cold)
    }

    pub fn save(home: &Utf8Path, location: &Utf8Path, path: &Utf8Path, id: Uuid) -> Result<()> {
        let parent = path.parent().context("missing rollout day")?;
        let day = NaiveDate::parse_from_str(
            parent.strip_prefix(home.join(".codex/sessions"))?.as_str(),
            "%Y/%m/%d",
        )?;
        let name = path
            .file_name()
            .context("missing rollout name")?
            .trim_end_matches(".zst")
            .to_owned();
        let pin = Self { id, day, name };
        // Concurrent first readers may agree, but cannot replace another selection.
        match store::publish(location, Publication::Create, |file| {
            Ok(serde_json::to_writer(file, &pin)?)
        }) {
            Ok(_) => (),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => ensure!(
                store::read_optional_json::<Self>(location)? == Some(pin),
                "Codex selection changed during discovery"
            ),
            Err(e) => return Err(e.into()),
        }
        Ok(())
    }
}

pub(crate) fn earliest(home: &Utf8Path, created_at: DateTime<Utc>) -> Result<Utf8PathBuf> {
    // Rollout names are local wall times (including folds). Only prune whole
    // days before the earliest possible local date. Startup has no deadline.
    // https://github.com/openai/codex/blob/rust-v0.172.0/codex-rs/rollout/src/recorder.rs
    let day = created_at
        .date_naive()
        .pred_opt()
        .context("launch date underflow")?;
    Ok(home.join(format!(".codex/sessions/{}", day.format("%Y/%m/%d"))))
}

pub(super) fn rollouts(
    home: &Utf8Path,
    created_at: DateTime<Utc>,
    catalog: &mut impl Catalog,
) -> Result<Vec<Utf8PathBuf>> {
    let cutoff = earliest(home, created_at)?;
    let mut dirs = vec![home.join(".codex/sessions")];
    for _ in 0..3 {
        let mut children = Vec::new();
        for dir in dirs {
            for path in catalog.paths(&dir)? {
                if (path >= cutoff || cutoff.starts_with(&path))
                    && path
                        .file_name()
                        .is_some_and(|name| name.bytes().all(|b| b.is_ascii_digit()))
                    && catalog.is_directory(&path)?
                {
                    children.push(path);
                }
            }
        }
        dirs = children;
    }
    let mut candidates = Vec::new();
    for dir in dirs {
        let paths = catalog.paths(&dir)?;
        for path in &paths {
            // Prefer the live plain representation when both were already listed.
            if path.as_str().ends_with(".jsonl.zst") {
                if paths.binary_search(&path.with_extension("")).is_ok() {
                    continue;
                }
            } else if path.extension() != Some("jsonl") {
                continue;
            }
            if path
                .file_name()
                .is_some_and(|name| name.starts_with("rollout-"))
            {
                candidates.push(path.to_owned());
            }
        }
    }
    Ok(candidates)
}

#[derive(Deserialize)]
struct CodexInfo {
    total_token_usage: Option<CodexCounters>,
    last_token_usage: Option<CodexCounters>,
    model_context_window: Option<u64>,
}
#[derive(Deserialize)]
struct CodexCounters {
    input_tokens: u64,
    output_tokens: u64,
    cached_input_tokens: u64,
    cache_write_input_tokens: Option<u64>,
    reasoning_output_tokens: u64,
}

impl CodexCounters {
    /// Codex's input count already includes its cached part.
    fn checked(&self) -> Result<Usage> {
        let input_tokens = self
            .input_tokens
            .checked_sub(self.cached_input_tokens)
            .context("Codex cached input exceeds input tokens")?;
        let prompt = self
            .input_tokens
            .checked_add(self.cache_write_input_tokens.into_iter().sum())
            .context("Codex prompt token count overflows")?;
        prompt
            .checked_add(self.output_tokens)
            .context("Codex total token count overflows")?;
        Ok(Usage {
            input_tokens,
            output_tokens: self.output_tokens,
            cache_read_tokens: self.cached_input_tokens,
            cache_write_tokens: self.cache_write_input_tokens,
            reasoning_tokens: Some(self.reasoning_output_tokens),
            prompt_tokens: Some(prompt),
            ..Usage::default()
        })
    }
}

#[derive(Deserialize)]
struct CodexError {
    message: String,
}

// Terminal errors are durable TurnCompleteEvent.error records; standalone ErrorEvent
// is transient and is not a turn-end signal (rollout/src/policy.rs in the same pinned source).
// https://github.com/openai/codex/blob/092d3acd6bec3e3a14bdc7e7a2810ab628ab759d/codex-rs/protocol/src/protocol.rs
pub(super) fn event(payload: Value, at: Option<DateTime<Utc>>) -> Result<Fact> {
    #[derive(Deserialize)]
    #[serde(tag = "type", rename_all = "snake_case")]
    enum Payload {
        TaskStarted,
        TaskComplete {
            error: Option<CodexError>,
        },
        TurnAborted,
        TokenCount {
            info: Option<CodexInfo>,
        },
        #[serde(other)]
        Other,
    }
    let at = at.context("missing Codex event timestamp")?;
    Ok(match serde_json::from_value(payload)? {
        Payload::TaskStarted => Fact::Start,
        Payload::TaskComplete { error } => Fact::State(TurnState::Idle(match error {
            Some(error) => StopReason::Error(SessionFailure {
                at,
                message: error.message,
            }),
            None => StopReason::EndTurn,
        })),
        Payload::TurnAborted => Fact::State(TurnState::Idle(StopReason::Cancelled)),
        Payload::TokenCount { info: Some(info) } => Fact::Cumulative {
            total: info
                .total_token_usage
                .as_ref()
                .map(CodexCounters::checked)
                .transpose()?,
            prompt: info
                .last_token_usage
                .as_ref()
                .map(CodexCounters::checked)
                .transpose()?
                .and_then(|u| u.prompt_tokens),
            window: info.model_context_window,
        },
        Payload::TokenCount { info: None } | Payload::Other => Fact::None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::telemetry::{
        decode,
        event::{Family, TextRole},
        session,
    };
    use serde_json::json;
    #[test]
    fn codex_terminal_error_is_failure_without_usage() {
        let body = concat!(
            r#"{"type":"event_msg","timestamp":"2026-10-01T00:00:00Z","payload":{"type":"task_complete","error":{"message":"Provider stopped","codex_error_info":"cyber_policy"}}}"#,
            "\n"
        );
        let record = session(Family::Codex, body, &[]).unwrap();
        assert!(matches!(record.turn.map(|turn| turn.state),
            Some(TurnState::Idle(StopReason::Error(failure))) if failure.message == "Provider stopped"));
        assert!(record.usage.is_none());
    }
    #[test]
    fn codex_omits_developer_system_reasoning_and_event_mirrors() {
        let messages = ["developer", "system", "user", "assistant"].map(|role|
            json!({"type":"response_item","payload":{"type":"message","role":role,"content":[{"type":"input_text","text":role}]}}));
        let other = [
            json!({"type":"response_item","payload":{"type":"reasoning","text":"private"}}),
            json!({"type":"event_msg","payload":{"type":"user_message","message":"user"}}),
        ];
        let roles: Vec<_> = messages
            .into_iter()
            .chain(other)
            .flat_map(|value| decode::record(Family::Codex, value, None).unwrap().turns())
            .map(|turn| turn.role)
            .collect();
        assert_eq!(roles, [TextRole::User, TextRole::Assistant]);
    }
}
