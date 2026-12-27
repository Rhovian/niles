//! The watcher's decision: given what the workspace looks like now, what the thread has already
//! accounted for, and which check-ins are armed — what should be said to the lead.
//!
//! Pure apart from the bookkeeping of which workers it has seen before: no clock of its own (the
//! tick passes `now`), no filesystem, no tmux. `watch.rs` reads the state, asks here, and delivers
//! whatever comes back through the one edge it owns.

use super::checkin::{Checkin, PlannedCheckin};
use super::digest::Item;
use crate::telemetry::SessionState;
use crate::worker::WorkerSnapshot;
use crate::worker::meta::Generation;
use camino::Utf8PathBuf;
use chrono::{DateTime, TimeDelta, Utc};
use std::collections::{BTreeMap, BTreeSet};

const MAX_NUDGE_HOLD: TimeDelta = TimeDelta::minutes(5);

/// What one tick should do, in the order the edge does it.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Plan {
    pub(crate) nudges: Vec<Item>,
    /// Check-ins the worker has answered: the arm state goes, and a fresh assignment arms its own.
    pub(crate) disarms: Vec<Disarm>,
}

/// A check-in the worker answered, and the state it was read from.
///
/// The planned state travels with the decision because the tick re-reads the file before deleting
/// it: a tick spends seconds inside `send_line`, and an assignment armed in that window must not be
/// thrown away along with the one it planned over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Disarm {
    pub(crate) id: String,
    pub(crate) worker_dir: Utf8PathBuf,
    pub(super) planned: PlannedCheckin,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Position {
    generation: Option<Generation>,
    delivered: u64,
    end: u64,
}

impl Position {
    pub(super) fn history(worker: &WorkerSnapshot) -> Self {
        Self {
            generation: worker.generation(),
            delivered: worker.log_len,
            end: worker.log_len,
        }
    }

    pub(super) fn replaced(self, worker: &WorkerSnapshot) -> bool {
        self.generation != worker.generation() || self.end > worker.log_len
    }
}

pub(super) fn report(worker: &WorkerSnapshot, seen: Position, reports_only: bool) -> Option<Item> {
    let generation = worker.generation();
    let wake = if reports_only {
        generation?;
        worker.last_report
    } else {
        // A pane also sees new exits, but wait progress only exposes readable reports.
        worker
            .last_report
            .into_iter()
            .chain(worker.last_answer.filter(|answer| answer.end > seen.end))
            .max_by_key(|wake| wake.end)
    }?;
    let delivered = worker.delivered();
    // A wait publishes one line per worker. Progress inside a digest
    // exposes the next unread wake even when no bytes were appended.
    if worker.wait_running
        || wake.end <= delivered
        || (wake.end <= seen.end && delivered <= seen.delivered)
    {
        return None;
    }
    Some(Item::Reported {
        id: worker.id.clone(),
        kind: wake.kind,
        position: Position {
            generation,
            delivered,
            end: seen.end.max(wake.end),
        },
    })
}

/// What the thread remembers between ticks.
///
/// In memory because the process is the lead's: there is no lock file, no recorded pid and no
/// second process to agree with. `niles wait`'s cursor stays the only thing that consumes a status
/// line. The watcher also sees reports from the latest batch before the lead acknowledges them.
#[derive(Debug, Default)]
pub(crate) struct WatchMemory {
    pub(super) reports_only: bool,
    seen: BTreeMap<String, Position>,
    held_since: Option<DateTime<Utc>>,
    pub(super) activity: BTreeMap<String, (PlannedCheckin, Option<SessionState>)>,
}

impl WatchMemory {
    pub(crate) fn hold_nudge(&mut self, has_draft: bool, now: DateTime<Utc>) -> bool {
        if !has_draft {
            self.held_since = None;
            return false;
        }
        let since = *self.held_since.get_or_insert(now);
        now.signed_duration_since(since) < MAX_NUDGE_HOLD
    }
    /// Memory for a watcher that is starting now.
    ///
    /// Everything already in a live worker's log is history: a `done:` written before this lead
    /// even launched must not nudge on every restart.
    pub(crate) fn at_start(snapshot: &[WorkerSnapshot]) -> Self {
        Self {
            seen: snapshot
                .iter()
                .map(|worker| (worker.id.clone(), Position::history(worker)))
                .collect(),
            ..Self::default()
        }
    }

