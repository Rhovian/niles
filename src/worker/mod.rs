#[cfg(feature = "remote")]
use crate::diagnostics::{self, Context as DiagnosticContext, Operation};
use crate::mux::{self, TargetState, WindowTarget};
use crate::skills::SkillName;
use crate::store;
#[cfg(feature = "remote")]
use crate::telemetry::transcript::TranscriptSource;
use crate::telemetry::{SessionState, Usage};
#[cfg(feature = "remote")]
use anyhow::Context;

pub(crate) mod agent_status;
mod archive;
mod close;
mod gates;
mod handoff;
mod list;
pub(crate) mod meta;
pub(crate) mod pane;
mod quarantine;
mod report;
mod resolve;
#[cfg(feature = "remote")]
pub(crate) use resolve::project_window_state;
mod skills;
pub(crate) mod snapshot;
mod spawn;
mod stage;
pub(crate) mod usage;
mod validation;
mod worktree;

pub(crate) use close::close_owned_worker;
pub use close::worker_close;
pub(crate) use list::{print_json, workers};
pub(crate) use pane::DEFAULT_PEEK_LINES;
pub use pane::{peek, send};
pub(crate) use quarantine::quarantine;
pub use report::report;
pub(crate) use resolve::resolve_worker as worker_dir;
pub(crate) use skills::skill_workspace;
#[cfg(test)]
pub(crate) use snapshot::worker_snapshot;
pub(crate) use snapshot::{ActionableWake, WorkerSnapshot, status_log_len};
pub(crate) use spawn::Spawned;
pub use spawn::{Assignment, SpawnTask, spawn};
pub(crate) use usage::lead_session;
pub use usage::usage;
pub(crate) use usage::worker_session;
pub(crate) use validation::{validate_id, validate_task_label};
pub use worktree::SpawnTree;
#[cfg(test)]
pub(crate) use worktree::{checkout, create_or_join, git};
pub(crate) use worktree::{remove_project_worktrees, trashed_worktrees};

pub(crate) struct StatusWorker {
    pub id: String,
    pub skill: SkillName,
    pub window: String,
    pub recorded_socket: Option<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub usage: Option<Usage>,
    pub state: SessionState,
}

impl StatusWorker {
    pub(crate) fn window_in(
        &self,
        server: &dyn mux::Backend,
        session: &mux::SessionName,
    ) -> Option<WindowTarget> {
        let Ok(window) = WindowTarget::parse_on(server, &self.window) else {
            return None;
        };
        (window.session() == session
            && mux::socket_matches(server, self.recorded_socket.as_deref()))
        .then_some(window)
    }
}

pub(crate) fn status_workers(workspace: &camino::Utf8Path) -> anyhow::Result<Vec<StatusWorker>> {
    let mut workers = Vec::new();
    for worker in snapshot::metadata_snapshot(workspace)? {
        if worker.meta.is_none() {
            continue;
        }
        let Some((meta, record)) = usage::current_session(&worker)? else {
            continue;
        };
        workers.push(StatusWorker {
            skill: meta.skill.clone(),
            window: meta.window.clone(),
            recorded_socket: meta.mux_socket.clone(),
            created_at: meta.created_at,
            usage: record.usage,
            state: record.state,
            id: worker.id,
        });
    }
    Ok(workers)
}

/// Live worker directory identities and their recorded windows, without activity or logs.
pub(crate) fn window_labels(workspace: &camino::Utf8Path) -> anyhow::Result<Vec<(String, String)>> {
    let mut labels = Vec::new();
    for entry in store::worker_locations(workspace)? {
        if let Some(meta) = meta::read_meta_if_exists(&entry.worker_dir)?
            && meta.local_window().is_ok()
        {
            labels.push((entry.id, meta.window));
        }
    }
    Ok(labels)
}

pub(crate) struct PublishedWorker {
    pub(crate) id: String,
    pub(crate) worker_dir: camino::Utf8PathBuf,
    pub(crate) generation: meta::Generation,
}

