use super::{WatchLog, composer};
use crate::mux::{self, Target};
use crate::telemetry::ResolvedSession;
use crate::worker;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};

/// The edge: read worker panes, send lead nudges, and record diagnostics without using stdout.
pub(super) trait Sink {
    fn activity(
        &mut self,
        worker: &worker::WorkerSnapshot,
        now: DateTime<Utc>,
    ) -> Result<ResolvedSession> {
        worker::worker_session(worker, now)
    }
    fn nudge(&mut self, text: &str) -> Result<()>;
    fn has_draft(&mut self) -> Result<bool>;
    fn capture_visible(&mut self, target: &Target) -> Result<String>;
    fn note(&mut self, line: &str);
}

pub(super) struct WatchSink {
    pub(super) target: Target,
    pub(super) log: WatchLog,
    pub(super) composer: Option<&'static [&'static str]>,
}

impl Sink for WatchSink {
    fn has_draft(&mut self) -> Result<bool> {
        let (screen, cursor) = mux::backend()
            .composer(&self.target)
            .context("could not read lead composer")?;
        Ok(self
            .composer
            .is_some_and(|markers| composer::recognize(&screen, cursor, markers)))
    }
    fn nudge(&mut self, text: &str) -> Result<()> {
        // Deliberately not `nudge_line` or a hand-rolled send-keys: `send_line` is the one place
        // that knows how to confirm a submit took, and a nudge that silently sat in the lead's
        // composer is the failure this whole feature exists to avoid.
        mux::backend().send_line(&self.target, text)
    }

    fn capture_visible(&mut self, target: &Target) -> Result<String> {
        mux::backend().capture_visible_pane(target)
    }

    fn note(&mut self, line: &str) {
        self.log.note(line);
    }
}
