#[cfg(feature = "remote")]
use crate::diagnostics::{self, Context as DiagnosticContext, Operation};
#[cfg(feature = "remote")]
use crate::harness::Execution;
use crate::mux::{self, TargetState};
use crate::skills::SkillName;
use crate::store;
#[cfg(feature = "remote")]
use crate::telemetry::transcript::{Opening, TranscriptSource};
use crate::telemetry::{SessionState, Usage};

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
pub(crate) mod retained;
#[cfg(feature = "remote")]
pub(crate) use resolve::Inventories;
mod skills;
pub(crate) mod snapshot;
mod spawn;
mod stage;
pub(crate) mod usage;
mod validation;
mod worktree;

pub(crate) use archive::UNPUBLISHED;
pub use close::worker_close;
pub(crate) use close::{close_owned_worker, reserve_empty_session};
pub(crate) use gates::gate_log;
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
pub(crate) use stage::Round as GateRound;
pub(crate) use usage::lead_session;
pub use usage::usage;
pub(crate) use usage::worker_session;
pub(crate) use validation::{validate_id, validate_task_label};
pub use worktree::SpawnTree;
pub(crate) use worktree::remove_project_worktrees;
#[cfg(test)]
pub(crate) use worktree::{checkout, create_or_join, git};

pub(crate) struct StatusWorker {
    pub launch: PublishedWorker,
    pub skill: SkillName,
    pub target: TargetState,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub usage: Option<Usage>,
    pub state: SessionState,
}

pub(crate) fn status_workers(
    workspace: &camino::Utf8Path,
    server: &dyn mux::Backend,
    session: &mux::SessionName,
) -> anyhow::Result<Vec<StatusWorker>> {
    let lookup = server.worker_lookup();
    let mut workers = Vec::new();
    for worker in snapshot::metadata_snapshot(workspace)? {
        let Some(meta) = &worker.meta else { continue };
        let Ok(recorded) = meta.window_on(server) else {
            continue;
        };
        let state = meta.display_state(lookup.as_ref(), &recorded);
        if state.location(&recorded).session() != session {
            continue;
        }
        let Some((meta, record)) = usage::current_session(&worker, &state)? else {
            continue;
        };
        workers.push(StatusWorker {
            skill: meta.skill.clone(),
            target: state,
            created_at: meta.created_at,
            usage: record.usage,
            state: record.state,
            launch: PublishedWorker {
                generation: meta.generation(),
                id: worker.id,
                worker_dir: worker.worker_dir,
            },
        });
    }
    Ok(workers)
}

/// Label only proven worker panes, without reading activity or logs.
pub(crate) fn window_labels(workspace: &camino::Utf8Path) -> anyhow::Result<Vec<(String, String)>> {
    let server = mux::backend();
    let lookup = server.worker_lookup();
    let mut labels = Vec::new();
    for entry in store::worker_locations(workspace)? {
        if let Some(meta) = meta::read_meta_if_exists(&entry.worker_dir)?
            && let Ok(recorded) = meta.window_on(server)
            && let Ok(owner) = meta.owner()
            && let Ok(state) = lookup(&recorded, owner)
            && let Some(pane) = state.pane()
        {
            labels.push((entry.id, pane.window_id.clone()));
        }
    }
    Ok(labels)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PublishedWorker {
    pub(crate) id: String,
    pub(crate) worker_dir: camino::Utf8PathBuf,
    pub(crate) generation: meta::Generation,
}

impl PublishedWorker {
    pub(crate) fn view_target(
        &self,
        project: &camino::Utf8Path,
        session: &mux::SessionName,
    ) -> anyhow::Result<mux::Target> {
        let stale = mux::OwnershipError::StaleWorker;
        let (_, meta) = resolve::live_record(project, &self.id)?.ok_or(stale)?;
        anyhow::ensure!(meta.generation() == self.generation, stale);
        meta.require_execution()?;
        let (state, recorded) = meta.resolve_on(mux::backend())?;
        anyhow::ensure!(state.location(&recorded).session() == session, stale);
        state
            .pane()
            .map(mux::WorkerPane::target)
            .ok_or_else(|| stale.into())
    }
}

#[cfg(feature = "remote")]
impl PublishedWorker {
    pub(crate) fn find(
        project: &camino::Utf8Path,
        id: &str,
        generation: uuid::Uuid,
    ) -> anyhow::Result<Option<Self>> {
        if validate_id(id).is_err() {
            return Ok(None);
        }
        let Some((worker_dir, meta)) = resolve::live_record(project, id)? else {
            return Ok(None);
        };
        let generation = meta::Generation::Launch(generation);
        anyhow::ensure!(
            meta.generation() == generation,
            mux::OwnershipError::StaleWorker
        );
        Ok(Some(Self {
            generation,
            id: id.to_owned(),
            worker_dir,
        }))
    }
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
    let window = resolve::Inventories::default().state(&meta);
    if matches!(window, TargetState::LaunchPending { .. }) {
        return Ok(Some(WaitHealth::Unknown));
    }
    if window.is_gone() {
        return Ok(Some(WaitHealth::Gone));
    }
    let activity = usage::meta_session(&meta, now, Some(&window))?;
    // A failed probe must abort the batch before wait can acknowledge any report.
    activity.blocker?;
    Ok(Some(match activity.state {
        SessionState::Waiting => WaitHealth::Idle,
        SessionState::NeedsAttention => WaitHealth::NeedsAttention,
        SessionState::Starting | SessionState::Working => WaitHealth::Running,
        SessionState::Unknown => WaitHealth::Unknown,
    }))
}

#[cfg(feature = "remote")]
pub(crate) struct ChatTarget {
    pub execution: Option<Execution>,
    pub transcript: TranscriptSource,
    pub window: Option<(&'static dyn mux::Backend, mux::Target)>,
}

#[cfg(feature = "remote")]
pub(crate) fn chat_target(
    worker: &PublishedWorker,
    workspace: &camino::Utf8Path,
    scope: Option<(&dyn mux::Backend, &mux::SessionName)>,
) -> anyhow::Result<Option<ChatTarget>> {
    let id = worker.id.as_str();
    let Some(meta) = meta::read_meta_if_exists(&worker.worker_dir)? else {
        return Ok(None);
    };
    anyhow::ensure!(
        meta.project == workspace && meta.id == id,
        "worker metadata ownership mismatch"
    );
    anyhow::ensure!(
        meta.generation() == worker.generation,
        mux::OwnershipError::StaleWorker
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
        Ok((server, TargetState::Live { pane } | TargetState::OrphanRecovered { pane, .. }, _)) => {
            Some((server, pane.target()))
        }
        Ok(_) | Err(_) => None,
    };
    Ok(Some(ChatTarget {
        execution: meta.execution,
        transcript: TranscriptSource {
            opening: Opening::Worker(meta.launch_id(), worker.worker_dir.clone()),
            workspace: meta.agent_dir().to_owned(),
            link: meta.session_link,
            created_at: meta.created_at,
        },
        window,
    }))
}
