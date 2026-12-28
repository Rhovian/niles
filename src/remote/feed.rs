use super::chat::{Chat, Lookup};
use crate::harness::acp::{self, Permission};
use crate::telemetry::transcript::{
    Opening, TextBlock, TextRole, TextTurn, TranscriptReader, TranscriptSource,
};
use crate::util;
use anyhow::Result;
use axum::response::sse::Event;
use serde::Serialize;
use std::collections::VecDeque;

const RECENT_TURNS: usize = 200;

#[derive(Debug, Serialize)]
pub(super) struct Turn {
    id: String,
    role: &'static str,
    text: String,
}

#[derive(Serialize)]
pub(super) struct Snapshot {
    turns: VecDeque<Turn>,
    truncated: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    read_only: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    permissions: Vec<Permission>,
}

impl Snapshot {
    pub(super) fn bound_text(&mut self, mut bytes: usize) {
        let mut kept = 0usize;
        for turn in self.turns.iter_mut().rev() {
            if let Some(remaining) = bytes.checked_sub(turn.text.len()) {
                bytes = remaining;
                kept = kept.saturating_add(1);
            } else {
                self.truncated = true;
                if kept == 0 {
                    // Include the start of the newest turn even when it alone exceeds the budget.
                    util::truncate_utf8(&mut turn.text, bytes);
                    kept = 1;
                }
                break;
            }
        }
        self.turns.drain(..self.turns.len().saturating_sub(kept));
    }
}

pub(super) struct Feed {
    chat: Chat,
    follower: Follower,
    next: u64,
    status_sent: bool,
    permission_instances: Option<Vec<String>>,
}

impl Feed {
    // axum's event stream has no transcript retention or reconnect snapshot policy.
    // https://docs.rs/axum/0.8.9/axum/response/struct.Sse.html
    pub(super) fn open(chat: Chat) -> Result<(Self, Snapshot)> {
        let read_only = chat.read_only();
        let mut feed = Self {
            chat,
            follower: Follower::default(),
            next: 0,
            status_sent: false,
            permission_instances: None,
        };
        let mut snapshot = Snapshot {
            turns: VecDeque::new(),
            truncated: false,
            read_only,
            permissions: Vec::new(),
        };
        for turn in feed.read()? {
            snapshot.turns.push_back(turn);
            if snapshot.turns.len() > RECENT_TURNS {
                snapshot.turns.pop_front();
                snapshot.truncated = true;
            }
        }
        Ok((feed, snapshot))
    }

    pub(super) fn web(chat: Chat, grants: &super::Grants) -> Result<(Self, Snapshot)> {
        let operate = !chat.read_only() && grants.allows(&chat.destination.project, super::Operate);
        let (mut feed, mut snapshot) = Self::open(chat)?;
        snapshot.read_only = !operate;
        if operate {
            feed.permission_instances = Some(Vec::new());
            if let Some(pending) = feed.changed_permissions()? {
                snapshot.permissions = pending;
            }
        }
        Ok((feed, snapshot))
    }

    fn changed_permissions(&mut self) -> Result<Option<Vec<Permission>>> {
        let Some(previous) = &mut self.permission_instances else {
            return Ok(None);
        };
        let pending = match self.chat.permission_dir() {
            Some(dir) => {
                let generation = match self.chat.transcript.opening {
                    Opening::Worker(id, _) => id,
                    Opening::Lead(_) => None,
                };
                acp::permissions(dir, generation)?
            }
            None => Vec::new(),
        };
        if previous.iter().eq(pending.iter().map(|p| &p.instance)) {
            return Ok(None);
        }
        *previous = pending.iter().map(|p| p.instance.clone()).collect();
        Ok(Some(pending))
    }

    fn read(&mut self) -> Result<Vec<Turn>> {
        let turns = self.follower.read(&self.chat.transcript)?;
        turns
            .into_iter()
            .filter_map(|turn| {
                let role = match turn.role {
                    TextRole::User | TextRole::Injected => "user",
                    TextRole::Assistant => "agent",
                };
                let text = mobile_text(turn)?;
                let id = format!("{}:{}", self.chat.destination.id, self.next);
                self.next = match self.next.checked_add(1) {
                    Some(next) => next,
                    None => return Some(Err(anyhow::anyhow!("transcript turn id overflow"))),
                };
                Some(Ok(Turn { id, role, text }))
            })
            .collect()
    }

