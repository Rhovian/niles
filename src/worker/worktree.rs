use super::meta::read_meta_if_exists;
use crate::diagnostics::{self, Context as DiagnosticContext, Operation};
use crate::store::{self, Lock, Scope};
use crate::util;
use crate::workspace_manifest::WorktreeConfig;
use anyhow::{Context, Result, bail};
use camino::{Utf8Component, Utf8Path, Utf8PathBuf};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::{fs, io};
use uuid::Uuid;

const DETACHED_HEAD: &str = "(detached HEAD)";
const TRASH: &str = ".trash";

pub enum SpawnTree {
    Path(Utf8PathBuf),
    Worktree {
        branch: String,
        base: Option<String>,
    },
}

impl SpawnTree {
    pub(super) fn path(&self, workspace: &Utf8Path) -> Result<Utf8PathBuf> {
        match self {
            Self::Path(path) => path
                .canonicalize_utf8()
                .with_context(|| format!("failed to resolve tree {path}")),
            Self::Worktree { branch, .. } => {
                git(workspace, &["check-ref-format", "--branch", branch])?;
                Ok(root(workspace)?.join(branch))
            }
        }
    }
}

fn git(workspace: &Utf8Path, args: &[&str]) -> Result<String> {
    let output = util::git_command()
        .args(args)
        .current_dir(workspace)
        .output()
        .with_context(|| format!("run git {}", args.join(" ")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("git {} failed: {}", args.join(" "), stderr.trim());
    }
    String::from_utf8(output.stdout).context("git output is not UTF-8")
}

// Keyed by the full workspace path so two workspaces with the same name never share a root.
fn root(workspace: &Utf8Path) -> Result<Utf8PathBuf> {
    let workspace = workspace
        .strip_prefix("/")
        .context("workspace path is not absolute")?;
    if workspace
        .components()
        .any(|part| part == Utf8Component::ParentDir)
    {
        bail!("workspace path contains parent traversal: {workspace}");
    }
    let home = util::home_dir()?.canonicalize_utf8()?;
    Ok(home.join(".niles/trees").join(workspace))
}

#[expect(clippy::disallowed_methods, reason = "detached HEAD")]
fn registered_worktrees(workspace: &Utf8Path) -> Result<Vec<(Utf8PathBuf, String)>> {
    // Git's -z porcelain preserves paths verbatim and separates records with two NULs:
    // https://git-scm.com/docs/git-worktree#_porcelain_format
    git(workspace, &["worktree", "list", "--porcelain", "-z"])?
        .split("\0\0")
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            let mut fields = entry.split('\0');
            let path = fields
                .next()
                .and_then(|field| field.strip_prefix("worktree "))
                .context("worktree record has no path")?;
            let branch = fields.find_map(|field| field.strip_prefix("branch "));
            Ok((
                Utf8PathBuf::from(path),
                branch.unwrap_or(DETACHED_HEAD).to_owned(),
            ))
        })
        .collect()
}

fn registered_branch(workspace: &Utf8Path, path: &Utf8Path) -> Result<Option<String>> {
    Ok(registered_worktrees(workspace)?
        .into_iter()
        .find_map(|(tree, branch)| (tree == path).then_some(branch)))
}

pub(super) fn create_or_join(
    workspace: &Utf8Path,
    path: &Utf8Path,
    branch: &str,
    base: Option<&str>,
    config: Option<&WorktreeConfig>,
) -> Result<()> {
    let state = store::paths::project_dir(workspace)?
        .join("worktrees")
        .join(branch);
    fs::create_dir_all(&state).with_context(|| format!("create worktree state {state}"))?;
    // Git forbids branch components starting with '.', so these files cannot collide with branches.
    let pending = state.join(".pending");
    // A released lock cannot distinguish successful setup from a dead creator.
    if pending
        .try_exists()
        .with_context(|| format!("inspect {pending}"))?
    {
        bail!(
            "worktree {branch} creation/setup is incomplete; stop any setup process, remove the incomplete worktree, then remove {pending} before recreating it"
        );
    }
    let wanted = format!("refs/heads/{branch}");
    match registered_branch(workspace, path)? {
        Some(found) if found == wanted => {
            if base.is_some() {
                bail!("tree for {branch} exists at {path}; omit --base to join it");
            }
            Ok(())
        }
        Some(found) => bail!("tree at {path} is on {found}, not {wanted}"),
        None => {
            let mut args = vec!["worktree", "add"];
            if let Some(base) = base {
                args.extend(["--no-track", "-b", branch, path.as_str(), base]);
            } else {
                args.extend([path.as_str(), branch]);
            }
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&pending)
                .with_context(|| format!("record unfinished worktree creation in {pending}"))?;
            git(workspace, &args)?;
            if let Some(config) = config
                && let Some(command) = &config.setup
                && let Err(error) = setup(path, command, config)
            {
                // A failed creation must not become a reusable tree whose setup never finished.
                git(workspace, &["worktree", "remove", "--force", path.as_str()])
                    .with_context(|| format!("{error:#}; also failed to remove new tree {path}"))?;
                fs::remove_file(&pending)
                    .with_context(|| format!("{error:#}; failed to clear {pending}"))?;
                return Err(error);
            }
            fs::remove_file(&pending)
                .with_context(|| format!("complete worktree creation: remove {pending}"))?;
            Ok(())
        }
    }
}

