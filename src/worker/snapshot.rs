use super::meta::{Generation, LaunchPhase, WorkerMeta, read_meta_if_exists};
use super::resolve::action_window;
use crate::mux::{self, Backend, SessionName, TargetState, WindowTarget};
use crate::wait::cursor::{cursor_path, parse_cursor, wait_running};
use crate::wait::delivery::Batch;
use crate::wake::{self, WakeKind};
use crate::{store, util};
use anyhow::{Context, Result};
use camino::{Utf8Path, Utf8PathBuf};
use chrono::{DateTime, TimeDelta, Utc};
use std::fs;
use std::io::ErrorKind;

/// The last actionable line in a worker's status log, with the byte offset just past it.
///
/// The offset is what keys both questions asked of a log: whether it holds something the lead has
/// not been told about, and whether it answers a check-in armed at some earlier length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ActionableWake {
    pub(crate) end: u64,
    pub(crate) kind: WakeKind,
}

/// One live worker, read once and read-only.
///
/// `niles workers` renders from this and the watcher decides from it, so neither keeps its own
/// idea of which workers are live or of where a line begins in a status log.
pub(crate) struct WorkerSnapshot {
    pub(crate) id: String,
    pub(crate) worker_dir: Utf8PathBuf,
    /// `None` when `meta.json` is missing or unreadable; `read_error` then says which of the two.
    pub(crate) meta: Option<WorkerMeta>,
    pub(crate) read_error: Option<String>,
    /// The status log's bytes, or `None` while there is no log to read.
    pub(super) log: Option<Vec<u8>>,
    /// Byte length of `log`. Report detection keys on the length rather than the state word, so
    /// `done:` → follow-up → `done:` counts as two reports.
    pub(crate) log_len: u64,
    pub(crate) last_report: Option<ActionableWake>,
    pub(crate) last_answer: Option<ActionableWake>,
    pub(super) exited: bool,
    /// The wake cursor: how far `niles wait` has delivered. No cursor means no wait has ever
    /// consumed a line, which is position zero.
    cursor: u64,
    /// End of the latest published receipt for this worker generation, or zero without one.
    published_end: u64,
    /// Whether a workspace `niles wait` was running when the snapshot was taken.
    pub(crate) wait_running: bool,
}

impl WorkerSnapshot {
    pub(super) fn metadata(&self) -> Result<&WorkerMeta> {
        self.meta.as_ref().with_context(|| match &self.read_error {
            Some(error) => format!("worker {} metadata is unreadable: {error}", self.id),
            None => format!("worker {} metadata is missing", self.id),
        })
    }

    pub(crate) fn generation(&self) -> Option<Generation> {
        self.meta.as_ref().map(WorkerMeta::generation)
    }

    pub(crate) fn published_only(&self) -> bool {
        self.meta
            .as_ref()
            .and_then(|meta| meta.identity)
            .is_some_and(|identity| identity.phase == LaunchPhase::Published)
    }

    /// Snapshots a worker's status log. The display fields are the reader's to fill.
    pub(crate) fn new(id: String, worker_dir: Utf8PathBuf, log: Option<Vec<u8>>) -> Self {
        let mut snapshot = Self {
            id,
            worker_dir,
            meta: None,
            read_error: None,
            log: None,
            log_len: 0,
            last_report: None,
            last_answer: None,
            exited: false,
            cursor: 0,
            published_end: 0,
            wait_running: false,
        };
        snapshot.set_log(log);
        snapshot
    }

    pub(crate) fn provider_tier(&self) -> Option<String> {
        let meta = self.meta.as_ref()?;
        let family = match &meta.agent_family {
            Some(family) => family.as_str(),
            None => meta.agent.as_str(),
        };
        Some(match &meta.model {
            Some(model) => format!("{family}:{model}"),
            None => family.to_owned(),
        })
    }

    fn set_log(&mut self, log: Option<Vec<u8>>) {
        self.log_len = log.as_ref().map_or(0, |log| log.len() as u64);
        (self.last_report, self.last_answer, self.exited) =
            log.as_deref().map_or((None, None, false), last_wakes);
        self.log = log;
    }

    pub(crate) fn refresh_log(&mut self) -> Result<()> {
        self.set_log(status_log(&self.worker_dir)?);
        Ok(())
    }

    /// The last non-empty status line, as `niles workers` renders it.
    pub(super) fn last_status_line(&self) -> Option<String> {
        String::from_utf8_lossy(self.log.as_deref()?)
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .map(str::to_owned)
    }

