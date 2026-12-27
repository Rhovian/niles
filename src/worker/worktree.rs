use super::meta::{WorkerTree, read_meta_if_exists};
use crate::diagnostics::{self, Context as DiagnosticContext, Operation};
use crate::store::{self, Lock, Scope};
use crate::util;
use crate::workspace_manifest::WorktreeConfig;
use anyhow::{Context, Result, bail};
use camino::{Utf8Path, Utf8PathBuf};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::{fs, io};
use uuid::Uuid;

pub enum SpawnTree {
    Path(Utf8PathBuf),
    Worktree {
        branch: String,
        base: Option<String>,
    },
}

impl SpawnTree {
    pub(super) fn resolve(&self, workspace: &Utf8Path) -> Result<WorkerTree> {
        match self {
            Self::Path(path) => path
                .canonicalize_utf8()
                .map(WorkerTree::External)
                .with_context(|| format!("failed to resolve tree {path}")),
            Self::Worktree { branch, .. } => {
                git(workspace, &["check-ref-format", "--branch", branch])?;
                checkout(workspace, branch).map(WorkerTree::Managed)
            }
        }
    }
}

pub(crate) fn git(workspace: &Utf8Path, args: &[&str]) -> Result<String> {
    let output = util::git_command()
        .args(args)
        .current_dir(workspace)
        .output()
        .with_context(|| format!("run git {} in {workspace}", args.join(" ")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("git {} failed: {}", args.join(" "), stderr.trim());
    }
    String::from_utf8(output.stdout).context("git output is not UTF-8")
}

fn root(workspace: &Utf8Path) -> Result<Utf8PathBuf> {
    let home = util::home_dir()?.join(".niles");
    let checkouts = home.join("checkouts");
    let base = if metadata(&checkouts)?.is_some() {
        canonical(&checkouts)?
    } else {
        canonical(&home)?.join("checkouts")
    };
    Ok(base.join(store::paths::project_key(workspace)?))
}

pub(crate) fn checkout(workspace: &Utf8Path, branch: &str) -> Result<Utf8PathBuf> {
    Ok(root(workspace)?
        .join("active")
        .join(hex::encode(Sha256::digest(branch))))
}

fn metadata(path: &Utf8Path) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("inspect {path}")),
    }
}

fn canonical(path: &Utf8Path) -> Result<Utf8PathBuf> {
    path.canonicalize_utf8()
        .with_context(|| format!("resolve {path}"))
}

fn require_canonical(path: &Utf8Path) -> Result<()> {
    anyhow::ensure!(
        canonical(path)? == path,
        "aliased checkout directory {path}"
    );
    Ok(())
}

fn admin_dir(tree: &Utf8Path) -> Result<Utf8PathBuf> {
    let admin = git(tree, &["rev-parse", "--absolute-git-dir"])?;
    Ok(admin
        .strip_suffix('\n')
        .context("missing Git directory")?
        .into())
}

fn ready(tree: &Utf8Path) -> Result<bool> {
    Ok(metadata(&admin_dir(tree)?.join("niles-ready"))?.is_some_and(|file| file.is_file()))
}

fn registered_checkouts(workspace: &Utf8Path) -> Result<BTreeSet<Utf8PathBuf>> {
    // Git's -z porcelain preserves paths verbatim and separates records with two NULs:
    // https://git-scm.com/docs/git-worktree#_porcelain_format
    let listing = git(workspace, &["worktree", "list", "--porcelain", "-z"])?;
    let mut trees = BTreeSet::new();
    for entry in listing.split("\0\0").filter(|entry| !entry.is_empty()) {
        let mut fields = entry.split('\0');
        let path = fields
            .next()
            .and_then(|field| field.strip_prefix("worktree "))
            .context("worktree record has no path")?;
        let Some(branch) = fields.find_map(|field| field.strip_prefix("branch refs/heads/")) else {
            continue;
        };
        let tree = checkout(workspace, branch)?;
        if tree == path && metadata(&tree)?.is_some() && canonical(&tree)? == tree {
            trees.insert(tree);
        }
    }
    Ok(trees)
}

