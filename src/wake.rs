use crate::util;
use anyhow::{Context, Result, ensure};
use camino::{Utf8Path, Utf8PathBuf};
use std::borrow::Cow;
use std::fmt;
use std::fs::File;
use std::io::{ErrorKind, Seek, SeekFrom, Write};

pub(crate) const FOLLOWUP_STARTED: &str = "working: follow-up dispatch started";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WakeKind {
    Done,
    Failed,
    Blocked,
    NeedsDecision,
    Closed,
    Gone,
    Attention,
    Working,
    Stage,
}

impl WakeKind {
    pub(crate) const ALL: [Self; 9] = [
        Self::Done,
        Self::Failed,
        Self::Blocked,
        Self::NeedsDecision,
        Self::Closed,
        Self::Gone,
        Self::Attention,
        Self::Working,
        Self::Stage,
    ];

    const fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Blocked => "blocked",
            Self::NeedsDecision => "needs-decision",
            Self::Closed => "closed",
            Self::Gone => "gone",
            Self::Attention => "attention",
            Self::Working => "working",
            Self::Stage => "stage",
        }
    }

    fn parse_line(line: &str) -> Option<Self> {
        Self::parse(line.split_once(':')?.0)
    }

    pub(crate) fn parse(state: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == state)
    }

    pub(crate) fn event(self) -> Event {
        match self {
            Self::Done | Self::Failed | Self::Blocked | Self::NeedsDecision => Event::Report,
            Self::Working | Self::Stage => Event::Progress,
            Self::Closed => Event::Closure,
            Self::Gone => Event::Gone,
            Self::Attention => Event::Attention,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Event {
    Report,
    Progress,
    Closure,
    Gone,
    Attention,
}

impl Event {
    pub(crate) fn wakes(self) -> bool {
        matches!(self, Self::Report | Self::Gone | Self::Attention)
    }

    pub(crate) fn answers_checkin(self) -> bool {
        matches!(self, Self::Report | Self::Gone | Self::Closure)
    }

    /// Closure and operator alerts preserve the previous dispatch outcome.
    pub(crate) fn reported(self) -> Option<bool> {
        match self {
            Self::Report | Self::Gone => Some(true),
            Self::Progress => Some(false),
            Self::Closure | Self::Attention => None,
        }
    }

    /// Synthetic alerts preserve any durable exit marker.
    pub(crate) fn exited(self) -> Option<bool> {
        match self {
            Self::Closure => Some(true),
            Self::Report | Self::Progress => Some(false),
            Self::Gone | Self::Attention => None,
        }
    }
}

impl fmt::Display for WakeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

const STATUS_LOG: &str = "status.log";

pub(crate) fn status_log_path(dir: &Utf8Path) -> Utf8PathBuf {
    dir.join(STATUS_LOG)
}

pub(crate) fn line(kind: WakeKind, detail: &str) -> String {
    format!("{kind}: {detail}")
}

// NUL cannot occur in a submitted detail or path. Preserve interrupted bytes
// and offsets without committing the fragment as a report, even after a retry.
const INTERRUPTED: char = '\0';

pub(crate) fn open_reader(path: &Utf8Path) -> Result<Option<File>> {
    match util::open_regular_with(path, File::options().read(true)) {
        Ok(file) => Ok(Some(file)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| format!("failed to read {path}")),
    }
}

pub(crate) struct Writer<'a> {
    path: &'a Utf8Path,
    file: File,
}

impl<'a> Writer<'a> {
    pub(crate) fn open(path: &'a Utf8Path) -> Result<Self> {
        let file = util::open_regular_with(path, File::options().read(true).append(true))
            .with_context(|| format!("failed to append to {path}"))?;
        Ok(Self { path, file })
    }

    pub(crate) fn file(&self) -> &File {
        &self.file
    }

    // Rust 1.89 std::fs::OpenOptions::append selects EOF per write. The lock
    // keeps the inspected tail stable through the entire record and close probe.
    fn record(file: &mut File, line: &str) -> Result<String> {
        ensure!(!line.contains(['\n', INTERRUPTED]), "invalid status line");
        file.lock()?;
        // Inspecting the last byte leaves even the shell's pinned descriptor at EOF.
        if util::needs_leading_newline(file)? {
            Ok(format!("{INTERRUPTED}\n{line}\n"))
        } else {
            Ok(format!("{line}\n"))
        }
    }

    pub(crate) fn append(self, line: &str) -> Result<()> {
        Self::append_pinned(self.file, line)
            .with_context(|| format!("failed to append to {}", self.path))
    }

    pub(crate) fn append_pinned(mut file: File, line: &str) -> Result<()> {
        ensure!(
            file.metadata()?.is_file(),
            "status descriptor is not a regular file"
        );
        let record = Self::record(&mut file, line)?;
        Ok(file.write_all(record.as_bytes())?)
    }

    pub(crate) fn append_if_len(mut self, expected: u64, line: &str) -> Result<bool> {
        let record = Self::record(&mut self.file, line)?;
        if self.file.metadata()?.len() != expected {
            return Ok(false);
        }
        self.file.write_all(record.as_bytes())?;
        Ok(true)
    }

    // A live log is append-only. Even temporary padding changes the offsets
    // used by wait and the watcher. Probe growth at the same offset on the
    // same volume without copying the log or touching its readers and writers.
    // https://docs.rs/tempfile/3.27.0/tempfile/fn.tempfile_in.html
    pub(crate) fn append_on_success<T>(
        mut self,
        line: &str,
        action: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let path = self.path;
        let context = || format!("failed to append to {path}");
        let record = Self::record(&mut self.file, line).with_context(context)?;
        let dir = path.parent().context("log has no parent directory")?;
        let mut probe = tempfile::tempfile_in(dir).with_context(context)?;
        probe.seek(SeekFrom::Start(self.file.metadata()?.len()))?;
        probe.write_all(record.as_bytes()).with_context(context)?;
        probe.sync_data().with_context(context)?;
        let value = action()?;
        drop(probe);
        self.file
            .write_all(record.as_bytes())
            .with_context(context)?;
        Ok(value)
    }
}

pub(crate) struct Record<'log> {
    pub(crate) end: usize,
    pub(crate) line: Cow<'log, str>,
    pub(crate) kind: Option<WakeKind>,
}

