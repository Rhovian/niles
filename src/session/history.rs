use super::{SessionMeta, sessions_dir};
use crate::diagnostics::{self, Context as DiagnosticContext, Operation};
use crate::util::read_dir_utf8_paths;
use crate::{mux, store};
use anyhow::{Context, Result, ensure};
use camino::{Utf8Path, Utf8PathBuf};
use std::{env, fs, io, os::unix::fs::OpenOptionsExt};

pub(crate) fn session_dirs(
    workspace: &Utf8Path,
) -> Result<impl DoubleEndedIterator<Item = Result<Utf8PathBuf>>> {
    Ok(read_dir_utf8_paths(&sessions_dir(workspace)?)?
        .into_iter()
        .rev()
        .filter_map(|dir| {
            match fs::symlink_metadata(&dir) {
                Ok(info) => info.is_dir().then_some(Ok(dir)),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None, // Pruned after listing.
                Err(error) => Some(Err(error).with_context(|| format!("failed to inspect {dir}"))),
            }
        }))
}

fn read(dir: &Utf8Path) -> Result<Option<(SessionMeta, String)>> {
    let record = store::read_optional_json_with_source::<SessionMeta>(&dir.join("session.json"))?;
    if let Some((meta, _)) = &record {
        ensure!(
            Some(meta.id.as_str()) == dir.file_name(),
            "session id does not match directory {dir}"
        );
    }
    Ok(record)
}

pub(crate) fn read_historical(
    workspace: &Utf8Path,
    dir: &Utf8Path,
) -> Result<Option<(SessionMeta, String)>> {
    read(dir).inspect_err(|error| {
        diagnostics::warn(
            Operation::LeadHistory,
            DiagnosticContext::project(workspace),
            diagnostics::Cause::from_error(error),
        )
    })
}

/// IDs are reserved at preparation. Only publication of session.json counts,
/// with concurrent starts ordered by ID so current lookup can stop early.
fn published<'a>(
    workspace: &'a Utf8Path,
    before: Option<&'a str>,
) -> Result<impl Iterator<Item = Result<(Utf8PathBuf, SessionMeta)>> + 'a> {
    let mut historical = before.is_some();
    Ok(session_dirs(workspace)?.filter_map(move |dir| {
        let dir = match dir {
            Ok(dir) => dir,
            Err(error) => return Some(Err(error)),
        };
        if before.is_some_and(|id| dir.file_name() >= Some(id)) {
            return None;
        }
        let (meta, _) = if historical {
            match read_historical(workspace, &dir) {
                Ok(meta) => meta?,
                Err(_) => return None,
            }
        } else {
            match read(&dir) {
                Ok(meta) => meta?,
                Err(error) => return Some(Err(error)),
            }
        };
        historical = true;
        Some(Ok((dir, meta)))
    }))
}

pub(crate) fn latest_lead(workspace: &Utf8Path) -> Result<Option<SessionMeta>> {
    lead_matching(workspace, None, |_| true)
}

pub(crate) fn lead_matching(
    workspace: &Utf8Path,
    before: Option<&str>,
    matches: impl Fn(&SessionMeta) -> bool,
) -> Result<Option<SessionMeta>> {
    for record in published(workspace, before)? {
        let (_, meta) = record?;
        if matches(&meta) {
            return Ok(Some(meta));
        }
    }
    Ok(None)
}

pub(crate) fn live_lead(workspace: &Utf8Path) -> Result<Option<SessionMeta>> {
    let server = mux::backend();
    let Some(pane) = server.current_pane()? else {
        return Ok(None);
    };
    let launch = env::var_os(mux::LEAD_LAUNCH_ENV);
    for (index, record) in published(workspace, None)?.enumerate() {
        let (dir, meta) = record?;
        if meta.workspace != workspace
            || meta.lead_pane.as_deref() != Some(&pane)
            || !mux::socket_matches(server, meta.mux_socket.as_deref())
        {
            continue;
        }
        let verified = match &meta.lead_launch {
            Some(id) => launch.as_deref() == Some(id.as_ref()),
            None => index == 0 || server.recorded_socket_id().is_none() || running(&dir)?,
        };
        return Ok((verified && meta.ended_at.is_none()).then_some(meta));
    }
    Ok(None)
}

pub(crate) fn running(dir: &Utf8Path) -> Result<bool> {
    Ok(inactive_guard(dir)?.is_none())
}

/// A shared lock excludes the runner without making other readers see a
/// running lead. See std::fs::File::try_lock_shared (Rust 1.89).
pub(crate) fn inactive_guard(dir: &Utf8Path) -> Result<Option<fs::File>> {
    let file = fs::File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
        .open(dir)
        .with_context(|| format!("failed to open {dir}"))?;
    match file.try_lock_shared() {
        Ok(()) => Ok(Some(file)),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(error)) => {
            Err(error).with_context(|| format!("failed to lock {dir}"))
        }
    }
}

pub(crate) struct History {
    pub current: Option<SessionMeta>,
    pub past: Vec<(Utf8PathBuf, SessionMeta)>,
}

pub(crate) fn history(workspace: &Utf8Path) -> Result<History> {
    let mut past = published(workspace, None)?.collect::<Result<Vec<_>>>()?;
    past.reverse();
    let current = past
        .pop_if(|(_, meta)| meta.ended_at.is_none())
        .map(|(_, meta)| meta);
    Ok(History { current, past })
}
