use crate::mux::{self, Backend, SessionName, WindowTarget, same_server};
#[cfg(test)]
use crate::store::atomic_write;
use crate::store::{Scope, paths};
use crate::util::{self, read_dir_utf8_paths, utf8_path};
use crate::worker;
use anyhow::{Context, Result, bail};
use camino::{Utf8Path, Utf8PathBuf};
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::{MetadataExt, symlink};

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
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

#[derive(Clone, Eq, Ord, PartialEq, PartialOrd)]
#[cfg_attr(test, derive(Default))]
struct LinkIdentity {
    device: u64,
    inode: u64,
    ctime: i64,
    ctime_nsec: i64,
}

#[derive(Clone, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct Entry {
    pub name: ProjectName,
    pub path: Utf8PathBuf,
    identity: LinkIdentity,
}

#[derive(PartialEq, Eq)]
pub(super) enum View {
    Lead,
    Worker(worker::PublishedWorker),
}

impl Entry {
    #[cfg(test)]
    pub(super) fn fixture(name: &str, path: Utf8PathBuf) -> Self {
        Self {
            name: ProjectName::parse(name).unwrap(),
            path,
            identity: Default::default(),
        }
    }

    fn read(link: &Utf8Path) -> Result<Self> {
        let name = ProjectName::parse(link.file_name().context("registry entry has no name")?)?;
        // Capture the link itself before reading its target. A recreated link
        // can point to the same path, and an inode number can be reused.
        let meta = link.symlink_metadata()?;
        let identity = LinkIdentity {
            device: meta.dev(),
            inode: meta.ino(),
            ctime: meta.ctime(),
            ctime_nsec: meta.ctime_nsec(),
        };
        let path = utf8_path(
            fs::read_link(link).with_context(|| format!("invalid registry link {link}"))?,
            "registry target",
        )?;
        if !path.is_absolute() {
            bail!("registry target for {} is not absolute", name.as_str());
        }
        Ok(Self {
            name,
            path,
            identity,
        })
    }

    pub(super) fn checked_link(&self) -> Result<Utf8PathBuf> {
        let link = directory()?.join(self.name.as_str());
        if Self::read(&link)? != *self {
            bail!("registration changed; select the project again");
        }
        Ok(link)
    }

    pub(super) fn window(&self, window: &str) -> Result<WindowTarget> {
        WindowTarget::new(self.name.session()?, window)
    }

    pub(super) fn live_owner(&self) -> Result<Option<&'static dyn Backend>> {
        Ok(self
            .discover(None)?
            .into_owner()?
            .filter(|owner| owner.live.is_some())
            .map(|owner| owner.server))
    }

    pub(super) fn local_target(&self, view: &View, selection: Option<&str>) -> Result<mux::Target> {
        let server = self
            .resolve(selection)?
            .context("project session is unavailable")?;
        anyhow::ensure!(
            same_server(server.server, mux::backend()),
            "project session is on another multiplexer or socket"
        );
        if let View::Worker(worker) = view {
            return worker.view_target(&self.path, &self.name.session()?);
        }
        let live = server.live.context(mux::OwnershipError::Unavailable)?;
        mux::Target::pane_on(server.server, &live.pane.id)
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

pub(crate) fn directory() -> Result<Utf8PathBuf> {
    Ok(util::home_dir()?.join(".niles/projects"))
}

pub(crate) fn entries() -> Result<Vec<Entry>> {
    read_dir_utf8_paths(&directory()?)?
        .into_iter()
        .filter(|link| !link.file_name().is_some_and(|name| name.starts_with('.')))
        .map(|link| Entry::read(&link))
        .collect()
}

pub(super) fn register(name: &ProjectName, path: &Utf8Path) -> Result<Entry> {
    let _lock = Scope::Project(path).reserve()?;
    anyhow::ensure!(
        path.canonicalize_utf8()?.as_str() == path.as_str() && path.is_dir(),
        "project directory changed: {path}"
    );
    if let Some(existing) = entries()?
        .into_iter()
        .find(|entry| entry.path == path && entry.name != *name)
    {
        bail!(
            "project directory is already registered as {}",
            existing.name.as_str()
        );
    }
    let dir = directory()?;
    fs::create_dir_all(&dir)?;
    let link = dir.join(name.as_str());
    match symlink(path, &link) {
        Ok(()) => Entry::read(&link),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            bail!("Name {} is already taken.", name.as_str())
        }
        Err(error) => Err(error).context("failed to register project"),
    }
}

pub(crate) fn find(name: &str) -> Result<Option<Entry>> {
    Ok(entries()?
        .into_iter()
        .find(|entry| entry.name.as_str() == name))
}

