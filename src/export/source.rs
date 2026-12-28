use super::MAX_INDEX;
use crate::{diagnostics::Cause, telemetry::transcript::Catalog};
use crate::{projects::registry, telemetry, util};
use anyhow::{Context, Result, ensure};
use camino::{Utf8Path, Utf8PathBuf};
use rustix::fs::{Dir, Mode, OFlags, openat};
use rustix::io::Errno;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{File, Metadata};
use std::io::{BufRead, Read};
use std::os::fd::AsFd;
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::{fmt, io, str};

const DIRECTORY: OFlags = OFlags::DIRECTORY;
const NONBLOCKING: OFlags = OFlags::NONBLOCK.union(OFlags::NOCTTY);
const ENTRY_LIMIT: usize = 100_000;
const MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_FILE: u64 = 16 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq)]
struct Stamp {
    device: u64,
    inode: u64,
    changed: (i64, i64),
    size: u64,
}

impl From<&Metadata> for Stamp {
    fn from(meta: &Metadata) -> Self {
        Self {
            device: meta.dev(),
            inode: meta.ino(),
            changed: (meta.ctime(), meta.ctime_nsec()),
            size: meta.len(),
        }
    }
}

enum Watch {
    Exact(Option<Stamp>),
    Candidate(Stamp),
    Captured(Stamp, [u8; 32]),
}

