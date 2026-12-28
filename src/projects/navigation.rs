use super::{
    ownership::{Candidate, Resolution},
    status::ForegroundSession,
};
use super::{registry, rows, snapshot::LiveProject, windows::LEAD_WINDOW};
use crate::diagnostics::{self, Cause, Context, Operation};
use crate::harness::Execution;
use crate::mux::TargetState;
use crate::skills::SkillName;
use crate::telemetry::SessionState;
use crate::worker;
use anyhow::Result;
use camino::Utf8PathBuf;
use serde::{Serialize, Serializer};

#[derive(Serialize)]
pub(crate) struct Project {
    name: String,
    #[serde(serialize_with = "serialize_state")]
    state: rows::State,
    workers: Vec<Worker>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lead_state: Option<AgentState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_error: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target_unavailable: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_target: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    session_candidates: Vec<Candidate>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Worker {
    Readable {
        generation: uuid::Uuid,
        model: String,
        id: String,
        skill: SkillName,
        lost: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        state: Option<AgentState>,
    },
    Unreadable {
        id: String,
        error: &'static str,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum AgentState {
    Working,
    Starting,
    Idle,
    Waiting,
}

pub(crate) fn collect_for(allows: impl Fn(&str) -> bool) -> Result<Vec<Project>> {
    Ok(records(allows, None)?
        .into_iter()
        .map(|(project, _)| project)
        .collect())
}

pub(crate) fn sessions_for(allows: impl Fn(&str) -> bool) -> Result<Vec<ForegroundSession>> {
    Ok(records(allows, None)?
        .into_iter()
        .filter_map(|(_, session)| session)
        .collect())
}

pub(crate) struct WorkerAttention {
    pub generation: uuid::Uuid,
    pub project: String,
    pub id: String,
    pub dir: Utf8PathBuf,
}

#[derive(Default)]
pub(crate) struct PushSessions {
    pub leads: Vec<ForegroundSession>,
    pub workers: Vec<WorkerAttention>,
}

pub(crate) fn push_sessions() -> Result<PushSessions> {
    let mut sessions = PushSessions::default();
    for (_, lead) in records(|_| true, Some(&mut sessions.workers))? {
        sessions.leads.extend(lead);
    }
    Ok(sessions)
}

type Record = (Project, Option<ForegroundSession>);
fn records(
    allows: impl Fn(&str) -> bool,
    mut attention: Option<&mut Vec<WorkerAttention>>,
) -> Result<Vec<Record>> {
    let mut inventories = worker::Inventories::default();
    let mut records = Vec::new();
    for entry in registry::entries()?
        .into_iter()
        .filter(|entry| allows(entry.name.as_str()))
    {
        let now = chrono::Utc::now();
        let mut session_candidates = Vec::new();
        let (live, cause) = if entry.path.is_dir() {
            match LiveProject::observe(&entry, now, None) {
                Ok(Resolution::Owned(live)) => (Some(live), None),
                Ok(Resolution::Absent) => (None, None),
                Ok(Resolution::Ambiguous(conflict)) => {
                    session_candidates = conflict;
                    (None, Some(Cause::AmbiguousOwnership))
                }
                Err(error) => (None, Some(Cause::from_error(&error))),
            }
        } else {
            (None, None)
        };
        diagnostics::observe(
            Operation::RemoteProject,
            Context::project(&entry.path),
            cause,
        );
        let session_error =
            cause.map(|_| "session metadata is unreadable or ownership is unavailable");
        let session = entry.name.session()?;
        let scope = live.as_ref().map(|live| (live.server, &session));
        let mut worker_count = 0usize;
        let mut workers = Vec::new();
        let mut working = false;
        let snapshots = worker::snapshot::metadata_snapshot(&entry.path)?;
        for snapshot in snapshots {
            let meta = match snapshot.meta {
                Some(meta) => meta,
                None => {
                    workers.push(Worker::Unreadable {
                        id: snapshot.id,
                        error: "worker metadata is unreadable",
                    });
                    continue;
                }
            };
            // Count scoped records unless absence is confirmed. Foreign and
            // unreadable metadata cannot establish session membership.
            let state = match inventories.project_state(&meta, &entry.path, &snapshot.id, scope) {
                Ok(None) => continue,
                Ok(Some(state)) => {
                    worker_count = worker_count.saturating_add(usize::from(!state.is_gone()));
                    state
                }
                Err(error) => TargetState::Unknown {
                    error: format!("{error:#}"),
                },
            };
            if matches!(state, TargetState::Unknown { .. }) {
                workers.push(Worker::Unreadable {
                    id: snapshot.id,
                    error: "worker target is unavailable",
                });
                continue;
            }
            let worker::meta::Generation::Launch(generation) = meta.generation() else {
                workers.push(Worker::Unreadable {
                    id: snapshot.id,
                    error: "worker has no launch UUID",
                });
                continue;
            };
            let lost = state.is_gone();
            let activity = if lost {
                None
            } else {
                let activity = worker::usage::meta_session(&meta, now, Some(&state));
                diagnostics::observe_result(
                    Operation::RemoteWorker,
                    Context::session(&entry.path, &snapshot.id),
                    &activity,
                );
                match activity {
                    Ok(record) => Some(record.state),
                    Err(_) => None,
                }
            };
            working |= activity == Some(SessionState::Working);
            if activity == Some(SessionState::NeedsAttention)
                && meta.execution.is_some_and(Execution::allows_attention)
                && let Some(attention) = &mut attention
            {
                attention.push(WorkerAttention {
                    generation,
                    project: entry.name.as_str().to_owned(),
                    id: snapshot.id.clone(),
                    dir: snapshot.worker_dir,
                });
            }
            workers.push(Worker::Readable {
                generation,
                id: snapshot.id,
                model: match meta.model {
                    Some(model) => model,
                    None => meta.agent,
                },
                skill: meta.skill,
                lost,
                state: activity.map(agent_state),
            });
        }
        workers.sort_by_key(|worker| match worker {
            Worker::Readable { lost, .. } => u8::from(*lost),
            Worker::Unreadable { .. } => 2,
        });
        let lead_activity = live
            .as_ref()
            .map_or(SessionState::Unknown, LiveProject::lead_state);
        let state = if let Some(live) = &live {
            live.state(working)
        } else if let Some(cause) = cause {
            rows::State::Unavailable(cause)
        } else if !entry.path.is_dir() {
            rows::State::Missing
        } else {
            rows::State::NotRunning
        };
        let lead_state = live
            .as_ref()
            .filter(|live| live.windows.iter().any(|window| window.name == LEAD_WINDOW))
            .map(|_| match lead_activity {
                SessionState::Working => AgentState::Working,
                SessionState::Starting => AgentState::Starting,
                SessionState::Waiting | SessionState::NeedsAttention | SessionState::Unknown => {
                    AgentState::Waiting
                }
            });
        let waiting = lead_activity.displayed() == SessionState::Waiting;
        let session_target = live.as_ref().map(|live| live.candidate.id.clone());
        let foreground = live.and_then(|live| {
            live.lead.map(|meta| ForegroundSession {
                project: entry.name.as_str().to_owned(),
                server: live.server,
                meta,
                waiting,
                worker_count,
            })
        });
        let project = Project {
            name: entry.name.as_str().to_owned(),
            target_unavailable: matches!(state, rows::State::Unavailable(_)).then_some(true),
            state,
            workers,
            lead_state,
            session_error,
            session_target,
            session_candidates,
        };
        records.push((project, foreground));
    }
    records.sort_by_key(|(project, _)| rows::sort_key(&project.state));
    Ok(records)
}

fn agent_state(state: SessionState) -> AgentState {
    match state {
        SessionState::Working => AgentState::Working,
        SessionState::Starting => AgentState::Starting,
        SessionState::Waiting | SessionState::NeedsAttention | SessionState::Unknown => {
            AgentState::Idle
        }
    }
}

fn serialize_state<S: Serializer>(state: &rows::State, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(match state {
        rows::State::Missing => "missing",
        rows::State::NotRunning | rows::State::Unavailable(_) => "not running",
        rows::State::Running => "running",
        rows::State::Starting => "starting",
        rows::State::Waiting(_) => "waiting",
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn projects_expose_all_states_and_worker_activity_without_private_details() {
        for (state, label) in [
            (rows::State::Missing, "missing"),
            (rows::State::NotRunning, "not running"),
            (rows::State::Running, "running"),
            (rows::State::Starting, "starting"),
            (rows::State::Waiting(None), "waiting"),
            (rows::State::Waiting(Some(chrono::Utc::now())), "waiting"),
        ] {
            let project = Project {
                name: "demo".into(),
                state,
                workers: Vec::new(),
                lead_state: None,
                session_error: None,
                target_unavailable: None,
                session_target: None,
                session_candidates: Vec::new(),
            };
            assert_eq!(
                serde_json::to_value(project).unwrap(),
                json!({"name":"demo", "state":label, "workers":[]})
            );
        }
        for (activity, expected) in [
            (SessionState::Working, "working"),
            (SessionState::Starting, "starting"),
            (SessionState::Unknown, "idle"),
            (SessionState::Waiting, "idle"),
            (SessionState::NeedsAttention, "idle"),
        ] {
            assert_eq!(
                serde_json::to_value(agent_state(activity)).unwrap(),
                json!(expected),
                "activity {activity:?}"
            );
        }
    }
}
