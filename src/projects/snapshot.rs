use crate::diagnostics::Cause;
use anyhow::Result;
use chrono::{DateTime, Utc};
use std::collections::BTreeMap;

use super::{
    ownership::{Candidate, LiveLead, Owner, Resolution},
    registry::{self, Entry},
    rows::{self, Row, State},
    windows::{self, SessionAgents},
};
use crate::{
    mux::{Backend, Window},
    session::SessionMeta,
    telemetry::{ResolvedSession, SessionState},
    worker,
};

pub(super) struct Project {
    pub row: Row,
    pub agents: Option<SessionAgents>,
    pub candidate: Option<Candidate>,
    pub candidates: Vec<Candidate>,
}

pub(super) struct LiveProject {
    pub server: &'static dyn Backend,
    pub windows: Vec<Window>,
    pub lead: Option<SessionMeta>,
    pub activity: Option<ResolvedSession>,
    pub candidate: Candidate,
}

impl LiveProject {
    pub(super) fn observe(
        entry: &Entry,
        now: DateTime<Utc>,
        choice: Option<&str>,
    ) -> Result<Resolution<Self>> {
        match entry.discover(choice)? {
            Resolution::Owned(Owner {
                server,
                lead,
                live: Some(LiveLead { candidate, .. }),
                ..
            }) => Ok(Self::on_server(entry, server, lead?, candidate, now)?
                .map_or(Resolution::Absent, Resolution::Owned)),
            Resolution::Absent | Resolution::Owned(_) => Ok(Resolution::Absent),
            Resolution::Ambiguous(choices) => Ok(Resolution::Ambiguous(choices)),
        }
    }

    fn on_server(
        entry: &Entry,
        server: &'static dyn Backend,
        lead: Option<SessionMeta>,
        candidate: Candidate,
        now: DateTime<Utc>,
    ) -> Result<Option<Self>> {
        let Some(windows) = server.windows(&entry.name.session()?)? else {
            return Ok(None);
        };
        let activity = lead
            .as_ref()
            .map(|meta| worker::lead_session(Some(server), meta, now))
            .transpose()?;
        Ok(Some(Self {
            server,
            windows,
            lead,
            activity,
            candidate,
        }))
    }

    pub(super) fn lead_state(&self) -> SessionState {
        self.activity
            .as_ref()
            .map_or(SessionState::Starting, |activity| activity.state)
    }

    pub(super) fn state(&self, workers_working: bool) -> State {
        rows::project_state(
            self.lead_state(),
            self.activity
                .as_ref()
                .and_then(|activity| activity.usage.as_ref()),
            workers_working,
        )
    }
}

pub(super) fn collect(choices: &BTreeMap<Entry, String>) -> Result<Vec<Project>> {
    let now = Utc::now();
    let mut projects = registry::entries()?
        .into_iter()
        .map(|entry| {
            let mut candidates = Vec::new();
            let mut candidate = None;
            let (state, agents) = if !entry.path.is_dir() {
                (State::Missing, None)
            } else {
                match LiveProject::observe(&entry, now, choices.get(&entry).map(String::as_str))
                    .and_then(|observation| match observation {
                        Resolution::Owned(live) => {
                            candidate = Some(live.candidate.clone());
                            windows::session_agents(&entry, live, now)
                                .map(|(state, agents)| (state, Some(agents)))
                        }
                        Resolution::Absent => Ok((State::NotRunning, None)),
                        Resolution::Ambiguous(conflict) => {
                            candidates = conflict;
                            Ok((State::Unavailable(Cause::AmbiguousOwnership), None))
                        }
                    }) {
                    Ok(project) => project,
                    Err(error) => (State::Unavailable(Cause::from_error(&error)), None),
                }
            };
            Project {
                row: Row { entry, state },
                agents,
                candidate,
                candidates,
            }
        })
        .collect::<Vec<_>>();
    projects.sort_by_key(|project| rows::sort_key(&project.row.state));
    Ok(projects)
}

