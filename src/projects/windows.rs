use super::{registry::Entry, rows::State, snapshot::LiveProject, status::Segment};
use crate::mux::{self, Backend, LeadPane, PaneLaunch, SessionName, TargetState};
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
}

impl WindowKind {
    pub(super) fn worker(&self) -> Option<&worker::PublishedWorker> {
        match self {
            Self::Worker(worker, _) => Some(worker),
            Self::Lead => None,
        }
    }
}

/// Explorer row for one agent. Several panes can share a window.
pub(super) struct AgentWindow {
    pub kind: WindowKind,
    /// Labelled by skill alone; each reader adds its own context.
    pub segment: Segment,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum WindowIssue {
    Lost,
    Pending,
    Unavailable,
}

impl WindowIssue {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Lost => "window lost",
            Self::Pending => "launch pending",
            Self::Unavailable => "worker target is unavailable",
        }
    }
}

pub(super) struct SessionAgents {
    pub windows: Vec<AgentWindow>,
    pub unplaced: Vec<(worker::PublishedWorker, SkillName, WindowIssue)>,
}

pub(super) fn session_agents(
    entry: &Entry,
    live: LiveProject,
    now: DateTime<Utc>,
) -> Result<(State, SessionAgents)> {
    let session = entry.name.session()?;
    let workers = worker::status_workers(&entry.path, live.server, &session)?;
    let state = live.state(
        workers
            .iter()
            .any(|worker| worker.state == SessionState::Working),
    );
    let windows = live.windows;
    let unplaced = workers
        .iter()
        .filter_map(|worker| {
            let issue = match &worker.target {
                TargetState::WindowDead | TargetState::OrphanGone => WindowIssue::Lost,
                TargetState::LaunchPending { .. } => WindowIssue::Pending,
                TargetState::Unknown { .. } => WindowIssue::Unavailable,
                TargetState::Live { pane }
                | TargetState::PaneExited { pane, .. }
                | TargetState::OrphanRecovered { pane, .. } => {
                    if windows.iter().any(|w| w.id == pane.window_id) {
                        return None;
                    }
                    WindowIssue::Unavailable
                }
            };
            Some((worker.launch.clone(), worker.skill.clone(), issue))
        })
        .collect();
    let mut rows = Vec::new();
    for window in windows {
        if window.name == LEAD_WINDOW {
            let activity = live.activity.as_ref();
            let lead_state = activity.map_or(SessionState::Starting, |record| record.state);
            let usage = activity.and_then(|record| record.usage.as_ref());
            let (state, tokens) = usage_fields(lead_state, usage)?;
            rows.push(AgentWindow {
                kind: WindowKind::Lead,
                segment: Segment {
                    label: "start".into(),
                    state,
                    tokens,
                    age: live.lead.as_ref().map(|lead| age(now, lead.created_at)),
                },
            });
        }
        for worker in workers.iter().filter(|worker| {
            worker
                .target
                .pane()
                .is_some_and(|pane| pane.window_id == window.id)
        }) {
            let (state, tokens) = usage_fields(worker.state, worker.usage.as_ref())?;
            rows.push(AgentWindow {
                kind: WindowKind::Worker(worker.launch.clone(), worker.skill.clone()),
                segment: Segment {
                    label: worker.launch.id.clone(),
                    state,
                    tokens,
                    age: Some(age(now, worker.created_at)),
                },
            });
        }
    }
    Ok((
        state,
        SessionAgents {
            windows: rows,
            unplaced,
        },
    ))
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
            let label = if project.is_some() && window.name == LEAD_WINDOW {
                "start".to_owned()
            } else if let Some((id, _)) = workers.iter().find(|(_, id)| *id == window.id) {
                id.clone()
            } else {
                window.name
            };
            (window.index, label)
        })
        .collect())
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
