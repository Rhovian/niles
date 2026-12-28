//! Inspect and unlink only entries seen in the reviewed directory tree.
//! rustix 1.1.5 fs::{openat, statat, unlinkat} operate on individual names.
//! A recursive remove_dir_all would also delete newly arrived, unreviewed children.

use crate::util;
use anyhow::{Context, Result, ensure};
use rustix::fs::{self, AtFlags, Dir, FileType, Mode, OFlags, Stat};
use rustix::io::{self, Errno};
use sha2::{Digest, Sha256};
use std::ffi::{CStr, CString};
use std::fs::File;
use std::os::unix::fs::MetadataExt;

pub(super) fn directory(parent: &File, name: &CStr) -> io::Result<File> {
    fs::openat(
        parent,
        name,
        OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map(File::from)
}

pub(super) fn names(parent: &File) -> Result<Vec<CString>> {
    let mut names = Vec::new();
    for entry in Dir::read_from(parent)? {
        let entry = entry?;
        let name = entry.file_name();
        if name != c"." && name != c".." {
            names.push(name.to_owned());
        }
    }
    names.sort();
    Ok(names)
}

pub(super) fn origin(parent: &File) -> Result<File> {
    let file = File::from(fs::openat(
        parent,
        c"origin",
        OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.nlink() == 1,
        "invalid checkout origin"
    );
    Ok(file)
}

pub(super) fn require_detached(files: &File) -> Result<()> {
    ensure!(
        matches!(
            fs::statat(files, c".git", AtFlags::SYMLINK_NOFOLLOW),
            Err(Errno::NOENT)
        ),
        "cannot verify absence of Git pointer"
    );
    Ok(())
}

pub(super) fn retired(project: &str) -> Result<Option<File>> {
    let mut dir = File::open(util::home_dir()?)?;
    for name in [".niles", "checkouts", project, "retired"] {
        dir = match directory(&dir, &CString::new(name)?) {
            Ok(child) => child,
            Err(Errno::NOENT) => return Ok(None),
            Err(error @ (Errno::LOOP | Errno::NOTDIR)) => {
                return Err(error).with_context(|| format!(
                    "expected a directory at checkout storage component {name:?}. Niles cannot inspect symlinked storage"
                ));
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("open checkout storage component {name:?}"));
            }
        };
    }
    Ok(Some(dir))
}

fn stat(parent: &File, name: &CStr) -> Result<Stat> {
    Ok(fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?)
}

fn stamp(s: &Stat) -> [u8; 32] {
    Sha256::new()
        .chain_update(s.st_dev.to_ne_bytes())
        .chain_update(s.st_ino.to_ne_bytes())
        .chain_update(s.st_mode.to_ne_bytes())
        .chain_update(s.st_size.to_ne_bytes())
        .chain_update(s.st_mtime.to_ne_bytes())
        .chain_update(s.st_mtime_nsec.to_ne_bytes())
        .finalize()
        .into()
}

pub(super) struct Entry {
    name: CString,
    stamp: [u8; 32],
    children: Option<Vec<Entry>>,
    pub(super) bytes: u64,
}

impl Entry {
    pub(super) fn scan(parent: &File, name: CString, digest: &mut Sha256) -> Result<Self> {
        let info = stat(parent, &name)?;
        ensure!(
            info.st_dev == fs::fstat(parent)?.st_dev,
            "checkout crosses a filesystem"
        );
        let kind = FileType::from_raw_mode(info.st_mode);
        let stamp = stamp(&info);
        digest.update(name.as_bytes_with_nul());
        digest.update(stamp);
        // Unlinking an earlier hard link changes ctime on the same inode.
        // Check it across preview and apply, before any unlink.
        digest.update(info.st_ctime.to_ne_bytes());
        digest.update(info.st_ctime_nsec.to_ne_bytes());
        let mut bytes = 0_u64;
        let children = if kind.is_dir() {
            let dir = directory(parent, &name)?;
            let mut children = Vec::new();
            for child in names(&dir)? {
                let entry = Self::scan(&dir, child, digest)?;
                bytes = bytes
                    .checked_add(entry.bytes)
                    .context("checkout size overflow")?;
                children.push(entry);
            }
            digest.update([0]);
            Some(children)
        } else {
            ensure!(kind.is_file() || kind.is_symlink(), "special checkout file");
            bytes = u64::try_from(info.st_size)?;
            None
        };
        Ok(Self {
            name,
            stamp,
            children,
            bytes,
        })
    }

    // Bind the reviewed traversal to the same open objects used for provenance.
    pub(super) fn verify_checkout(&self, dir: &File, files: &File, origin: &File) -> Result<()> {
        let Some([payload, record]) = self.children.as_deref() else {
            anyhow::bail!("incomplete checkout");
        };
        ensure!(
            self.stamp == stamp(&fs::fstat(dir)?)
                && payload.stamp == stamp(&fs::fstat(files)?)
                && record.stamp == stamp(&fs::fstat(origin)?),
            "checkout changed during inspection"
        );
        Ok(())
    }

    pub(super) fn remove(self, parent: &File) -> Result<()> {
        let current = stat(parent, &self.name)?;
        ensure!(
            stamp(&current) == self.stamp,
            "checkout changed during disposal"
        );
        let flags = if let Some(children) = self.children {
            let dir = directory(parent, &self.name)?;
            ensure!(
                stamp(&fs::fstat(&dir)?) == self.stamp,
                "checkout directory changed"
            );
            for child in children {
                child.remove(&dir)?;
            }
            ensure!(
                stat(parent, &self.name)?.st_ino == current.st_ino,
                "checkout directory replaced"
            );
            AtFlags::REMOVEDIR
        } else {
            AtFlags::empty()
        };
        fs::unlinkat(parent, &self.name, flags)?;
        Ok(())
    }
}
