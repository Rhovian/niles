use super::MAX_INDEX;
use crate::{projects::registry, util};
use anyhow::{Context, Result, ensure};
use camino::{Utf8Path, Utf8PathBuf};
use rustix::fs::{Dir, Mode, OFlags, openat};
use rustix::io::Errno;
use std::collections::BTreeMap;
use std::fs::{File, Metadata};
use std::io::{BufRead, BufReader, Read};
use std::os::fd::AsFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

const DIRECTORY: OFlags = OFlags::DIRECTORY;
const NONBLOCKING: OFlags = OFlags::NONBLOCK.union(OFlags::NOCTTY);
const ENTRY_LIMIT: usize = 100_000;
const MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_FILE: u64 = 16 * 1024 * 1024;

#[derive(PartialEq)]
struct Stamp {
    device: u64,
    inode: u64,
    changed: (i64, i64),
    size: u64,
}

impl From<Metadata> for Stamp {
    fn from(meta: Metadata) -> Self {
        Self {
            device: meta.dev(),
            inode: meta.ino(),
            changed: (meta.ctime(), meta.ctime_nsec()),
            size: meta.len(),
        }
    }
}

pub(super) struct Source {
    directory: File,
    root: Utf8PathBuf,
    observed: BTreeMap<Utf8PathBuf, Option<Stamp>>,
    entries_left: usize,
    bytes_left: u64,
    usage_left: u64,
}

impl Source {
    pub(super) fn new() -> Result<Self> {
        Self::open_root(util::home_dir()?, libc::O_DIRECTORY)
    }

    pub(super) fn at(root: Utf8PathBuf) -> Result<Self> {
        Self::open_root(root, libc::O_DIRECTORY | libc::O_NOFOLLOW)
    }

    fn open_root(root: Utf8PathBuf, flags: i32) -> Result<Self> {
        Ok(Self {
            directory: File::options()
                .read(true)
                .custom_flags(flags)
                .open(&root)
                .with_context(|| format!("opening directory {root}"))?,
            root,
            observed: BTreeMap::new(),
            entries_left: ENTRY_LIMIT,
            bytes_left: MAX_BYTES,
            usage_left: MAX_BYTES,
        })
    }

    // rustix 1.1.5 fs::openat applies NOFOLLOW only to the last component.
    // Walk from the trusted root descriptor, including during revalidation.
    fn open(&self, path: &Utf8Path, flags: OFlags) -> Result<Option<File>> {
        let mut parent = None;
        let mut parts = path.strip_prefix(&self.root)?.iter().peekable();
        while let Some(name) = parts.next() {
            ensure!(!matches!(name, "." | ".." | "/"), "unsafe source {path}");
            let kind = if parts.peek().is_some() {
                DIRECTORY
            } else {
                flags
            };
            let fd = openat(
                parent.as_ref().map_or(self.directory.as_fd(), File::as_fd),
                name,
                OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | kind,
                Mode::empty(),
            );
            match fd {
                Ok(fd) => parent = Some(File::from(fd)),
                Err(Errno::NOENT) => return Ok(None),
                Err(error @ (Errno::LOOP | Errno::NOTDIR)) => {
                    return Err(error).with_context(|| {
                        format!("cannot open {path}: symlink or non-directory component {name:?}")
                    });
                }
                Err(error) => return Err(error).with_context(|| format!("cannot open {path}")),
            }
        }
        Ok(parent)
    }

    fn checked(&self, path: &Utf8Path, flags: OFlags) -> Result<(Option<File>, Option<Stamp>)> {
        let file = self.open(path, flags)?;
        let stamp = file
            .as_ref()
            .map(File::metadata)
            .transpose()?
            .map(Stamp::from);
        if let Some(previous) = self.observed.get(path) {
            ensure!(*previous == stamp, "source changed during export: {path}");
        }
        Ok((file, stamp))
    }

    fn observe(&mut self, path: &Utf8Path, flags: OFlags) -> Result<Option<File>> {
        let (file, stamp) = self.checked(path, flags)?;
        self.observed.insert(path.to_owned(), stamp);
        Ok(file)
    }