#[cfg(test)]
#[path = "../../tests/common/herdr.rs"]
mod herdr_fixture;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{herdr::Herdr, store, telemetry::fixtures, test_support};
    use serde_json::{Value, json};
    use std::fs;

    #[test]
    fn explorer_refresh_ignores_the_previous_tmux_lead_during_herdr_startup() {
        let project = test_support::temp_dir("explorer-herdr-startup");
        let socket = tempfile::Builder::new()
            .prefix("niles-h-")
            .tempdir_in("/tmp")
            .unwrap();
        let path = socket.path().join("h");
        let fixture = herdr_fixture::HerdrFixture::new(path.clone());
        fixture.add_lead("demo", project.as_std_path());
        let server = Box::leak(Box::new(Herdr::new(Some(path.as_os_str())).unwrap()));
        let entry = Entry::fixture("demo", project.to_path_buf());
        let worker_dir = store::workers_dir(&entry.path).unwrap().join("linked");
        let generation = uuid::Uuid::new_v4();
        let ticket = worker_dir.join(format!("launching/{generation}.{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&ticket).unwrap();
        fixture.add_worker(
            "demo",
            "linked",
            project.as_std_path(),
            Some(ticket.into_std_path_buf()),
        );
        store::write_json(&worker_dir.join("meta.json"), &json!({
            "generation":generation, "phase":"active", "id": "linked", "project": entry.path, "agent": "codex", "skill": "worker", "created_at": Utc::now(),
            "window": format!("{}demo:niles-linked", server.namespace()),
            "brief": worker_dir.join("brief.md"), "launch": worker_dir.join("launch.sh")
        })).unwrap();
        fs::create_dir(worker_dir.join("launching/second")).unwrap();
        let project_state = store::paths::project_dir(&entry.path).unwrap();
        let now = Utc::now();
        let write = |id: &str, pane: &str, link: Option<Value>, ended: Option<DateTime<Utc>>| {
            let dir = project_state.join("sessions").join(id);
            fs::create_dir_all(&dir).unwrap();
            store::write_json(
                &dir.join("session.json"),
                &json!({
                    "id": id, "entry_skill": "lead", "agent": "claude",
                    "workspace": entry.path, "brief": dir.join("lead.md"),
                    "created_at": now, "ended_at": ended, "lead_pane": pane, "session_link": link
                }),
            )
            .unwrap();
        };
        let observe = || {
            let session = entry.name.session().unwrap();
            let lead = windows::current_lead(server, &session, &entry.path).unwrap();
            let pane = server
                .lead_pane(&entry.window(windows::LEAD_WINDOW).unwrap())
                .unwrap()
                .unwrap();
            assert_eq!(pane.id, fixture.pane());
            LiveProject::on_server(
                &entry,
                server,
                lead,
                Candidate {
                    id: pane.id,
                    label: String::new(),
                },
                now,
            )
            .unwrap()
            .unwrap()
        };
        write("old", "%464", None, None);
        let before = observe();
        assert!(
            before.lead.is_none(),
            "the new pane must not inherit the saved tmux lead"
        );
        let (state, agents) = windows::session_agents(&entry, before, now).unwrap();
        assert!(matches!(state, State::Starting));
        assert!(agents.windows.first().unwrap().segment.age.is_none());

        assert_eq!(
            agents.unplaced.first().unwrap().2,
            windows::WindowIssue::Unavailable
        );
        fs::remove_dir(worker_dir.join("launching/second")).unwrap();
        let link = test_support::telemetry::pi_link(&entry.path.join("transcript"));
        write("replacement", &fixture.pane(), Some(link), None);
        let broken = project_state.join("sessions/superseded");
        fs::create_dir_all(&broken).unwrap();
        store::atomic_write(broken.join("session.json"), "{").unwrap();
        write("unrelated", "%465", None, None);
        let mut after = observe();
        // Both panes now share the lead window.
        let joined = after.windows.pop().unwrap();
        after.windows.first_mut().unwrap().id = joined.id;
        assert_eq!(after.lead.as_ref().unwrap().id, "replacement");
        let (state, agents) = windows::session_agents(&entry, after, now).unwrap();
        assert!(matches!(state, State::Waiting(_)));
        let [lead, worker] = test_support::array(&agents.windows);
        assert!(matches!(lead.kind, windows::WindowKind::Lead));
        let segment = &lead.segment;
        assert_eq!(segment.age.as_deref(), Some("0m"));
        assert_eq!(segment.tokens, Some(fixtures::pi().total_tokens().unwrap()));
        assert_eq!(worker.kind.worker().unwrap().id, "linked");
        assert!(agents.unplaced.is_empty());
        write("subsequent", &fixture.pane(), None, None);
        assert_eq!(observe().lead.unwrap().id, "subsequent");
        for id in ["subsequent", "zzz"] {
            write(id, &fixture.pane(), None, Some(now));
            assert!(observe().lead.is_none(), "{id}");
        }
        assert!(fixture.closed().is_empty());
        test_support::remove_workspace(&entry.path).unwrap();
    }
}
