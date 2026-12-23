use super::{registry::Entry, rows::State, snapshot::LiveProject, status::Segment};
use crate::mux::{self, Backend, PaneLaunch, SessionName};
use crate::skills::SkillName;
use crate::telemetry::{SessionState, Usage};
use crate::{session, theme, worker};
use anyhow::Result;
use camino::Utf8Path;
use chrono::{DateTime, Utc};

/// The lead's window in every project session.
pub(super) const LEAD_WINDOW: &str = "niles";

pub(super) fn current_lead(
    server: &dyn Backend,
    session: &SessionName,
    project: &Utf8Path,
) -> Result<Option<session::SessionMeta>> {
    let Some(meta) = session::latest_lead(project)? else {
        return Ok(None);
    };
    let Some(pane) = meta.lead_pane.as_deref() else {
        return Ok(None);
    };
    if meta.workspace != project
        || meta
            .mux_socket
            .as_deref()
            .is_some_and(|id| server.recorded_socket_id() != Some(id))
        || mux::Target::pane_on(server, pane).is_err()
    {
        return Ok(None);
    }
    let target = mux::WindowTarget::new(session.clone(), LEAD_WINDOW)?;
    let matches = match server.live_pane(&target, pane)? {
        Some(PaneLaunch::Stable) => true,
        Some(PaneLaunch::Marked(id)) => meta.lead_launch.as_deref() == Some(id.as_str()),
        Some(PaneLaunch::Legacy { session_created }) => {
            meta.lead_launch.is_none() && meta.created_at.timestamp() >= session_created
        }
        None => false,
    };
    Ok(matches.then_some(meta))
}

pub(super) enum WindowKind {
    Lead,
    Worker(String, SkillName),
    Plain,
}

impl WindowKind {
    pub(super) fn worker_id(&self) -> Option<&str> {
        match self {
            Self::Worker(id, _) => Some(id),
            Self::Lead | Self::Plain => None,
        }
    }
}

/// One window of a session and the agent it holds. The status bar and the explorer both read
/// windows through this, so they can't disagree about what a window is.
pub(super) struct AgentWindow {
    pub name: String,
    pub kind: WindowKind,
    /// Labelled by skill alone; each reader adds its own context.
    pub segment: Segment,
}

pub(super) struct SessionAgents {
    pub windows: Vec<AgentWindow>,
    /// Ids of live workers whose recorded window is not in the session.
    pub lost: Vec<(String, SkillName)>,
}

pub(super) fn session_agents(
    entry: &Entry,
    live: LiveProject,
    now: DateTime<Utc>,
) -> Result<(State, SessionAgents)> {
    let workers = worker::status_workers(&entry.path)?;
    let state = live.state(
        workers
            .iter()
            .any(|worker| worker.state == SessionState::Working),
    );
    let recorded =
        |name: &str| format!("{}{}:{name}", live.server.namespace(), entry.name.as_str());
    let matches = |worker: &worker::StatusWorker, window: &str| {
        worker.window == recorded(window)
            && worker
                .recorded_socket
                .as_deref()
                .is_none_or(|id| live.server.recorded_socket_id() == Some(id))
    };
    let windows = live.windows;
    let lost = workers
        .iter()
        .filter(|worker| !windows.iter().any(|window| matches(worker, &window.name)))
        .map(|worker| (worker.id.clone(), worker.skill.clone()))
        .collect();
    let windows = windows
        .into_iter()
        .map(|window| {
            let (kind, state, tokens, age) = if window.name == LEAD_WINDOW {
                let activity = live.activity.as_ref();
                let lead_state = activity.map_or(SessionState::Starting, |record| record.state);
                let usage = activity.and_then(|record| record.usage.as_ref());
                let (state, tokens) = usage_fields(lead_state, usage)?;
                let runtime = live.lead.as_ref().map(|lead| age(now, lead.created_at));
                (WindowKind::Lead, state, tokens, runtime)
            } else if let Some(worker) = workers.iter().find(|worker| matches(worker, &window.name))
            {
                let (state, tokens) = usage_fields(worker.state, worker.usage.as_ref())?;
                (
                    WindowKind::Worker(worker.id.clone(), worker.skill.clone()),
                    state,
                    tokens,
                    Some(age(now, worker.created_at)),
                )
            } else {
                (WindowKind::Plain, None, None, None)
            };
            let label = window_label(&window.name, true, kind.worker_id());
            Ok(AgentWindow {
                name: window.name,
                kind,
                segment: Segment {
                    label,
                    state,
                    tokens,
                    age,
                },
            })
        })
        .collect::<Result<_>>()?;
    Ok((state, SessionAgents { windows, lost }))
}

pub(super) fn labels(
    session: &SessionName,
    project: Option<&Utf8Path>,
) -> Result<Vec<(u32, String)>> {
    let Some(windows) = mux::backend().windows(session)? else {
        return Ok(Vec::new());
    };
    let workers = match project {
        Some(path) => worker::window_labels(path)?,
        None => Vec::new(),
    };
    Ok(windows
        .into_iter()
        .map(|window| {
            let recorded = mux::recorded(session, &window.name);
            let worker = workers.iter().find(|(_, target)| *target == recorded);
            let label = window_label(
                &window.name,
                project.is_some(),
                worker.map(|(id, _)| id.as_str()),
            );
            (window.index, label)
        })
        .collect())
}

fn window_label(name: &str, project: bool, worker: Option<&str>) -> String {
    match (project && name == LEAD_WINDOW, worker) {
        (true, _) => "start",
        (false, Some(id)) => id,
        (false, None) => name,
    }
    .to_owned()
}

fn usage_fields(
    state: SessionState,
    usage: Option<&Usage>,
) -> Result<(Option<theme::State>, Option<u64>)> {
    let state = match state {
        SessionState::Working => theme::State::Running,
        SessionState::Starting => theme::State::Starting,
        SessionState::NeedsAttention => theme::State::Waiting,
        SessionState::Waiting | SessionState::Unknown => theme::State::Idle,
    };
    Ok((Some(state), usage.map(Usage::total_tokens).transpose()?))
}

pub(super) fn age(now: DateTime<Utc>, since: DateTime<Utc>) -> String {
    let minutes = now.signed_duration_since(since).num_minutes().max(0);
    if minutes >= 60 {
        format!("{}h", minutes / 60)
    } else {
        format!("{minutes}m")
    }
}
