use super::{Cause, Context, Event, Level, Observation, Operation, Record};
use crate::store::{Publication, publish};
use anyhow::{Result, ensure};
use camino::{Utf8Path, Utf8PathBuf};
use chrono::{DateTime, TimeDelta, Utc};
use std::{
    collections::HashMap,
    fs::{self, DirBuilder, File, Metadata, OpenOptions},
    io::{self, ErrorKind, Read, Seek, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    time::SystemTime,
};

const LOG: &str = ".niles/logs/diagnostics.jsonl";
const PREVIOUS: &str = ".niles/logs/diagnostics.jsonl.1";
const MAX_BYTES: u64 = 256 * 1024;
const EVENT_INTERVAL: TimeDelta = TimeDelta::seconds(60);

pub(super) struct Sink {
    home: Utf8PathBuf,
    level: Level,
    stamp: Option<Stamp>,
    active: HashMap<(Operation, Context), (Cause, DateTime<Utc>)>,
}

#[derive(Eq, PartialEq)]
struct Stamp {
    device: u64,
    inode: u64,
    modified: SystemTime,
    len: u64,
}
impl Stamp {
    fn read(data: Metadata) -> Result<Self> {
        Ok(Self {
            device: data.dev(),
            inode: data.ino(),
            modified: data.modified()?,
            len: data.len(),
        })
    }
}

impl Sink {
    pub(super) fn new(home: Utf8PathBuf, level: Level) -> Self {
        Self {
            home,
            level,
            stamp: None,
            active: HashMap::new(),
        }
    }

    pub(super) fn observe(
        &mut self,
        operation: Operation,
        context: Context,
        observation: Observation,
    ) -> Result<()> {
        if matches!(observation, Observation::Advisory(_)) && self.level == Level::Warn {
            return Ok(());
        }
        let Some(mut file) = open(&self.home, !matches!(observation, Observation::Poll(None)))?
        else {
            return Ok(());
        };
        // Rust 1.89 File::try_lock guards the read, comparison and append across CLI processes.
        // https://doc.rust-lang.org/1.89.0/std/fs/struct.File.html#method.try_lock
        file.try_lock()?;
        self.refresh(&file)?;
        let key = (operation, context);
        let previous = self.active.get(&key);
        let timestamp = Utc::now();
        let (event, level, cause) = match (observation, previous) {
            (Observation::Poll(None), Some(&(cause, _))) => (Event::Recovered, Level::Info, cause),
            (Observation::Poll(None), None) => return Ok(()),
            (Observation::Poll(Some(cause)), Some(&(previous, _))) if cause == previous => {
                return Ok(());
            }
            (Observation::Warning(cause) | Observation::Advisory(cause), Some(&(previous, at)))
                if cause == previous && timestamp.signed_duration_since(at) < EVENT_INTERVAL =>
            {
                return Ok(());
            }
            (Observation::Poll(Some(cause)) | Observation::Warning(cause), _) => {
                (Event::Failed, Level::Warn, cause)
            }
            (Observation::Advisory(cause), _) => (Event::Advisory, Level::Info, cause),
        };
        let record = Record {
            timestamp,
            level,
            component: operation.component(),
            operation,
            context: key.1,
            event,
            cause,
        };
        let mut line = serde_json::to_vec(&record)?;
        line.push(b'\n');
        if file
            .metadata()?
            .len()
            .saturating_add(u64::try_from(line.len())?)
            > MAX_BYTES
        {
            file.rewind()?;
            // Keep the current inode locked through publication and truncation.
            publish(self.home.join(PREVIOUS), Publication::Replace, |previous| {
                io::copy(&mut (&file).take(MAX_BYTES), previous).map(drop)
            })?;
            file.set_len(0)?;
            self.active.clear();
        }
        file.write_all(&line)?;
        self.apply(record);
        self.stamp = Some(Stamp::read(file.metadata()?)?);
        Ok(())
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "skip only the individual unreplayable JSONL record"
    )]
    fn refresh(&mut self, file: &File) -> Result<()> {
        let stamp = Stamp::read(file.metadata()?)?;
        if self.stamp.as_ref() == Some(&stamp) {
            return Ok(());
        }
        // Replay the bounded JSONL file only when another process has written it. A partial last
        // line is a torn write. serde_json 1.0.154 cannot delimit the next JSONL append for us.
        let mut body = String::new();
        let mut reader = file;
        reader.rewind()?;
        reader.take(MAX_BYTES).read_to_string(&mut body)?;
        let (complete, len) = body.rsplit_once('\n').map_or(("", 0), |(complete, _)| {
            (complete, complete.len().saturating_add(1))
        });
        let len = u64::try_from(len)?;
        if stamp.len <= MAX_BYTES && len != stamp.len {
            file.set_len(len)?;
        }
        self.active.clear();
        // Each JSONL record stands alone. Older builds can replay their own kinds even when
        // another feature set or version has appended kinds they cannot deserialize.
        for record in complete
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
        {
            self.apply(record);
        }
        self.stamp = Some(Stamp::read(file.metadata()?)?);
        Ok(())
    }

    fn apply(&mut self, record: Record) {
        let key = (record.operation, record.context);
        match record.event {
            Event::Failed | Event::Advisory => {
                let _previous = self.active.insert(key, (record.cause, record.timestamp));
            }
            Event::Recovered => {
                let _previous = self.active.remove(&key);
            }
        }
    }
}