    /// How far into this log `niles wait` has delivered, including the latest published receipt.
    pub(crate) fn delivered(&self) -> u64 {
        self.bounded_end(self.cursor)
            .max(self.bounded_end(self.published_end))
    }

    /// An offset past the end belongs to a longer log that wait can no longer resume.
    fn bounded_end(&self, end: u64) -> u64 {
        if end <= self.log_len { end } else { 0 }
    }

    /// The bytes still eligible for replay.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::indexing_slicing,
        reason = "the cursor is bounded by log_len, derived from this owned log's usize length"
    )]
    pub(super) fn undelivered(&self) -> Option<&[u8]> {
        let log = self.log.as_deref()?;
        Some(&log[self.bounded_end(self.cursor) as usize..])
    }

    /// The recorded pane and workspace while an otherwise-silent worker is still starting.
    pub(crate) fn startup_target(
        &self,
        now: DateTime<Utc>,
        window: TimeDelta,
    ) -> Option<(&str, &Utf8Path)> {
        if self.log_len != 0 {
            return None;
        }
        let meta = self.meta.as_ref()?;
        let created_at = meta.created_at;
        let age = now.signed_duration_since(created_at);
        (age >= TimeDelta::zero() && age <= window).then_some((&meta.window, meta.agent_dir()))
    }
}

/// The workspace's live workers: those with a `meta.json`, which is what makes a directory a
/// worker rather than a leftover.
pub(crate) fn metadata_snapshot(workspace: &Utf8Path) -> Result<Vec<WorkerSnapshot>> {
    let mut workers = Vec::new();
    for entry in store::worker_locations(workspace)? {
        let (meta, read_error) = match read_meta_if_exists(&entry.worker_dir) {
            Ok(Some(meta)) => (Some(meta), None),
            Ok(None) => continue,
            Err(err) => (None, Some(format!("{err:#}"))),
        };
        let mut snapshot = WorkerSnapshot::new(entry.id, entry.worker_dir, None);
        snapshot.meta = meta;
        snapshot.read_error = read_error;
        workers.push(snapshot);
    }
    Ok(workers)
}

pub(crate) fn worker_snapshot(workspace: &Utf8Path) -> Result<Vec<WorkerSnapshot>> {
    snapshot_with(workspace, |_| true)
}

pub(crate) fn worker_snapshot_for(
    workspace: &Utf8Path,
    server: &dyn Backend,
    session: &SessionName,
    mut note: impl FnMut(&str),
) -> Result<Vec<WorkerSnapshot>> {
    snapshot_with(workspace, |worker| {
        match belongs_to(workspace, worker, server, session) {
            Ok(belongs) => belongs,
            Err(err) => {
                note(&format!("watcher skipped worker {}: {err:#}", worker.id));
                false
            }
        }
    })
}

fn belongs_to(
    workspace: &Utf8Path,
    worker: &WorkerSnapshot,
    server: &dyn Backend,
    session: &SessionName,
) -> Result<bool> {
    // No session can claim an unreadable record. List reports the error on demand.
    let Some(meta) = &worker.meta else {
        return Ok(false);
    };
    if !WindowTarget::parse_on(server, &meta.window).is_ok_and(|target| target.session() == session)
    {
        return Ok(false);
    }
    if let Some(id) = meta.mux_socket.as_deref() {
        return Ok(server.recorded_socket_id() == Some(id));
    }
    if server.recorded_socket_id().is_none() || mux::tmux_connections()?.nth(1).is_none() {
        return Ok(true);
    }
    let (owner, state, recorded) = action_window(meta, workspace, &worker.id)?;
    let target = if let TargetState::OrphanRecovered { actual } = &state {
        actual
    } else {
        &recorded
    };
    Ok(owner.recorded_socket_id() == server.recorded_socket_id() && target.session() == session)
}

fn snapshot_with(
    workspace: &Utf8Path,
    include: impl FnMut(&WorkerSnapshot) -> bool,
) -> Result<Vec<WorkerSnapshot>> {
    // Check presence before reading the batch, and read the batch before its ack cursors.
    let wait_running = wait_running(workspace)?;
    let batch = if wait_running {
        None
    } else {
        Batch::latest(workspace)?
    };
    let mut workers = metadata_snapshot(workspace)?;
    workers.retain(include);
    for snapshot in &mut workers {
        let Some(generation) = snapshot.generation() else {
            continue;
        };
        snapshot.set_log(status_log(&snapshot.worker_dir)?);
        snapshot.cursor = read_wake_cursor(&snapshot.worker_dir)?;
        snapshot.published_end = batch
            .as_ref()
            .map_or(0, |batch| batch.published_end(&snapshot.id, generation));
        snapshot.wait_running = wait_running;
    }
    Ok(workers)
}

