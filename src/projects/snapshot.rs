use anyhow::Result;
use chrono::{DateTime, Utc};

use super::{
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
}

pub(super) struct LiveProject {
    pub server: &'static dyn Backend,
    pub windows: Vec<Window>,
    pub lead: Option<SessionMeta>,
    pub activity: Option<ResolvedSession>,
}

impl LiveProject {
    pub(super) fn observe(entry: &Entry, now: DateTime<Utc>) -> Result<Option<Self>> {
        let Some(server) = entry.live_owner()? else {
            return Ok(None);
        };
        Self::on_server(entry, server, now)
    }

    fn on_server(
        entry: &Entry,
        server: &'static dyn Backend,
        now: DateTime<Utc>,
    ) -> Result<Option<Self>> {
        let session = entry.name.session()?;
        let Some(windows) = server.windows(&session)? else {
            return Ok(None);
        };
        let lead = windows::current_lead(server, &session, &entry.path)?;
        let activity = lead
            .as_ref()
            .map(|meta| worker::lead_session(Some(server), meta, now))
            .transpose()?;
        Ok(Some(Self {
            server,
            windows,
            lead,
            activity,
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

pub(super) fn collect() -> Result<Vec<Project>> {
    let now = Utc::now();
    let mut projects = registry::entries()?
        .into_iter()
        .map(|entry| {
            let (state, agents) = if !entry.path.is_dir() {
                (State::Missing, None)
            } else {
                match LiveProject::observe(&entry, now).and_then(|live| {
                    live.map(|live| windows::session_agents(&entry, live, now))
                        .transpose()
                }) {
                    Ok(Some((state, agents))) => (state, Some(agents)),
                    Ok(None) => (State::NotRunning, None),
                    Err(error) => {
                        eprintln!("{} status unavailable: {error:#}", entry.name.as_str());
                        (State::Unavailable, None)
                    }
                }
            };
            Project {
                row: Row { entry, state },
                agents,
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
    use crate::{herdr::Herdr, projects::registry::ProjectName, store, test_support};
    use serde_json::json;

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
        let entry = Entry {
            name: ProjectName::parse("demo").unwrap(),
            path: project.to_path_buf(),
        };
        let state = store::paths::project_dir(&entry.path).unwrap();
        let now = Utc::now();
        let write = |id: &str, pane: &str, link: Option<serde_json::Value>| {
            let dir = state.join("sessions").join(id);
            std::fs::create_dir_all(&dir).unwrap();
            store::write_json(
                &dir.join("session.json"),
                &json!({
                    "id": id, "entry_skill": "lead", "agent": "claude",
                    "workspace": entry.path, "brief": dir.join("lead.md"),
                    "created_at": now, "lead_pane": pane, "session_link": link
                }),
            )
            .unwrap();
        };
        write("old", "%464", None);
        let before = LiveProject::on_server(&entry, server, now)
            .unwrap()
            .unwrap();
        assert!(
            before.lead.is_none(),
            "the new pane must not inherit the saved tmux lead"
        );
        let (state, agents) = windows::session_agents(&entry, before, now).unwrap();
        assert!(matches!(state, State::Starting));
        assert!(agents.windows.first().unwrap().segment.age.is_none());

        let link = test_support::telemetry::pi_link(&entry.path.join("transcript"));
        write("replacement", &fixture.pane(), Some(link));
        let after = LiveProject::on_server(&entry, server, now)
            .unwrap()
            .unwrap();
        assert_eq!(after.lead.as_ref().unwrap().id, "replacement");
        let (state, agents) = windows::session_agents(&entry, after, now).unwrap();
        assert!(matches!(state, State::Waiting(_)));
        let segment = &agents.windows.first().unwrap().segment;
        assert_eq!(segment.age.as_deref(), Some("0m"));
        assert_eq!(
            segment.tokens,
            Some(crate::telemetry::fixtures::pi().total_tokens().unwrap())
        );
        assert!(fixture.closed().is_empty());
        test_support::remove_workspace(&entry.path).unwrap();
    }
}
