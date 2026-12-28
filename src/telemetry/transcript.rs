use super::{SessionLink, codex};
use crate::diagnostics::{self, Context as DiagnosticContext, Operation};
use crate::{store, util, worker::meta};
use anyhow::{Context, Result, ensure};
use camino::{Utf8Path, Utf8PathBuf};
use chrono::{DateTime, Utc};
use project::file_turns;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs::{File, Metadata};
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::{error, fmt};

pub(crate) mod baseline;
mod commands;
mod handoff;
pub(crate) use handoff::History;
mod project;

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Opening {
    Lead(Utf8PathBuf),
    Worker(Option<uuid::Uuid>, Utf8PathBuf),
}

impl Opening {
    pub(super) fn dir(&self) -> &Utf8Path {
        match self {
            Self::Lead(dir) | Self::Worker(_, dir) => dir,
        }
    }

    pub(crate) fn matches(&self, text: &str) -> bool {
        match self {
            Self::Lead(dir) => {
                text.starts_with(&format!("# Niles start session\nsession_dir: {dir}\n"))
            }
            Self::Worker(Some(id), _) => {
                text.starts_with("# Niles ") && matches_generation(text, *id)
            }
            Self::Worker(None, _) => false,
        }
    }
}

pub(crate) fn matches_generation(brief: &str, id: uuid::Uuid) -> bool {
    // Only the launch header identifies the worker. Handoffs and tasks can quote other briefs.
    let expected = format!("generation: {id}");
    brief
        .lines()
        .take_while(|line| !line.starts_with("## "))
        .find(|line| line.starts_with("generation: "))
        == Some(expected.as_str())
}

#[cfg(feature = "remote")]
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct TranscriptSource {
    pub link: Option<SessionLink>,
    pub workspace: Utf8PathBuf,
    pub opening: Opening,
    pub created_at: DateTime<Utc>,
}

#[cfg(feature = "remote")]
impl TranscriptSource {
    pub fn open(&self) -> Result<Option<TranscriptReader>> {
        match &self.link {
            Some(link) => {
                TranscriptReader::open(link, &self.workspace, &self.opening, self.created_at)
            }
            None => Ok(None),
        }
    }
}

/// One visible text/tool block, in persisted order. Identical blocks remain distinct.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct TextTurn {
    pub(crate) role: TextRole,
    pub(crate) timestamp: Option<DateTime<Utc>>,
    pub(crate) content: TextBlock,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum TextRole {
    User,
    Injected,
    Assistant,
}

impl TextRole {
    fn parse(role: &str) -> Option<Self> {
        match role {
            "user" => Some(Self::User),
            "assistant" => Some(Self::Assistant),
            _ => None,
        }
    }
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum TextBlock {
    Text { text: String },
    ToolUse { name: String, input: Value },
    CommandOutcome { title: String, failed: bool },
}

#[derive(Clone, Copy)]
pub(super) enum Family {
    Claude,
    Codex,
    Pi,
    Acp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TranscriptIssue {
    Ambiguous,
    Changed,
}

impl fmt::Display for TranscriptIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Ambiguous => "ambiguous provider transcript",
            Self::Changed => "source transcript changed",
        })
    }
}

impl error::Error for TranscriptIssue {}

/// The selected provider file stays open from identification through consumption.
pub(crate) struct TranscriptReader {
    path: Utf8PathBuf,
    file: TranscriptFile,
    selected: Metadata,
    sample: [u8; 32],
    family: Family,
    evidence: Evidence,
}

enum TranscriptFile {
    Live(BufReader<File>),
    Cold(Option<(File, Utf8PathBuf, Opening)>),
}

// Check the opening and old append boundary without hashing an entire rollout
// per poll. FileExt::read_exact_at leaves the provider stream offset intact.
fn fingerprint(file: &File, len: u64) -> Result<[u8; 32]> {
    let mut hash = Sha256::new();
    let mut bytes = [0; 4096];
    let window = u64::try_from(bytes.len())?;
    for start in [0, len.saturating_sub(window).max(window)] {
        let n = usize::try_from(len.saturating_sub(start).min(window))?;
        let (sample, _) = bytes.split_at_mut(n);
        file.read_exact_at(sample, start)?;
        hash.update(sample);
    }
    Ok(hash.finalize().into())
}

impl TranscriptReader {
    pub(crate) fn open(
        link: &SessionLink,
        workspace: &Utf8Path,
        needle: &Opening,
        created_at: DateTime<Utc>,
    ) -> Result<Option<Self>> {
        Self::open_in(&util::home_dir()?, link, workspace, needle, created_at)
    }

