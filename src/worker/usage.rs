use super::WorkerSnapshot;
use super::list::print_json;
use super::meta::{WorkerMeta, meta_path, read_meta_if_exists, report_path};
use super::resolve::window_state;
use super::snapshot::worker_snapshot;
use crate::agents::gateway;
use crate::mux::{Target, TargetState, WindowTarget};
use crate::skills::SkillName;
use crate::telemetry::{self, Buckets, SessionState};
use crate::util::{current_dir_utf8, parse_timestamp_id};
use crate::{session, store};
use anyhow::{Context, Result, bail};
use camino::Utf8Path;
use chrono::{DateTime, Utc};
use serde::Serialize;

#[derive(Serialize)]
pub(crate) struct SessionUsage {
    #[serde(skip)]
    pub(crate) route: Option<gateway::Route>,
    pub(crate) id: String,
    pub(crate) skill: SkillName,
    pub(crate) entry: bool,
    pub(crate) agent: String,
    pub(crate) state: SessionState,
    pub(crate) usage: Option<telemetry::Usage>,
    /// Always `false` for the lead.
    #[serde(skip)]
    pub(crate) window_gone: bool,
    #[serde(skip)]
    pub(crate) created_at: DateTime<Utc>,
}

/// A worker that was closed, or a lead a later session superseded. Neither changes again, so
/// their buckets are cached.
pub(crate) struct ClosedSession {
    pub(crate) id: String,
    pub(crate) skill: SkillName,
    pub(crate) entry: bool,
    pub(crate) agent: String,
    pub(crate) created_at: DateTime<Utc>,
    pub(crate) closed_at: DateTime<Utc>,
    pub(crate) buckets: Buckets,
}

#[derive(Serialize)]
struct UsageOutput {
    sessions: Vec<SessionUsage>,
}

pub fn usage() -> Result<()> {
    let workspace = current_dir_utf8()?;
    let mut sessions = collect(&workspace, session::live_lead(&workspace)?)?;
    for session in &mut sessions {
        if let Some(usage) = &mut session.usage
            && let Some(route) = &session.route
        {
            match gateway::estimate(&session.agent, route, usage) {
                Ok(cost) => usage.estimated_cost_usd = cost,
                Err(error) => eprintln!("{} cost unknown: {error:#}", session.id),
            }
        }
    }
    print_json(&UsageOutput { sessions })
}

pub(crate) fn collect(
    workspace: &Utf8Path,
    lead: Option<session::SessionMeta>,
) -> Result<Vec<SessionUsage>> {
    collect_snapshots(worker_snapshot(workspace)?, lead)
}

pub(super) fn current_session(
    worker: &WorkerSnapshot,
) -> Result<Option<(&WorkerMeta, telemetry::ResolvedSession)>> {
    let Some(meta) = &worker.meta else {
        let error = worker
            .read_error
            .as_ref()
            .context("missing worker metadata error")?;
        bail!(
            "worker {} metadata is unreadable; remove its directory to recover: {error}",
            worker.id
        );
    };
    let record = meta_session(meta, Utc::now());
    // Close can move the directory and spawn can reuse it while the transcript is read.
    let current =
        read_meta_if_exists(&worker.worker_dir)?.is_some_and(|m| m.created_at == meta.created_at);
    current.then(|| record.map(|r| (meta, r))).transpose()
}

pub(crate) fn collect_snapshots(
    workers: impl IntoIterator<Item = WorkerSnapshot>,
    lead: Option<session::SessionMeta>,
) -> Result<Vec<SessionUsage>> {
    let mut sessions = Vec::new();
    for worker in workers {
        let Some((meta, record)) = current_session(&worker)? else {
            continue;
        };
        sessions.push(SessionUsage {
            route: meta.route.clone(),
            skill: meta.skill.clone(),
            entry: false,
            agent: meta.agent.clone(),
            state: record.state.displayed(),
            usage: record.usage,
            window_gone: window_state(meta).is_gone(),
            created_at: meta.created_at,
            id: worker.id,
        });
    }
    if let Some(meta) = lead {
        let record = lead_session(&meta, Utc::now())?;
        sessions.push(SessionUsage {
            route: meta.route,
            id: meta.id,
            skill: meta.entry_skill,
            entry: true,
            agent: meta.agent,
            state: record.state.displayed(),
            usage: record.usage,
            window_gone: false,
            created_at: meta.created_at,
        });
    }
    Ok(sessions)
}

