use super::cursor::*;
use super::delivery::{Batch, Receipt};
use super::exit::Outcome;
use super::{Identity, Target, render};
use crate::wake::{self, WakeKind};
use crate::{store, util, worker};
use anyhow::{Context, Result};
use camino::{Utf8Path, Utf8PathBuf};
use std::collections::BTreeMap;
use std::fs::{self, File, TryLockError};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::thread;
use std::time::{Duration, Instant};

const TAKEOVER_POLL: Duration = Duration::from_millis(100);
const WAIT_LOCK: &str = "wait.lock";

/// Cursor claims and archives cannot start inside a poll or ACP submission.
pub(crate) fn with_worker_change<T>(
    dir: &Utf8Path,
    change: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let root = dir.parent().context("worker has no parent directory")?;
    let gate = store::open_lock_file(&root.join(WAIT_LOCK))?;
    gate.lock_shared()?;
    change()
}

/// Never block the ACP runner behind a workspace operation.
pub(crate) fn try_delivery_lock(workspace: &Utf8Path) -> Result<Option<File>> {
    let gate = store::open_lock_file(&store::workers_dir(workspace)?.join(WAIT_LOCK))?;
    match gate.try_lock() {
        Ok(()) => Ok(Some(gate)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(err)) => Err(err.into()),
    }
}

/// Replacing the presence inode under a short-lived lock serializes takeover with batch publication.
struct Registration {
    path: Utf8PathBuf,
    running: Utf8PathBuf,
    presence: File,
}

impl Registration {
    fn start(workspace: &Utf8Path) -> Result<Self> {
        let root = store::workers_dir(workspace)?;
        fs::create_dir_all(&root).with_context(|| format!("failed to create {root}"))?;
        let path = root.join(WAIT_LOCK);
        let _gate = lock_exclusive(&path)?;
        let running = root.join("wait.running");
        // Refuse a planted symlink just as for the workspace and cursor locks.
        drop(store::open_lock_file(&running)?);
        // A stale waiter keeps only the unlinked old inode, never current presence.
        let presence = store::publish(&running, store::Publication::Replace, |file| {
            file.lock_shared()
        })?;
        Ok(Self {
            path,
            running,
            presence,
        })
    }

    fn current(&self) -> Result<bool> {
        let current = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&self.running)
            .with_context(|| format!("failed to open {}", self.running))?
            .metadata()?;
        let own = self.presence.metadata()?;
        // The held descriptor prevents this inode from being reused during our lifetime.
        Ok(current.dev() == own.dev() && current.ino() == own.ino())
    }
}

pub(crate) fn wait(
    workspace: &Utf8Path,
    interval: Duration,
    timeout: Duration,
    mut ack: Option<String>,
) -> Result<Outcome> {
    let registration = Registration::start(workspace)?;
    let batch_path = Batch::path(workspace)?;
    let deadline = Instant::now()
        .checked_add(timeout)
        .context("wait deadline overflow")?;
    let mut next_poll = Instant::now();
    // Rust 1.89 File::open/seek (std/fs.rs) do not retain offsets across reopened files.
    // Remember progress here without persisting past unprinted reports.
    let mut targets = BTreeMap::new();
    loop {
        // Serialize takeover with acknowledging and publishing batches.
        let gate = lock_exclusive(&registration.path)?;
        if !registration.current()? {
            return Ok(Outcome::Superseded);
        }
        if let Some(ack) = ack.take() {
            Batch::acknowledge(&batch_path, workspace, &ack)?;
        }
        if Instant::now() >= next_poll {
            let batch = poll_workers(workspace, &mut targets)?;
            if !batch.is_empty() {
                let (wakes, receipts) = batch.into_iter().unzip();
                let ack = Batch::publish(&batch_path, receipts)?;
                return Ok(Outcome::Wake { wakes, ack });
            }
            next_poll = Instant::now()
                .checked_add(interval)
                .context("poll deadline overflow")?;
        }
        if Instant::now() >= deadline {
            return Ok(Outcome::Timeout { timeout });
        }
        drop(gate);
        let now = Instant::now();
        thread::sleep(
            TAKEOVER_POLL
                .min(next_poll.saturating_duration_since(now))
                .min(deadline.saturating_duration_since(now)),
        );
    }
}

