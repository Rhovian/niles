use super::WorkerSnapshot;
use super::list::print_json;
use super::meta::{WorkerMeta, is_current, meta_path, read_record};
use super::resolve::{Inventories, action_window};
use super::snapshot::{metadata_snapshot, worker_snapshot};
use crate::agents::gateway;
use crate::diagnostics::{self, Context as DiagnosticContext, Operation};
use crate::harness::Execution;
use crate::mux::{self, Target};
use crate::skills::SkillName;
use crate::telemetry::transcript::Opening;
use crate::telemetry::{self, Buckets, SessionState};
use crate::util::current_dir_utf8;
use crate::{session, store};
use anyhow::{Context, Result};
use camino::{Utf8Path, Utf8PathBuf};
use chrono::{DateTime, Utc};
use serde::Serialize;
use std::io::{self, Write};

pub(super) fn displayed_state(state: SessionState, execution: Option<Execution>) -> SessionState {
    if execution.is_some() {
        state.displayed()
    } else {
        state
    }
}

#[derive(Serialize)]
pub(crate) struct SessionUsage {
    pub(crate) execution: Option<Execution>,
    #[serde(skip)]
    pub(crate) route: Option<gateway::Route>,
    pub(crate) id: String,
    pub(crate) skill: SkillName,
    pub(crate) entry: bool,
    pub(crate) agent: String,
    pub(crate) state: SessionState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) transcript_error: Option<String>,
    pub(crate) usage: Option<telemetry::Usage>,
    #[serde(skip)]
    pub(crate) window_live: Option<bool>,
    #[serde(skip)]
    pub(crate) target_unavailable: bool,
    #[serde(skip)]
    pub(crate) created_at: DateTime<Utc>,
}

pub(crate) struct HistoricalSession {
    pub(crate) id: String,
    pub(crate) skill: SkillName,
    pub(crate) entry: bool,
    pub(crate) agent: String,
    pub(crate) created_at: DateTime<Utc>,
    pub(crate) closed_at: Option<DateTime<Utc>>,
    pub(crate) buckets: Buckets,
}

#[derive(Serialize)]
struct UsageOutput {
    sessions: Vec<SessionUsage>,
}

pub fn usage() -> Result<()> {
    let workspace = current_dir_utf8()?;
    let mut sessions = collect_snapshots(
        worker_snapshot(&workspace)?,
        session::live_lead(&workspace)?,
        Some(mux::backend()),
    )?;
    let mut cost_unknown = false;
    for session in &mut sessions {
        if let Some(usage) = &mut session.usage
            && let Some(route) = &session.route
        {
            let estimate = gateway::estimate(&session.agent, route, usage);
            diagnostics::observe_result(
                Operation::WorkerCost,
                DiagnosticContext::session(&workspace, &session.id),
                &estimate,
            );
            match estimate {
                Ok(cost) => usage.estimated_cost_usd = cost,
                Err(_) => cost_unknown = true,
            }
        }
    }
    if cost_unknown {
        drop(writeln!(io::stderr(), "warning: cost unknown"));
    }
    print_json(&UsageOutput { sessions })
}

pub(crate) fn collect(
    workspace: &Utf8Path,
    lead: Option<session::SessionMeta>,
) -> Result<Vec<SessionUsage>> {
    collect_snapshots(worker_snapshot(workspace)?, lead, None)
}

pub(super) fn current_session<'a>(
    worker: &'a WorkerSnapshot,
    state: &mux::TargetState,
) -> Result<Option<(&'a WorkerMeta, telemetry::ResolvedSession)>> {
    let meta = worker.metadata()?;
    let record = meta_session(meta, Utc::now(), Some(state));
    // Close can move the directory and spawn can reuse it while the transcript is read.
    let current = is_current(&worker.worker_dir, worker.generation())?;
    current.then(|| record.map(|r| (meta, r))).transpose()
}

pub(crate) fn collect_local(
    workspace: &Utf8Path,
    lead: Option<session::SessionMeta>,
) -> Result<Vec<SessionUsage>> {
    let workers = metadata_snapshot(workspace)?.into_iter().filter(|worker| {
        worker
            .meta
            .as_ref()
            .is_some_and(|meta| meta.window_on(mux::backend()).is_ok())
    });
    collect_snapshots(workers, lead, Some(mux::backend()))
}

pub(crate) fn collect_snapshots(
    workers: impl IntoIterator<Item = WorkerSnapshot>,
    lead: Option<session::SessionMeta>,
    lead_server: Option<&dyn mux::Backend>,
) -> Result<Vec<SessionUsage>> {
    let mut inventories = Inventories::default();
    let mut sessions = Vec::new();
    for worker in workers {
        let state = inventories.state(worker.metadata()?);
        let Some((meta, record)) = current_session(&worker, &state)? else {
            continue;
        };
        let window_live = state.liveness();
        sessions.push(SessionUsage {
            execution: meta.execution,
            route: meta.route.clone(),
            skill: meta.skill.clone(),
            entry: false,
            agent: meta.agent.clone(),
            state: displayed_state(record.state, meta.execution),
            transcript_error: record.transcript_error(),
            usage: record.usage,
            window_live,
            target_unavailable: window_live.is_none(),
            created_at: meta.created_at,
            id: worker.id,
        });
    }
    if let Some(meta) = lead {
        let record = lead_session(lead_server, &meta, Utc::now())?;
        sessions.push(SessionUsage {
            execution: meta.execution,
            route: meta.route,
            id: meta.id,
            skill: meta.entry_skill,
            entry: true,
            agent: meta.agent,
            state: displayed_state(record.state, meta.execution),
            transcript_error: record.transcript_error(),
            usage: record.usage,
            window_live: lead_server.map(|_| true),
            target_unavailable: meta.lead_pane.is_some() && lead_server.is_none(),
            created_at: meta.created_at,
        });
    }
    Ok(sessions)
}

