use super::registry;
#[cfg(feature = "remote")]
use crate::workspace_manifest;
use crate::{mux, store::Scope, theme::Theme, worker};
use anyhow::Result;
#[cfg(feature = "remote")]
use std::collections::BTreeMap;

#[cfg(feature = "remote")]
pub(crate) enum Start {
    Running,
    Unregistered,
    Conflict(&'static str),
}
#[cfg(feature = "remote")]
pub(crate) enum Stop {
    Stopped,
    NotRunning,
}
#[cfg(feature = "remote")]
pub(crate) enum Closed {
    Closed,
    NotFound,
}
#[cfg(feature = "remote")]
pub(crate) fn start(name: &str) -> Result<Start> {
    let Some(entry) = registry::find(name)? else {
        return Ok(Start::Unregistered);
    };
    if !entry.path.is_dir() {
        return Ok(Start::Conflict("Project directory missing"));
    }
    let _lock = Scope::ProjectSession(&entry.path).reserve()?;
    if !workspace_manifest::unattended(&entry.path)? {
        return Ok(Start::Conflict("No saved manifest; start once at the desk"));
    }
    let server = match entry.start_owner()? {
        Some(server) => server,
        None => {
            let server = mux::backend();
            if server
                .project_session(&entry.name.session()?)?
                .is_some_and(|tag| tag != entry.path.as_str())
            {
                return Ok(Start::Conflict(
                    "Project session belongs to another directory",
                ));
            }
            server
        }
    };
    start_on(server, &entry, mux::LeadStart::Unattended, &Theme::load()?)?;
    Ok(Start::Running)
}

pub(super) fn start_entry(
    entry: &registry::Entry,
    start: mux::LeadStart,
    theme: &Theme,
) -> Result<&'static dyn mux::Backend> {
    let _lock = Scope::ProjectSession(&entry.path).reserve()?;
    let server = match entry.start_owner()? {
        Some(server) => server,
        None => mux::backend(),
    };
    start_on(server, entry, start, theme)?;
    Ok(server)
}

fn start_on(
    server: &dyn mux::Backend,
    entry: &registry::Entry,
    start: mux::LeadStart,
    theme: &Theme,
) -> Result<()> {
    entry.checked_link()?;
    let session = entry.name.session()?;
    if server.project_session(&session)?.as_deref() == Some(entry.path.as_str())
        && server.lead_running(&session)?
    {
        return Ok(());
    }
    server.open_session(&session, &entry.path, start, theme)
}

#[cfg(feature = "remote")]
pub(crate) fn stop(
    name: &str,
    selection: Option<&str>,
    workers: &BTreeMap<String, uuid::Uuid>,
) -> Result<Stop> {
    let Some(entry) = registry::find(name)? else {
        return Ok(Stop::NotRunning);
    };
    let _lock = Scope::ProjectSession(&entry.path).reserve()?;
    let Some(owner) = entry.resolve(selection)? else {
        return Ok(Stop::NotRunning);
    };
    let session = entry.name.session()?;
    let selection = owner.live.as_ref().map(|live| live.candidate.id.as_str());
    let revalidate = || -> Result<()> {
        anyhow::ensure!(
            entry
                .resolve(selection)?
                .is_some_and(|current| mux::same_server(current.server, owner.server)),
            mux::OwnershipError::Unavailable
        );
        Ok(())
    };
    // Check the entire selected session before closing its first member.
    let scope = (owner.server, &session);
    let mut inventories = worker::Inventories::default();
    let mut selected = Vec::new();
    for snapshot in worker::snapshot::metadata_snapshot(&entry.path)? {
        let unavailable = mux::OwnershipError::WorkerUnavailable;
        let meta = snapshot.metadata().map_err(|_| unavailable)?;
        let Some(state) = inventories
            .project_state(meta, &entry.path, &snapshot.id, Some(scope))
            .map_err(|_| unavailable)?
        else {
            continue;
        };
        let (id, _) = meta.require_execution().map_err(|_| unavailable)?;
        anyhow::ensure!(
            !matches!(state, mux::TargetState::Unknown { .. }),
            unavailable
        );
        anyhow::ensure!(
            workers.get(&snapshot.id) == Some(&id),
            mux::OwnershipError::StaleWorker
        );
        selected.push(worker::PublishedWorker {
            generation: worker::meta::Generation::Launch(id),
            id: snapshot.id,
            worker_dir: snapshot.worker_dir,
        });
    }
    for worker in selected {
        revalidate()?;
        worker::close_owned_worker(&entry.path, &worker, Some((owner.server, &session)))?;
    }
    let _project = worker::reserve_empty_session(&entry.path, (owner.server, &session))?;
    revalidate()?;
    kill(&entry, &owner)?;
    Ok(Stop::Stopped)
}

pub(super) fn kill(entry: &registry::Entry, owner: &super::ownership::Owner) -> Result<()> {
    let session = entry.name.session()?;
    owner.server.kill_session(
        &session,
        &entry.path,
        owner.live.as_ref().map(|live| &live.pane),
    )?;
    // The runner can die with the pane before it records its own exit. Only
    // the lead verified against the killed pane may be closed here.
    if let Ok(Some(meta)) = &owner.lead {
        meta.clone().end()?;
    }
    Ok(())
}

pub(super) fn close_entry_worker(
    entry: &registry::Entry,
    worker: &worker::PublishedWorker,
    selection: Option<&str>,
) -> Result<Option<String>> {
    let _lock = Scope::ProjectSession(&entry.path).reserve()?;
    let owner = entry.resolve(selection)?;
    let session = entry.name.session()?;
    let scope = owner.as_ref().map(|owner| (owner.server, &session));
    worker::close_owned_worker(&entry.path, worker, scope)
}

#[cfg(feature = "remote")]
pub(crate) fn close_worker(
    name: &str,
    id: &str,
    generation: uuid::Uuid,
    selection: Option<&str>,
) -> Result<Closed> {
    let Some(entry) = registry::find(name)? else {
        return Ok(Closed::NotFound);
    };
    let Some(worker) = worker::PublishedWorker::find(&entry.path, id, generation)? else {
        return Ok(Closed::NotFound);
    };
    Ok(match close_entry_worker(&entry, &worker, selection)? {
        Some(_) => Closed::Closed,
        None => Closed::NotFound,
    })
}
