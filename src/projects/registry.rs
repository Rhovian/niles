use crate::mux::{self, Backend, SessionName, WindowTarget};
#[cfg(test)]
use crate::store::atomic_write;
use crate::store::{Scope, paths};
use crate::util::{self, read_dir_utf8_paths, utf8_path};
use crate::{session, worker};
use anyhow::{Context, Result, bail};
use camino::{Utf8Path, Utf8PathBuf};
use std::fs;
use std::io::{self, Error};
use std::os::unix::fs::symlink;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ProjectName(String);

impl ProjectName {
    pub fn parse(name: &str) -> Result<Self> {
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            bail!("project name must use ASCII letters, digits, _ or -");
        }
        Ok(Self(name.to_owned()))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
    pub fn session(&self) -> Result<SessionName> {
        SessionName::new(self.0.clone())
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    pub name: ProjectName,
    pub path: Utf8PathBuf,
}

impl Entry {
    pub(super) fn window(&self, window: &str) -> Result<WindowTarget> {
        WindowTarget::new(self.name.session()?, window)
    }

    pub(super) fn session_owner(&self) -> Result<Option<&'static dyn Backend>> {
        let owner = self.scan_owners(|_| true)?;
        if owner.is_none()
            && let Ok(Some(meta)) = session::latest_lead(&self.path)
            && let Some(Err(error)) = recorded_owner(Some(&meta))
        {
            return Err(error.context(mux::OwnershipError::Unavailable));
        }
        Ok(owner)
    }

    fn scan_owners(
        &self,
        relevant: impl Fn(&dyn Backend) -> bool,
    ) -> Result<Option<&'static dyn Backend>> {
        let session = self.name.session()?;
        let mut owner = None;
        let mut unavailable = None;
        for server in mux::connections()? {
            match server.project_session(&session) {
                Ok(Some(path)) if path == self.path.as_str() => {
                    if owner.replace(server).is_some() {
                        return Err(mux::OwnershipError::Ambiguous)
                            .with_context(|| format!("project {}", self.name.as_str()));
                    }
                }
                Err(error) if relevant(server) => unavailable = Some(error),
                Ok(_) | Err(_) => continue,
            }
        }
        match unavailable {
            Some(error) => Err(error.context(mux::OwnershipError::Unavailable)),
            None => Ok(owner),
        }
    }

    pub(super) fn live_owner(&self) -> Result<Option<&'static dyn Backend>> {
        let saved = session::latest_lead(&self.path)?;
        let expected = recorded_owner(saved.as_ref());
        let server = self.scan_owners(
            |server| matches!(&expected, Some(Ok(expected)) if same_server(*expected, server)),
        )?;
        let Some(server) = server else {
            if let Some(Err(error)) = expected {
                return Err(error);
            }
            return Ok(None);
        };
        Ok(server
            .lead_running(&self.name.session()?)?
            .then_some(server))
    }

    pub(super) fn local_window(&self, window: &str) -> Result<WindowTarget> {
        let server = self
            .session_owner()?
            .context("project session is unavailable")?;
        self.window_on_local(server, window)
    }

    pub(super) fn window_on_local(
        &self,
        server: &dyn Backend,
        window: &str,
    ) -> Result<WindowTarget> {
        anyhow::ensure!(
            same_server(server, mux::backend()),
            "project session is on another multiplexer or socket"
        );
        self.window(window)
    }
}

fn recorded_owner(meta: Option<&session::SessionMeta>) -> Option<Result<&'static dyn Backend>> {
    let meta = meta?;
    let pane = meta.lead_pane.as_deref()?;
    Some(mux::owner(pane, meta.mux_socket.as_deref()))
}

fn same_server(left: &dyn Backend, right: &dyn Backend) -> bool {
    left.namespace() == right.namespace() && left.recorded_socket_id() == right.recorded_socket_id()
}

pub(super) fn directory() -> Result<Utf8PathBuf> {
    Ok(util::home_dir()?.join(".niles/projects"))
}

pub(crate) fn entries() -> Result<Vec<Entry>> {
    read_dir_utf8_paths(&directory()?)?
        .into_iter()
        .filter(|link| !link.file_name().is_some_and(|name| name.starts_with('.')))
        .map(|link| {
            let name = ProjectName::parse(link.file_name().context("registry entry has no name")?)?;
            let path = utf8_path(
                fs::read_link(&link).with_context(|| format!("invalid registry link {link}"))?,
                "registry target",
            )?;
            if !path.is_absolute() {
                bail!("registry target for {} is not absolute", name.as_str());
            }
            Ok(Entry { name, path })
        })
        .collect()
}

