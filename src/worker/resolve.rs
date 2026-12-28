use super::meta::{WorkerMeta, read_meta_if_exists};
use super::validation::validate_id;
use crate::mux::{self, Backend, TargetState, WindowTarget, WorkerLookup, WorkerOwner};
use crate::{store, util};
use anyhow::{Context, Result};
use camino::{Utf8Path, Utf8PathBuf};
use std::collections::BTreeMap;

impl WorkerMeta {
    pub(super) fn owner(&self) -> Result<WorkerOwner<'_>> {
        Ok(WorkerOwner {
            project: &self.project,
            launcher: &self.launch,
            id: &self.id,
            generation: self.generation().require_launch()?,
        })
    }

    pub(super) fn display_state(
        &self,
        lookup: &WorkerLookup<'_>,
        target: &WindowTarget,
    ) -> TargetState {
        self.owner()
            .and_then(|owner| lookup(target, owner))
            .unwrap_or_else(unknown)
    }

    pub(crate) fn resolve_on(
        &self,
        server: &dyn mux::Backend,
    ) -> Result<(TargetState, WindowTarget)> {
        let target = self.window_on(server)?;
        Ok((server.target_state(&target, self.owner()?)?, target))
    }
}

pub(super) fn unknown(err: anyhow::Error) -> TargetState {
    TargetState::Unknown {
        error: format!("{err:#}"),
    }
}

/// Scoped to one refresh or preflight. Actions revalidate independently.
#[derive(Default)]
pub(crate) struct Inventories(BTreeMap<mux::ServerKey<'static>, Box<WorkerLookup<'static>>>);

impl Inventories {
    pub(super) fn state(&mut self, meta: &WorkerMeta) -> TargetState {
        self.recorded(meta, &meta.project, &meta.id)
            .map(|(_, state, _)| state)
            .unwrap_or_else(unknown)
    }

    #[cfg(feature = "remote")]
    pub(crate) fn project_state(
        &mut self,
        meta: &WorkerMeta,
        project: &Utf8Path,
        id: &str,
        scope: Option<(&dyn Backend, &mux::SessionName)>,
    ) -> Result<Option<TargetState>> {
        let (server, state, target) = self.recorded(meta, project, id)?;
        Ok(scope
            .is_none_or(|scope| in_session(scope, server, &state, &target))
            .then_some(state))
    }

    pub(super) fn recorded(
        &mut self,
        meta: &WorkerMeta,
        project: &Utf8Path,
        id: &str,
    ) -> Result<(&'static dyn Backend, TargetState, WindowTarget)> {
        let server = owner_server(meta, project, id)?;
        let target = meta.window_on(server)?;
        let lookup = self
            .0
            .entry(mux::server_key(server))
            .or_insert_with(|| server.worker_lookup());
        let state = meta.display_state(lookup.as_ref(), &target);
        Ok((server, state, target))
    }
}

pub(super) fn in_session(
    (owner, session): (&dyn mux::Backend, &mux::SessionName),
    server: &dyn mux::Backend,
    state: &TargetState,
    target: &WindowTarget,
) -> bool {
    mux::same_server(owner, server) && state.location(target).session() == session
}

pub(super) fn action_window(
    meta: &WorkerMeta,
    workspace: &Utf8Path,
    id: &str,
) -> Result<(&'static dyn mux::Backend, TargetState, WindowTarget)> {
    let server = owner_server(meta, workspace, id)?;
    let (state, target) = meta.resolve_on(server)?;
    Ok((server, state, target))
}

fn owner_server(meta: &WorkerMeta, workspace: &Utf8Path, id: &str) -> Result<&'static dyn Backend> {
    anyhow::ensure!(
        meta.project == workspace && meta.id == id,
        "worker metadata ownership mismatch"
    );
    mux::owner(&meta.window, meta.mux_socket.as_deref())
}

pub(super) fn live_record(
    project: &Utf8Path,
    id: &str,
) -> Result<Option<(Utf8PathBuf, WorkerMeta)>> {
    let Some(dir) = store::worker_location(project, id)? else {
        return Ok(None);
    };
    Ok(read_meta_if_exists(&dir)?.map(|meta| (dir, meta)))
}

pub(crate) fn resolve_worker(id: &str) -> Result<Utf8PathBuf> {
    resolve_worker_if_exists(id)?.with_context(|| format!("unknown worker id '{id}'"))
}

pub(super) fn resolve_worker_if_exists(id: &str) -> Result<Option<Utf8PathBuf>> {
    validate_id(id)?;
    store::worker_location(&util::current_dir_utf8()?, id)
}

pub(super) fn no_live_worker_message(id: &str) -> String {
    match latest_archive(id) {
        Ok(Some(archive)) => format!("no live worker '{id}'; latest archive: {archive}"),
        Ok(None) => format!("no live worker '{id}'"),
        Err(err) => format!("no live worker '{id}'; failed to inspect archives: {err}"),
    }
}

pub(super) fn latest_archive(id: &str) -> Result<Option<Utf8PathBuf>> {
    Ok(store::latest_worker_archive(&util::current_dir_utf8()?, id)?.map(|(_, path)| path))
}