    pub(super) fn verify(&self) -> Result<()> {
        for path in self.observed.keys() {
            self.checked(path, NONBLOCKING)?;
        }
        Ok(())
    }

    fn count_entries(&mut self, count: usize) -> Result<()> {
        self.entries_left = self
            .entries_left
            .checked_sub(count)
            .with_context(|| format!("export exceeds {ENTRY_LIMIT} directory entries"))?;
        Ok(())
    }

    pub(super) fn names(&mut self, path: &Utf8Path) -> Result<Option<Vec<String>>> {
        let Some(dir) = self.observe(path, DIRECTORY)? else {
            return Ok(None);
        };
        let mut names = Vec::new();
        for entry in Dir::new(dir)? {
            let entry = entry?;
            let name = entry
                .file_name()
                .to_str()
                .with_context(|| format!("non-UTF-8 entry in {path}"))?;
            if matches!(name, "." | "..") {
                continue;
            }
            self.count_entries(1)?;
            names.push(name.to_owned());
        }
        names.sort();
        Ok(Some(names))
    }

    pub(super) fn projects(&mut self, requested: &[String]) -> Result<Vec<registry::Entry>> {
        // read_link protects the registration itself, but follows parent symlinks.
        self.observe(&registry::directory()?, DIRECTORY)?
            .context("missing project registry")?;
        let mut projects = registry::entries()?;
        self.count_entries(projects.len())?;
        if !requested.is_empty() {
            projects.retain(|entry| requested.iter().any(|name| name == entry.name.as_str()));
        }
        for name in requested {
            ensure!(
                projects.iter().any(|entry| entry.name.as_str() == name),
                "unknown project {name:?}"
            );
        }
        ensure!(!projects.is_empty(), "no registered projects");
        Ok(projects)
    }

    pub(super) fn read(&mut self, path: &Utf8Path) -> Result<Vec<u8>> {
        let bytes = self
            .read_bounded(path, MAX_FILE.min(self.bytes_left))?
            .with_context(|| format!("evidence exceeds read limit: {path}"))?;
        self.bytes_left = self.bytes_left.saturating_sub(u64::try_from(bytes.len())?);
        Ok(bytes)
    }

    pub(super) fn index(&mut self, name: &str) -> Result<Vec<u8>> {
        self.read_bounded(&self.root.join(name), MAX_INDEX)?
            .context("export index exceeds read limit")
    }

    // Classification must never consume the budget for mandatory payloads.
    pub(super) fn usage_input(&mut self, path: &Utf8Path) -> Result<Option<Vec<u8>>> {
        let limit = MAX_FILE.min(self.usage_left);
        let bytes = if path.file_name() == Some("transcript.jsonl") {
            let (file, meta) = self.evidence(path)?;
            let mut line = Vec::new();
            BufReader::new(file.take(limit)).read_until(b'\n', &mut line)?;
            if !line.ends_with(b"\n") && meta.len() > limit {
                self.usage_left = self.usage_left.saturating_sub(limit);
                return Ok(None);
            }
            line
        } else if let Some(bytes) = self.read_bounded(path, limit)? {
            bytes
        } else {
            return Ok(None);
        };
        self.usage_left = self.usage_left.saturating_sub(u64::try_from(bytes.len())?);
        Ok(Some(bytes))
    }

    fn evidence(&mut self, path: &Utf8Path) -> Result<(File, Metadata)> {
        let file = self
            .observe(path, NONBLOCKING)?
            .with_context(|| format!("source disappeared: {path}"))?;
        let meta = file.metadata()?;
        ensure!(
            meta.is_file() && meta.nlink() == 1,
            "unsafe evidence file {path}"
        );
        Ok((file, meta))
    }

    fn read_bounded(&mut self, path: &Utf8Path, limit: u64) -> Result<Option<Vec<u8>>> {
        let (file, meta) = self.evidence(path)?;
        if meta.len() > limit {
            return Ok(None);
        }
        let mut bytes = Vec::new();
        file.take(meta.len()).read_to_end(&mut bytes)?;
        ensure!(
            u64::try_from(bytes.len())? == meta.len(),
            "short read: {path}"
        );
        Ok(Some(bytes))
    }
}
