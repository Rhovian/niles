use super::{
    Scope, WatchLog, composer, decide,
    digest::{self, Item},
};
use crate::mux::Target;
use crate::telemetry::ResolvedSession;
use crate::{wait, worker};
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Utc};
use std::{fs::File, time::Instant};
use tokio::sync::{mpsc, oneshot};

pub(crate) struct Nudge {
    tick_started: Instant,
    scope: Scope,
    log: WatchLog,
    items: Vec<Item>,
    delivered: oneshot::Sender<Result<Delivery>>,
}

impl Nudge {
    pub(crate) fn deliver(
        self,
        idle_since: Option<Instant>,
        start: impl FnOnce(String) -> Result<()>,
    ) -> Result<()> {
        let result = match self.claim(idle_since) {
            Ok(Some(_gate)) => {
                let text = digest::text(&self.items);
                start(text.clone())?;
                Ok(Delivery::Sent(text))
            }
            Ok(None) => Ok(Delivery::Deferred),
            Err(err) => Err(err),
        };
        ensure!(self.delivered.send(result).is_ok(), "watcher disconnected");
        Ok(())
    }

    fn claim(&self, idle_since: Option<Instant>) -> Result<Option<File>> {
        if idle_since.is_none_or(|idle| self.tick_started < idle) {
            return Ok(None);
        }
        let Some(gate) = wait::try_delivery_lock(&self.scope.workspace)? else {
            return Ok(None);
        };
        // Wait, send or close may have removed work since the first snapshot.
        // Both snapshots are in worker order. Rebuild on any stale item.
        let snapshot = self.scope.snapshot(|line| self.log.note(line))?;
        let mut pending = snapshot
            .iter()
            .filter_map(|w| decide::report(w, Default::default()));
        Ok(self
            .items
            .iter()
            .all(|item| pending.any(|now| now == *item))
            .then_some(gate))
    }
}

pub(super) enum Delivery {
    Deferred,
    Sent(String),
}

pub(super) struct VisiblePane {
    pub id: String,
    pub screen: String,
}

/// The edge: read worker panes, send lead nudges, and record diagnostics without using stdout.
pub(super) trait Sink {
    fn activity(
        &mut self,
        worker: &worker::WorkerSnapshot,
        now: DateTime<Utc>,
    ) -> Result<ResolvedSession> {
        worker::worker_session(worker, now)
    }
    fn nudge(&mut self, items: &[Item]) -> Result<Delivery>;
    fn has_draft(&mut self) -> Result<bool>;
    fn capture_visible(&mut self, worker: &worker::WorkerSnapshot) -> Result<VisiblePane>;
    fn note(&mut self, line: &str);
}

pub(super) enum Lead {
    Pane {
        target: Target,
        composer: Option<&'static [&'static str]>,
    },
    Headless(mpsc::Sender<Nudge>),
}

pub(super) struct WatchSink<'a> {
    pub(super) lead: &'a Lead,
    pub(super) scope: &'a Scope,
    pub(super) log: &'a WatchLog,
    pub(super) tick_started: Instant,
}

impl Sink for WatchSink<'_> {
    fn has_draft(&mut self) -> Result<bool> {
        let Lead::Pane { target, composer } = self.lead else {
            return Ok(false);
        };
        let (screen, cursor) = self
            .scope
            .server
            .composer(target)
            .context("could not read lead composer")?;
        Ok(composer.is_some_and(|markers| composer::recognize(&screen, cursor, markers)))
    }
    fn nudge(&mut self, items: &[Item]) -> Result<Delivery> {
        match self.lead {
            Lead::Pane { target, .. } => {
                let text = digest::text(items);
                self.scope.server.send_line(target, &text)?;
                Ok(Delivery::Sent(text))
            }
            Lead::Headless(runner) => {
                let (delivered, receipt) = oneshot::channel();
                runner
                    .blocking_send(Nudge {
                        tick_started: self.tick_started,
                        scope: self.scope.clone(),
                        log: self.log.clone(),
                        items: items.to_vec(),
                        delivered,
                    })
                    .context("headless lead disconnected")?;
                receipt.blocking_recv()?
            }
        }
    }

    fn capture_visible(&mut self, worker: &worker::WorkerSnapshot) -> Result<VisiblePane> {
        let server = self.scope.server;
        let meta = worker.metadata()?;
        meta.require_execution()?;
        let (state, _) = meta.resolve_on(server)?;
        let pane = state
            .pane()
            .with_context(|| format!("worker {} pane unavailable: {state}", worker.id))?;
        Ok(VisiblePane {
            id: pane.id.escape_default().to_string(),
            screen: server.capture_visible_pane(&pane.target())?,
        })
    }

    fn note(&mut self, line: &str) {
        self.log.note(line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{self, atomic_write};
    use crate::test_support::{at, remove_workspace, write_worker_meta};
    use crate::watch::tests::{scope, workspace, write_starting_worker};
    use serde_json::{Map, Value, json};
    use std::fs::TryLockError;

    #[test]
    fn submission_excludes_wait_and_senders_until_the_prompt_is_enqueued() -> Result<()> {
        let root = workspace("submit-lock");
        for i in 0..64 {
            write_starting_worker(&root, &format!("job-{i}"), "done: result\n", at(0));
        }
        let workers = store::workers_dir(&root)?;
        let gate = store::open_lock_file(&workers.join("wait.lock"))?;
        let submit = |text: String| {
            assert_eq!(text.matches("reported (done)").count(), 64);
            assert!(matches!(
                gate.try_lock_shared(),
                Err(TryLockError::WouldBlock)
            ));
            Ok(())
        };
        let (delivered, receipt) = oneshot::channel();
        let now = Instant::now();
        let nudge = Nudge {
            tick_started: now,
            items: worker::worker_snapshot(&root)?
                .iter()
                .filter_map(|w| decide::report(w, Default::default()))
                .collect(),
            scope: scope(&root),
            log: WatchLog {
                path: root.join("watch.log"),
            },
            delivered,
        };
        // Contention must defer before reading even the first cursor.
        let first = workers.join("job-0");
        let cursor = first.join("status.cursor");
        atomic_write(&cursor, "incomplete")?;
        let claim = wait::with_worker_change(&first, || nudge.claim(Some(now)))?;
        assert!(claim.is_none());
        atomic_write(&cursor, "")?;
        write_worker_meta(&root, "other", "other-session:niles-other", at(0), None);
        atomic_write(workers.join("other/status.cursor"), "incomplete")?;
        let socket_worker = workers.join("other-socket");
        write_worker_meta(
            &root,
            "other-socket",
            &format!("{}:niles-other-socket", nudge.scope.session),
            at(0),
            None,
        );
        let meta_path = socket_worker.join("meta.json");
        let mut meta = store::read_optional_json::<Map<String, Value>>(&meta_path)?.unwrap();
        meta.extend([("mux_socket".to_owned(), json!("foreign-tmux-socket"))]);
        store::write_json(&meta_path, &meta)?;
        atomic_write(socket_worker.join("status.cursor"), "incomplete")?;
        nudge.deliver(Some(now), submit)?;
        assert!(matches!(receipt.blocking_recv()??, Delivery::Sent(_)));
        remove_workspace(&root)
    }
}
