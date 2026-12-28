use super::{Family, Opening, SessionLink, TextBlock, TextRole, codex, file_turns, next_record};
use crate::{harness::acp, util};
use anyhow::{Result, ensure};
use camino::{Utf8Path, Utf8PathBuf};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;
use std::io::BufRead;

pub(crate) trait Catalog {
    fn paths(&mut self, dir: &Utf8Path) -> Result<Vec<Utf8PathBuf>>;
    fn is_directory(&self, path: &Utf8Path) -> Result<bool>;
    fn present(&self, path: &Utf8Path) -> Result<bool>;

    fn jsonl(&mut self, dir: &Utf8Path) -> Result<Vec<Utf8PathBuf>> {
        let mut paths = self.paths(dir)?;
        paths.retain(|path| path.extension() == Some("jsonl"));
        Ok(paths)
    }

    fn subagents(&mut self, path: &Utf8Path) -> Result<Vec<Utf8PathBuf>> {
        self.jsonl(&path.with_extension("").join("subagents"))
    }
}

pub(in crate::telemetry) struct Local;
impl Catalog for Local {
    fn paths(&mut self, dir: &Utf8Path) -> Result<Vec<Utf8PathBuf>> {
        util::read_dir_utf8_paths(dir)
    }
    fn is_directory(&self, path: &Utf8Path) -> Result<bool> {
        Ok(path.symlink_metadata()?.is_dir())
    }
    fn present(&self, path: &Utf8Path) -> Result<bool> {
        Ok(path.try_exists()?)
    }
}

impl SessionLink {
    pub(super) fn family(&self) -> Family {
        match self {
            Self::Pi { .. } => Family::Pi,
            Self::Acp { .. } => Family::Acp,
            Self::Codex => Family::Codex,
            Self::Claude { .. } => Family::Claude,
        }
    }

