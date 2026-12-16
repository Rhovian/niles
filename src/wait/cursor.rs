use crate::store;
use anyhow::{Context, Result};
use camino::{Utf8Path, Utf8PathBuf};
use std::fs::{self, File, TryLockError};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;

const CURSOR_FILE: &str = "status.cursor";
pub(crate) fn cursor_path(dir: &Utf8Path) -> Utf8PathBuf {
    dir.join(CURSOR_FILE)
}

pub(crate) fn resume_lock_path(dir: &Utf8Path) -> Utf8PathBuf {
    dir.join("resume.lock")
}

/// Presence is separate from the delivery lock so probing cannot replace a wait.
pub(crate) fn wait_running(workspace: &Utf8Path) -> Result<bool> {
    locked(&store::workers_dir(workspace)?.join("wait.running"))
}

pub(crate) fn locked(path: &Utf8Path) -> Result<bool> {
    let file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
    {
        Ok(file) => file,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err).with_context(|| format!("failed to open {path}")),
    };
    match file.try_lock() {
        Ok(()) => {
            file.unlock()?;
            Ok(false)
        }
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(err)) => Err(err).with_context(|| format!("failed to lock {path}")),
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

pub(crate) fn lock_exclusive(path: &Utf8Path) -> Result<File> {
    let file = open_lock_file(path)?;
    file.lock()
        .with_context(|| format!("failed to lock {path}"))?;
    Ok(file)
}

pub(super) fn read_cursor(file: &mut File, path: &Utf8Path) -> Result<u64> {
    file.seek(SeekFrom::Start(0))
        .with_context(|| format!("failed to read {path}"))?;
    let mut body = String::new();
    file.read_to_string(&mut body)
        .with_context(|| format!("failed to read {path}"))?;
    parse_cursor(&body, path)
}

pub(crate) fn parse_cursor(body: &str, path: &Utf8Path) -> Result<u64> {
    let body = body.trim();
    if body.is_empty() {
        return Ok(0);
    }
    body.parse::<u64>()
        .with_context(|| format!("invalid wake cursor in {path}; remove it to resume"))
}

pub(super) fn write_cursor(file: &mut File, path: &Utf8Path, offset: u64) -> Result<()> {
    let body = format!("{offset}\n");
    file.set_len(0)
        .with_context(|| format!("failed to write {path}"))?;
    file.seek(SeekFrom::Start(0))
        .with_context(|| format!("failed to write {path}"))?;
    file.write_all(body.as_bytes())
        .with_context(|| format!("failed to write {path}"))
}
