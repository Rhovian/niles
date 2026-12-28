//! The foreground process watches for actionable reports and overdue check-ins.
//! One digest goes to the native pane or the headless runner. It carries no status
//! text and consumes nothing. Only `niles wait` delivers and acknowledges wakes.
//! Diagnostics go to the session's `watch.log`.

use crate::mux::{OwnershipError, Target};
use crate::wake::WakeKind;
use crate::worker;
use crate::worker::meta::Generation;
use crate::workspace_manifest::setup::SetupSelection;
use crate::{util, wait, workspace_manifest};
use anyhow::{Context, Result};
use cadence::Cadence;
use camino::{Utf8Path, Utf8PathBuf};
use chrono::{DateTime, SecondsFormat, Utc};
use decide::{Plan, WatchMemory};
use digest::Item;
use due::read_checkins;
use scope::Scope;
use sink::{Delivery, Lead, Nudge, Sink, WatchSink};
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc as sync_mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use std::{fs, panic};
use tokio::sync::mpsc;

mod cadence;
pub(crate) use cadence::resolve_cadence;
mod checkin;
pub(crate) mod composer;
mod decide;
mod digest;
pub(crate) use digest::is_nudge;
mod due;
mod report;
mod scope;
mod sink;
#[cfg(test)]
mod tests;
mod trust;

pub(crate) use cadence::{
    DEFAULT_DELAY, Delay, Recheck, describe_delay, parse_delay, parse_recheck,
};
pub(crate) use checkin::Checkin;

/// How often the workspace is re-read. Report detection is a log-length comparison, so this only
/// has to be prompt enough that a lead who is idle does not stay idle for long.
const TICK_INTERVAL: Duration = Duration::from_secs(1);

/// The tick is slept in slices so stopping the watcher does not wait out a whole one.
const STOP_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// One in-flight `send_line` gets its settle+submit time to land; past that, exiting beats finishing
/// the nudge.
const EXIT_JOIN_TIMEOUT: Duration = Duration::from_secs(10);

const WATCH_LOG: &str = "watch.log";
const WATCH_THREAD_NAME: &str = "niles-watch";

/// Dropping the watcher stops and joins the thread on every lead exit path.
pub(crate) struct Watcher {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            join_watcher(handle);
        }
    }
}

#[expect(
    clippy::let_underscore_must_use,
    reason = "the hook records thread panics; shutdown is bounded even if the watcher stalls or disconnects"
)]
fn join_watcher(handle: JoinHandle<()>) {
    let (joined, waiter) = sync_mpsc::channel();
    thread::spawn(move || {
        let _ = handle.join();
        let _ = joined.send(());
    });
    let _ = waiter.recv_timeout(EXIT_JOIN_TIMEOUT);
}

fn install_panic_hook(log: WatchLog) {
    let previous = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        if thread::current().name() == Some(WATCH_THREAD_NAME) {
            log.note(&format!("watcher panic: {info}"));
        } else {
            previous(info);
        }
    }));
}

/// Starts the watcher with the native lead's recorded pane so focus changes cannot redirect nudges.
pub(crate) fn start(
    session_dir: &Utf8Path,
    workspace: &Utf8Path,
    lead_pane: Option<&str>,
    composer: Option<&'static [&'static str]>,
) -> Option<Watcher> {
    let log = WatchLog {
        path: session_dir.join(WATCH_LOG),
    };
    let Some(pane) = lead_pane else {
        log.note("watcher not started: this session recorded no lead pane");
        return None;
    };
    let started = Target::pane(pane).and_then(|target| {
        spawn(
            Scope::current(workspace)?,
            &log,
            Lead::Pane { target, composer },
        )
    });
    match started {
        Ok(watcher) => Some(watcher),
        Err(err) => {
            log.note(&format!("watcher not started: {err:#}"));
            None
        }
    }
}

pub(crate) type Nudges = mpsc::Receiver<Nudge>;

