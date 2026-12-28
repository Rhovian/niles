use super::meta::WorkerMeta;
use crate::store::{self, atomic_write};
use crate::util::timestamp_id;
use crate::{wait, watch};
use anyhow::{Context, Result};
use camino::{Utf8Path, Utf8PathBuf};
use chrono::Utc;
use std::fs;
use uuid::Uuid;

pub(crate) const UNPUBLISHED: &str = ".unpublished";
const FINAL_PANE_FILE: &str = "final-pane.txt";
pub(super) fn final_pane_path(worker_dir: &Utf8Path) -> Utf8PathBuf {
    worker_dir.join(FINAL_PANE_FILE)
}

pub(super) fn save_final_pane(archive: &Utf8Path, text: String) -> Result<Option<Utf8PathBuf>> {
    if text.is_empty() {
        return Ok(None);
    }
    let path = final_pane_path(archive);
    atomic_write(&path, text)?;
    Ok(Some(path))
}

pub(super) struct Archive {
    root: Utf8PathBuf,
    prefix: String,
    suffix: Uuid,
}

impl Archive {
    // The slot reservation serializes sequence allocation, including across clock rollback.
    pub(super) fn prepare(workspace: &Utf8Path, worker: Option<&WorkerMeta>) -> Result<Self> {
        let root = store::archive_dir(workspace)?;
        fs::create_dir_all(&root).with_context(|| format!("failed to create {root}"))?;
        let (key, order, suffix) = match worker {
            Some(meta) => {
                let previous = store::latest_worker_archive(workspace, &meta.id)?
                    .map_or(0, |(order, _)| order);
                let order = previous
                    .checked_add(1)
                    .context("archive sequence exhausted")?;
                (
                    store::archive_key(&meta.id),
                    order,
                    meta.launch_id().unwrap_or_else(Uuid::new_v4),
                )
            }
            None => (UNPUBLISHED.to_owned(), 0, Uuid::new_v4()),
        };
        Ok(Self {
            root,
            prefix: format!("{key}-{order:016x}"),
            suffix,
        })
    }

    pub(super) fn publish(self, worker_dir: &Utf8Path) -> Result<Utf8PathBuf> {
        let stamp = timestamp_id(&Utc::now());
        let archive = self
            .root
            .join(format!("{}.{stamp}.{}", self.prefix, self.suffix.simple()));
        let _checkin = watch::Checkin::lock(worker_dir)?;
        wait::with_worker_change(worker_dir, || store::move_dir(worker_dir, &archive))?;
        Ok(archive)
    }
}