/// Close the registered project's session and remove its orchestration data.
pub(super) fn deregister(entry: &Entry, selection: Option<&str>) -> Result<String> {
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
    let _lock = Scope::Project(&entry.path).reserve()?;
    let link = entry.checked_link()?;
    if let Some(owner) = entry.resolve(selection)? {
        anyhow::ensure!(
            !owner.contested,
            "close the conflicting sessions before deregistering"
        );
        super::lifecycle::kill(entry, &owner)?;
    }
    let note = worker::remove_project_worktrees(&entry.path)?;
    util::remove_dir_all_if_exists(&paths::project_dir(&entry.path)?)?;
    fs::remove_file(&link).with_context(|| format!("remove registration {link}"))?;
    let name = entry.name.as_str();
    Ok(match note {
        Some(reason) => format!("deregistered {name}, {reason}"),
        None => format!("deregistered {name}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projects::prune;
    use crate::test_support::{self, assert_err_contains, temp_dir};
    use chrono::Utc;

    fn registered(path: &Utf8Path) -> Entry {
        let name = ProjectName::parse(path.file_name().unwrap()).unwrap();
        register(&name, path).unwrap()
    }

    #[test]
    fn names_fit_tmux_sessions() {
        assert!(ProjectName::parse("api_2-prod").is_ok());
        for name in ["", "a.b", "two words", "é"] {
            assert!(ProjectName::parse(name).is_err());
        }
    }
    #[test]
    fn deregister_deletes_live_worker_state_and_dirty_managed_trees() {
        let dir = temp_dir("deregister");
        let project = dir.canonicalize_utf8().unwrap();
        let git = |args: &[&str]| worker::git(&project, args).unwrap();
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
        let entry = registered(&project);
        let checkout = |branch: &str| {
            let path = worker::checkout(&project, branch).unwrap();
            worker::create_or_join(&project, &path, branch, Some("HEAD"), None).unwrap();
            path
        };
        let tree = checkout("managed");
        let external = checkout("external");
        git(&["worktree", "remove", external.as_str()]);
        git(&["worktree", "add", external.as_str(), "external"]);
        atomic_write(tree.join("dirty"), "uncommitted").unwrap();
        let state = paths::project_dir(&project).unwrap();
        let evidence = state.with_file_name("@worker-quarantine").join("unknown");
        fs::create_dir_all(&evidence).unwrap();
        let note = deregister(&entry, None).unwrap();
        assert!(note.contains("quarantine"));
        assert!(tree.join("dirty").exists());
        fs::remove_dir(&evidence).unwrap();
        let entry = registered(&project);
        let created_at = "2026-01-01T00:00:00Z".parse().unwrap();
        test_support::write_worker_meta(&project, "w", "api:w", created_at, None);
        let link = directory().unwrap().join(entry.name.as_str());
        deregister(&entry, None).unwrap();
        assert!(link.symlink_metadata().is_err());
        assert!(!state.exists());
        assert!(!tree.exists());
        assert!(project.join(".git").exists() && external.exists());
        assert!(!git(&["worktree", "list", "--porcelain"]).contains(tree.as_str()));
        git(&["worktree", "remove", external.as_str()]);
        fs::remove_dir(tree.parent().unwrap()).unwrap();
    }

    #[test]
    fn deregister_missing_project_and_refuse_changed_registration() {
        let project = temp_dir("missing-project");
        let path = project.canonicalize_utf8().unwrap();
        let entry = registered(&path);
        drop(project);
        let link = entry.checked_link().unwrap();
        let trees = test_support::home_dir()
            .join(".niles/trees")
            .join(path.strip_prefix("/").unwrap());
        let legacy = trees.join(".trash/stale");
        let retired = worker::checkout(&path, "stale")
            .unwrap()
            .ancestors()
            .nth(2)
            .unwrap()
            .join("retired")
            .join(uuid::Uuid::new_v4().to_string());
        fs::create_dir_all(&legacy).unwrap();
        fs::create_dir_all(&retired).unwrap();
        let new_link = link.with_file_name(".replacement");
        symlink(&path, &new_link).unwrap();
        fs::rename(new_link, &link).unwrap();
        let replacement = Entry::read(&link).unwrap();
        assert_err_contains(deregister(&entry, None), "registration changed");
        let now = Utc::now();
        let prune = |observed| prune::project(observed, now, now, true);
        assert_err_contains(prune(&entry), "registration changed");
        let session = Scope::ProjectSession(&path).reserve().unwrap();
        assert_err_contains(prune(&replacement), "busy");
        drop(session);
        let active = Scope::Project(&path).reserve_shared().unwrap();
        assert_err_contains(prune(&replacement), "busy");
        assert_err_contains(deregister(&replacement, None), "busy");
        assert!(retired.exists());
        drop(active);
        deregister(&replacement, None).unwrap();
        assert!(link.symlink_metadata().is_err());
        assert!(legacy.exists());
        fs::remove_dir(retired).unwrap();
        fs::remove_dir_all(trees).unwrap();
    }
}
