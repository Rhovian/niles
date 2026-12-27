use super::transcript::Opening;
use super::{
    Buckets, StopReason, Turn, TurnState, Usage, finish_transcript, parse_lines, transcript_stream,
};
use crate::util::{escape_controls, open_regular_file, read_dir_utf8_paths};
use anyhow::{Context, Result};
use camino::{Utf8Path, Utf8PathBuf};
use chrono::{DateTime, Duration, Local, LocalResult, NaiveDateTime, TimeZone, Utc};
use serde::Deserialize;
use std::fs::File;
use std::io::{BufRead, Error, ErrorKind};

#[expect(
    clippy::disallowed_methods,
    reason = "invalid usage rejects the transcript after successful file reads"
)]
pub(super) fn read_codex(
    home: &Utf8Path,
    workspace: &Utf8Path,
    needle: Opening<'_>,
    created_at: DateTime<Utc>,
) -> Result<Option<super::SessionRecord>> {
    Ok(
        read_codex_source(home, workspace, needle, created_at)?.and_then(|(_, lines)| {
            let usage = codex_usage(&lines).ok()?;
            Some(super::SessionRecord {
                turn: codex_activity(&lines),
                usage,
            })
        }),
    )
}

pub(super) fn read_codex_source(
    home: &Utf8Path,
    workspace: &Utf8Path,
    needle: Opening<'_>,
    created_at: DateTime<Utc>,
) -> Result<Option<(Utf8PathBuf, Vec<CodexLine>)>> {
    find_rollout(home, created_at, |path| {
        // Stop at an unrelated opening. Keep the matched prefix and consume
        // the same stream even if the provider replaces the path.
        let (path, file) = open_rollout(path)?;
        let mut stream = transcript_stream(path, &file)?;
        let mut prefix = Vec::new();
        let context = || format!("read {path}");
        if !codex_matches(&mut stream, workspace, needle, Some(&mut prefix))
            .with_context(context)?
        {
            return Ok(None);
        }
        let body = finish_transcript(stream, prefix).with_context(context)?;
        Ok(parse_lines(&body).map(|lines| (path.to_owned(), lines)))
    })
}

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

pub(super) fn find_rollout<T>(
    home: &Utf8Path,
    created_at: DateTime<Utc>,
    mut select: impl FnMut(&Utf8Path) -> Result<Option<T>>,
) -> Result<Option<T>> {
    let start = created_at.with_timezone(&Local);
    let deadline = start
        .checked_add_signed(Duration::minutes(2))
        .context("rollout deadline overflow")?;
    for day in [start.date_naive(), deadline.date_naive()]
        .into_iter()
        .enumerate()
    {
        let (index, day) = day;
        if index == 1 && day == start.date_naive() {
            break;
        }
        let dir = home.join(format!(".codex/sessions/{}", day.format("%Y/%m/%d")));
        let paths = read_dir_utf8_paths(&dir)?;
        for path in &paths {
            // Prefer the live plain representation when both were already listed.
            if path.as_str().ends_with(".jsonl.zst") {
                if paths.binary_search(&path.with_extension("")).is_ok() {
                    continue;
                }
            } else if path.extension() != Some("jsonl") {
                continue;
            }
            let Some(stamp) = path.file_name().and_then(rollout_time) else {
                continue;
            };
            if !rollout_in_window(Local.from_local_datetime(&stamp), start) {
                continue;
            }
            if let Some(found) = select(path)? {
                return Ok(Some(found));
            }
        }
    }
    Ok(None)
}

fn rollout_in_window(candidates: LocalResult<DateTime<Local>>, start: DateTime<Local>) -> bool {
    [candidates.earliest(), candidates.latest()]
        .into_iter()
        .flatten()
        .any(|local| {
            local.signed_duration_since(start) >= Duration::seconds(-1)
                && local.signed_duration_since(start) <= Duration::minutes(2)
        })
}