    pub(crate) fn candidates(
        &self,
        home: &Utf8Path,
        opening: &Opening,
        created_at: DateTime<Utc>,
        catalog: &mut impl Catalog,
    ) -> Result<Vec<Utf8PathBuf>> {
        let mut paths = Vec::new();
        match self {
            Self::Claude { session_id } => {
                ensure!(
                    Utf8Path::new(session_id).file_name() == Some(session_id),
                    "invalid Claude session ID"
                );
                for project in catalog.paths(&home.join(".claude/projects"))? {
                    let path = project.join(format!("{session_id}.jsonl"));
                    if catalog.is_directory(&project)? && catalog.present(&path)? {
                        paths.push(path);
                    }
                }
            }
            Self::Acp { dir } => {
                let path = dir.join("transcript.jsonl");
                if catalog.present(&path)? {
                    paths.push(path);
                }
            }
            Self::Codex if matches!(opening, Opening::Worker(None, _)) => return Ok(paths),
            Self::Codex => return codex::rollouts(home, created_at, catalog),
            Self::Pi { session_dir } => {
                return catalog.jsonl(session_dir);
            }
        }
        Ok(paths)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::telemetry) enum Evidence {
    Directory,
    Opening,
    Thread(uuid::Uuid),
}

// Only the first operator turn can establish a launch. Project instructions can
// precede it, and later turns can quote a different worker's entire brief.
pub(in crate::telemetry) fn matches_opening(
    stream: impl BufRead,
    link: &SessionLink,
    workspace: &Utf8Path,
    opening: &Opening,
) -> Result<Option<Evidence>> {
    identify(stream, link, workspace, opening, Lookup::Live)
}

pub(crate) enum Lookup<'a> {
    Live,
    Captured { brief: Option<&'a str> },
}

impl Lookup<'_> {
    fn parse(&self, bytes: &[u8]) -> Result<Option<Value>> {
        match serde_json::from_slice(bytes) {
            Ok(value) => Ok(Some(value)),
            Err(_error) if matches!(self, Self::Live) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
}

pub(super) fn identify(
    mut stream: impl BufRead,
    link: &SessionLink,
    workspace: &Utf8Path,
    opening: &Opening,
    lookup: Lookup<'_>,
) -> Result<Option<Evidence>> {
    let family = link.family();
    if matches!(family, Family::Codex) {
        return Ok(codex_opening(stream, lookup)?
            .filter(|header| header.matches(workspace, opening))
            .map(|header| header.thread.map_or(Evidence::Opening, Evidence::Thread)));
    }
    let evidence = Evidence::Opening;
    let mut fallback = (matches!(family, Family::Pi)
        && !matches!(opening, Opening::Worker(Some(_), _)))
    .then_some(Evidence::Directory);
    let mut bytes = Vec::new();
    while next_record(&mut stream, &mut bytes)? {
        let Some(mut line) = lookup.parse(&bytes)? else {
            return Ok(None);
        };
        // Pi 1.7.0 dist/core/session-manager.js newSession and
        // createBranchedSession persist the same directory but distinct headers.
        if matches!(family, Family::Pi)
            && line.get("type").and_then(Value::as_str) == Some("session")
        {
            if line
                .get("parentSession")
                .is_some_and(|parent| !parent.is_null())
            {
                return Ok(None);
            }
            fallback = None;
        }
        if let SessionLink::Claude { session_id } = link {
            // The CLI receives this ID at launch. Compaction may remove the brief.
            if let Some(id) = line.get("sessionId") {
                if matches!(lookup, Lookup::Captured { .. }) && id != session_id {
                    return Ok(None);
                }
                ensure!(id == session_id, super::TranscriptIssue::Changed);
            }
            // Publication covers the whole file. Check later IDs too before
            // releasing bytes from a main or subagent transcript.
            if matches!(lookup, Lookup::Captured { .. }) {
                continue;
            }
            if line.get("sessionId").is_some()
                || matches!(
                    line.get("type").and_then(Value::as_str),
                    Some("user" | "assistant")
                )
            {
                return Ok(Some(evidence));
            }
            continue;
        }
        if let SessionLink::Acp { dir } = link
            && line.get("role").and_then(Value::as_str) == Some("user")
            && let Some(binding) = line.get("binding")
        {
            return Ok(acp::matches_binding(dir, binding, opening)?.then_some(evidence));
        }
        // Discovery needs the operator and content, not the display timestamp.
        if let Some(fields) = line.as_object_mut() {
            fields.remove("timestamp");
        }
        for turn in file_turns(family, line)? {
            if turn.role != TextRole::Injected {
                if let (TextRole::User, TextBlock::Text { text }) = (turn.role, turn.content) {
                    if let (Family::Pi, Opening::Worker(None, dir)) = (family, opening)
                        && let Some(saved) = (match lookup {
                            Lookup::Live => util::read_optional_string(&dir.join("brief.md"))?,
                            Lookup::Captured { brief } => brief.map(str::to_owned),
                        })
                    {
                        return Ok(
                            (text.trim_end_matches('\n') == saved.trim_end_matches('\n'))
                                .then_some(evidence),
                        );
                    }
                    if text.starts_with("# Niles ") {
                        return Ok(opening.matches(&text).then_some(evidence));
                    }
                }
                return Ok(fallback);
            }
        }
    }
    ensure!(
        bytes.is_empty() || matches!(lookup, Lookup::Live),
        super::TranscriptIssue::Incomplete
    );
    Ok(if matches!(family, Family::Claude) {
        Some(evidence)
    } else {
        fallback
    })
}

pub(crate) struct CodexOpening {
    cwd: String,
    text: String,
    pub(crate) thread: Option<uuid::Uuid>,
}

impl CodexOpening {
    pub(crate) fn matches(&self, workspace: &Utf8Path, opening: &Opening) -> bool {
        self.cwd == workspace.as_str() && opening.matches(&self.text)
    }
}

pub(crate) fn codex_opening(
    mut stream: impl BufRead,
    lookup: Lookup<'_>,
) -> Result<Option<CodexOpening>> {
    let mut cwd = None;
    let mut thread = None;
    let mut bytes = Vec::new();
    while next_record(&mut stream, &mut bytes)? {
        let Some(mut line) = lookup.parse(&bytes)? else {
            return Ok(None);
        };
        if line.get("type").and_then(Value::as_str) == Some("session_meta") {
            // A fork can inherit the original brief. SessionMeta identifies
            // the new thread even when the copied user records are identical.
            // https://github.com/openai/codex/blob/rust-v0.172.0/codex-rs/protocol/src/protocol.rs
            if line
                .pointer("/payload/forked_from_id")
                .is_some_and(|id| !id.is_null())
            {
                return Ok(None);
            }
            if let Some(id) = line.pointer("/payload/id") {
                thread = Some(uuid::Uuid::deserialize(id)?);
            }
            let Some(dir) = line.pointer("/payload/cwd").and_then(Value::as_str) else {
                return Ok(None);
            };
            if cwd
                .replace(dir.to_owned())
                .is_some_and(|previous| previous != dir)
            {
                return Ok(None);
            }
        }

        if let Some(fields) = line.as_object_mut() {
            fields.remove("timestamp");
        }
        if let Some(turn) = file_turns(Family::Codex, line)?
            .into_iter()
            .find(|turn| turn.role != TextRole::Injected)
        {
            return Ok(match (cwd, turn.role, turn.content) {
                (Some(cwd), TextRole::User, TextBlock::Text { text })
                    if text.starts_with("# Niles ") =>
                {
                    Some(CodexOpening { cwd, text, thread })
                }
                _ => None,
            });
        }
    }
    ensure!(
        bytes.is_empty() || matches!(lookup, Lookup::Live),
        super::TranscriptIssue::Incomplete
    );
    Ok(None)
}