    pub(super) fn poll(&mut self, lookup: &Lookup) -> Result<Option<Vec<Event>>> {
        let Some(chat) = lookup()? else {
            return Ok(None);
        };
        if chat.transcript != self.chat.transcript {
            return Ok(None);
        }
        let mut events = Vec::new();
        if let Some(status) = &chat.status
            && (!self.status_sent || chat.status != self.chat.status)
        {
            events.push(Event::default().event("status").json_data(status)?);
            self.status_sent = true;
        }
        self.chat = chat;
        if let Some(pending) = self.changed_permissions()? {
            events.push(Event::default().event("permissions").json_data(pending)?);
        }
        for turn in self.read()? {
            events.push(Event::default().event("turn").json_data(turn)?);
        }
        Ok(Some(events))
    }
}

#[derive(Default)]
pub(super) struct Follower(Option<(TranscriptSource, TranscriptReader)>);
impl Follower {
    fn read(&mut self, source: &TranscriptSource) -> Result<Vec<TextTurn>> {
        // File handles keep their original source; worker IDs can be reused between polls.
        // https://doc.rust-lang.org/1.89.0/std/fs/struct.File.html
        if self.0.as_ref().is_none_or(|(current, _)| current != source) {
            self.0 = source.open()?.map(|reader| (source.clone(), reader));
        }
        match &mut self.0 {
            Some((_, reader)) => reader.read(),
            None => Ok(Vec::new()),
        }
    }
    pub(super) fn read_new(&mut self, source: &TranscriptSource) -> Result<Vec<TextTurn>> {
        let baseline = self.0.as_ref().is_none_or(|(current, _)| current != source);
        let turns = self.read(source)?;
        // A rollout discovered late is a baseline, not a batch of new messages.
        Ok(if baseline { Vec::new() } else { turns })
    }
}

pub(super) fn mobile_text(turn: TextTurn) -> Option<String> {
    let mut text = match turn.content {
        TextBlock::Text { text } => text,
        TextBlock::ToolUse { .. } | TextBlock::CommandOutcome { .. } => return None,
    };
    // A worker's opening user message can quote otherwise hidden command and code blocks.
    if matches!(turn.role, TextRole::User | TextRole::Injected)
        && text.starts_with("# Niles ")
        && let Some((prefix, history)) = text.split_once("\n## Handoff from ")
        && !prefix
            .split_once("\nreport_file: ")
            .map_or(prefix, |(_, rest)| rest)
            .contains("\n\n## Task\n")
    {
        let (_, task) = history.split_once("\n## Task\n\n")?;
        return Some(format!("{prefix}\n## Task\n\n{task}"));
    }
    if matches!(turn.role, TextRole::Assistant) {
        // pulldown-cmark supplies complete code-block source ranges; remove them without
        // reserializing prose or implementing Markdown fence/indentation parsing ourselves.
        // https://docs.rs/pulldown-cmark/0.13.5/pulldown_cmark/struct.OffsetIter.html
        let blocks = pulldown_cmark::Parser::new_ext(&text, pulldown_cmark::Options::ENABLE_TABLES)
            .into_offset_iter()
            .filter_map(|(event, range)| {
                matches!(
                    event,
                    pulldown_cmark::Event::Start(pulldown_cmark::Tag::CodeBlock(_))
                )
                .then_some(range)
            })
            .collect::<Vec<_>>();
        for block in blocks.into_iter().rev() {
            text.replace_range(block, "");
        }
    }
    (!text.trim().is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_budget_retains_the_newest_complete_turns() {
        let mut snapshot = Snapshot {
            turns: (0..26)
                .map(|index| Turn {
                    id: index.to_string(),
                    role: "agent",
                    text: "x".repeat(1024),
                })
                .collect(),
            truncated: false,
            read_only: false,
            permissions: Vec::new(),
        };

        snapshot.bound_text(24 * 1024);

        assert!(snapshot.truncated);
        assert_eq!(
            snapshot
                .turns
                .into_iter()
                .map(|turn| turn.id)
                .collect::<Vec<_>>(),
            (2..26).map(|index| index.to_string()).collect::<Vec<_>>(),
        );
    }
}
