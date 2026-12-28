//! Evidence retained for each provider record, independent of display and billing.
use super::{TokenCounts, TurnState, Usage};
use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One visible text/tool block, in persisted order. Identical blocks remain distinct.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct TextTurn {
    pub(crate) role: TextRole,
    pub(crate) timestamp: Option<DateTime<Utc>>,
    pub(crate) content: TextBlock,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum TextRole {
    User,
    Injected,
    Assistant,
}

impl TextRole {
    pub(super) fn parse(role: &str) -> Option<Self> {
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

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct References {
    pub(super) record: Option<String>,
    pub(super) parent: Option<String>,
    pub(super) message: Option<String>,
    pub(super) task: Option<String>,
    pub(super) turn: Option<String>,
    pub(super) polled_call: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Origin {
    Recorded(TextRole),
    TextMarker,
    Call(Option<String>),
    Result(Option<String>),
}

pub(super) struct Block {
    pub(super) origin: Origin,
    pub(super) content: Option<TextBlock>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Completion {
    pub(super) line: usize,
    pub(super) title: String,
    pub(super) failed: bool,
    pub(super) call: String,
}

pub(super) struct Event {
    pub(super) at: Option<DateTime<Utc>>,
    pub(super) refs: References,
    pub(super) blocks: Vec<Block>,
    pub(super) fact: Result<Fact>,
    pub(super) background: Option<Completion>,
}

impl Event {
    pub(super) fn turns(self) -> impl Iterator<Item = TextTurn> {
        self.blocks.into_iter().filter_map(move |block| {
            Some(TextTurn {
                role: match block.origin {
                    Origin::Recorded(role) => role,
                    Origin::TextMarker => TextRole::Injected,
                    Origin::Call(_) | Origin::Result(_) => TextRole::Assistant,
                },
                timestamp: self.at,
                content: block.content?,
            })
        })
    }
}

pub(super) enum Fact {
    None,
    Start,
    State(TurnState),
    Assistant {
        billing_id: Option<String>,
        complete: bool,
        state: Option<TurnState>,
        usage: Option<(TokenCounts, Option<u64>)>,
    },
    Cumulative {
        total: Option<Usage>,
        prompt: Option<u64>,
        window: Option<u64>,
    },
}