pub(super) struct Source {
    directory: File,
    root: Utf8PathBuf,
    observed: BTreeMap<Utf8PathBuf, Watch>,
    entries_left: usize,
    bytes_left: u64,
    usage_left: u64,
    provider_entries_left: usize,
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
            provider_entries_left: ENTRY_LIMIT,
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
                Err(error) => {
                    return Err(io::Error::from(error))
                        .with_context(|| format!("cannot open {path}"));
                }
            }
        }
        Ok(parent)
    }

    fn checked(&self, path: &Utf8Path, flags: OFlags) -> Result<Option<(File, Metadata)>> {
        let Some(file) = self.open(path, flags)? else {
            ensure!(
                matches!(self.observed.get(path), None | Some(Watch::Exact(None))),
                "source changed during export: {path}"
            );
            return Ok(None);
        };
        let meta = file.metadata()?;
        let stamp = Stamp::from(&meta);
        let unchanged = match self.observed.get(path) {
            None => true,
            Some(Watch::Exact(previous)) => previous.as_ref() == Some(&stamp),
            Some(Watch::Candidate(old) | Watch::Captured(old, _)) if *old == stamp => true,
            Some(watch @ (Watch::Candidate(old) | Watch::Captured(old, _))) => {
                // Discovery rechecks the opening on the captured bytes. After
                // selection an append must preserve every byte we published.
                if (old.device, old.inode) != (stamp.device, stamp.inode) || old.size >= stamp.size
                {
                    false
                } else if let Watch::Captured(_, hash) = watch {
                    let mut bytes = vec![0; usize::try_from(old.size)?];
                    file.read_exact_at(&mut bytes, 0)?;
                    meta.nlink() == 1 && Sha256::digest(bytes).as_slice() == hash
                } else {
                    true
                }
            }
        };
        ensure!(unchanged, "source changed during export: {path}");
        Ok(Some((file, meta)))
    }

    fn watch(&mut self, path: &Utf8Path, watch: Watch) {
        // Later probes must never discard a published prefix digest.
        if !matches!(self.observed.get(path), Some(Watch::Captured(..))) {
            self.observed.insert(path.to_owned(), watch);
        }
    }

    fn observe(&mut self, path: &Utf8Path, flags: OFlags) -> Result<Option<File>> {
        let entry = self.checked(path, flags)?;
        let stamp = entry.as_ref().map(|(_, meta)| Stamp::from(meta));
        self.watch(path, Watch::Exact(stamp));
        Ok(entry.map(|(file, _)| file))
    }

    pub(super) fn verify(&self) -> Result<()> {
        for (path, watch) in &self.observed {
            if !matches!(watch, Watch::Candidate(_)) {
                self.checked(path, NONBLOCKING)?;
            }
        }
        Ok(())
    }

    pub(super) fn names(&mut self, path: &Utf8Path) -> Result<Option<Vec<String>>> {
        let Some(dir) = self.observe(path, DIRECTORY)? else {
            return Ok(None);
        };
        Ok(Some(Self::list(dir, path, &mut self.entries_left)?))
    }

    fn list(dir: File, path: &Utf8Path, left: &mut usize) -> Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in Dir::new(dir).map_err(io::Error::from)? {
            let entry = entry.map_err(io::Error::from)?;
            let name = entry
                .file_name()
                .to_str()
                .with_context(|| format!("non-UTF-8 entry in {path}"))?;
            if matches!(name, "." | "..") {
                continue;
            }
            *left = left.checked_sub(1).context(EntryLimit)?;
            names.push(name.to_owned());
        }
        names.sort();
        Ok(names)
    }

    pub(super) fn projects(&mut self, requested: &[String]) -> Result<Vec<registry::Entry>> {
        // read_link protects the registration itself, but follows parent symlinks.
        self.observe(&registry::directory()?, DIRECTORY)?
            .context("missing project registry")?;
        let mut projects = registry::entries()?;
        self.entries_left = self
            .entries_left
            .checked_sub(projects.len())
            .context(EntryLimit)?;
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

    pub(super) fn home(&self) -> &Utf8Path {
        &self.root
    }

    pub(super) fn retain(&mut self, path: &Utf8Path, bytes: &[u8]) -> Result<()> {
        let Some(Watch::Candidate(stamp)) = self.observed.get(path) else {
            anyhow::bail!("uncaptured provider file {path}")
        };
        let stamp = Stamp {
            size: u64::try_from(bytes.len())?,
            ..*stamp
        };
        self.observed.insert(
            path.to_owned(),
            Watch::Captured(stamp, Sha256::digest(bytes).into()),
        );
        Ok(())
    }

    pub(super) fn candidate(&mut self, path: &Utf8Path) -> Result<Option<Vec<u8>>> {
        let bytes = self.usage_input(path)?;
        if let Some(Watch::Exact(Some(stamp))) = self.observed.get(path) {
            self.observed
                .insert(path.to_owned(), Watch::Candidate(*stamp));
        }
        Ok(bytes)
    }

    // Optional evidence is collected after all mandatory payloads.
    pub(super) fn usage_input(&mut self, path: &Utf8Path) -> Result<Option<Vec<u8>>> {
        let Some(bytes) = self.read_bounded(path, MAX_FILE.min(self.usage_left))? else {
            return Ok(None);
        };
        self.usage_left = self.usage_left.saturating_sub(u64::try_from(bytes.len())?);
        Ok(Some(bytes))
    }

    // Charge the larger of the compressed and decoded sizes, as for prefix reads.
    pub(super) fn decode(&mut self, path: &Utf8Path, bytes: &[u8]) -> Result<String, Cause> {
        let remaining = self.usage_left.saturating_add(bytes.len() as u64);
        let limit = remaining.min(MAX_FILE);
        let mut body = Vec::new();
        let result = telemetry::transcript_stream(path, bytes).and_then(|reader| {
            Ok(reader
                .take(limit.saturating_add(1))
                .read_to_end(&mut body)?)
        });
        self.usage_left = self
            .usage_left
            .min(remaining.saturating_sub(body.len() as u64));
        match result {
            Ok(len) if len as u64 > limit => Err(Cause::ReadLimit),
            Ok(_) => String::from_utf8(body).map_err(|_| Cause::InvalidJson),
            Err(error) => Err(Cause::from_error(&error)),
        }
    }

    pub(super) fn reserve_payload(&mut self, size: u64) -> bool {
        let Some(left) = self.bytes_left.checked_sub(size) else {
            return false;
        };
        self.bytes_left = left;
        true
    }

    // Discovery may only need the opening of a much larger journal. Bound both
    // the file and the decompressed stream (zstd 0.14.5 read::Decoder streams
    // concatenated frames without an output size limit).
    pub(super) fn prefix<T>(
        &mut self,
        path: &Utf8Path,
        read: impl FnOnce(&mut dyn BufRead) -> Result<T>,
    ) -> Result<Option<T>> {
        let limit = self.usage_left.min(MAX_FILE);
        let (file, meta) = self.evidence(path)?;
        self.watch(path, Watch::Candidate(Stamp::from(&meta)));
        let mut raw = file.take(limit);
        let mut decoded = telemetry::transcript_stream(path, &mut raw)?.take(limit);
        let value = read(&mut decoded);
        let remaining = decoded.limit();
        drop(decoded);
        let remaining = remaining.min(raw.limit());
        self.usage_left = self
            .usage_left
            .saturating_sub(limit.saturating_sub(remaining));
        if remaining == 0 {
            return Ok(None);
        }
        value.map(Some)
    }

    fn evidence(&self, path: &Utf8Path) -> Result<(File, Metadata)> {
        let (file, meta) = self.checked(path, NONBLOCKING)?.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("source disappeared: {path}"),
            )
        })?;
        ensure!(
            meta.is_file() && meta.nlink() == 1,
            "unsafe evidence file {path}"
        );
        Ok((file, meta))
    }

    fn read_bounded(&mut self, path: &Utf8Path, limit: u64) -> Result<Option<Vec<u8>>> {
        let (file, meta) = self.evidence(path)?;
        self.watch(path, Watch::Exact(Some(Stamp::from(&meta))));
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

#[derive(Debug)]
struct EntryLimit;
impl fmt::Display for EntryLimit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "export exceeds {ENTRY_LIMIT} directory entries")
    }
}

