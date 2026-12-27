use super::paths::{ARCHIVE_DIR, workers_dir};
#[cfg(test)]
use crate::store::atomic_write;
use crate::util::read_dir_utf8_paths;
use anyhow::{Context, Result, ensure};
use camino::{Utf8Path, Utf8PathBuf};
use std::io::ErrorKind;

pub(crate) fn worker_location(workspace: &Utf8Path, worker: &str) -> Result<Option<Utf8PathBuf>> {
    let worker_dir = workers_dir(workspace)?.join(worker);
    Ok(check_directory(&worker_dir)?.then_some(worker_dir))
}

pub(crate) fn check_directory(path: &Utf8Path) -> Result<bool> {
    let metadata = match path.symlink_metadata() {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error).with_context(|| format!("failed to inspect {path}")),
    };
    let root = path.parent().context("missing worker root")?;
    ensure!(
        metadata.is_dir() && read_dir_utf8_paths(root)?.iter().any(|entry| entry == path),
        "invalid worker directory or filesystem alias: {path}"
    );
    Ok(true)
}

pub(crate) fn worker_locations(workspace: &Utf8Path) -> Result<Vec<WorkerListEntry>> {
    Ok(read_dir_utf8_paths(&workers_dir(workspace)?)?
        .into_iter()
        .filter(|path| path.is_dir() && !path.is_symlink())
        .filter_map(|worker_dir| {
            let id = worker_dir.file_name()?.to_owned();
            (id != ARCHIVE_DIR).then_some(WorkerListEntry { id, worker_dir })
        })
        .collect())
}

#[derive(Clone, Debug)]
pub(crate) struct WorkerListEntry {
    pub(crate) id: String,
    pub(crate) worker_dir: Utf8PathBuf,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Scope;
    use crate::test_support::{self, temp_test_path};
    use std::fs;
    use std::os::unix::fs::symlink;

    #[test]
    fn lookup_and_listing_use_only_local_worker_directories() {
        let root = temp_test_path("worker-resolution-dir-only");
        let workspace = root.join("workspace");
        let local_workers_dir = workers_dir(&workspace).unwrap();
        fs::create_dir_all(&local_workers_dir).unwrap();

        let worker = "auth-fix";
        atomic_write(local_workers_dir.join("auth-fix.json"), "{}").unwrap();
        assert!(worker_location(&workspace, worker).unwrap().is_none());

        let worker_dir = local_workers_dir.join(worker);
        fs::create_dir_all(&worker_dir).unwrap();
        assert_eq!(
            worker_location(&workspace, worker).unwrap(),
            Some(worker_dir.clone())
        );

        let _lock = Scope::Worker(&workspace, worker).reserve().unwrap();
        assert!(
            Scope::Worker(&workspace, "AUTH-FIX")
                .reserve_shared()
                .is_err()
        );
        if local_workers_dir.join("AUTH-FIX").exists() {
            assert!(worker_location(&workspace, "AUTH-FIX").is_err());
        }
        symlink(&worker_dir, local_workers_dir.join("alias")).unwrap();
        assert!(worker_location(&workspace, "alias").is_err());
        fs::create_dir(local_workers_dir.join(ARCHIVE_DIR)).unwrap();
        let entries = worker_locations(&workspace).unwrap();
        assert_eq!(test_support::only(&entries).id, worker);
        fs::remove_dir_all(&worker_dir).unwrap();
        assert!(worker_location(&workspace, worker).unwrap().is_none());
        test_support::remove_workspace(&workspace).unwrap();
    }
}
