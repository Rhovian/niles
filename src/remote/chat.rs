use super::{Collection, Session, session_id};
use crate::harness::acp::Headless;
use crate::mux::{Backend, Target};
use crate::store::Scope;
use crate::telemetry::SessionLink;
use crate::{projects::status, telemetry::transcript::TranscriptSource, worker};
use anyhow::{Context, Result};
use camino::{Utf8Path, Utf8PathBuf};
use std::sync::Arc;

#[derive(Clone)]
pub(super) struct Destination {
    pub id: String,
    pub project: String,
}

impl Destination {
    pub(super) fn worker(project: &str, id: &str) -> Self {
        Self {
            id: format!("{project}/{id}"),
            project: project.into(),
        }
    }
}

impl From<&Session> for Destination {
    fn from(session: &Session) -> Self {
        Self {
            id: session.id.clone(),
            project: session.project.clone(),
        }
    }
}

pub(super) enum Input<'a> {
    Runner(Headless),
    Pane(&'static dyn Backend, &'a Target),
}

pub(super) struct Chat {
    pub destination: Destination,
    pub transcript: TranscriptSource,
    pub target: Option<(&'static dyn Backend, Target)>,
    pub status: Option<Session>,
}
pub(super) type Lookup = Arc<dyn Fn() -> Result<Option<Chat>> + Send + Sync>;

pub(super) fn lead(
    source: Collection<status::ForegroundSession>,
    id: String,
    allows: impl Fn(&str) -> bool + Send + Sync + 'static,
) -> Lookup {
    Arc::new(move || {
        source(&allows)?
            .iter()
            .find(|record| session_id(record) == id)
            .map(Chat::lead)
            .transpose()
    })
}
pub(super) fn worker(project: String, id: String) -> Lookup {
    Arc::new(move || find_worker(&project, &id))
}

fn worker_paths(project: &str, id: &str) -> Result<Option<(Utf8PathBuf, Utf8PathBuf)>> {
    let Some(workspace) = status::project(project)? else {
        return Ok(None);
    };
    Ok(worker::location(&workspace, id)?.map(|dir| (workspace, dir)))
}

pub(super) fn find_worker(project: &str, id: &str) -> Result<Option<Chat>> {
    let Some((workspace, dir)) = worker_paths(project, id)? else {
        return Ok(None);
    };
    worker_at(&workspace, &dir, project, id)
}

// A replacement worker can reuse the window name with a different input
// protocol. Exclude close and spawn from metadata lookup through submission.
pub(super) fn with_worker_input<T>(
    project: &str,
    id: &str,
    send: impl FnOnce(Option<Chat>) -> Result<T>,
) -> Result<T> {
    let Some((workspace, dir)) = worker_paths(project, id)? else {
        return send(None);
    };
    let _lock = Scope::Worker(&workspace, id).reserve()?;
    send(worker_at(&workspace, &dir, project, id)?)
}

fn worker_at(
    workspace: &Utf8Path,
    dir: &Utf8Path,
    project: &str,
    id: &str,
) -> Result<Option<Chat>> {
    Ok(worker::chat_target(dir, workspace, id)?.map(|target| Chat {
        destination: Destination::worker(project, id),
        transcript: target.transcript,
        target: target
            .window
            .map(|(server, window)| (server, Target::window(&window))),
        status: None,
    }))
}
impl Chat {
    pub(super) fn acp_dir(&self) -> Option<&Utf8Path> {
        match &self.transcript.link {
            Some(SessionLink::Acp { dir }) => Some(dir),
            _ => None,
        }
    }

    pub(super) fn input(&self) -> Result<Option<Input<'_>>> {
        // Pasting into the ACP window would let ordinary messages invoke :approve.
        Ok(match self.acp_dir() {
            Some(dir) => Headless::live(dir)?.map(Input::Runner),
            None => self
                .target
                .as_ref()
                .map(|(server, target)| Input::Pane(*server, target)),
        })
    }

    pub(super) fn lead(record: &status::ForegroundSession) -> Result<Self> {
        let session = Session::from_record(record);
        Ok(Self {
            destination: Destination::from(&session),
            transcript: TranscriptSource {
                link: record.meta.session_link.clone(),
                workspace: record.meta.workspace.clone(),
                needle: record
                    .meta
                    .brief
                    .parent()
                    .context("session brief has no parent")?
                    .to_owned(),
                created_at: record.meta.created_at,
            },
            target: record
                .meta
                .lead_pane
                .as_ref()
                .map(|pane| {
                    let server = record.server;
                    Ok::<_, anyhow::Error>((server, Target::pane_on(server, pane)?))
                })
                .transpose()?,
            status: Some(session),
        })
    }
}