    fn open_in(
        home: &Utf8Path,
        link: &SessionLink,
        workspace: &Utf8Path,
        needle: &Opening,
        created_at: DateTime<Utc>,
    ) -> Result<Option<Self>> {
        let pin = if let SessionLink::Codex = link {
            codex::Pin::location(needle, needle.dir())
        } else {
            None
        };
        if let Some(location) = &pin
            && let Some(saved) = store::read_optional_json::<codex::Pin>(location)?
        {
            let path = saved.path(home)?;
            let reader = Self::candidate(&path, link, workspace, needle)?
                .filter(|reader| reader.evidence == Evidence::Thread(saved.id))
                .context(TranscriptIssue::Changed)?;
            return Ok(Some(reader));
        }
        let mut selected = None;
        let mut fallback = None;
        let mut ambiguous = false;
        let mut unreadable = None;
        for path in link.candidates(home, needle, created_at)? {
            let reader = match Self::candidate(&path, link, workspace, needle) {
                Ok(Some(reader)) => reader,
                Ok(None) => continue,
                // A damaged unrelated rollout must not hide a conclusive match.
                Err(err) if pin.is_some() => {
                    diagnostics::warn(
                        Operation::Transcript,
                        DiagnosticContext::session_only(path.as_str()),
                        diagnostics::Cause::from_error(&err),
                    );
                    unreadable = Some(err);
                    continue;
                }
                Err(err) => return Err(err),
            };
            if reader.evidence == Evidence::Directory {
                ambiguous |= fallback.replace(reader).is_some();
            } else {
                ensure!(selected.is_none(), TranscriptIssue::Ambiguous);
                selected = Some(reader);
            }
        }
        if selected.is_none()
            && let Some(error) = unreadable
        {
            return Err(error);
        }
        ensure!(selected.is_some() || !ambiguous, TranscriptIssue::Ambiguous);
        if let (Some(location), Some(reader)) = (pin, &selected)
            && let Evidence::Thread(id) = reader.evidence
        {
            reader.check_source()?;
            let _lock = if let Opening::Worker(Some(launch), dir) = needle {
                let Some(lock) = meta::try_lock_transcript(dir, *launch)? else {
                    return Ok(selected);
                };
                Some(lock)
            } else {
                None
            };
            codex::Pin::save(home, &location, &reader.path, id)?;
        }
        Ok(selected.or(fallback))
    }

    fn candidate(
        path: &Utf8Path,
        link: &SessionLink,
        workspace: &Utf8Path,
        needle: &Opening,
    ) -> Result<Option<Self>> {
        let (path, mut file) = if matches!(link, SessionLink::Codex) {
            codex::open_rollout(path)?
        } else {
            (path, util::open_regular_file(path)?)
        };
        let selected = file.metadata()?;
        let stream = super::transcript_stream(path, &file)?;
        let Some(evidence) = discovery::matches_opening(stream, link, workspace, needle)
            .with_context(|| format!("read {path}"))?
        else {
            return Ok(None);
        };
        file.rewind()?;
        let sample =
            fingerprint(&file, selected.len()).with_context(|| format!("sample {path}"))?;
        let file = if path.as_str().ends_with(".jsonl.zst") {
            TranscriptFile::Cold(Some((file, workspace.to_owned(), needle.clone())))
        } else {
            TranscriptFile::Live(BufReader::new(file))
        };
        Ok(Some(Self {
            path: path.to_owned(),
            file,
            selected,
            sample,
            family: link.family(),
            evidence,
        }))
    }

    fn descriptor(&self) -> Result<&File> {
        match &self.file {
            TranscriptFile::Live(reader) => Ok(reader.get_ref()),
            TranscriptFile::Cold(source) => Ok(&source.as_ref().context("exhausted transcript")?.0),
        }
    }

    fn check_source(&self) -> Result<()> {
        let named = self
            .path
            .symlink_metadata()
            .with_context(|| format!("inspect {}", self.path))?;
        ensure!(
            named.dev() == self.selected.dev() && named.ino() == self.selected.ino(),
            TranscriptIssue::Changed
        );
        let len = self.selected.len();
        if named.len() != len || named.modified()? != self.selected.modified()? {
            ensure!(
                named.len() >= len && fingerprint(self.descriptor()?, len)? == self.sample,
                TranscriptIssue::Changed
            );
        }
        Ok(())
    }

