use super::meta::LaunchPhase;
use super::resolve::Inventories;
use super::snapshot::{WorkerSnapshot, worker_snapshot};
use crate::commands::Output;
use crate::mux::TargetState;
use crate::skills::SkillName;
use crate::telemetry::SessionState;
use crate::util::current_dir_utf8;
use crate::watch;
use anyhow::{Context, Result};
use camino::Utf8PathBuf;
use chrono::{DateTime, Utc};
use serde::Serialize;
use std::io::{self, Write};

/// Lists the workspace's live workers and their recorded state.
///
/// Every fact comes from [`worker_snapshot`], which is also what the watcher reads: a listing that
/// enumerated workers its own way would be a second answer to "which workers are live", and the
/// two would drift.
pub fn workers(output: &mut Output<'_>) -> Result<WorkersOutput> {
    let snapshots = worker_snapshot(&current_dir_utf8()?)?;
    for worker in &snapshots {
        if let Some(error) = &worker.read_error {
            writeln!(
                output.err,
                "worker {} metadata is unreadable: {error}",
                worker.id
            )?;
        }
    }
    let mut inventories = Inventories::default();
    let workers = snapshots
        .iter()
        .map(|worker| WorkerOutput::read(worker, &mut inventories))
        .collect::<Result<Vec<_>>>()?;
    Ok(WorkersOutput { workers })
}

pub(crate) fn print_json(value: &impl Serialize) -> Result<()> {
    let stdout = io::stdout();
    let mut output = stdout.lock();
    serde_json::to_writer(&mut output, value).context("failed to serialize JSON")?;
    writeln!(output).context("failed to write JSON")
}

#[derive(Serialize)]
pub(crate) struct WorkersOutput {
    workers: Vec<WorkerOutput>,
}

#[derive(Serialize)]
struct WorkerOutput {
    id: String,
    generation: Option<uuid::Uuid>,
    phase: Phase,
    skill: Option<SkillName>,
    agent: Option<String>,
    tree: Option<Utf8PathBuf>,
    task_label: Option<String>,
    started_at: Option<DateTime<Utc>>,
    window: Option<TargetState>,
    wake: Option<WakeState>,
    last_status: Option<String>,
    state: Option<SessionState>,
    checkin: Option<CheckinOutput>,
    error: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum Phase {
    Legacy,
    Unreadable,
    Exited,
    #[serde(untagged)]
    Launch(LaunchPhase),
}

impl WorkerOutput {
    fn read(worker: &WorkerSnapshot, inventories: &mut Inventories) -> Result<Self> {
        let meta = worker.meta.as_ref();
        let wake = match meta {
            Some(_) if worker.has_pending_wake() => Some(WakeState::Pending),
            Some(_) => Some(WakeState::Clear),
            None => None,
        };
        // A corrupt sidecar must not obscure a metadata failure or imply ownership.
        let checkin = meta
            .map(|_| watch::Checkin::read(&worker.worker_dir))
            .transpose()?
            .flatten()
            .map(|checkin| CheckinOutput {
                deadline: checkin.deadline,
            });

        let window = meta.map(|meta| inventories.state(meta));
        let (state, error) = match meta {
            None => (None, worker.read_error.clone()),
            Some(meta) => match super::usage::meta_session(meta, Utc::now(), window.as_ref()) {
                Ok(activity) => (
                    Some(super::usage::displayed_state(
                        activity.state,
                        meta.execution,
                    )),
                    worker
                        .read_error
                        .clone()
                        .or_else(|| activity.transcript_error()),
                ),
                Err(err) => (None, Some(format!("failed to read activity: {err:#}"))),
            },
        };
        let phase = match meta {
            None => Phase::Unreadable,
            Some(_) if worker.exited => Phase::Exited,
            Some(meta) => meta
                .identity
                .map_or(Phase::Legacy, |identity| Phase::Launch(identity.phase)),
        };
        Ok(Self {
            id: worker.id.clone(),
            generation: meta.and_then(|meta| meta.launch_id()),
            phase,
            skill: meta.map(|meta| meta.skill.clone()),
            agent: meta.map(|meta| meta.agent.clone()),
            tree: meta
                .and_then(|meta| meta.tree.as_ref())
                .map(|tree| tree.path().to_owned()),
            task_label: meta.and_then(|meta| meta.task_label.clone()),
            started_at: meta.map(|meta| meta.created_at),
            window,
            wake,
            last_status: meta.and(worker.last_status.clone()),
            state,
            checkin,
            error,
        })
    }
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum WakeState {
    Pending,
    Clear,
}

#[derive(Serialize)]
struct CheckinOutput {
    deadline: DateTime<Utc>,
}