    /// Decides this tick's nudges and disarms.
    pub(crate) fn plan(
        &mut self,
        snapshot: &[WorkerSnapshot],
        checkins: &BTreeMap<String, Checkin>,
        now: DateTime<Utc>,
    ) -> anyhow::Result<Plan> {
        let mut plan = Plan::default();
        let mut live = BTreeSet::new();

        for worker in snapshot {
            live.insert(worker.id.as_str());
            let seen = self.seen.entry(worker.id.clone()).or_default();
            if seen.replaced(worker) {
                *seen = Position::default();
            }
            if let Some(checkin) = checkins.get(&worker.id) {
                let planned = checkin.planned_for(worker);
                if worker
                    .last_answer
                    .is_some_and(|wake| checkin.answered_by(wake))
                {
                    plan.disarms.push(Disarm {
                        id: worker.id.clone(),
                        worker_dir: worker.worker_dir.clone(),
                        planned,
                    });
                } else if !self.reports_only && now >= checkin.deadline {
                    let state = self
                        .activity
                        .get(&worker.id)
                        .filter(|(arm, _)| *arm == planned)
                        .and_then(|(_, state)| *state);
                    plan.nudges.push(Item::Checkin {
                        id: worker.id.clone(),
                        worker_dir: worker.worker_dir.clone(),
                        state,
                        planned,
                        next: (state != Some(SessionState::Waiting))
                            .then(|| checkin.rearmed(now))
                            .transpose()?,
                    });
                }
            }

            if let Some(report) = report(worker, *seen, self.reports_only) {
                plan.nudges.push(report);
            }
        }

        // A worker that is gone takes its arm state with it: the check-in file lives in the
        // directory that was archived or removed.
        self.seen.retain(|id, _| live.contains(id.as_str()));
        self.activity.retain(|id, _| live.contains(id.as_str()));
        Ok(plan)
    }

