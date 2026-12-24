use super::registry;
#[cfg(feature = "remote")]
use crate::diagnostics::{self, Cause, Context, Operation};
use crate::{mux, store::Scope, theme::Theme};
#[cfg(feature = "remote")]
use crate::{worker, workspace_manifest};
use anyhow::Result;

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
    if !workspace_manifest::unattended(&entry.path)? {
        return Ok(Start::Conflict("No saved manifest; start once at the desk"));
    }
    let _lock = Scope::ProjectSession(&entry.path).reserve()?;
    let server = match entry.session_owner() {
        Ok(Some(server)) => server,
        Ok(None) => {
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
        Err(error) => {
            diagnostics::warn(
                Operation::RemoteStart,
                Context::project(&entry.path),
                Cause::from_error(&error),
            );
            return Ok(Start::Conflict("Project session ownership is unavailable"));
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
    let server = match entry.session_owner()? {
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
    let session = entry.name.session()?;
    if server.project_session(&session)?.as_deref() == Some(entry.path.as_str())
        && server.lead_running(&session)?
    {
        return Ok(());
    }
    server.open_session(&session, &entry.path, start, theme)
}

#[cfg(feature = "remote")]
pub(crate) fn stop(name: &str) -> Result<Stop> {
    let Some(entry) = registry::find(name)? else {
        return Ok(Stop::NotRunning);
    };
    let _lock = Scope::ProjectSession(&entry.path).reserve()?;
    let session = entry.name.session()?;
    let Some(server) = entry.session_owner()? else {
        return Ok(Stop::NotRunning);
    };
    for worker in worker::live_worker_locations(&entry.path)? {
        worker::close_owned_worker(&entry.path, &worker.id)?;
    }
    if server.project_session(&session)?.as_deref() != Some(entry.path.as_str()) {
        return Ok(Stop::NotRunning);
    }
    if let Err(error) = server.kill_session(&session) {
        // A concurrent stop is success only once our tagged session is gone.
        if server.project_session(&session)?.as_deref() == Some(entry.path.as_str()) {
            return Err(error);
        }
        diagnostics::advisory(
            Operation::RemoteStop,
            Context::project(&entry.path),
            Cause::from_error(&error),
        );
    }
    Ok(Stop::Stopped)
}

#[cfg(feature = "remote")]
pub(crate) fn close_worker(name: &str, id: &str) -> Result<Closed> {
    let Some(entry) = registry::find(name)? else {
        return Ok(Closed::NotFound);
    };
    Ok(match worker::close_owned_worker(&entry.path, id)? {
        Some(_) => Closed::Closed,
        None => Closed::NotFound,
    })
}
