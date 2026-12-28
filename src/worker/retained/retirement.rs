use super::{Origin, worktree};
use crate::store;
use anyhow::{Context, Result};
use camino::Utf8Path;
use chrono::Utc;
use std::fs;
use std::os::unix::fs::MetadataExt;
use uuid::Uuid;

impl Origin {
    fn record(
        workspace: &Utf8Path,
        tree: &Utf8Path,
        retained: &Utf8Path,
        id: Uuid,
        origin: &str,
    ) -> Result<()> {
        // Git 2.50.1 Documentation/git-rev-parse.adoc emits one revision per line.
        let (commit, reference) = origin
            .trim_end()
            .split_once('\n')
            .context("missing HEAD ref")?;
        let branch = reference
            .strip_prefix("refs/heads/")
            .context("HEAD detached during close")?;
        let dir = retained.symlink_metadata()?;
        store::write_json(
            &retained.join("origin"),
            &Self {
                id,
                workspace: workspace.to_owned(),
                retained_at: Utc::now(),
                commit: commit.into(),
                branch: branch.into(),
                device: dir.dev(),
                directory: dir.ino(),
                files: tree.symlink_metadata()?.ino(),
            },
        )
    }
}

pub(in crate::worker) fn detach(
    workspace: &Utf8Path,
    tree: &Utf8Path,
    retired: &Utf8Path,
) -> Result<String> {
    let origin = worktree::git(tree, &["rev-parse", "HEAD", "--symbolic-full-name", "HEAD"])?;
    // Editors can save after status. Older versions of prune delete bare UUIDs.
    let id = Uuid::new_v4();
    let retained = retired.join(format!("retained-{id}"));
    fs::create_dir(&retained).with_context(|| format!("create {retained}"))?;
    let origin_path = retained.join("origin");
    if let Err(error) = Origin::record(workspace, tree, &retained, id, &origin) {
        fs::remove_dir(&retained)
            .with_context(|| format!("{error:#}; failed to remove {retained}"))?;
        return Err(error);
    }
    let discard = |error: anyhow::Error| {
        fs::remove_file(&origin_path)
            .and_then(|()| fs::remove_dir(&retained))
            .with_context(|| format!("{error:#}; failed to clean up {retained}"))?;
        Err(error)
    };
    let files = retained.join("files");
    if let Err(error) = fs::rename(tree, &files).with_context(|| format!("move {tree} to {files}"))
    {
        return discard(error);
    }
    let backup = retained.join("gitfile");
    if let Err(error) = unregister(workspace, tree, &files, &backup) {
        fs::rename(&files, tree)
            .with_context(|| format!("{error:#}; failed to restore {tree} from {files}"))?;
        return discard(error);
    }
    fs::remove_file(&backup).with_context(|| format!("remove obsolete {backup}"))?;
    Ok(format!("retained: {retained}"))
}

fn unregister(
    workspace: &Utf8Path,
    tree: &Utf8Path,
    files: &Utf8Path,
    backup: &Utf8Path,
) -> Result<()> {
    // Disconnect before Git can reuse the admin directory for another checkout.
    let pointer = files.join(".git");
    fs::rename(&pointer, backup).with_context(|| format!("move {pointer} to {backup}"))?;
    if let Err(error) = worktree::git(workspace, &["worktree", "remove", tree.as_str()]) {
        fs::rename(backup, &pointer)
            .with_context(|| format!("{error:#}; failed to restore {pointer} from {backup}"))?;
        return Err(error);
    }
    Ok(())
}
