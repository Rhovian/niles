use crate::diagnostics::{self, Cause, Context as DiagnosticContext, Operation};
use crate::harness::acp;
use crate::{util, wake};
use agent_client_protocol::v1::schema;
use anyhow::{Context, Result};
use camino::{Utf8Path, Utf8PathBuf};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use zstd::stream::read::Decoder;

mod activity;
mod buckets;
mod cache;
mod claude;
mod codex;
mod pi;
mod processes;
pub(crate) mod transcript;

pub(crate) use crate::harness::{SessionFailure, StopReason, Turn, TurnState};
pub(crate) use activity::{
    Blocker, ResolvedSession, SessionRecord, initial_deadline, resolve_session,
};
pub(crate) use buckets::{BUCKET, Buckets};
pub(crate) use cache::historical_buckets;

pub(crate) use processes::process_activity;
use transcript::{Opening, TranscriptReader};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "family", rename_all = "lowercase")]
pub(crate) enum SessionLink {
    Claude { session_id: String },
    Codex,
    Acp { dir: Utf8PathBuf },
    Pi { session_dir: Utf8PathBuf },
}

#[derive(Debug, Default, Serialize)]
pub(crate) struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    pub last_turn_at: Option<DateTime<Utc>>,
    pub estimated_cost_usd: Option<f64>,
    /// `total_tokens`, spread over the buckets its turns were spent in.
    #[serde(skip)]
    pub buckets: Buckets,
    /// The latest main-transcript turn's prompt: its input, cache read and cache write tokens.
    #[serde(skip)]
    pub prompt_tokens: Option<u64>,
    /// The context window the transcript records, which only Codex does.
    #[serde(skip)]
    pub context_window: Option<u64>,
}

/// Checked aggregation shared by provider counters and dashboard totals.
/// Iterator::sum for u64 does not return overflow errors (Rust 1.89 core/iter/traits/accum.rs).
pub(crate) fn sum(values: impl IntoIterator<Item = u64>) -> Result<u64> {
    values.into_iter().try_fold(0u64, |total, value| {
        total.checked_add(value).context("token count overflow")
    })
}

#[derive(Serialize, Deserialize)]
pub(super) struct TokenCounts {
    #[serde(alias = "input")]
    input_tokens: u64,
    #[serde(alias = "output")]
    output_tokens: u64,
    #[serde(alias = "cache_read_input_tokens", alias = "cacheRead")]
    cache_read_tokens: u64,
    #[serde(alias = "cache_creation_input_tokens", alias = "cacheWrite")]
    cache_write_tokens: u64,
}

impl TokenCounts {
    fn prompt(&self) -> Result<u64> {
        sum([
            self.input_tokens,
            self.cache_read_tokens,
            self.cache_write_tokens,
        ])
    }
}

impl Usage {
    fn accumulate(&mut self, at: DateTime<Utc>, counts: &TokenCounts) -> Result<()> {
        self.input_tokens = sum([self.input_tokens, counts.input_tokens])?;
        self.output_tokens = sum([self.output_tokens, counts.output_tokens])?;
        self.cache_read_tokens = sum([self.cache_read_tokens, counts.cache_read_tokens])?;
        self.cache_write_tokens = Some(sum(self
            .cache_write_tokens
            .into_iter()
            .chain([counts.cache_write_tokens]))?);
        self.buckets
            .add(at, sum([counts.prompt()?, counts.output_tokens])?)?;
        self.last_turn_at = Some(self.last_turn_at.map_or(at, |prior| prior.max(at)));
        Ok(())
    }

    pub(crate) fn total_tokens(&self) -> Result<u64> {
        sum([
            self.input_tokens,
            self.cache_read_tokens,
            self.output_tokens,
        ]
        .into_iter()
        .chain(self.cache_write_tokens))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum SessionState {
    Starting,
    Unknown,
    Working,
    Waiting,
    #[serde(rename = "needs_attention")]
    NeedsAttention,
}

impl SessionState {
    pub(crate) fn displayed(self) -> Self {
        match self {
            Self::Unknown => Self::Waiting,
            Self::Starting | Self::Working | Self::Waiting | Self::NeedsAttention => self,
        }
    }
}

impl SessionLink {
    /// Worker-local journals move with the worker. The recorded path can
    /// already belong to another generation when inspecting the archive.
    pub(crate) fn archived(self, archive: &Utf8Path) -> Self {
        match self {
            Self::Acp { .. } => Self::Acp {
                dir: archive.to_owned(),
            },
            Self::Pi { .. } => Self::Pi {
                session_dir: archive.join("pi"),
            },
            Self::Claude { .. } | Self::Codex => self,
        }
    }

    pub(crate) fn args(&self) -> Vec<String> {
        match self {
            Self::Claude { session_id } => vec!["--session-id".into(), session_id.clone()],
            Self::Codex | Self::Acp { .. } => Vec::new(),
            Self::Pi { session_dir } => vec!["--session-dir".into(), session_dir.to_string()],
        }
    }
}

fn with_transcript<T>(
    link: &SessionLink,
    workspace: &Utf8Path,
    needle: &Opening,
    created_at: DateTime<Utc>,
    read: impl FnOnce(TranscriptReader) -> Result<Option<T>>,
) -> Result<Option<T>> {
    let result = TranscriptReader::open(link, workspace, needle, created_at)
        .and_then(|reader| reader.map_or(Ok(None), read));
    diagnostics::observe_result(
        Operation::Transcript,
        DiagnosticContext::session(workspace, needle.dir().as_str()),
        &result,
    );
    result
}

fn acp_session(dir: &Utf8Path, workspace: &Utf8Path) -> Result<SessionRecord> {
    let turn = acp::turn(dir)?;
    // A corrupt counter must not invalidate the independent ACP turn used by wait.
    #[expect(
        clippy::disallowed_methods,
        reason = "read_acp_usage reports the failure before returning"
    )]
    let usage = read_acp_usage(dir, workspace).ok().flatten();
    Ok(SessionRecord { turn, usage })
}

