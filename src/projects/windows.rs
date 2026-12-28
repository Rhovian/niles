use super::{registry::Entry, rows::State, snapshot::LiveProject, status::Segment};
use crate::mux::{self, Backend, LeadPane, PaneLaunch, SessionName};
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
    let target = mux::WindowTarget::new(session.clone(), LEAD_WINDOW)?;
    let Some(pane) = server.lead_pane(&target)? else {
        return Ok(None);
    };
    let Some(meta) = session::latest_lead(project)? else {
        return Ok(None);
    };
    lead_record(server, project, &pane, meta, false)
}

pub(super) fn lead_record(
    server: &dyn Backend,
    project: &Utf8Path,
    pane: &LeadPane,
    latest: session::SessionMeta,
    contested: bool,
) -> Result<Option<session::SessionMeta>> {
    if matches_lead(server, project, pane, &latest, contested) {
        return Ok(latest.ended_at.is_none().then_some(latest));
    }
    if matches!(pane.launch, PaneLaunch::Legacy { .. }) {
        return Ok(None);
    }
    session::lead_matching(project, Some(&latest.id), |meta| {
        matches_lead(server, project, pane, meta, true)
    })
    .map(|record| record.filter(|meta| meta.ended_at.is_none()))
}

pub(super) fn matches_lead(
    server: &dyn Backend,
    project: &Utf8Path,
    pane: &LeadPane,
    meta: &session::SessionMeta,
    verified: bool,
) -> bool {
    if meta.workspace != project || meta.lead_pane.as_deref() != Some(pane.id.as_str()) {
        return false;
    }
    if !mux::socket_matches(server, meta.mux_socket.as_deref()) {
        return false;
    }
    match &pane.launch {
        PaneLaunch::Stable => meta.mux_socket.is_none(),
        PaneLaunch::Marked(id) => meta.lead_launch.as_deref() == Some(id.as_str()),
        PaneLaunch::Legacy { session_created } => {
            !verified
                && meta.lead_launch.is_none()
                && meta.created_at.timestamp() >= *session_created
        }
    }
}

pub(super) enum WindowKind {
    Lead,
    Worker(worker::PublishedWorker, SkillName),
    Plain,
}

impl WindowKind {
    pub(super) fn worker(&self) -> Option<&worker::PublishedWorker> {
        match self {
            Self::Worker(worker, _) => Some(worker),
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
    /// Live workers whose recorded window is not in the session.
    pub lost: Vec<(worker::PublishedWorker, SkillName)>,
}

pub(super) fn session_agents(
    entry: &Entry,
    live: LiveProject,
    now: DateTime<Utc>,
) -> Result<(State, SessionAgents)> {
    let session = entry.name.session()?;
    let workers = worker::status_workers(&entry.path)?
        .into_iter()
        .filter_map(|worker| {
            let window = worker.window_in(live.server, &session)?;
            Some((worker, window))
        })
        .collect::<Vec<_>>();
    let state = live.state(
        workers
            .iter()
            .any(|(worker, _)| worker.state == SessionState::Working),
    );
    let windows = live.windows;
    let lost = workers
        .iter()
        .filter(|(_, target)| !windows.iter().any(|window| target.window() == window.name))
        .map(|(worker, _)| (worker.launch.clone(), worker.skill.clone()))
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
            } else if let Some((worker, _)) = workers
                .iter()
                .find(|(_, target)| target.window() == window.name)
            {
                let (state, tokens) = usage_fields(worker.state, worker.usage.as_ref())?;
                (
                    WindowKind::Worker(worker.launch.clone(), worker.skill.clone()),
                    state,
                    tokens,
                    Some(age(now, worker.created_at)),
                )
            } else {
                (WindowKind::Plain, None, None, None)
            };
            let label = window_label(&window.name, true, kind.worker().map(|w| w.id.as_str()));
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