pub(crate) fn lead_session(
    server: Option<&dyn mux::Backend>,
    meta: &session::SessionMeta,
    now: DateTime<Utc>,
) -> Result<telemetry::ResolvedSession> {
    let dir = meta.brief.parent().context("lead brief has no parent")?;
    telemetry::resolve_session(
        telemetry::Observation {
            mode: meta.execution.map(|execution| execution.mode),
            link: meta.session_link.as_ref(),
        },
        &meta.workspace,
        &Opening::Lead(dir.to_owned()),
        meta.created_at,
        telemetry::initial_deadline(meta.created_at, None)?,
        now,
        |since| match (server, &meta.lead_pane) {
            (Some(server), Some(pane)) => pane_activity(&meta.workspace, &meta.id, || {
                telemetry::process_activity(server, &Target::pane_on(server, pane)?, since)
            }),
            _ => Ok(None),
        },
    )
}

/// Archived workers closed at or after `since` that recorded a `session_link`.
pub(crate) fn closed_workers(
    workspace: &Utf8Path,
    since: DateTime<Utc>,
) -> Result<Vec<HistoricalSession>> {
    let mut closed = Vec::new();
    for (closed_at, dir) in store::worker_archives(workspace)? {
        if closed_at < since {
            continue;
        }
        let path = meta_path(&dir);
        let Some(mut meta) = read_record(&dir)? else {
            continue;
        };
        let link = meta
            .session_link
            .take()
            .with_context(|| format!("missing session_link in {path}"))?;
        let buckets = telemetry::historical_buckets(
            &dir,
            link.archived(&dir),
            meta.agent_dir(),
            &Opening::Worker(meta.launch_id(), dir.clone()),
            meta.created_at,
        )?;
        closed.push(HistoricalSession {
            skill: meta.skill.clone(),
            entry: false,
            id: meta.id,
            agent: meta.agent,
            created_at: meta.created_at,
            closed_at: Some(closed_at),
            buckets,
        });
    }
    Ok(closed)
}

pub(crate) fn historical_leads(
    past: Vec<(Utf8PathBuf, session::SessionMeta)>,
    since: DateTime<Utc>,
) -> Result<Vec<HistoricalSession>> {
    let mut closed = Vec::new();
    for (dir, meta) in past {
        if meta.ended_at.is_some_and(|end| end < since) {
            continue;
        }
        let buckets = if meta.ended_at.is_none() && session::running(&dir)? {
            lead_session(None, &meta, Utc::now())?
                .usage
                .map_or_else(Buckets::default, |usage| usage.buckets)
        } else if let Some(link) = meta.session_link {
            telemetry::historical_buckets(
                &dir,
                link,
                &meta.workspace,
                &Opening::Lead(dir.clone()),
                meta.created_at,
            )?
        } else {
            Buckets::default()
        };
        // Without a recorded end only an observed start or usage inside the
        // requested window warrants a row. Never substitute a successor time.
        if meta.ended_at.is_none()
            && meta.created_at < since
            && !buckets.iter().any(|(at, _)| at >= since)
        {
            continue;
        }
        closed.push(HistoricalSession {
            id: meta.id,
            skill: meta.entry_skill,
            entry: true,
            agent: meta.agent,
            created_at: meta.created_at,
            closed_at: meta.ended_at,
            buckets,
        });
    }
    Ok(closed)
}
pub(crate) fn worker_session(
    worker: &WorkerSnapshot,
    now: DateTime<Utc>,
) -> Result<telemetry::ResolvedSession> {
    meta_session(worker.metadata()?, now, None)
}

pub(crate) fn meta_session(
    meta: &WorkerMeta,
    now: DateTime<Utc>,
    state: Option<&mux::TargetState>,
) -> Result<telemetry::ResolvedSession> {
    let starting_until = match meta.starting_until {
        Some(deadline) => deadline,
        None => telemetry::initial_deadline(meta.created_at, None)?,
    };
    telemetry::resolve_session(
        telemetry::Observation {
            mode: meta.execution.map(|execution| execution.mode),
            link: meta.session_link.as_ref(),
        },
        meta.agent_dir(),
        &Opening::Worker(
            meta.launch_id(),
            meta.brief
                .parent()
                .context("worker brief has no parent")?
                .to_owned(),
        ),
        meta.created_at,
        starting_until,
        now,
        |since| {
            pane_activity(&meta.project, &meta.id, || {
                let fresh;
                let state = match state {
                    Some(state) => state,
                    None => {
                        fresh = action_window(meta, &meta.project, &meta.id)?.1;
                        &fresh
                    }
                };
                let Some(since) = since.filter(|_| state.liveness() == Some(true)) else {
                    return Ok(state.liveness());
                };
                match state.pane().and_then(|p| p.activity_root) {
                    Some(root) => telemetry::descendant_activity(root, since),
                    None => Ok(None),
                }
            })
        },
    )
}

fn pane_activity(
    workspace: &Utf8Path,
    id: &str,
    probe: impl FnOnce() -> Result<Option<bool>>,
) -> Result<Option<bool>> {
    Ok(diagnostics::observe_optional(
        Operation::WorkerActivity,
        DiagnosticContext::session(workspace, id),
        probe(),
    ))
}