fn read_wake_cursor(worker_dir: &Utf8Path) -> Result<u64> {
    let path = cursor_path(worker_dir);
    let Some(body) = util::read_optional_string(&path)? else {
        return Ok(0);
    };
    parse_cursor(&body, &path)
}

/// How long a worker's status log is, in bytes, without reading it twice.
pub(crate) fn status_log_len(worker_dir: &Utf8Path) -> Result<u64> {
    Ok(status_log(worker_dir)?.map_or(0, |log| log.len() as u64))
}

pub(super) fn status_log(worker_dir: &Utf8Path) -> Result<Option<Vec<u8>>> {
    let status_path = wake::status_log_path(worker_dir);
    match fs::read(&status_path) {
        Ok(body) => Ok(Some(body)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| format!("failed to read {status_path}")),
    }
}

/// Exit markers answer check-ins but wait skips them. Attention needs a lead
/// turn but does not answer an assignment.
fn last_wakes(log: &[u8]) -> (Option<ActionableWake>, Option<ActionableWake>, bool) {
    let mut exited = false;
    let mut found = None;
    let mut answer = None;
    for (end, line) in wake::complete_lines(log) {
        let Some(kind) = WakeKind::parse_line(&line) else {
            continue;
        };
        // A generated gone wake must not erase the launcher's durable exit marker.
        if !matches!(kind, WakeKind::Attention | WakeKind::Gone) {
            exited = kind == WakeKind::Closed;
        }
        if kind.wakes() {
            let wake = Some(ActionableWake {
                end: end as u64,
                kind,
            });
            if kind != WakeKind::Closed {
                found = wake;
            }
            if kind != WakeKind::Attention {
                answer = wake;
            }
        }
    }
    (found, answer, exited)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(id: &str, log: &str) -> WorkerSnapshot {
        WorkerSnapshot::new(
            id.to_owned(),
            Utf8PathBuf::from("/w"),
            Some(log.as_bytes().to_vec()),
        )
    }

    #[test]
    fn log_length_is_the_byte_length() {
        assert_eq!(snapshot("impl", "done: x\n").log_len, 8);
        assert_eq!(snapshot("impl", "working: café\n").log_len, 15);
        let empty = WorkerSnapshot::new("impl".to_owned(), Utf8PathBuf::from("/w"), None);
        assert_eq!(empty.log_len, 0);
        assert_eq!(empty.last_report, None);
        assert_eq!(empty.last_status_line(), None);
    }

    #[test]
    fn actionable_lines_carry_their_exact_end_offset() {
        for (log, expected) in [
            (
                "done: one\nworking: more\ndone: shipped\n",
                Some((WakeKind::Done, 38)),
            ),
            ("done: shipped\r\n", Some((WakeKind::Done, 15))),
            ("done: shipped", None),
            (
                "done: shipped\nclosed: exited\n",
                Some((WakeKind::Done, 14)),
            ),
            ("closed: exited\n", None),
            ("working: launch\n", None),
            ("note: launch\n", None),
        ] {
            assert_eq!(
                snapshot("impl", log)
                    .last_report
                    .map(|wake| (wake.kind, wake.end)),
                expected,
                "{log:?}"
            );
        }
    }

    #[test]
    fn the_last_status_line_ignores_trailing_blanks() {
        let worker = snapshot("impl", "working: launch\ndone: shipped\n\n");

        assert_eq!(worker.last_status_line().as_deref(), Some("done: shipped"));
    }

    #[test]
    fn undelivered_slices_from_the_cursor_and_falls_back_to_the_whole_log() {
        let mut worker = snapshot("impl", "done: one\ndone: two\n");

        worker.cursor = 10;
        worker.published_end = 200;
        assert_eq!(worker.delivered(), 10);
        worker.published_end = 20;
        assert_eq!(worker.delivered(), 20);
        assert_eq!(worker.undelivered(), Some(&b"done: two\n"[..]));
        worker.published_end = 0;
        worker.cursor = 0;
        assert_eq!(worker.undelivered(), Some(&b"done: one\ndone: two\n"[..]));
        worker.cursor = 200;
        assert_eq!(worker.delivered(), 0);
        assert_eq!(worker.undelivered(), Some(&b"done: one\ndone: two\n"[..]));
    }
}