fn poll_workers(
    workspace: &Utf8Path,
    targets: &mut BTreeMap<String, Target>,
) -> Result<Vec<(String, Receipt)>> {
    let workers = worker::live_worker_locations(workspace)?;
    let live: BTreeMap<_, _> = workers
        .iter()
        .map(|w| (w.id.as_str(), w.generation))
        .collect();
    targets.retain(|id, target| live.get(id.as_str()) == Some(&target.generation));
    let mut delivered = Vec::new();
    for worker in &workers {
        let target = targets.entry(worker.id.clone()).or_insert_with(|| {
            Target::new(
                worker.id.clone(),
                worker.worker_dir.clone(),
                worker.generation,
            )
        });
        delivered.extend(poll_worker(target)?);
    }
    Ok(delivered)
}

/// Check interrupted launches and exit markers without advancing a cursor.
/// Spawn holds the cursor until launch completes or fails.
pub(crate) fn check_exit(workspace: &Utf8Path, worker: &mut worker::WorkerSnapshot) -> Result<()> {
    let pending_exit = worker
        .last_answer
        .is_some_and(|exit| exit.kind == WakeKind::Closed && exit.end > worker.delivered());
    if !worker.wait_running
        && let Some(generation) = worker.generation()
        && (worker.published_only() || pending_exit)
        && worker.last_report.is_none_or(|wake| wake.end <= worker.delivered())
        && let Some(_gate) = try_delivery_lock(workspace)?
        // Close and respawn may have finished since the watcher's snapshot.
        && worker::meta::is_current(&worker.worker_dir, Some(generation))?
        && poll_worker(&mut Target::new(worker.id.clone(), worker.worker_dir.clone(), generation))?.is_some()
    {
        worker.refresh_log()?;
    }
    Ok(())
}

fn poll_worker(target: &mut Target) -> Result<Option<(String, Receipt)>> {
    let path = cursor_path(&target.dir);
    let mut cursor = match store::open_lock_file(&path) {
        Ok(cursor) => cursor,
        Err(_) if !target.dir.exists() => return Ok(None),
        Err(error) => return Err(error),
    };
    // Senders lock cursors only under the shared gate. Never hold up takeover on one.
    match cursor.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Ok(None),
        Err(TryLockError::Error(error)) => return Err(error.into()),
    }
    let persisted = read_cursor(&mut cursor, &path)?;
    let mut report = target.next_report(persisted)?;
    if report.is_none()
        && (target.unreported || persisted == 0)
        && target.liveness.due(Instant::now())
        && !locked(&resume_lock_path(&target.dir))?
    {
        let health = worker::wait_health(&target.dir, chrono::Utc::now())
            .with_context(|| format!("failed to probe worker {}", target.id))?;
        if let Some(detail) = target.liveness.observe(health, Instant::now()) {
            // Activity probing may have taken time; an actual worker report wins.
            report = target.next_report(persisted)?;
            if report.is_none() {
                util::append_line(&target.status, &wake::line(WakeKind::Gone, detail))?;
                report = target.next_report(persisted)?;
            }
        }
    }
    let wake = if let Some(report) = report
        && let Some(meta) = worker::meta::read_meta_if_exists(&target.dir)?
        && meta.generation() == target.generation
    {
        let metadata = report.log.metadata()?;
        let line = render(&format!("{} {}", target.id, report.line));
        Some((
            line,
            Receipt {
                id: target.id.clone(),
                generation: target.generation,
                identity: Identity::from(&metadata),
                end: report.end,
                reset_from: (persisted > metadata.len()).then_some(persisted),
            },
        ))
    } else {
        None
    };
    // A concurrent fork can retain the descriptor until exec, even on an empty poll.
    cursor.unlock()?;
    Ok(wake)
}

#[cfg(test)]
#[path = "workspace_tests.rs"]
mod tests;
