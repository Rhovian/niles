use super::{Family, Opening, SessionLink, TextBlock, TextRole, codex, file_turns, next_record};
use crate::{harness::acp, util};
use anyhow::{Result, ensure};
use camino::{Utf8Path, Utf8PathBuf};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;
use std::io::BufRead;

impl SessionLink {
    pub(super) fn family(&self) -> Family {
        match self {
            Self::Pi { .. } => Family::Pi,
            Self::Acp { .. } => Family::Acp,
            Self::Codex => Family::Codex,
            Self::Claude { .. } => Family::Claude,
        }
    }

    pub(super) fn candidates(
        &self,
        home: &Utf8Path,
        opening: &Opening,
        created_at: DateTime<Utc>,
    ) -> Result<Vec<Utf8PathBuf>> {
        let mut paths = Vec::new();
        match self {
            Self::Claude { session_id } => {
                ensure!(
                    Utf8Path::new(session_id).file_name() == Some(session_id),
                    "invalid Claude session ID"
                );
                for project in util::read_dir_utf8_paths(&home.join(".claude/projects"))? {
                    let path = project.join(format!("{session_id}.jsonl"));
                    if project.symlink_metadata()?.is_dir() && path.try_exists()? {
                        paths.push(path);
                    }
                }
            }
            Self::Acp { dir } => {
                let path = dir.join("transcript.jsonl");
                if path.try_exists()? {
                    paths.push(path);
                }
            }
            Self::Codex if matches!(opening, Opening::Worker(None, _)) => return Ok(paths),
            Self::Codex => return codex::rollouts(home, created_at),
            Self::Pi { session_dir } => {
                paths = util::read_dir_utf8_paths(session_dir)?;
                paths.retain(|path| path.extension() == Some("jsonl"));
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
    mut stream: impl BufRead,
    link: &SessionLink,
    workspace: &Utf8Path,
    opening: &Opening,
) -> Result<Option<Evidence>> {
    let family = link.family();
    let mut evidence = Evidence::Opening;
    let mut fallback = (matches!(family, Family::Pi)
        && !matches!(opening, Opening::Worker(Some(_), _)))
    .then_some(Evidence::Directory);
    let mut cwd_matches = !matches!(family, Family::Codex);
    let mut bytes = Vec::new();
    while next_record(&mut stream, &mut bytes)? {
        let Ok(mut line) = serde_json::from_slice::<Value>(&bytes) else {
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
                ensure!(id == session_id, super::TranscriptIssue::Changed);
                return Ok(Some(evidence));
            }
            if matches!(
                line.get("type").and_then(Value::as_str),
                Some("user" | "assistant")
            ) {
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
        if matches!(family, Family::Codex)
            && line.get("type").and_then(Value::as_str) == Some("session_meta")
        {
            // A fork can inherit the original brief. SessionMeta identifies
            // the new thread even when the copied user records are identical.
            // https://github.com/openai/codex/blob/rust-v0.172.0/codex-rs/protocol/src/protocol.rs
            if line
                .pointer("/payload/forked_from_id")
                .is_some_and(|id| !id.is_null())
                || line.pointer("/payload/cwd").and_then(Value::as_str) != Some(workspace.as_str())
            {
                return Ok(None);
            }
            if let Some(id) = line.pointer("/payload/id") {
                evidence = Evidence::Thread(uuid::Uuid::deserialize(id)?);
            }
            cwd_matches = true;
        }
        // Discovery needs the operator and content, not the display timestamp.
        if let Some(fields) = line.as_object_mut() {
            fields.remove("timestamp");
        }
        for turn in file_turns(family, line, None)? {
            if !turn.context_before_brief(family) {
                if let (TextRole::User, TextBlock::Text { text }) = (turn.role, turn.content) {
                    if let (Family::Pi, Opening::Worker(None, dir)) = (family, opening)
                        && let Some(saved) = util::read_optional_string(&dir.join("brief.md"))?
                    {
                        return Ok(
                            (text.trim_end_matches('\n') == saved.trim_end_matches('\n'))
                                .then_some(evidence),
                        );
                    }
                    if text.starts_with("# Niles ") {
                        return Ok((cwd_matches && opening.matches(&text)).then_some(evidence));
                    }
                }
                return Ok(fallback);
            }
        }
    }
    Ok(if matches!(family, Family::Claude) {
        Some(evidence)
    } else {
        fallback
    })
}
