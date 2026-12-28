use super::{
    SessionRecord, TokenCounts, Turn, TurnState, Usage,
    decode::records,
    event::{Fact, Family},
};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use std::{collections::HashMap, iter, mem};

#[derive(Default)]
struct Snapshot {
    complete: bool,
    observation: Option<(DateTime<Utc>, TokenCounts, Option<u64>)>,
}

/// Native provider journals carry both activity and spend. ACP stores these
/// independently in the runner state and usage journal.
pub(super) fn session(family: Family, main: &str, subagents: &[String]) -> Result<SessionRecord> {
    let mut usage = Usage::default();
    let mut state = None;
    let mut started_at = None;
    let mut snapshots = HashMap::<String, Snapshot>::new();
    let sources = iter::once(main).chain(subagents.iter().map(String::as_str));
    for (source, body) in sources.enumerate() {
        let primary = source == 0;
        for record in records(family, body) {
            let (_, event) = record?;
            let at = event.at;
            let next = match event.fact? {
                Fact::None => continue,
                Fact::Start => {
                    if primary {
                        started_at = at;
                    }
                    Some(TurnState::Running)
                }
                Fact::State(next) => Some(next),
                Fact::Cumulative {
                    total,
                    prompt,
                    window,
                } => {
                    usage.context_window = window.or(usage.context_window);
                    usage.prompt_tokens = prompt.or(usage.prompt_tokens);
                    if let Some(next) = total {
                        let timestamp = at.context("missing counter timestamp")?;
                        let delta = next
                            .total_tokens()?
                            .checked_sub(usage.total_tokens()?)
                            .context("Codex token totals decreased")?;
                        if delta != 0 || usage.last_turn_at.is_none() {
                            usage.buckets.add(timestamp, delta)?;
                            usage.last_turn_at = Some(timestamp);
                        }
                        usage = Usage {
                            buckets: mem::take(&mut usage.buckets),
                            last_turn_at: usage.last_turn_at,
                            prompt_tokens: usage.prompt_tokens,
                            context_window: usage.context_window,
                            ..next
                        };
                    }
                    continue;
                }
                Fact::Assistant {
                    billing_id,
                    complete,
                    state,
                    usage: counts,
                } => {
                    let at = at.context("missing assistant timestamp")?;
                    // Claude Code 2.1.296 qDn repeats a message's counters across
                    // blocks. Keep every block for chat but bill one snapshot per ID.
                    let mut anonymous = Snapshot::default();
                    let snapshot = match billing_id {
                        Some(id) => snapshots.entry(id).or_default(),
                        None => &mut anonymous,
                    };
                    if snapshot.complete {
                        continue;
                    }
                    snapshot.complete = complete;
                    if let Some((counts, reasoning)) = counts {
                        if primary {
                            usage.prompt_tokens = Some(counts.prompt()?);
                        }
                        snapshot.observation = Some((at, counts, reasoning));
                    }
                    if let Some((at, counts, reasoning)) = anonymous.observation {
                        usage.accumulate(at, &counts, reasoning)?;
                    }
                    state
                }
            };
            if primary {
                state = next;
            }
        }
    }
    for (at, counts, thinking) in snapshots.into_values().filter_map(|s| s.observation) {
        usage.accumulate(at, &counts, thinking)?;
    }
    usage.total_tokens()?;
    Ok(SessionRecord {
        turn: state.map(|state| Turn { state, started_at }),
        usage: usage.last_turn_at.map(|_| usage),
    })
}