pub(super) fn register(name: &ProjectName, path: &Utf8Path) -> io::Result<()> {
    let dir = directory().map_err(Error::other)?;
    fs::create_dir_all(&dir)?;
    symlink(path, dir.join(name.as_str()))
}

pub(super) fn find(name: &str) -> Result<Option<Entry>> {
    Ok(entries()?
        .into_iter()
        .find(|entry| entry.name.as_str() == name))
}

/// Close the registered project's session and remove its orchestration data.
pub(super) fn deregister(entry: &Entry) -> Result<()> {
    let link = directory()?.join(entry.name.as_str());
    if fs::read_link(&link)? != entry.path.as_std_path() {
        bail!("registration changed; select the project again");
    }
    if !entry.path.is_absolute()
        || entry.path.parent().is_none()
        || entry.path.components().any(|part| {
            matches!(
                part,
                camino::Utf8Component::ParentDir | camino::Utf8Component::CurDir
            )
        })
    {
        bail!("unsafe project path: {}", entry.path);
    }
    let _session = Scope::ProjectSession(&entry.path).reserve()?;
    let _lock = Scope::Deregister(&entry.path).reserve()?;
    if let Some(server) = entry.session_owner()? {
        server.kill_session(&entry.name.session()?)?;
    }
    worker::remove_project_worktrees(&entry.path)?;
    util::remove_dir_all_if_exists(&paths::project_dir(&entry.path)?)?;
    fs::remove_file(&link).with_context(|| format!("remove registration {link}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{test_support, util};

    #[test]
    fn names_fit_tmux_sessions() {
        assert!(ProjectName::parse("api_2-prod").is_ok());
        for name in ["", "a.b", "two words", "é"] {
            assert!(ProjectName::parse(name).is_err());
        }
    }
    #[test]
    fn deregister_deletes_live_worker_state_and_dirty_managed_trees() {
        use crate::{
            store,
            test_support::{remove_workspace, temp_dir, temp_test_path, write_worker_meta},
        };
        let project = temp_dir("deregister");
        let git = |args: &[&str]| {
            let output = util::git_command()
                .current_dir(&project)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap()
        };
        git(&["init"]);
        git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "--allow-empty",
            "-m",
            "initial",
        ]);
        let trees = util::home_dir()
            .unwrap()
            .join(".niles/trees")
            .join(project.strip_prefix("/").unwrap());
        let tree = trees.join("managed");
        let external = temp_test_path("external-tree");
        git(&["worktree", "add", "-b", "managed", tree.as_str()]);
        git(&["worktree", "add", "-b", "external", external.as_str()]);
        atomic_write(tree.join("dirty"), "uncommitted").unwrap();
        let name = ProjectName::parse(project.file_name().unwrap()).unwrap();
        register(&name, &project).unwrap();
        let entry = Entry {
            name,
            path: project.to_path_buf(),
        };
        let state = store::paths::project_dir(&project).unwrap();
        let created_at = "2026-01-01T00:00:00Z".parse().unwrap();
        write_worker_meta(&project, "w", "api:w", created_at, None);
        let link = directory().unwrap().join(entry.name.as_str());
        deregister(&entry).unwrap();
        assert!(link.symlink_metadata().is_err());
        assert!(!state.exists());
        assert!(!tree.exists());
        assert!(project.join(".git").exists() && external.exists());
        assert!(!git(&["worktree", "list", "--porcelain"]).contains(tree.as_str()));
        git(&["worktree", "remove", external.as_str()]);
        fs::remove_dir_all(trees).unwrap();
        remove_workspace(&project).unwrap();
    }

    #[test]
    fn deregister_missing_project_and_refuse_changed_registration() {
        let path = test_support::temp_test_path("missing-project");
        let name = ProjectName::parse(path.file_name().unwrap()).unwrap();
        register(&name, &path).unwrap();
        let trees = util::home_dir()
            .unwrap()
            .join(".niles/trees")
            .join(path.strip_prefix("/").unwrap());
        fs::create_dir_all(trees.join("feat/stale")).unwrap();
        let mut entry = Entry { name, path };
        entry.path.push("changed");
        assert!(
            deregister(&entry)
                .unwrap_err()
                .to_string()
                .contains("registration changed")
        );
        entry.path.pop();
        deregister(&entry).unwrap();
        assert!(find(entry.name.as_str()).unwrap().is_none());
        assert!(!trees.exists());
    }
}