    /// Records a nudge that landed.
    pub(crate) fn commit(&mut self, nudge: &Item) {
        if let Item::Reported { id, position, .. } = nudge {
            self.seen.insert(id.clone(), *position);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{super::cadence::Recheck, *};
    use crate::test_support::only;
    use crate::{
        test_support::at,
        watch::{cadence::Delay, tests::reported},
    };
    use std::path::PathBuf;

    const WINDOW: &str = "working: launch\n";

    const DONE: &str = "done: shipped\n";

    fn worker(id: &str, log: &str) -> WorkerSnapshot {
        WorkerSnapshot::new(
            id.to_owned(),
            Utf8PathBuf::from_path_buf(PathBuf::from(format!("/w/{id}"))).unwrap(),
            Some(log.as_bytes().to_vec()),
        )
    }

    fn fresh() -> WatchMemory {
        WatchMemory::at_start(&[worker("impl", WINDOW)])
    }

    /// A check-in armed the way `spawn` arms one over `log`: the delay asked for, doubling after.
    fn armed_over(log: &str, delay_secs: u64, now: DateTime<Utc>) -> BTreeMap<String, Checkin> {
        BTreeMap::from([(
            "impl".to_owned(),
            Checkin::armed(
                Delay::seconds(delay_secs),
                Recheck::Backoff,
                worker("impl", log).log_len,
                now,
            )
            .unwrap(),
        )])
    }

    fn reports(plan: &Plan) -> Vec<String> {
        plan.nudges
            .iter()
            .filter(|nudge| matches!(nudge, Item::Reported { .. }))
            .map(|nudge| nudge.text())
            .collect()
    }

    #[test]
    fn stage_does_not_answer_checkin_or_nudge() {
        let now = at(1_000);
        let checkins = armed_over(WINDOW, 300, now);
        let mut memory = fresh();
        let plan = memory
            .plan(
                &[worker("impl", &format!("{WINDOW}stage: ready\n"))],
                &checkins,
                at(1060),
            )
            .unwrap();
        assert!(plan.nudges.is_empty());
        assert!(plan.disarms.is_empty());
    }

    #[test]
    fn log_history_growth_and_replacement_control_reports() {
        for (start_log, next_log, expected) in [
            (
                WINDOW.to_owned(),
                format!("{WINDOW}working: still going\n"),
                vec![],
            ),
            (format!("{WINDOW}{DONE}"), format!("{WINDOW}{DONE}"), vec![]),
            (
                "done: a much longer report\n".into(),
                DONE.into(),
                vec![reported("impl", "done")],
            ),
        ] {
            let mut memory = WatchMemory::at_start(&[worker("impl", &start_log)]);
            let plan = memory
                .plan(&[worker("impl", &next_log)], &BTreeMap::new(), at(1_000))
                .unwrap();
            assert_eq!(reports(&plan), expected, "{start_log:?} -> {next_log:?}");
            if expected.is_empty() {
                assert!(plan.nudges.is_empty(), "{plan:?}");
            }
        }
    }

    #[test]
    fn check_ins_fire_at_five_fifteen_and_thirty_five_minutes_with_no_report() {
        let now = at(1_000);
        let mut memory = fresh();
        let mut armed = armed_over(WINDOW, 300, now);
        let busy = || worker("impl", WINDOW);

        let early = memory.plan(&[busy()], &armed, at(1299)).unwrap();
        assert!(early.nudges.is_empty(), "{early:?}");

        for (state, text, rearm) in [
            (
                Some(SessionState::Waiting),
                "niles: impl stopped without a report — check workers",
                false,
            ),
            (
                Some(SessionState::Unknown),
                "niles: no report from impl — check workers",
                true,
            ),
            (None, "niles: no report from impl — check workers", true),
        ] {
            memory.activity.insert(
                "impl".to_owned(),
                (armed.get("impl").unwrap().planned_for(&busy()), state),
            );
            let idle = memory.plan(&[busy()], &armed, at(1300)).unwrap();
            let nudge = only(&idle.nudges);
            assert_eq!(nudge.text(), text);
            assert!(matches!(nudge, Item::Checkin { next, .. } if next.is_some() == rearm));
        }

        memory.activity.clear();
        // The gap doubles after each fire: a silence of 5m, then 15m, then 35m, rather than a
        // nudge every three minutes at a worker nobody has heard from.
        for offset in [300, 900, 2_100] {
            let plan = memory.plan(&[busy()], &armed, at(1_000 + offset)).unwrap();
            assert_eq!(
                plan.nudges
                    .iter()
                    .map(|nudge| nudge.text())
                    .collect::<Vec<_>>(),
                vec!["niles: no report from impl — check workers"],
                "at {offset}s"
            );
            assert!(plan.disarms.is_empty());

            // The re-arm only happens because the nudge landed; it is what stops the next tick
            // from firing the same check-in again.
            let retry = memory
                .plan(&[busy()], &armed, at(1_001i64.checked_add(offset).unwrap()))
                .unwrap();
            assert_eq!(only(&plan.nudges).text(), only(&retry.nudges).text());
            assert_ne!(only(&plan.nudges), only(&retry.nudges));
            let nudge = only(&plan.nudges).clone();
            memory.commit(&nudge);
            let next = match nudge {
                Item::Checkin { next, .. } => next,
                Item::Reported { .. } => None,
            }
            .expect("a check-in nudge must carry its re-arm");
            armed = BTreeMap::from([("impl".to_owned(), next)]);
        }
    }

    #[test]
    fn an_actionable_line_past_the_armed_length_disarms_and_an_older_one_does_not() {
        let now = at(1_000);
        let checkins = armed_over(WINDOW, 300, now);
        let mut memory = fresh();

        for extra in [0, 10] {
            let mut stale = armed_over(&format!("{WINDOW}{DONE}"), 300, now);
            stale.get_mut("impl").unwrap().armed_len += extra;
            let plan = memory
                .plan(
                    &[worker("impl", &format!("{WINDOW}{DONE}"))],
                    &stale,
                    at(1300),
                )
                .unwrap();
            assert!(plan.disarms.is_empty(), "{plan:?}");
            memory.commit(plan.nudges.first().unwrap());
        }

        let attention = memory
            .plan(
                &[worker("impl", &format!("{WINDOW}attention: permission\n"))],
                &checkins,
                at(1300),
            )
            .unwrap();
        assert!(attention.disarms.is_empty());
        assert_eq!(reports(&attention), vec![reported("impl", "attention")]);
        // A report that lands after arming does answer it, including beneath a newer alert.
        let plan = memory
            .plan(
                &[worker(
                    "impl",
                    &format!("{WINDOW}{DONE}done: answered\nattention: permission\n"),
                )],
                &checkins,
                at(1300),
            )
            .unwrap();
        assert_eq!(plan.disarms.len(), 1, "{plan:?}");
    }
}