pub(crate) fn create_or_join(
    workspace: &Utf8Path,
    path: &Utf8Path,
    branch: &str,
    base: Option<&str>,
    config: Option<&WorktreeConfig>,
) -> Result<()> {
    if metadata(path)?.is_some() {
        anyhow::ensure!(
            registered_checkouts(workspace)?.contains(path) && ready(path)?,
            "worktree {branch} creation/setup is incomplete or its Git registration changed; inspect {path}"
        );
        anyhow::ensure!(
            base.is_none(),
            "tree for {branch} exists at {path}; omit --base to join it"
        );
        return Ok(());
    }
    let active = path.parent().context("missing active directory")?;
    fs::create_dir_all(active).with_context(|| format!("create {active}"))?;
    require_canonical(active)?;
    let mut args = vec!["worktree", "add"];
    if let Some(base) = base {
        args.extend(["--no-track", "-b", branch, path.as_str(), base]);
    } else {
        args.extend([path.as_str(), branch]);
    }
    git(workspace, &args)?;
    if let Some(config) = config
        && let Some(command) = &config.setup
        && let Err(error) = setup(path, command, config)
    {
        git(workspace, &["worktree", "remove", "--force", path.as_str()])
            .with_context(|| format!("{error:#}; also failed to remove new tree {path}"))?;
        return Err(error);
    }
    // Git removes this per-worktree record with the registration, so a new
    // checkout at the same path cannot inherit successful setup.
    let ready = admin_dir(path)?.join("niles-ready");
    fs::File::create_new(&ready).with_context(|| format!("record setup completion in {ready}"))?;
    Ok(())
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

pub(super) fn retire(workspace: &Utf8Path, tree: &Utf8Path, _lock: Lock) -> Result<String> {
    if !registered_checkouts(workspace)?.contains(tree) || !ready(tree)? {
        return Ok(format!(
            "kept: cannot verify branch, registration or setup at {tree}"
        ));
    }
    for entry in store::worker_locations(workspace)? {
        if read_meta_if_exists(&entry.worker_dir)?.is_some_and(|meta| meta.agent_dir() == tree) {
            return Ok(format!("kept: in use by {}", entry.id));
        }
    }
    let dirty = git(tree, &["status", "--porcelain"])?.lines().count();
    if dirty > 0 {
        return Ok(format!("kept: {dirty} uncommitted files"));
    }
    let commits = git(tree, &["rev-list", "HEAD", "--not", "--remotes"])?
        .lines()
        .count();
    if commits > 0 {
        return Ok(format!("kept: {commits} commits not on any remote"));
    }
    // Git only checks for submodules while the old checkout exists.
    // https://github.com/git/git/blob/v2.50.1/builtin/worktree.c
    if metadata(&admin_dir(tree)?.join("modules"))?.is_some()
        || git(tree, &["submodule", "status"])?
            .lines()
            .any(|line| !line.starts_with('-'))
    {
        bail!("working trees containing submodules cannot be moved or removed");
    }
    trash_worktree(workspace, tree, &root(workspace)?.join("retired"))?;
    Ok(format!("removed: {tree}"))
}

fn trash_worktree(workspace: &Utf8Path, tree: &Utf8Path, trash: &Utf8Path) -> Result<()> {
    let _trash_lock = Scope::Trash(trash).reserve()?;
    fs::create_dir_all(trash).with_context(|| format!("create {trash}"))?;
    require_canonical(trash)?;
    let id = Uuid::new_v4();
    let moving = trash.join(format!(".{id}"));
    let entry = trash.join(id.to_string());
    fs::rename(tree, &moving).with_context(|| format!("move {tree} to {moving}"))?;
    if let Err(error) = git(workspace, &["worktree", "remove", tree.as_str()]) {
        fs::rename(&moving, tree)
            .with_context(|| format!("{error:#}; failed to restore {tree} from {moving}"))?;
        return Err(error);
    }
    // Only publish after Git removal. Partial background deletion leaves
    // the UUID directory recognizable until its last child is gone.
    fs::rename(&moving, &entry).with_context(|| format!("publish {moving} as {entry}"))?;
    let cleanup = Command::new("rm")
        .args(["-rf", "--", entry.as_str()])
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
    let trash = root(workspace)?.join("retired");
    let _trash_lock = Scope::Trash(&trash).reserve()?;
    let mut entries = Vec::new();
    for path in util::read_dir_utf8_paths(&trash)? {
        let name = path.file_name().context("retired entry has no name")?;
        if Uuid::parse_str(name).is_ok_and(|id| id.to_string() == name)
            && metadata(&path)?.is_some_and(|entry| entry.is_dir())
        {
            entries.push(path);
        }
    }
    if !entries.is_empty() {
        require_canonical(&trash)?;
    }
    Ok(entries)
}

/// Use Git to remove only this repository's completed managed trees, including dirty trees.
pub(crate) fn remove_project_worktrees(workspace: &Utf8Path) -> Result<()> {
    let active = root(workspace)?.join("active");
    if metadata(workspace)?.is_none() || metadata(&active)?.is_none() {
        return Ok(());
    }
    for path in registered_checkouts(workspace)? {
        if ready(&path)? {
            git(workspace, &["worktree", "remove", "--force", path.as_str()])?;
        }
    }
    Ok(())
}