fn setup(path: &Utf8Path, command: &str, config: &WorktreeConfig) -> Result<()> {
    let status = Command::new("sh")
        .args(["-c", command])
        .current_dir(path)
        .envs(&config.env)
        .stdin(Stdio::null())
        .stdout(Stdio::from(io::stderr()))
        .status()
        .with_context(|| format!("run worktree setup in {path}"))?;
    if !status.success() {
        bail!("worktree setup in {path} failed: {status}");
    }
    Ok(())
}

pub(super) fn retire(workspace: &Utf8Path, tree: &Utf8Path, _lock: Lock) -> Result<Option<String>> {
    let root = root(workspace)?;
    if !tree.starts_with(&root) || registered_branch(workspace, tree)?.is_none() {
        return Ok(None);
    }
    for entry in store::worker_locations(workspace)? {
        if read_meta_if_exists(&entry.worker_dir)?
            .is_some_and(|meta| meta.tree.as_deref() == Some(tree))
        {
            return Ok(Some(format!("kept: in use by {}", entry.id)));
        }
    }
    let dirty = git(tree, &["status", "--porcelain"])?.lines().count();
    if dirty > 0 {
        return Ok(Some(format!("kept: {dirty} uncommitted files")));
    }
    let commits = git(tree, &["rev-list", "HEAD", "--not", "--remotes"])?
        .lines()
        .count();
    if commits > 0 {
        return Ok(Some(format!("kept: {commits} commits not on any remote")));
    }
    // Git only checks for submodules while the old checkout exists.
    // https://github.com/git/git/blob/v2.50.1/builtin/worktree.c
    let admin = git(tree, &["rev-parse", "--absolute-git-dir"])?;
    let admin = Utf8Path::new(admin.strip_suffix('\n').context("missing Git directory")?);
    if admin.join("modules").try_exists()?
        || git(tree, &["submodule", "status"])?
            .lines()
            .any(|line| !line.starts_with('-'))
    {
        bail!("working trees containing submodules cannot be moved or removed");
    }
    trash_worktree(workspace, tree, &root.join(TRASH))?;
    Ok(Some(format!("removed: {tree}")))
}

fn trash_worktree(workspace: &Utf8Path, tree: &Utf8Path, trash: &Utf8Path) -> Result<()> {
    let _trash_lock = Scope::Trash(trash).reserve()?;
    fs::create_dir_all(trash).with_context(|| format!("create {trash}"))?;
    let retired = trash.join(Uuid::new_v4().to_string());
    fs::rename(tree, &retired).with_context(|| format!("move {tree} to {retired}"))?;
    if let Err(error) = git(workspace, &["worktree", "remove", tree.as_str()]) {
        fs::rename(&retired, tree)
            .with_context(|| format!("{error:#}; failed to restore {tree} from {retired}"))?;
        return Err(error);
    }
    let cleanup = Command::new("rm")
        .args(["-rf", "--", retired.as_str()])
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(anyhow::Error::from);
    diagnostics::observe_result(
        Operation::WorktreeTrash,
        DiagnosticContext::project(workspace),
        &cleanup,
    );
    Ok(())
}

/// Snapshot entries after any in-flight Git removal or rollback completes.
pub(crate) fn trashed_worktrees(workspace: &Utf8Path) -> Result<Vec<Utf8PathBuf>> {
    let trash = root(workspace)?.join(TRASH);
    let _trash_lock = Scope::Trash(&trash).reserve()?;
    util::read_dir_utf8_paths(&trash)
}

/// Use Git to remove only this repository's managed trees, including dirty trees.
pub(crate) fn remove_project_worktrees(workspace: &Utf8Path) -> Result<()> {
    let root = root(workspace)?;
    if !root.try_exists()? {
        return Ok(());
    }
    if !workspace.try_exists()? {
        // A moved or deleted workspace leaves git nothing to ask; its trees' commits live in
        // the repository wherever it went, and `git worktree prune` there drops the stale entries.
        return util::remove_dir_all_if_exists(&root);
    }
    let root = util::utf8_path(fs::canonicalize(root)?, "managed worktree root")?;
    for (path, _) in registered_worktrees(workspace)? {
        if path != workspace && path.starts_with(&root) {
            git(workspace, &["worktree", "remove", "--force", path.as_str()])?;
        }
    }
    Ok(())
}