fn open(home: &Utf8Path, create: bool) -> Result<Option<File>> {
    let base = home.join(".niles");
    let logs = base.join("logs");
    if create {
        fs::create_dir_all(&base)?;
    }
    let dir_data = |path| match fs::symlink_metadata(path) {
        Ok(data) => Ok(Some(data)),
        Err(error) if error.kind() == ErrorKind::NotFound && !create => Ok(None),
        Err(error) => Err(error),
    };

    // SAFETY: geteuid has no arguments and returns the process's effective uid.
    let uid = unsafe { libc::geteuid() };
    let Some(data) = dir_data(&base)? else {
        return Ok(None);
    };
    ensure!(data.is_dir() && data.uid() == uid && data.mode() & 0o022 == 0);
    if create {
        match DirBuilder::new().mode(0o700).create(&logs) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    }
    let Some(data) = dir_data(&logs)? else {
        return Ok(None);
    };
    ensure!(data.is_dir() && data.uid() == uid && data.mode() & 0o077 == 0);

    let file = OpenOptions::new()
        .read(true)
        .append(true)
        .create(create)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(home.join(LOG));
    let file = match file {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound && !create => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let data = file.metadata()?;
    ensure!(data.is_file() && data.uid() == uid && data.mode() & 0o077 == 0 && data.nlink() == 1);
    Ok(Some(file))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::atomic_write;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn shared_log_replays_transitions_and_replaces_history_at_its_size_limit() {
        let home = tempfile::tempdir().unwrap();
        let home = Utf8Path::from_path(home.path()).unwrap();
        let mut writer = Sink::new(home.into(), Level::Info);
        let mut another = Sink::new(home.into(), Level::Info);
        let context = Context::project(&home.join("private-project"));
        let update = |sink: &mut Sink, cause| {
            sink.observe(
                Operation::ProjectStatus,
                context.clone(),
                Observation::Poll(cause),
            )
            .unwrap();
        };
        let log = home.join(".niles/logs/diagnostics.jsonl");
        let failure = Some(Cause::OwnershipUnavailable);
        update(&mut writer, failure);
        let first = fs::read_to_string(&log).unwrap();
        let mut future: serde_json::Value = serde_json::from_str(&first).unwrap();
        let remote = first.replace("\"project_status\"", "\"remote_stream\"");
        assert_eq!(
            serde_json::from_str::<Record>(&remote).is_ok(),
            cfg!(feature = "remote")
        );
        *future.get_mut("operation").unwrap() = serde_json::json!("future_operation");
        let mixed = format!("{first}{remote}{future}\n");
        atomic_write(&log, &mixed).unwrap();
        update(&mut another, failure);
        assert_eq!(fs::read_to_string(&log).unwrap(), mixed);
        update(&mut another, None);
        update(&mut writer, failure);
        assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 5);

        // Fill the existing private file with complete records so the next transition rolls it.
        let full_lines = usize::try_from(MAX_BYTES)
            .unwrap()
            .checked_div(first.len())
            .unwrap();
        let full = first.repeat(full_lines);
        atomic_write(&log, &full).unwrap();
        writer
            .observe(
                Operation::ProjectStatus,
                Context::session(home, "another-session"),
                Observation::Poll(Some(Cause::AmbiguousOwnership)),
            )
            .unwrap();
        let history = fs::read_to_string(&log).unwrap();
        assert_eq!(history.lines().count(), 1);
        assert!(history.contains("ambiguous_ownership"));
        assert_eq!(fs::read_to_string(home.join(PREVIOUS)).unwrap(), full);

        fs::set_permissions(&log, fs::Permissions::from_mode(0o644)).unwrap();
        let write = |writer: &mut Sink| {
            writer.observe(
                Operation::ProjectStatus,
                context.clone(),
                Observation::Poll(failure),
            )
        };
        assert!(write(&mut writer).is_err());
        assert_eq!(fs::read_to_string(&log).unwrap(), history);

        let target = home.join("symlink-target");
        fs::rename(&log, &target).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
        symlink(&target, &log).unwrap();
        assert!(write(&mut writer).is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), history);
    }
}