    /// Read the original provider bytes, including compression. Publish the
    /// result only after the post-read check succeeds.
    pub(crate) fn capture<T>(self, read: impl FnOnce(&Utf8Path, &File) -> Result<T>) -> Result<T> {
        self.check_source()?;
        let mut file = self.descriptor()?;
        file.rewind()?;
        let result = read(&self.path, file)?;
        self.check_source()?;
        Ok(result)
    }

    pub(super) fn historical_usage(self, workspace: &Utf8Path) -> Result<Option<super::Buckets>> {
        // Directory-only Pi records can indicate activity but cannot verify totals.
        ensure!(
            self.evidence != Evidence::Directory,
            TranscriptIssue::Ambiguous
        );
        if matches!(self.family, Family::Acp) {
            return self.capture(|path, _| {
                let dir = path.parent().context("missing ACP directory")?;
                super::complete_acp_usage(super::acp_usage(dir)?)
            });
        }
        Ok(self
            .session(workspace)?
            .and_then(|record| record.usage)
            .map(|usage| usage.buckets))
    }

    pub(super) fn session(self, workspace: &Utf8Path) -> Result<Option<super::SessionRecord>> {
        let family = self.family;
        self.capture(|path, file| {
            let body = || super::read_open_transcript(path, file);
            match family {
                Family::Claude => super::claude::read_claude(path, &body()?),
                Family::Pi => Ok(super::pi::pi_session(&body()?)),
                Family::Codex => Ok(codex::codex_session(&body()?)),
                Family::Acp => {
                    super::acp_session(path.parent().context("missing ACP directory")?, workspace)
                        .map(Some)
                }
            }
        })
    }

    #[cfg(any(test, feature = "remote"))]
    pub(crate) fn read(&mut self) -> Result<Vec<TextTurn>> {
        if matches!(self.file, TranscriptFile::Cold(None)) {
            return Ok(Vec::new());
        }
        // Follow the selected descriptor even after close or compression
        // moves its name. Never reopen a reusable worker path here.
        if let TranscriptFile::Live(reader) = &self.file {
            let metadata = reader.get_ref().metadata()?;
            ensure!(
                metadata.len() >= self.selected.len(),
                "source transcript truncated"
            );
            self.selected = metadata;
        }
        let mut turns = Vec::new();
        let family = self.family;
        self.visit(|line| {
            turns.extend(file_turns(family, line, None)?);
            Ok(())
        })?;
        if let TranscriptFile::Cold(source) = &mut self.file {
            *source = None;
        }
        Ok(turns)
    }

    fn visit(&mut self, mut visit: impl FnMut(Value) -> Result<()>) -> Result<()> {
        match &mut self.file {
            TranscriptFile::Live(file) => read_jsonl(file, visit),
            TranscriptFile::Cold(None) => Ok(()),
            TranscriptFile::Cold(Some((file, ..))) => {
                file.rewind()?;
                let mut stream = super::transcript_stream(&self.path, file)?;
                let mut line = Vec::new();
                while next_record(&mut stream, &mut line)? {
                    visit(serde_json::from_slice(&line)?)?;
                }
                Ok(())
            }
        }
    }
}

impl TextTurn {
    fn context_before_brief(&self, family: Family) -> bool {
        self.role == TextRole::Injected
            || (matches!(family, Family::Codex)
                && self.role == TextRole::User
                && matches!(&self.content, TextBlock::Text { text } if text.starts_with("# AGENTS.md instructions")))
    }
}

mod discovery;
use discovery::Evidence;
#[cfg(test)]
pub(super) use discovery::matches_opening;

// std BufRead::read_until includes delimiters but doesn't distinguish committed JSONL
// records from a partial append: https://doc.rust-lang.org/1.89.0/std/io/trait.BufRead.html#method.read_until
pub(super) fn next_record(file: &mut impl BufRead, line: &mut Vec<u8>) -> Result<bool> {
    line.clear();
    file.read_until(b'\n', line)?;
    Ok(line.ends_with(b"\n"))
}

fn read_jsonl(
    file: &mut (impl BufRead + Seek),
    mut visit: impl FnMut(Value) -> Result<()>,
) -> Result<()> {
    let start = file.stream_position()?;
    let result = (|| {
        let mut line = Vec::new();
        loop {
            let position = file.stream_position()?;
            if !next_record(file, &mut line)? {
                file.seek(SeekFrom::Start(position))?;
                break;
            }
            visit(serde_json::from_slice(&line)?)?;
        }
        Ok(())
    })();
    if result.is_err() {
        file.seek(SeekFrom::Start(start))?;
    }
    result
}

#[cfg(test)]
#[path = "transcript_tests.rs"]
mod tests;
