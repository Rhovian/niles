use crate::mux::{self, Backend, SessionName};
use crate::worker::WorkerSnapshot;
use crate::worker::snapshot::worker_snapshot_for;
use anyhow::{Context, Result};
use camino::{Utf8Path, Utf8PathBuf};

#[derive(Clone)]
pub(super) struct Scope {
    pub(super) workspace: Utf8PathBuf,
    pub(super) server: &'static dyn Backend,
    pub(super) session: SessionName,
}

impl Scope {
    pub(super) fn current(workspace: &Utf8Path) -> Result<Self> {
        let server = mux::backend();
        Ok(Self {
            workspace: workspace.to_owned(),
            server,
            session: server
                .current_session()
                .context("resolve watcher session")?,
        })
    }

    pub(super) fn snapshot(&self, note: impl FnMut(&str)) -> Result<Vec<WorkerSnapshot>> {
        worker_snapshot_for(&self.workspace, self.server, &self.session, note)
    }
}