pub(crate) fn lead_session(
    meta: &session::SessionMeta,
    now: DateTime<Utc>,
) -> Result<telemetry::ResolvedSession> {
    let dir = meta.brief.parent().context("lead brief has no parent")?;
    telemetry::resolve_session(
        meta.session_link.as_ref(),
        &meta.workspace,
        dir,
        meta.created_at,
        telemetry::initial_deadline(meta.created_at, None)?,
        now,
        |since| match &meta.lead_pane {
            Some(pane) => telemetry::process_activity(&Target::pane(pane)?, since, None),
            None => Ok(Some(false)),
        },
    )
}

/// Archived workers closed at or after `since` that recorded a `session_link`.
pub(crate) fn closed_workers(
    workspace: &Utf8Path,
    since: DateTime<Utc>,
) -> Result<Vec<ClosedSession>> {
    let mut closed = Vec::new();
    for (closed_at, dir) in store::worker_archives(workspace)? {
        if closed_at < since {
            continue;
        }
        let path = meta_path(&dir);
        let Some(mut meta) = store::read_optional_json::<WorkerMeta>(&path)? else {
            continue;
        };
        let link = meta
            .session_link
            .take()
            .with_context(|| format!("missing session_link in {path}"))?;
        let worker_dir = meta.brief.parent().context("worker brief has no parent")?;
        let buckets = telemetry::closed_buckets(
            &dir,
            Some(worker_dir),
            link,
            meta.agent_dir(),
            &report_path(worker_dir),
            meta.created_at,
        )?;
        closed.push(ClosedSession {
            skill: meta.skill.clone(),
            entry: false,
            id: meta.id,
            agent: meta.agent,
            created_at: meta.created_at,
            closed_at,
            buckets,
        });
    }
    Ok(closed)
}

/// Leads whose session a later one superseded, at or after `since`. Each ended when the next
/// session began. The latest session is never one: its lead may not have started yet.
pub(crate) fn superseded_leads(
    workspace: &Utf8Path,
    since: DateTime<Utc>,
) -> Result<Vec<ClosedSession>> {
    let Some(latest) = session::latest_lead(workspace)? else {
        return Ok(Vec::new());
    };
    let latest = parse_timestamp_id(&latest.id).context("lead session id is not a timestamp")?;
    let dirs = session::session_dirs(workspace)?;
    let mut closed = Vec::new();
    for ((started, dir), (closed_at, _)) in dirs.iter().zip(dirs.iter().skip(1)) {
        if *started >= latest {
            break;
        }
        if *closed_at < since {
            continue;
        }
        let Some(meta) = session::read_session_meta(dir)? else {
            continue;
        };
        let buckets = match meta.session_link {
            Some(link) => {
                telemetry::closed_buckets(dir, None, link, &meta.workspace, dir, meta.created_at)?
            }
            None => Buckets::default(),
        };
        closed.push(ClosedSession {
            id: meta.id,
            skill: meta.entry_skill,
            entry: true,
            agent: meta.agent,
            created_at: meta.created_at,
            closed_at: *closed_at,
            buckets,
        });
    }
    Ok(closed)
}
pub(crate) fn worker_session(
    worker: &WorkerSnapshot,
    now: DateTime<Utc>,
) -> Result<telemetry::ResolvedSession> {
    let meta = worker
        .meta
        .as_ref()
        .context("worker metadata is unreadable")?;
    meta_session(meta, now)
}

pub(crate) fn meta_session(
    meta: &WorkerMeta,
    now: DateTime<Utc>,
) -> Result<telemetry::ResolvedSession> {
    let starting_until = match meta.starting_until {
        Some(deadline) => deadline,
        None => telemetry::initial_deadline(meta.created_at, None)?,
    };
    telemetry::resolve_session(
        meta.session_link.as_ref(),
        meta.agent_dir(),
        &report_path(meta.brief.parent().context("worker brief has no parent")?),
        meta.created_at,
        starting_until,
        now,
        |since| {
            let state = window_state(meta);
            let target = match &state {
                TargetState::Live => WindowTarget::parse(&meta.window)?,
                TargetState::OrphanRecovered { actual } => actual.clone(),
                TargetState::LaunchPending { .. }
                | TargetState::PaneExited
                | TargetState::WindowDead
                | TargetState::OrphanGone
                | TargetState::Unknown { .. } => return Ok(state.liveness()),
            };
            telemetry::process_activity(&Target::window(&target), since, Some(&meta.launch))
        },
    )
}
