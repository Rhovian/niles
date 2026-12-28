use super::{Collection, Session, session_id};
use crate::harness::{Execution, Mode, acp::Headless};
use crate::mux::{Backend, OwnershipError, Target};
use crate::store::Scope;
use crate::telemetry::SessionState;
use crate::{
    projects::{registry, status},
    telemetry::transcript::{Opening, TranscriptSource},
    worker,
};
use anyhow::{Context, Result};
use camino::Utf8Path;
use std::sync::Arc;

#[derive(Clone)]
pub(super) struct Destination {
    pub id: String,
    pub project: String,
}

impl Destination {
    pub(super) fn worker(project: &str, id: &str, generation: uuid::Uuid) -> Self {
        Self {
            id: format!("{project}/{id}/{generation}"),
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

pub(super) enum Control {
    Project,
    Historical,
    Native(Option<(&'static dyn Backend, Target)>),
    Headless { attention: bool },
}

impl Control {
    fn launch(
        execution: Option<Execution>,
        target: Option<(&'static dyn Backend, Target)>,
    ) -> Self {
        match execution {
            None => Self::Historical,
            Some(record) => match record.mode {
                Mode::NativeTui => Self::Native(target),
                Mode::Headless => Self::Headless {
                    attention: record.allows_attention(),
                },
            },
        }
    }
}

pub(super) struct Chat {
    pub destination: Destination,
    pub transcript: TranscriptSource,
    pub control: Control,
    pub status: Option<Session>,
}
pub(super) type Lookup = Arc<dyn Fn() -> Result<Option<Chat>> + Send + Sync>;

pub(super) fn lead(
    source: Collection<status::ForegroundSession>,
    id: String,
    selection: Option<String>,
    allows: impl Fn(&str) -> bool + Send + Sync + 'static,
) -> Lookup {
    Arc::new(move || {
        if let Some((project, candidate)) = id.split_once(":target:") {
            if !allows(project) {
                return Ok(None);
            }
            anyhow::ensure!(
                selection.as_deref().is_none_or(|query| query == candidate),
                OwnershipError::Unavailable
            );
            return Ok(project_lead(project, Some(candidate))?.map(|mut chat| {
                if let Some(status) = &mut chat.status {
                    status.id.clone_from(&id);
                }
                chat
            }));
        }
        if let Some(candidate) = selection.as_deref() {
            let Some((project, _)) = id.split_once(':').filter(|(project, _)| allows(project))
            else {
                return Ok(None);
            };
            return Ok(project_lead(project, Some(candidate))?
                .filter(|chat| chat.status.as_ref().is_some_and(|status| status.id == id)));
        }
        source(&allows)?
            .iter()
            .find(|record| session_id(record) == id)
            .map(Chat::lead)
            .transpose()
    })
}
pub(super) fn project_lead(project: &str, selection: Option<&str>) -> Result<Option<Chat>> {
    let Some(entry) = registry::find(project)? else {
        return Ok(None);
    };
    let Some(owner) = entry.resolve(selection)? else {
        return Ok(None);
    };
    if let Some(meta) = owner.lead? {
        let activity = worker::lead_session(Some(owner.server), &meta, chrono::Utc::now())?;
        let session = entry.name.session()?;
        let worker_count = worker::status_workers(&entry.path, owner.server, &session)?
            .iter()
            .filter(|worker| !worker.target.is_gone())
            .count();
        return Chat::lead(&status::ForegroundSession {
            project: project.into(),
            server: owner.server,
            meta,
            waiting: activity.state.displayed() == SessionState::Waiting,
            worker_count,
        })
        .map(Some);
    }
    Ok(selection.map(|selection| Chat {
        destination: Destination {
            project: project.into(),
            id: format!("{project}:target:{selection}"),
        },
        transcript: TranscriptSource {
            link: None,
            opening: Opening::Lead(entry.path.clone()),
            workspace: entry.path,
            created_at: chrono::DateTime::UNIX_EPOCH,
        },
        control: Control::Project,
        status: None,
    }))
}

pub(super) fn worker(
    project: String,
    id: String,
    generation: uuid::Uuid,
    selection: Option<String>,
) -> Lookup {
    Arc::new(move || find_worker(&project, &id, generation, selection.as_deref()))
}

pub(super) fn find_worker(
    project: &str,
    id: &str,
    generation: uuid::Uuid,
    selection: Option<&str>,
) -> Result<Option<Chat>> {
    resolve_worker(project, id, generation, selection, false, Ok)
}

// A replacement worker can reuse the window name with a different input protocol.
pub(super) fn with_worker_input<T>(
    project: &str,
    id: &str,
    generation: uuid::Uuid,
    selection: Option<&str>,
    send: impl FnOnce(Option<Chat>) -> Result<T>,
) -> Result<T> {
    resolve_worker(project, id, generation, selection, true, send)
}

fn resolve_worker<T>(
    project: &str,
    id: &str,
    generation: uuid::Uuid,
    selection: Option<&str>,
    input: bool,
    operation: impl FnOnce(Option<Chat>) -> Result<T>,
) -> Result<T> {
    let Some(entry) = registry::find(project)? else {
        return operation(None);
    };
    let Some(worker) = worker::PublishedWorker::find(&entry.path, id, generation)? else {
        return operation(None);
    };
    let _project_lock = input
        .then(|| Scope::ProjectSession(&entry.path).reserve())
        .transpose()?;
    let _worker_lock = input
        .then(|| Scope::Worker(&entry.path, id).reserve())
        .transpose()?;
    let owner = entry.resolve(selection)?;
    let session = entry.name.session()?;
    let scope = owner.as_ref().map(|owner| (owner.server, &session));
    operation(
        worker::chat_target(&worker, &entry.path, scope)?.map(|target| Chat {
            destination: Destination::worker(project, id, generation),
            transcript: target.transcript,
            control: Control::launch(target.execution, target.window),
            status: None,
        }),
    )
}
impl Chat {
    pub(super) fn read_only(&self) -> bool {
        matches!(self.control, Control::Project | Control::Historical)
    }

    pub(super) fn permission_dir(&self) -> Option<&Utf8Path> {
        matches!(self.control, Control::Headless { attention: true })
            .then(|| self.transcript.opening.dir())
    }

    pub(super) fn input(&self) -> Result<Option<Input<'_>>> {
        // Pasting into the ACP window would let ordinary messages invoke :approve.
        Ok(match &self.control {
            Control::Project | Control::Historical => None,
            Control::Headless { .. } => {
                Headless::live(self.transcript.opening.dir())?.map(Input::Runner)
            }
            Control::Native(target) => target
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
                opening: Opening::Lead(
                    record
                        .meta
                        .brief
                        .parent()
                        .context("session brief has no parent")?
                        .to_owned(),
                ),
                created_at: record.meta.created_at,
            },
            control: Control::launch(
                record.meta.execution,
                record
                    .meta
                    .lead_pane
                    .as_ref()
                    .map(|pane| {
                        let server = record.server;
                        Ok::<_, anyhow::Error>((server, Target::pane_on(server, pane)?))
                    })
                    .transpose()?,
            ),
            status: Some(session),
        })
    }
}
