use std::{fs, io::ErrorKind};

use anyhow::{Context, Result};
use camino::Utf8Path;
use chrono::{DateTime, Duration, Utc};

use super::registry;
use crate::{store, util, worker};

mod leads;

pub fn run(older_than: u32, apply: bool) -> Result<()> {
    let now = Utc::now();
    let cutoff = now
        .checked_sub_signed(Duration::days(i64::from(older_than)))
        .context("--older-than exceeds the timestamp range")?;
    for entry in registry::entries()? {
        project(&entry, now, cutoff, apply)?;
    }
    Ok(())
}

pub(super) fn project(
    entry: &registry::Entry,
    now: DateTime<Utc>,
    cutoff: DateTime<Utc>,
    apply: bool,
) -> Result<()> {
    let missing = || match entry.path.metadata() {
        Ok(meta) => Ok(!meta.is_dir()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error),
    };
    let was_missing = missing()?;
    let project = store::Scope::Project(&entry.path);
    let _session = (apply && was_missing)
        .then(|| store::Scope::ProjectSession(&entry.path).reserve())
        .transpose()?;
    let _lock = match (apply, was_missing) {
        (false, _) => None,
        (true, true) => Some(project.reserve()?),
        (true, false) => Some(project.reserve_shared()?),
    };
    let trash = worker::trashed_worktrees(&entry.path)?;
    let link = entry.checked_link()?;
    for path in trash {
        if apply {
            util::remove_dir_all_if_exists(&path)?;
        }
        print_removal(&path, apply);
    }
    if was_missing && missing()? {
        if apply {
            fs::remove_file(&link).with_context(|| format!("failed to remove {link}"))?;
        }
        print_removal(&link, apply);
        return Ok(());
    }
    for (timestamp, path) in store::worker_archives(&entry.path)? {
        if timestamp < cutoff {
            remove_directory(&path, apply)?;
        }
    }
    leads::prune(&entry.path, now, cutoff, apply)
}

fn remove_directory(path: &Utf8Path, apply: bool) -> Result<()> {
    if apply {
        fs::remove_dir_all(path).with_context(|| format!("failed to remove {path}"))?;
    }
    print_removal(path, apply);
    Ok(())
}

fn print_removal(path: &Utf8Path, apply: bool) {
    let action = if apply { "removed" } else { "would remove" };
    println!("{action} {path}");
}