pub(crate) fn start_headless(
    session_dir: &Utf8Path,
    workspace: &Utf8Path,
) -> Result<(Watcher, Nudges)> {
    let log = WatchLog {
        path: session_dir.join(WATCH_LOG),
    };
    let (send, nudges) = mpsc::channel(1);
    let watcher = spawn(Scope::current(workspace)?, &log, Lead::Headless(send))?;
    Ok((watcher, nudges))
}

fn spawn(scope: Scope, log: &WatchLog, lead: Lead) -> Result<Watcher> {
    // Establish the history boundary before the lead can dispatch its first worker.
    let memory = match scope.snapshot(|line| log.note(line)) {
        Ok(snapshot) => WatchMemory::at_start(&snapshot),
        Err(err) => {
            log.note(&format!(
                "the first worker snapshot failed ({err:#}); workers appearing from now on are \
                 read from the start of their log"
            ));
            WatchMemory::default()
        }
    };
    let stop = Arc::new(AtomicBool::new(false));
    let handle = thread::Builder::new()
        .name(WATCH_THREAD_NAME.to_owned())
        .spawn({
            let stop = Arc::clone(&stop);
            let log = log.clone();
            move || {
                install_panic_hook(log.clone());
                watch(scope, lead, log, memory, stop);
            }
        })
        .context("failed to spawn the watcher thread")?;
    Ok(Watcher {
        stop,
        handle: Some(handle),
    })
}

/// The check-in a dispatch arms, resolved from the `--checkin` flag and the workspace manifest.
///
/// Read here rather than at the arming edge because the two moments differ: this is resolved
/// before anything is dispatched, and armed after. A workspace without a manifest has no
/// defaults to apply; sending to an existing worker still works without one.
pub(crate) fn checkin_cadence(
    project: &Utf8Path,
    flag: Option<&str>,
    selection: Option<&SetupSelection>,
) -> Result<Cadence> {
    let path = workspace_manifest::manifest_path(project, selection)?;
    let manifest = workspace_manifest::load(project, selection)
        .with_context(|| format!("cannot resolve the check-in from {path}"))?;
    cadence::resolve_cadence(flag, manifest.as_ref(), &path)
}

/// Arms a worker's check-in, as `spawn` and `send` do: the lead is the only one who arms one.
///
/// `armed_len` is the status log's length *before* the work was dispatched — the caller reads it
/// before the message is typed or the window launched, because a line written while that happens is
/// the worker answering this assignment, and a length read afterwards would fold it into the
/// baseline and leave it unable to answer anything.
///
/// Returns the delay armed, or `None` when the cadence asked for no check-in at all.
pub(crate) fn arm_checkin(
    worker_dir: &Utf8Path,
    generation: Generation,
    cadence: Cadence,
    armed_len: u64,
    now: DateTime<Utc>,
) -> Result<Option<Duration>> {
    let _lock = Checkin::lock_current(worker_dir, Some(generation))?
        .with_context(|| format!("worker at {worker_dir} changed during dispatch"))?;
    let Some(delay) = cadence.delay else {
        // `off`/`0` asks for no check-in and has to mean it: leaving the previous one armed would
        // make the `checkin: off` the lead was just printed a lie.
        Checkin::disarm(worker_dir)?;
        return Ok(None);
    };
    Checkin::armed(delay, cadence.recheck, armed_len, now)?.write(worker_dir)?;
    Ok(Some(delay.duration()))
}

/// `niles quiet <id>`: the lead disarming a check-in by hand, for a worker that is idle on purpose.
/// Returns whether one was armed to begin with.
pub(crate) fn quiet(id: &str) -> Result<bool> {
    let worker_dir = worker::worker_dir(id)?;
    let selected =
        worker::meta::read_meta_if_exists(&worker_dir)?.context("worker metadata missing")?;
    let generation = selected.generation().require_launch()?;
    let _lock = Checkin::lock_current(&worker_dir, Some(Generation::Launch(generation)))?
        .context(OwnershipError::StaleWorker)?;
    Checkin::disarm(&worker_dir)
}