/// Worker directories whose metadata is present and readable.
pub(crate) fn live_worker_locations(
    workspace: &camino::Utf8Path,
) -> anyhow::Result<Vec<PublishedWorker>> {
    let mut live = Vec::new();
    for worker in snapshot::metadata_snapshot(workspace)? {
        live.push(PublishedWorker {
            generation: worker.metadata()?.generation(),
            id: worker.id,
            worker_dir: worker.worker_dir,
        });
    }
    Ok(live)
}

#[derive(Clone, Copy)]
pub(crate) enum WaitHealth {
    Gone,
    Idle,
    NeedsAttention,
    Running,
    Unknown,
}

pub(crate) fn wait_health(
    dir: &camino::Utf8Path,
    now: chrono::DateTime<chrono::Utc>,
) -> anyhow::Result<Option<WaitHealth>> {
    let Some(meta) = meta::read_meta_if_exists(dir)? else {
        return Ok(None);
    };
    let window = resolve::window_state(&meta);
    if matches!(window, TargetState::LaunchPending { .. }) {
        return Ok(Some(WaitHealth::Unknown));
    }
    if window.is_gone() {
        return Ok(Some(WaitHealth::Gone));
    }
    let mut snapshot = WorkerSnapshot::new(meta.id.clone(), dir.to_path_buf(), None);
    snapshot.meta = Some(meta);
    Ok(Some(match worker_session(&snapshot, now)?.state {
        SessionState::Waiting => WaitHealth::Idle,
        SessionState::NeedsAttention => WaitHealth::NeedsAttention,
        SessionState::Starting | SessionState::Working => WaitHealth::Running,
        SessionState::Unknown => WaitHealth::Unknown,
    }))
}

#[cfg(feature = "remote")]
pub(crate) fn location(
    project: &camino::Utf8Path,
    id: &str,
) -> anyhow::Result<Option<camino::Utf8PathBuf>> {
    if validation::validate_id(id).is_err() {
        return Ok(None);
    }
    let Some(dir) = store::worker_location(project, id)? else {
        return Ok(None);
    };
    Ok(meta::meta_path(&dir).try_exists()?.then_some(dir))
}

#[cfg(feature = "remote")]
pub(crate) struct ChatTarget {
    pub transcript: TranscriptSource,
    pub window: Option<(&'static dyn mux::Backend, WindowTarget)>,
}

#[cfg(feature = "remote")]
pub(crate) fn chat_target(
    dir: &camino::Utf8Path,
    workspace: &camino::Utf8Path,
    id: &str,
    scope: Option<(&dyn mux::Backend, &mux::SessionName)>,
) -> anyhow::Result<Option<ChatTarget>> {
    let Some(meta) = meta::read_meta_if_exists(dir)? else {
        return Ok(None);
    };
    anyhow::ensure!(
        meta.project == workspace && meta.id == id,
        "worker metadata ownership mismatch"
    );
    let resolved = resolve::action_window(&meta, workspace, id);
    diagnostics::observe_result(
        Operation::WorkerChatTarget,
        DiagnosticContext::session(workspace, id),
        &resolved,
    );
    if let Some(scope) = scope {
        let (server, state, target) = resolved.as_ref().map_err(|error| {
            anyhow::anyhow!("{error:#}").context(mux::OwnershipError::Unavailable)
        })?;
        anyhow::ensure!(
            resolve::in_session(scope, *server, state, target),
            mux::OwnershipError::Unavailable
        );
    }
    let window = match resolved {
        Ok((server, TargetState::Live, target)) => Some((server, target)),
        Ok((server, TargetState::OrphanRecovered { actual }, _)) => Some((server, actual)),
        Ok(_) | Err(_) => None,
    };
    Ok(Some(ChatTarget {
        transcript: TranscriptSource {
            generation: meta.launch_id(),
            workspace: meta.agent_dir().to_owned(),
            needle: meta::report_path(meta.brief.parent().context("worker brief has no parent")?),
            link: meta.session_link,
            created_at: meta.created_at,
        },
        window,
    }))
}
