use super::{SessionLink, codex};
use crate::util;
use anyhow::{Context, Result};
use camino::{Utf8Path, Utf8PathBuf};
use chrono::{DateTime, Utc};
use project::file_turns;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs::File;
use std::io::{BufRead, BufReader, Seek, SeekFrom};

mod commands;
mod handoff;
pub(crate) use handoff::History;
mod project;

#[derive(Clone, Copy)]
pub(crate) enum Opening<'a> {
    Brief(&'a str),
    Generation(uuid::Uuid),
    Path(&'a Utf8Path),
}

impl<'a> Opening<'a> {
    pub(crate) fn for_session(generation: Option<uuid::Uuid>, path: &'a Utf8Path) -> Self {
        generation.map_or(Self::Path(path), Self::Generation)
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
    pub needle: Utf8PathBuf,
    pub generation: Option<uuid::Uuid>,
    pub created_at: DateTime<Utc>,
}

#[cfg(feature = "remote")]
impl TranscriptSource {
    pub fn open(&self) -> Result<Option<TranscriptReader>> {
        match &self.link {
            Some(link) => TranscriptReader::open(
                link,
                &self.workspace,
                Opening::for_session(self.generation, &self.needle),
                self.created_at,
            ),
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

/// Independent of usage/activity reads. Owns an append cursor, not a polling timer.
pub(crate) struct TranscriptReader {
    path: Utf8PathBuf,
    file: TranscriptFile,
    family: Family,
}

enum TranscriptFile {
    Live(BufReader<File>),
    Cold(Option<(File, Utf8PathBuf)>),
}

impl TranscriptReader {
    pub(crate) fn open(
        link: &SessionLink,
        workspace: &Utf8Path,
        needle: Opening<'_>,
        created_at: DateTime<Utc>,
    ) -> Result<Option<Self>> {
        Self::open_in(&util::home_dir()?, link, workspace, needle, created_at)
    }

    fn open_in(
        home: &Utf8Path,
        link: &SessionLink,
        workspace: &Utf8Path,
        needle: Opening<'_>,
        created_at: DateTime<Utc>,
    ) -> Result<Option<Self>> {
        let (path, family) = match link {
            SessionLink::Claude { session_id } => (
                super::claude::transcript_path(home, session_id)?.map(|(_, path)| path),
                Family::Claude,
            ),
            SessionLink::Acp { dir } => (Some(dir.join("transcript.jsonl")), Family::Acp),
            SessionLink::Codex => {
                return codex::find_rollout(home, created_at, |path| {
                    Self::open_codex(path, workspace, needle)
                });
            }
            SessionLink::Pi { session_dir } => {
                (super::pi::transcript_path(session_dir)?, Family::Pi)
            }
        };
        path.map(|path| {
            Ok(Self {
                file: TranscriptFile::Live(BufReader::new(util::open_regular_file(&path)?)),
                path,
                family,
            })
        })
        .transpose()
    }

    fn open_codex(
        path: &Utf8Path,
        workspace: &Utf8Path,
        needle: Opening<'_>,
    ) -> Result<Option<Self>> {
        let (path, mut file) = codex::open_rollout(path)?;
        let stream = super::transcript_stream(path, &file)?;
        if !codex::codex_matches(stream, workspace, needle, None)
            .with_context(|| format!("read {path}"))?
        {
            return Ok(None);
        }
        let file = if path.as_str().ends_with(".jsonl.zst") {
            TranscriptFile::Cold(Some((file, workspace.to_owned())))
        } else {
            file.rewind()?;
            TranscriptFile::Live(BufReader::new(file))
        };
        Ok(Some(Self {
            path: path.to_owned(),
            file,
            family: Family::Codex,
        }))
    }

    #[cfg(any(test, feature = "remote"))]
    pub(crate) fn read(&mut self) -> Result<Vec<TextTurn>> {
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
            TranscriptFile::Cold(Some((file, _))) => {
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