fn watch(scope: Scope, lead: Lead, log: WatchLog, mut memory: WatchMemory, stop: Arc<AtomicBool>) {
    memory.reports_only = matches!(lead, Lead::Headless(_));
    let destination = match &lead {
        Lead::Pane { target, .. } => format!("pane={target}"),
        Lead::Headless(_) => "headless".to_owned(),
    };
    log.note(&format!(
        "watcher started: {destination} workspace={}",
        scope.workspace
    ));

    while !stop.load(Ordering::Relaxed) {
        let mut sink = WatchSink {
            lead: &lead,
            scope: &scope,
            log: &log,
            tick_started: Instant::now(),
        };
        if let Err(error) = tick(&scope, Utc::now(), &mut memory, &mut sink, &stop) {
            log.note(&format!("watcher tick failed: {error:#}"));
        }
        sleep_until_next_tick(&stop);
    }
    log.note("watcher stopped: the foreground agent exited");
}

fn sleep_until_next_tick(stop: &AtomicBool) {
    let started = Instant::now();
    while started.elapsed() < TICK_INTERVAL {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        thread::sleep(STOP_POLL_INTERVAL);
    }
}

/// One pass: read the workspace, decide, deliver what the decision asked for.
fn tick(
    scope: &Scope,
    now: DateTime<Utc>,
    memory: &mut WatchMemory,
    sink: &mut dyn Sink,
    stop: &AtomicBool,
) -> Result<()> {
    let mut snapshot = scope
        .snapshot(|line| sink.note(line))
        .context("failed to read the workspace")?;
    for worker in &mut snapshot {
        if memory.reports_only || worker.published_only() {
            wait::check_exit(&scope.workspace, worker)?;
        }
    }
    trust::inspect_starting_workers(&snapshot, now, sink);
    let mut checkins = read_checkins(&snapshot, sink);
    due::check_due(&mut snapshot, &mut checkins, now, memory, sink)?;
    let plan = memory.plan(&snapshot, &checkins, now)?;
    apply(&plan, memory, sink, now, stop)
}

/// Delivers all pending items in one nudge.
///
/// Every file this touches is re-read first: a tick spends seconds inside `send_line`, and anything
/// armed or answered in that window is newer than the plan and is left for the next tick to judge.
/// Nothing here is worth losing — a lost nudge costs a look.
fn apply(
    plan: &Plan,
    memory: &mut WatchMemory,
    sink: &mut dyn Sink,
    now: DateTime<Utc>,
    stop: &AtomicBool,
) -> Result<()> {
    for disarm in &plan.disarms {
        with_planned_checkin(
            &disarm.id,
            &disarm.worker_dir,
            &disarm.planned,
            sink,
            |worker_dir, sink| match Checkin::disarm(worker_dir) {
                Ok(true) => sink.note(&format!("check-in disarmed: {} answered it", disarm.id)),
                // Gone between the re-read and the remove.
                Ok(false) => {}
                Err(err) => sink.note(&format!(
                    "failed to disarm the check-in for {}: {err:#}",
                    disarm.id
                )),
            },
        );
    }

    let has_draft = !plan.nudges.is_empty() && sink.has_draft()?;
    if memory.hold_nudge(has_draft, now) || plan.nudges.is_empty() || stop.load(Ordering::Relaxed) {
        return Ok(());
    }
    let ids: Vec<_> = plan.nudges.iter().map(Item::id).collect();
    match sink.nudge(&plan.nudges) {
        Ok(Delivery::Deferred) => {}
        Ok(Delivery::Sent(text)) => {
            for item in &plan.nudges {
                memory.commit(item);
                if let Item::Checkin {
                    id,
                    worker_dir,
                    planned,
                    next,
                    ..
                } = item
                {
                    with_planned_checkin(id, worker_dir, planned, sink, |dir, sink| {
                        let written = match next {
                            Some(next) => next.write(dir),
                            None => Checkin::disarm(dir).map(|_| ()),
                        };
                        if let Err(err) = written {
                            sink.note(&format!("the check-in for {id} is still armed: {err:#}"));
                        }
                    });
                }
            }
            sink.note(&format!("nudged {}: {text}", ids.join(",")));
        }
        Err(err) => sink.note(&format!(
            "the nudge for {} did not land, retrying next tick: {err:#}",
            ids.join(",")
        )),
    }
    Ok(())
}