pub(crate) fn records(log: &[u8]) -> impl Iterator<Item = Record<'_>> {
    complete_lines(log)
        .filter(|(_, line)| !line.ends_with(INTERRUPTED))
        .map(|(end, line)| Record {
            end,
            kind: WakeKind::parse_line(&line),
            line,
        })
}

#[expect(
    clippy::arithmetic_side_effects,
    reason = "chunks partition log, so consumed bytes cannot exceed its length"
)]
pub(crate) fn complete_lines(log: &[u8]) -> impl Iterator<Item = (usize, Cow<'_, str>)> {
    let mut end = 0;
    log.split_inclusive(|byte| *byte == b'\n')
        .filter_map(move |raw| {
            end += raw.len();
            let mut raw = raw.strip_suffix(b"\n")?;
            while let Some(stripped) = raw.strip_suffix(b"\r") {
                raw = stripped;
            }
            Some((end, String::from_utf8_lossy(raw)))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_reader_rejects_a_fifo_without_waiting_for_a_writer() {
        use crate::test_support;
        use std::{ffi::CString, sync::mpsc, thread, time::Duration};
        let dir = test_support::temp_dir("status-fifo");
        let path = status_log_path(&dir);
        let fifo = CString::new(path.as_str()).unwrap();
        // SAFETY: fifo is NUL-terminated and lives through the call.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let (tx, rx) = mpsc::channel();
        let reader = thread::spawn(move || tx.send(open_reader(&path)).unwrap());
        let result = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("reader blocked on FIFO");
        reader.join().unwrap();
        test_support::assert_err_contains(result, "not a regular file");
    }

    #[test]
    fn parses_case_sensitive_wake_kind_prefixes() {
        for (line, expected) in [
            ("done: shipped", Some(WakeKind::Done)),
            ("needs-decision: choose", Some(WakeKind::NeedsDecision)),
            ("working: launch", Some(WakeKind::Working)),
            ("Done: shipped", None),
            ("done shipped", None),
            ("done : shipped", None),
        ] {
            assert_eq!(WakeKind::parse_line(line), expected, "{line}");
        }
    }

    #[test]
    fn complete_lines_trim_all_carriage_returns_without_shifting_offsets() {
        let lines = complete_lines(b"done: x\r\r\n").collect::<Vec<_>>();
        assert_eq!(lines, vec![(10, Cow::Borrowed("done: x"))]);
    }
}
