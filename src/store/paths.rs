use crate::util;
use anyhow::{Context, Result, bail};
use camino::{Utf8Path, Utf8PathBuf};
use sha2::{Digest, Sha256};
use std::fs::{self, File, TryLockError};
use std::os::unix::fs::OpenOptionsExt;

pub(crate) const WORKERS_DIR: &str = "worker";
pub(crate) const ARCHIVE_DIR: &str = "archive";

pub(crate) fn project_key(workspace: &Utf8Path) -> Result<String> {
    if !workspace.is_absolute() {
        bail!("workspace path is not absolute: {workspace}");
    }
    Ok(hex::encode(Sha256::digest(workspace.as_str().as_bytes())))
}

pub(crate) fn project_dir(workspace: &Utf8Path) -> Result<Utf8PathBuf> {
    Ok(util::home_dir()?
        .join(".niles/state")
        .join(project_key(workspace)?)
        .join("@state"))
}

pub(crate) fn workers_dir(workspace: &Utf8Path) -> Result<Utf8PathBuf> {
    Ok(project_dir(workspace)?.join(WORKERS_DIR))
}

pub(crate) fn archive_dir(workspace: &Utf8Path) -> Result<Utf8PathBuf> {
    let path = workers_dir(workspace)?.join(ARCHIVE_DIR);
    super::worker::check_directory(&path)?;
    Ok(path)
}

// Serialized variant names and field order are the on-disk keys shared with older clients.
#[derive(Debug, serde::Serialize)]
pub(crate) enum Scope<'a> {
    Project(&'a Utf8Path),
    ProjectSession(&'a Utf8Path),
    Worker(&'a Utf8Path, &'a str),
    Tree(&'a Utf8Path),
    Trash(&'a Utf8Path),
    Pane(&'a str),
    Manifest(&'a Utf8Path),
}

pub(crate) struct Lock {
    _file: File,
    _alias: Option<File>,
}
impl Scope<'_> {
    pub(crate) fn reserve(self) -> Result<Lock> {
        match self {
            Self::Pane(_) | Self::Trash(_) | Self::Manifest(_) => {
                self.acquire(|file| file.lock().map_err(TryLockError::Error))
            }
            Self::Project(_) | Self::ProjectSession(_) | Self::Worker(..) | Self::Tree(_) => {
                self.acquire(File::try_lock)
            }
        }
    }

    pub(crate) fn reserve_shared(self) -> Result<Lock> {
        self.acquire(File::try_lock_shared)
    }

    fn acquire(self, lock: fn(&File) -> Result<(), TryLockError>) -> Result<Lock> {
        // Never unlink these global lock inodes, including during deregistration.
        let root = util::home_dir()?.join(".niles/locks");
        fs::create_dir_all(&root)?;
        let acquire = |key: &Scope<'_>| -> Result<File> {
            let path = root.join(hex::encode(Sha256::digest(serde_json::to_vec(key)?)));
            let file = open_lock_file(&path)?;
            lock(&file).with_context(|| format!("{self:?} is busy; cannot lock {path}"))?;
            Ok(file)
        };
        // Preserve the exact on-disk key and exclude case aliases even before creation.
        let file = acquire(&self)?;
        let alias = if let Self::Worker(project, id) = self
            && id.bytes().any(|b| b.is_ascii_uppercase())
        {
            Some(acquire(&Scope::Worker(project, &id.to_ascii_lowercase()))?)
        } else {
            None
        };
        Ok(Lock {
            _file: file,
            _alias: alias,
        })
    }
}

/// Opens a worker or workspace lock file. `O_NOFOLLOW` prevents a symlink at the
/// final component from redirecting the open outside workspace state.
pub(crate) fn open_lock_file(path: &Utf8Path) -> Result<File> {
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .with_context(|| format!("failed to open {path}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util;
    use std::fs;

    #[test]
    fn workspace_keeps_its_existing_state_directory() {
        let dir = project_dir(Utf8Path::new("/workspace")).unwrap();
        assert_eq!(
            dir,
            util::home_dir()
                .unwrap()
                .join(".niles/state")
                .join("c52ddf65534b7b46035084358ab7902be4bfef220bdb503ac7039cc861905b05")
                .join("@state")
        );
    }

    #[test]
    fn keys_separate_separators_case_and_reserved_names() {
        let workspaces = [
            "/a-b",
            "/a/b",
            "/A-b",
            "/a/@state",
            "/a",
            "/a/state",
            "/é",
            "/e",
        ];
        let dirs: Vec<_> = workspaces
            .iter()
            .map(|path| project_dir(Utf8Path::new(path)).unwrap())
            .collect();
        for (index, dir) in dirs.iter().enumerate() {
            for other in dirs.iter().skip(index).skip(1) {
                assert_ne!(dir.as_str().to_lowercase(), other.as_str().to_lowercase());
                assert!(!dir.starts_with(other) && !other.starts_with(dir));
            }
        }
    }

    #[test]
    fn long_keys_use_bounded_components_and_disjoint_state_leaves() {
        let root = util::home_dir().unwrap().join(".niles/state");
        for workspace in [
            "/".to_owned(),
            "/é".into(),
            format!("/{}", "a/".repeat(libc::PATH_MAX as usize / 3)),
        ] {
            let dir = project_dir(Utf8Path::new(&workspace)).unwrap();
            let key = dir.strip_prefix(&root).unwrap();
            assert_eq!(key.iter().count(), 2);
            assert_eq!(key.iter().next().unwrap().len(), 64);
            assert_eq!(key.file_name(), Some("@state"));
            fs::create_dir_all(&dir).unwrap();
            fs::remove_dir_all(&dir).unwrap();
        }
        assert!(project_dir(Utf8Path::new("relative/path")).is_err());
    }
}