/// Runs `action` on a check-in only when the file is still the state the plan was built from.
///
/// A tick spends seconds inside `send_line`, so an arm state written in that window is newer than
/// the plan and belongs to work the tick has not seen: the action is skipped, and the reason is
/// logged here once rather than in each caller.
fn with_planned_checkin(
    id: &str,
    worker_dir: &Utf8Path,
    planned: &checkin::PlannedCheckin,
    sink: &mut dyn Sink,
    action: impl FnOnce(&Utf8Path, &mut dyn Sink),
) {
    let _lock = match Checkin::lock_current(worker_dir, planned.generation) {
        Ok(Some(lock)) => lock,
        Ok(None) => return,
        Err(err) => {
            sink.note(&format!("failed to lock the check-in for {id}: {err:#}"));
            return;
        }
    };
    let planned = &planned.checkin;
    match Checkin::read(worker_dir) {
        Ok(Some(current)) if current == *planned => action(worker_dir, sink),
        // Nothing armed: `niles quiet` got there first, or the worker reported twice.
        Ok(None) => {}
        Ok(Some(current)) => sink.note(&format!(
            "left the check-in for {id} alone: it was re-armed while this tick was delivering \
             (armed_len {} where this tick planned on {})",
            current.armed_len, planned.armed_len
        )),
        Err(err) => sink.note(&format!("failed to re-read the check-in for {id}: {err:#}")),
    }
}

/// The report nudges a session's `watch.log` records as delivered, with when each was.
pub(crate) fn delivered_reports(
    session_dir: &Utf8Path,
) -> Result<Vec<(DateTime<Utc>, String, WakeKind)>> {
    let path = session_dir.join(WATCH_LOG);
    let Some(body) = util::read_optional_string(&path)? else {
        return Ok(Vec::new());
    };
    #[expect(clippy::disallowed_methods, reason = "other notes are not reports")]
    let reports = body
        .lines()
        .filter_map(|line| {
            let (stamp, note) = line.split_once(' ')?;
            let (_, text) = note.strip_prefix("nudged ")?.split_once(": ")?;
            Some((DateTime::parse_from_rfc3339(stamp).ok()?.to_utc(), text))
        })
        .flat_map(|(at, text)| {
            digest::parse_reports(text).map(move |(id, kind)| (at, id.to_owned(), kind))
        });
    Ok(reports.collect())
}

/// The watcher's own record of what it did, appended one line at a time.
#[derive(Clone)]
struct WatchLog {
    path: Utf8PathBuf,
}

impl WatchLog {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "watch diagnostics are best effort; log failure must not prevent the nudge"
    )]
    fn note(&self, line: &str) {
        let stamp = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
        // A log that cannot be appended is not worth stopping the watcher over: the nudge is the
        // feature, and there is nowhere else this failure could be reported to.
        let _ = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .and_then(|mut file| writeln!(file, "{stamp} {line}"));
    }
}

#[cfg(test)]
mod panic_tests {
    use super::*;
    use crate::test_support::temp_test_path;

    #[test]
    #[expect(
        clippy::panic,
        reason = "inject a thread panic to exercise the panic hook"
    )]
    fn a_panicking_watcher_is_recorded_by_its_hook() {
        let session = temp_test_path("panic-session");
        fs::create_dir_all(&session).unwrap();
        let log = WatchLog {
            path: session.join(WATCH_LOG),
        };
        let handle = thread::Builder::new()
            .name(WATCH_THREAD_NAME.to_owned())
            .spawn(move || {
                install_panic_hook(log);
                panic!("broken watcher");
            })
            .unwrap();

        join_watcher(handle);

        let body = fs::read_to_string(session.join(WATCH_LOG)).unwrap();
        assert!(body.contains("watcher panic:"), "{body}");
        assert!(body.contains("broken watcher"), "{body}");
        fs::remove_dir_all(&session).unwrap();
    }
}