// codex-acp 2.9.0 TokenCount.ts and claude-agent-acp 0.109.1 session-usage.ts
// report per-prompt increments, excluding cache reads and writes from input.
// ACP UsageUpdate.used is context occupancy, not a token increment.
pub(crate) fn record_acp_usage(dir: &Utf8Path, usage: schema::Usage) -> Result<()> {
    let counts = TokenCounts {
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        cache_read_tokens: usage.cached_read_tokens.into_iter().sum(),
        cache_write_tokens: usage.cached_write_tokens.into_iter().sum(),
    };
    util::append_line(
        &dir.join("usage.jsonl"),
        &serde_json::to_string(&(Utc::now(), counts, usage.thought_tokens))?,
    )
}

fn read_acp_usage(dir: &Utf8Path, workspace: &Utf8Path) -> Result<Option<Usage>> {
    let result = acp_usage(dir);
    let scope = DiagnosticContext::session(workspace, dir.as_str());
    diagnostics::observe_result(Operation::AcpUsage, scope.clone(), &result);
    result.map(|(usage, incomplete)| {
        diagnostics::observe(
            Operation::AcpUsageRecord,
            scope,
            incomplete.then_some(Cause::IncompleteJson),
        );
        usage
    })
}

fn acp_usage(dir: &Utf8Path) -> Result<(Option<Usage>, bool)> {
    let Some(body) = util::read_optional_string(&dir.join("usage.jsonl"))? else {
        return Ok((None, false));
    };
    parse_acp_usage(&body)
}

fn complete_acp_usage((usage, incomplete): (Option<Usage>, bool)) -> Result<Option<Buckets>> {
    anyhow::ensure!(!incomplete, "incomplete ACP usage journal");
    Ok(usage.map(|usage| usage.buckets))
}

fn parse_acp_usage(body: &str) -> Result<(Option<Usage>, bool)> {
    let mut incomplete = !body.is_empty() && !body.ends_with('\n');
    let mut usage = Usage::default();
    for (_, line) in wake::complete_lines(body.as_bytes()) {
        if line.is_empty() {
            continue;
        }
        // Both writers delimit the next record after a torn append. serde_json 1.0.154
        // Error::is_eof distinguishes an unfinished value from a malformed record.
        let (at, counts, reasoning) =
            match serde_json::from_str::<(DateTime<Utc>, TokenCounts, Option<u64>)>(&line) {
                Ok(row) => row,
                Err(err) if err.is_eof() => {
                    incomplete = true;
                    continue;
                }
                Err(err) => return Err(err.into()),
            };
        usage.accumulate(at, &counts)?;
        if let Some(value) = reasoning {
            usage.reasoning_tokens = Some(sum(usage.reasoning_tokens.into_iter().chain([value]))?);
        }
    }
    Ok((usage.last_turn_at.map(|_| usage), incomplete))
}

fn transcript_stream<'a>(path: &Utf8Path, file: &'a File) -> Result<Box<dyn BufRead + 'a>> {
    if path.as_str().ends_with(".jsonl.zst") {
        // The decoder consumes concatenated frames by default.
        // https://docs.rs/zstd/0.14.5/zstd/stream/read/struct.Decoder.html
        Ok(Box::new(BufReader::new(Decoder::new(file)?)))
    } else {
        Ok(Box::new(BufReader::new(file)))
    }
}

fn read_transcript(path: &Utf8Path) -> Result<String> {
    read_open_transcript(path, &util::open_regular_file(path)?)
}

fn read_open_transcript(path: &Utf8Path, file: &File) -> Result<String> {
    let mut stream = transcript_stream(path, file)?;
    let mut bytes = Vec::new();
    stream
        .read_to_end(&mut bytes)
        .with_context(|| format!("read {path}"))?;
    // The append in progress can end inside a multibyte character.
    bytes.truncate(
        bytes
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(0, |i| i.saturating_add(1)),
    );
    String::from_utf8(bytes).with_context(|| format!("read {path}"))
}

/// No usage and no turn evidence: the shared resolver reports the session as Unknown, so a
/// transcript Niles cannot parse reaches the lead instead of failing every reader.
#[expect(
    clippy::disallowed_methods,
    reason = "unparseable session data has no usage and no turn evidence"
)]
fn parse_lines<'a, T: Deserialize<'a>>(body: &'a str) -> Option<Vec<T>> {
    body.split_inclusive('\n')
        .filter(|line| line.ends_with('\n'))
        .map(serde_json::from_str)
        .collect::<Result<Vec<_>, _>>()
        .ok()
}

/// One small transcript per family, each read by that family's reader.
#[cfg(test)]
pub(crate) mod fixtures;

#[cfg(test)]
mod tests;
