use super::meta::{in_worker, read_slot};
use super::validate_id;
use crate::commands::Output;
use crate::store::{self, Scope};
use crate::{util, wait, watch};
use anyhow::{Context, Result, bail, ensure};
use camino::{Utf8Path, Utf8PathBuf};
use std::fs;

fn evidence_root(project: &Utf8Path) -> Result<Utf8PathBuf> {
    // Deregistration deletes @state. It must not silently release this reservation.
    let root = store::paths::project_dir(project)?.with_file_name("@worker-quarantine");
    store::check_directory(&root)?;
    Ok(root)
}

// Damaged metadata cannot rule out sharing any checkout in this project.
pub(super) fn has_evidence(project: &Utf8Path) -> Result<bool> {
    Ok(!util::read_dir_utf8_paths(&evidence_root(project)?)?.is_empty())
}

// The evidence directory itself reserves the name, even after a crash.
// Keep the original spelling for operators and exclude every lock alias.
pub(super) fn ensure_available(project: &Utf8Path, id: &str) -> Result<()> {
    for path in util::read_dir_utf8_paths(&evidence_root(project)?)? {
        if path
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case(id))
        {
            bail!(
                "worker ID '{id}' reserved by quarantine at {path}. Resources may still exist. Use a different ID"
            );
        }
    }
    Ok(())
}

fn require_unreadable(dir: &Utf8Path) -> Result<anyhow::Error> {
    match read_slot(dir) {
        Ok(Some(_)) => bail!("worker metadata is readable at {dir}; refusing quarantine"),
        Ok(None) => bail!("worker metadata is missing at {dir}; refusing quarantine"),
        Err(error) => Ok(error),
    }
}

pub(crate) fn quarantine(id: &str, output: &mut Output<'_>) -> Result<()> {
    ensure!(!in_worker(), "quarantine requires a lead or operator shell");
    validate_id(id)?;
    let project = util::current_dir_utf8()?;
    let _project = Scope::Project(&project).reserve_shared()?;
    let _worker = Scope::Worker(&project, id).reserve()?;
    store::check_directory(&store::paths::project_dir(&project)?)?;
    store::check_directory(&store::workers_dir(&project)?)?;
    let dir = store::worker_location(&project, id)?
        .with_context(|| format!("unknown worker id '{id}'"))?;
    require_unreadable(&dir)?;
    let (evidence, cause) = {
        let _checkin = watch::Checkin::lock(&dir)?;
        wait::with_worker_change(&dir, || {
            let cause = require_unreadable(&dir)?;
            let root = evidence_root(&project)?;
            let evidence = root.join(id);
            ensure!(
                !store::check_directory(&evidence)?,
                "evidence already exists at {evidence}"
            );
            fs::create_dir_all(&root).with_context(|| format!("failed to create {root}"))?;
            // One same-filesystem rename preserves every entry and open descriptor.
            fs::rename(&dir, &evidence)
                .with_context(|| format!("failed to quarantine {dir} at {evidence}"))?;
            Ok((evidence, cause))
        })?
    };
    writeln!(output.out, "quarantined {id} at {evidence}")?;
    writeln!(
        output.out,
        "ID reserved. Terminal, process and checkout may still exist."
    )?;
    writeln!(output.err, "unreadable worker metadata: {cause:#}")?;
    Ok(())
}
