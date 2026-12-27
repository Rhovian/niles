use super::meta::{WorkerMeta, read_meta_if_exists};
use super::validation::validate_id;
use crate::mux::{self, TargetState, WindowTarget};
use crate::{store, util};
use anyhow::{Context, Result};
use camino::{Utf8Path, Utf8PathBuf};

pub(super) fn window_state(meta: &WorkerMeta) -> TargetState {
    let server = mux::backend();
    meta.local_window()
        .and_then(|target| server.target_state(&target, &meta.project, &meta.id))
        .unwrap_or_else(|err| TargetState::Unknown {
            error: format!("{err:#}"),
        })
}

pub(super) fn in_session(
    (owner, session): (&dyn mux::Backend, &mux::SessionName),
    server: &dyn mux::Backend,
    state: &TargetState,
    target: &WindowTarget,
) -> bool {
    mux::same_server(owner, server)
        && target.session() == session
        && !matches!(state, TargetState::OrphanRecovered { actual } if actual.session() != session)
}

#[cfg(feature = "remote")]
pub(crate) fn project_window_state(
    meta: &WorkerMeta,
    project: &Utf8Path,
    id: &str,
    scope: Option<(&dyn mux::Backend, &mux::SessionName)>,
) -> Option<TargetState> {
    match action_window(meta, project, id) {
        Ok((server, state, target)) => scope
            .is_none_or(|scope| in_session(scope, server, &state, &target))
            .then_some(state),
        Err(error) => Some(TargetState::Unknown {
            error: format!("{error:#}"),
        }),
    }
}

pub(super) fn owned_window(meta: &WorkerMeta) -> Result<(&'static dyn mux::Backend, WindowTarget)> {
    let server = mux::owner(&meta.window, meta.mux_socket.as_deref())?;
    Ok((server, WindowTarget::parse_on(server, &meta.window)?))
}

pub(super) fn action_window(
    meta: &WorkerMeta,
    workspace: &Utf8Path,
    id: &str,
) -> Result<(&'static dyn mux::Backend, TargetState, WindowTarget)> {
    anyhow::ensure!(
        meta.project == workspace && meta.id == id,
        "worker metadata ownership mismatch"
    );
    if !mux::has_recorded_connection(&meta.window, meta.mux_socket.as_deref()) {
        let mut servers = mux::tmux_connections()?;
        let first = servers.next().context("no tmux connection configured")?;
        let target = WindowTarget::parse_on(first, &meta.window)?;
        if let Some(next) = servers.next() {
            let mut owner = None;
            for server in [first, next].into_iter().chain(servers) {
                let state = server.action_target_state(&target, workspace, id)?;
                match state {
                    TargetState::Live
                    | TargetState::PaneExited
                    | TargetState::OrphanRecovered { .. } => {
                        anyhow::ensure!(
                            owner.is_none(),
                            "ambiguous tmux ownership for worker {id}"
                        );
                        owner = Some((server, state, target.clone()));
                    }
                    TargetState::Unknown { error } => anyhow::bail!("{error}"),
                    TargetState::LaunchPending { .. }
                    | TargetState::WindowDead
                    | TargetState::OrphanGone => {}
                }
            }
            return owner.with_context(|| format!("missing tmux socket ownership for worker {id}"));
        }
    }
    let (server, target) = owned_window(meta)?;
    let state = server.action_target_state(&target, workspace, id)?;
    Ok((server, state, target))
}

pub(crate) fn resolve_worker(id: &str) -> Result<Utf8PathBuf> {
    resolve_worker_if_exists(id)?.with_context(|| format!("unknown worker id '{id}'"))
}

pub(super) fn resolve_worker_if_exists(id: &str) -> Result<Option<Utf8PathBuf>> {
    validate_id(id)?;
    store::worker_location(&util::current_dir_utf8()?, id)
}

pub(super) fn resolve_live_worker_if_exists(id: &str) -> Result<Option<Utf8PathBuf>> {
    let Some(worker_dir) = resolve_worker_if_exists(id)? else {
        return Ok(None);
    };
    Ok(read_meta_if_exists(&worker_dir)?
        .is_some()
        .then_some(worker_dir))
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