pub(super) fn optional(error: anyhow::Error) -> Result<Cause> {
    if error.is::<EntryLimit>() {
        return Ok(Cause::ReadLimit);
    }
    if error.is::<str::Utf8Error>() {
        return Ok(Cause::Other);
    }
    let cause = Cause::from_error(&error);
    if matches!(
        cause,
        Cause::PermissionDenied | Cause::NotFound | Cause::IncompleteJson | Cause::InvalidJson
    ) {
        Ok(cause)
    } else {
        Err(error)
    }
}

impl Catalog for Source {
    fn paths(&mut self, dir: &Utf8Path) -> Result<Vec<Utf8PathBuf>> {
        let Some(file) = self.open(dir, DIRECTORY)? else {
            return Ok(Vec::new());
        };
        Ok(Self::list(file, dir, &mut self.provider_entries_left)?
            .into_iter()
            .map(|name| dir.join(name))
            .collect())
    }

    fn is_directory(&self, path: &Utf8Path) -> Result<bool> {
        let Some(file) = self.open(path, NONBLOCKING)? else {
            return Ok(false);
        };
        Ok(file.metadata()?.is_dir())
    }
    fn present(&self, path: &Utf8Path) -> Result<bool> {
        Ok(self.open(path, NONBLOCKING)?.is_some())
    }
}

#[cfg(test)]
#[test]
fn decoded_rollouts_share_the_optional_read_budget() {
    use crate::{store, test_support};
    use zstd::stream;
    let workspace = test_support::temp_dir("export-budget");
    let mut source = Source::at(workspace.to_owned()).unwrap();
    let path = workspace.join("rollout.jsonl.zst");
    let compressed = stream::encode_all([b'x'; 256].as_slice(), 0).unwrap();
    store::atomic_write(&path, compressed).unwrap();
    source.usage_left = 400;
    let mut read = || {
        let bytes = source.candidate(&path).unwrap().unwrap();
        source.decode(&path, &bytes)
    };
    assert_eq!(read().unwrap().len(), 256);
    assert_eq!(read(), Err(Cause::ReadLimit));
}

#[cfg(test)]
#[test]
fn selected_rollouts_allow_only_appends_preserving_captured_bytes() {
    use crate::{store, test_support};
    use std::{fs, io::Write};
    let workspace = test_support::temp_dir("export-rollout");
    // A candidate may change between opening discovery and full capture.
    let rollout = workspace.join("rollout-test.jsonl");
    let mut source = Source::at(workspace.to_owned()).unwrap();
    store::atomic_write(&rollout, b"one\n").unwrap();
    let mut line = String::new();
    assert_eq!(
        source
            .prefix(&rollout, |reader| Ok(reader.read_line(&mut line)?))
            .unwrap(),
        Some(4)
    );
    let listing = workspace.join("provider");
    fs::create_dir(&listing).unwrap();
    assert!(source.paths(&listing).unwrap().is_empty());
    let unrelated = listing.join("other.jsonl");
    store::atomic_write(&unrelated, b"other\n").unwrap();
    source
        .prefix(&unrelated, |reader| Ok(reader.read_line(&mut line)?))
        .unwrap();
    let append = |path: &Utf8Path| {
        fs::OpenOptions::new()
            .append(true)
            .open(path)
            .unwrap()
            .write_all(b"more\n")
            .unwrap()
    };
    append(&unrelated);
    source
        .verify()
        .expect("unrelated rollout append and new entry");
    source.provider_entries_left = 0;
    let error = source.paths(&listing).unwrap_err();
    assert_eq!(optional(error).unwrap(), Cause::ReadLimit);
    assert_eq!(source.names(&listing).unwrap().unwrap().len(), 1);
    store::atomic_write(&rollout, b"two\n").unwrap();
    test_support::assert_err_contains(source.candidate(&rollout), "source changed during export");

    let mut source = Source::at(workspace.to_owned()).unwrap();
    assert_eq!(source.candidate(&rollout).unwrap().unwrap(), b"two\n");
    source.retain(&rollout, b"two\n").unwrap();
    append(&rollout);
    assert_eq!(source.candidate(&rollout).unwrap().unwrap(), b"two\nmore\n");
    source.verify().expect("selected rollout append");
    fs::OpenOptions::new()
        .write(true)
        .open(&rollout)
        .unwrap()
        .write_all(b"bad")
        .unwrap();
    test_support::assert_err_contains(source.verify(), "source changed during export");
}
