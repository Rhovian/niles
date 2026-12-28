use super::meta::{Generation, LaunchPhase, WorkerMeta, read_meta_if_exists};
use crate::mux::{self, Backend, SessionName, WindowTarget};
use crate::wait::Identity;
use crate::wait::cursor::{cursor_path, parse_cursor, wait_running};
use crate::wait::delivery::Batch;
use crate::wake::{self, WakeKind};
use crate::{store, util};
use anyhow::{Context, Result};
use camino::{Utf8Path, Utf8PathBuf};
use chrono::{DateTime, TimeDelta, Utc};
use std::borrow::Cow;
use std::io::Read;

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
    pub(super) last_status: Option<String>,
    log_identity: Option<Identity>,
    /// Observed status log length in bytes, including any uncommitted tail.
    pub(crate) log_len: u64,
    pub(crate) last_report: Option<ActionableWake>,
    pub(crate) last_answer: Option<ActionableWake>,
    pub(super) exited: bool,
    /// The wake cursor: how far `niles wait` has delivered. No cursor means no wait has ever
    /// consumed a line, which is position zero.
    cursor: u64,
    /// End of the published receipt matching this generation and log inode, or zero without one.
    published_end: u64,
    /// Whether a workspace `niles wait` was running when the snapshot was taken.
    pub(crate) wait_running: bool,
}

impl WorkerSnapshot {
    pub(crate) fn metadata(&self) -> Result<&WorkerMeta> {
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
    pub(crate) fn new(id: String, worker_dir: Utf8PathBuf, log: &[u8]) -> Self {
        let mut snapshot = Self {
            id,
            worker_dir,
            meta: None,
            read_error: None,
            last_status: None,
            log_identity: None,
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

    fn set_log(&mut self, bytes: &[u8]) {
        self.last_report = None;
        self.last_answer = None;
        self.exited = false;
        self.log_len = bytes.len() as u64;
        let mut last = None;
        for record in wake::records(bytes) {
            if !record.line.trim().is_empty() {
                last = Some(record.line);
            }
            let Some(kind) = record.kind else { continue };
            let event = kind.event();
            if let Some(exited) = event.exited() {
                self.exited = exited;
            }
            let wake = Some(ActionableWake {
                end: record.end as u64,
                kind,
            });
            if event.wakes() {
                self.last_report = wake;
            }
            if event.answers_checkin() {
                self.last_answer = wake;
            }
        }
        self.last_status = last.map(Cow::into_owned);
    }

    pub(crate) fn refresh_log(&mut self) -> Result<()> {
        let mut bytes = Vec::new();
        let identity =
            if let Some(mut file) = wake::open_reader(&wake::status_log_path(&self.worker_dir))? {
                file.read_to_end(&mut bytes)?;
                Some(Identity::from(&file.metadata()?))
            } else {
                None
            };
        if self.log_identity != identity {
            self.published_end = 0;
            self.log_identity = identity;
        }
        self.set_log(&bytes);
        Ok(())
    }

    /// Publication suppresses duplicate nudges, but only a cursor advance prevents replay.
    pub(super) fn has_pending_wake(&self) -> bool {
        self.last_report
            .is_some_and(|wake| wake.end > self.bounded_end(self.cursor))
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

    /// The workspace while an otherwise-silent worker is still starting.
    pub(crate) fn startup_project(
        &self,
        now: DateTime<Utc>,
        window: TimeDelta,
    ) -> Option<&Utf8Path> {
        if self.log_len != 0 {
            return None;
        }
        let meta = self.meta.as_ref()?;
        let created_at = meta.created_at;
        let age = now.signed_duration_since(created_at);
        (age >= TimeDelta::zero() && age <= window).then_some(meta.agent_dir())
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
        let mut snapshot = WorkerSnapshot::new(entry.id, entry.worker_dir, &[]);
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
        match belongs_to(worker, server, session) {
            Ok(belongs) => belongs,
            Err(err) => {
                note(&format!("watcher skipped worker {}: {err:#}", worker.id));
                false
            }
        }
    })
}

fn belongs_to(
    worker: &WorkerSnapshot,
    server: &dyn Backend,
    session: &SessionName,
) -> Result<bool> {
    // No session can claim an unreadable record. List reports the error on demand.
    let Some(meta) = &worker.meta else {
        return Ok(false);
    };
    let Ok(recorded) = WindowTarget::parse_on(server, &meta.window) else {
        return Ok(false);
    };
    if recorded.session() != session {
        return Ok(false);
    }
    if let Some(id) = meta.mux_socket.as_deref() {
        return Ok(server.recorded_socket_id() == Some(id));
    }
    if server.recorded_socket_id().is_none() || mux::tmux_connections()?.nth(1).is_none() {
        return Ok(true);
    }
    // Legacy log attribution cannot authorize pane access. Resolve only
    // UUID-marked launches and require one claimant across the catalog.
    let mut owner = None;
    for candidate in mux::tmux_connections()? {
        let state = candidate.target_state(&recorded, meta.owner()?)?;
        if let mux::TargetState::Unknown { error } = state {
            anyhow::bail!("{error}");
        }
        if state.pane().is_some() {
            anyhow::ensure!(
                owner.is_none(),
                "ambiguous tmux ownership for worker {}",
                worker.id
            );
            owner = Some(
                mux::same_server(server, candidate)
                    && state.location(&recorded).session() == session,
            );
        }
    }
    owner.with_context(|| format!("missing tmux socket ownership for worker {}", worker.id))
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
        snapshot.refresh_log()?;
        snapshot.cursor = read_wake_cursor(&snapshot.worker_dir)?;
        snapshot.published_end = batch
            .as_ref()
            .zip(snapshot.log_identity)
            .map_or(0, |(batch, log_identity)| {
                batch.published_end(&snapshot.id, generation, log_identity)
            });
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
    match wake::open_reader(&wake::status_log_path(worker_dir))? {
        Some(log) => Ok(log.metadata()?.len()),
        None => Ok(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(id: &str, log: &str) -> WorkerSnapshot {
        WorkerSnapshot::new(id.to_owned(), Utf8PathBuf::from("/w"), log.as_bytes())
    }

    #[test]
    fn log_length_is_the_byte_length() {
        assert_eq!(snapshot("impl", "done: x\n").log_len, 8);
        assert_eq!(snapshot("impl", "working: café\n").log_len, 15);
        let empty = WorkerSnapshot::new("impl".to_owned(), Utf8PathBuf::from("/w"), &[]);
        assert_eq!(empty.log_len, 0);
        assert_eq!(empty.last_report, None);
        assert_eq!(empty.last_status, None);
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
    fn pending_uses_the_cursor_even_after_publication_or_truncation() {
        let mut worker = snapshot("impl", "done: one\ndone: two\n");

        worker.cursor = 10;
        worker.published_end = 200;
        assert_eq!(worker.delivered(), 10);
        worker.published_end = 20;
        assert_eq!(worker.delivered(), 20);
        assert!(worker.has_pending_wake());
        worker.cursor = 20;
        assert!(!worker.has_pending_wake());
        worker.published_end = 0;
        worker.cursor = 200;
        assert_eq!(worker.delivered(), 0);
        assert!(worker.has_pending_wake());
    }
}