#[expect(clippy::disallowed_methods, reason = "non-rollout names are skipped")]
fn rollout_time(name: &str) -> Option<NaiveDateTime> {
    NaiveDateTime::parse_from_str(
        name.strip_prefix("rollout-")?.get(..19)?,
        "%Y-%m-%dT%H-%M-%S",
    )
    .ok()
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum CodexLine {
    SessionMeta {
        payload: CodexMeta,
    },
    ResponseItem {
        payload: CodexResponse,
    },
    EventMsg {
        timestamp: DateTime<Utc>,
        payload: CodexEvent,
    },
    #[serde(other)]
    Other,
}
#[derive(Deserialize)]
pub(super) struct CodexMeta {
    cwd: Utf8PathBuf,
}
#[derive(Deserialize)]
pub(super) struct CodexResponse {
    #[serde(rename = "type")]
    kind: String,
    role: Option<String>,
    content: Option<Vec<CodexContent>>,
}
#[derive(Deserialize)]
struct CodexContent {
    text: Option<String>,
}
#[derive(Deserialize)]
pub(super) struct CodexEvent {
    #[serde(rename = "type")]
    kind: String,
    error: Option<CodexError>,
    info: Option<CodexInfo>,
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

pub(super) fn codex_matches(
    mut file: impl BufRead,
    workspace: &Utf8Path,
    needle: Opening<'_>,
    mut prefix: Option<&mut Vec<u8>>,
) -> Result<bool> {
    let mut cwd_matches = false;
    let mut bytes = Vec::new();
    while super::transcript::next_record(&mut file, &mut bytes)? {
        if let Some(prefix) = &mut prefix {
            prefix.extend_from_slice(&bytes);
        }
        // As in parse_lines, malformed candidates are not session matches.
        let Ok(line) = serde_json::from_slice::<CodexLine>(&bytes) else {
            return Ok(false);
        };
        match line {
            CodexLine::SessionMeta { payload } => cwd_matches = payload.cwd == workspace,
            CodexLine::ResponseItem { payload }
                if payload.kind == "message" && payload.role.as_deref() == Some("user") =>
            {
                if let Some(text) = payload
                    .content
                    .into_iter()
                    .flatten()
                    .filter_map(|item| item.text)
                    .find(|text| text.starts_with("# Niles "))
                {
                    return Ok(cwd_matches
                        && match needle {
                            Opening::Brief(brief) => text.trim_end_matches('\n') == brief,
                            Opening::Generation(id) => {
                                super::transcript::matches_generation(&text, id)
                            }
                            Opening::Path(path) => {
                                text.contains(path.as_str())
                                    || text.contains(&escape_controls(path.as_str()))
                            }
                        });
                }
            }
            CodexLine::ResponseItem { .. } | CodexLine::EventMsg { .. } | CodexLine::Other => {}
        }
    }
    Ok(false)
}

pub(super) fn codex_usage(lines: &[CodexLine]) -> Result<Option<Usage>> {
    let (mut last, mut prompt, mut window, mut spent) = (None, None, None, 0);
    let mut buckets = Buckets::default();
    for line in lines {
        let CodexLine::EventMsg { timestamp, payload } = line else {
            continue;
        };
        if payload.kind != "token_count" {
            continue;
        }
        let Some(info) = payload.info.as_ref() else {
            continue;
        };
        window = info.model_context_window.or(window);
        prompt = info
            .last_token_usage
            .as_ref()
            .map(CodexCounters::checked)
            .transpose()?
            .and_then(|usage| usage.prompt_tokens)
            .or(prompt);
        let Some(counts) = info.total_token_usage.as_ref() else {
            continue;
        };
        let mut usage = counts
            .checked()
            .with_context(|| format!("invalid Codex token record at {timestamp}"))?;
        let total = usage.total_tokens()?;
        let delta = total
            .checked_sub(spent)
            .context("Codex token totals decreased")?;
        buckets.add(*timestamp, delta)?;
        spent = total;
        usage.last_turn_at = Some(*timestamp);
        last = Some(usage);
    }
    Ok(last.map(|usage| Usage {
        buckets,
        prompt_tokens: prompt,
        context_window: window,
        ..usage
    }))
}

#[derive(Deserialize)]
struct CodexError {
    message: String,
}

// Terminal errors are durable TurnCompleteEvent.error records; standalone ErrorEvent
// is transient and is not a turn-end signal (rollout/src/policy.rs in the same pinned source).
// https://github.com/openai/codex/blob/092d3acd6bec3e3a14bdc7e7a2810ab628ab759d/codex-rs/protocol/src/protocol.rs
pub(super) fn codex_activity(lines: &[CodexLine]) -> Option<Turn> {
    let mut turn = None;
    let mut started_at = None;
    for line in lines {
        let CodexLine::EventMsg { timestamp, payload } = line else {
            continue;
        };
        match payload.kind.as_str() {
            "task_started" => {
                started_at = Some(*timestamp);
                turn = Some(TurnState::Running);
            }
            "task_complete" => {
                turn = Some(match &payload.error {
                    Some(error) => TurnState::Idle(StopReason::Error(super::SessionFailure {
                        at: *timestamp,
                        message: error.message.clone(),
                    })),
                    None => TurnState::Idle(StopReason::EndTurn),
                })
            }
            "turn_aborted" => turn = Some(TurnState::Idle(StopReason::Cancelled)),
            _ => continue,
        }
    }
    turn.map(|state| Turn { state, started_at })
}

#[cfg(test)]
mod refusal_tests {
    use super::*;
    #[test]
    fn codex_terminal_error_is_failure_without_usage() {
        let body = concat!(
            r#"{"type":"event_msg","timestamp":"2026-10-01T00:00:00Z","payload":{"type":"task_complete","error":{"message":"Provider stopped","codex_error_info":"cyber_policy"}}}"#,
            "\n"
        );
        let lines = parse_lines::<CodexLine>(body).unwrap();
        assert!(matches!(codex_activity(&lines).map(|turn| turn.state),
            Some(TurnState::Idle(StopReason::Error(failure))) if failure.message == "Provider stopped"));
        assert!(codex_usage(&lines).unwrap().is_none());
    }

    #[test]
    fn rollout_window_checks_both_fold_instants_and_bounds() {
        let first = Utc::now().with_timezone(&Local);
        let second = first + Duration::hours(1);
        for (seconds, expected) in [(0, true), (3600, true), (-121, false), (3602, false)] {
            assert_eq!(
                rollout_in_window(
                    LocalResult::Ambiguous(first, second),
                    first + Duration::seconds(seconds)
                ),
                expected
            );
        }
    }
}
