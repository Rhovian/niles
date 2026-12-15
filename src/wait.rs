//! Workspace wake delivery. Each poll prints at most one actionable line per live worker.
//! The workspace lock serializes presence replacement with batch publication and acknowledgement.
//! Worker cursor locks serialize acknowledgement with `send`.

use crate::duration::parse_duration;
use crate::wake::{self, WakeKind};
use crate::watch::Checkin;
use anyhow::{Context, Result};
use camino::{Utf8Path, Utf8PathBuf};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fs::{self, Metadata};
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::time::Duration;
pub(crate) mod cursor;
pub(crate) mod delivery;
mod exit;
mod liveness;
mod workspace;
use cursor::{cursor_path, lock_exclusive, read_cursor, write_cursor};
pub(crate) use exit::{Outcome, format_duration};
pub(crate) use workspace::{check_exit, try_delivery_lock, wait, with_worker_change};

pub const EXIT_WAKE: u8 = 0;
pub const EXIT_SUPERSEDED: u8 = 11;
pub const EXIT_TIMEOUT: u8 = 22;
pub const DEFAULT_INTERVAL: Duration = Duration::from_secs(2);
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(3600);
const MAX_INTERVAL: Duration = Duration::from_secs(60 * 60);
// Includes the newline added at delivery.
const MAX_LINE_BYTES: usize = 4096;

struct Target {
    id: String,
    dir: Utf8PathBuf,
    status: Utf8PathBuf,
    scanned: u64,
    identity: Option<Identity>,
    unreported: bool,
    liveness: liveness::Liveness,
}
#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
struct Identity(u64, u64);

impl From<&Metadata> for Identity {
    fn from(metadata: &Metadata) -> Self {
        Self(metadata.dev(), metadata.ino())
    }
}

struct Report {
    line: String,
    end: u64,
    log: fs::File,
}

impl Target {
    fn new(id: String, dir: Utf8PathBuf) -> Self {
        let status = wake::status_log_path(&dir);
        Self {
            id,
            dir,
            status,
            scanned: 0,
            identity: None,
            unreported: false,
            liveness: liveness::Liveness::default(),
        }
    }
    /// Reads only the bytes appended since the last scan and returns the first selected wake
    /// with the offset just past it. A trailing partial line is left for the next poll.
    /// Logs are append-only: an in-place rewrite that regrows to or beyond the cached offset
    /// between polls cannot be distinguished from an append and its rewritten prefix is skipped.
    #[expect(
        clippy::arithmetic_side_effects,
        reason = "take caps consumed bytes at metadata length"
    )]
    fn scan(
        &mut self,
        persisted: u64,
        mut select: impl FnMut(WakeKind, &str) -> bool,
    ) -> Result<Option<Report>> {
        self.scanned = self.scanned.max(persisted);
        let mut file = match fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&self.status)
        {
            Ok(file) => file,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
            Err(err) => {
                return Err(err).with_context(|| format!("failed to read {}", self.status));
            }
        };

        let metadata = file
            .metadata()
            .with_context(|| format!("failed to inspect {}", self.status))?;
        let identity = Identity::from(&metadata);
        if self.identity != Some(identity) {
            // A replacement invalidates the cache, not a cursor send already advanced.
            if self.identity.is_some() {
                self.scanned = persisted;
            }
            self.unreported = false;
            let mut delivered = Vec::new();
            (&mut file).take(persisted).read_to_end(&mut delivered)?;
            for (_, line) in wake::complete_lines(&delivered) {
                if let Some(kind) = WakeKind::parse_line(&line) {
                    self.observe(kind);
                }
            }
        }
        self.identity = Some(identity);
        let len = metadata.len();
        // Observed truncation also invalidates the remembered offset in the same inode.
        if len < self.scanned {
            self.scanned = 0;
            self.unreported = false;
        }
        if len == self.scanned {
            return Ok(None);
        }

        file.seek(SeekFrom::Start(self.scanned))
            .with_context(|| format!("failed to seek {}", self.status))?;
        let mut appended = Vec::new();
        let unread = len
            .checked_sub(self.scanned)
            .context("status cursor exceeds log length")?;
        (&mut file)
            .take(unread)
            .read_to_end(&mut appended)
            .with_context(|| format!("failed to read {}", self.status))?;

        let mut complete = 0;
        for (end, line) in wake::complete_lines(&appended) {
            complete = end;
            if line == wake::FOLLOWUP_STARTED {
                self.liveness.reset();
            }
            if let Some(kind) = WakeKind::parse_line(&line) {
                self.observe(kind);
                if kind.wakes() && select(kind, &line) {
                    return Ok(Some(Report {
                        line: render(&line),
                        end: self.scanned + end as u64,
                        log: file,
                    }));
                }
            }
        }

        self.scanned += complete as u64;
        Ok(None)
    }

    fn observe(&mut self, kind: WakeKind) {
        if !matches!(kind, WakeKind::Closed | WakeKind::Attention) {
            self.unreported = !kind.wakes();
        }
    }

    fn next_report(&mut self, persisted: u64) -> Result<Option<Report>> {
        self.scan(persisted, |kind, _| kind != WakeKind::Closed)
    }
}

/// Return the assignment lock for the dispatch marker. Connect after diagnostics
/// so a slow reader cannot exhaust the ACP runner's read_control deadline.
pub(crate) fn prepare_send<T>(
    id: &str,
    dir: &Utf8Path,
    created_at: DateTime<Utc>,
    mut skipped: impl FnMut(&str) -> Result<()>,
    connect: impl Fn() -> Result<T>,
) -> Result<(fs::File, T)> {
    let mut target = Target::new(id.to_owned(), dir.to_owned());
    let path = cursor_path(dir);
    loop {
        let assignment = Checkin::lock_current(dir, Some(created_at))?
            .with_context(|| format!("worker {id} changed before send"))?;
        let mut lines = Vec::new();
        // Ack skips busy cursors. Every scan must release its cursor before
        // releasing the workspace gate, even when no advance is committed.
        let ready = with_worker_change(dir, || {
            let mut cursor = path
                .try_exists()?
                .then(|| lock_exclusive(&path))
                .transpose()?;
            let persisted = cursor
                .as_mut()
                .map_or(Ok(0), |file| read_cursor(file, &path))?;
            let found = target.scan(persisted, |_, line| {
                lines.push(render(line));
                false
            })?;
            debug_assert!(found.is_none());
            if !lines.is_empty() {
                return Ok(None);
            }
            // Under the gate: connect must not block, nor may anything after it wait.
            let harness = connect()?;
            let mut file = match cursor {
                Some(file) => file,
                None => cursor::open_lock_file(&path)?,
            };
            write_cursor(&mut file, &path, target.scanned)?;
            Ok(Some(harness))
        })?;
        if let Some(harness) = ready {
            return Ok((assignment, harness));
        }
        drop(assignment);
        for line in lines {
            skipped(&line)?;
        }
    }
}

/// Escapes control characters so a status line cannot rewrite the manager's terminal, and caps
/// the length so it cannot flood it.
fn render(line: &str) -> String {
    let mut rendered = String::with_capacity(line.len());
    for character in line.chars() {
        if character.is_control() {
            rendered.extend(character.escape_debug());
        } else {
            rendered.push(character);
        }
    }

    if rendered.len() < MAX_LINE_BYTES {
        return rendered;
    }
    let mut cut = MAX_LINE_BYTES
        .saturating_sub(1)
        .saturating_sub("... (truncated)".len());
    while cut > 0 && !rendered.is_char_boundary(cut) {
        cut = cut.saturating_sub(1);
    }
    rendered.truncate(cut);
    rendered.push_str("... (truncated)");
    rendered
}

pub(crate) fn parse_interval(value: &str) -> Result<Duration, String> {
    let interval = parse_duration(value).map_err(|error| error.to_string())?;
    if interval.is_zero() || interval > MAX_INTERVAL {
        return Err("wait `--interval` must be greater than zero and at most 1h".to_owned());
    }
    Ok(interval)
}

pub(crate) fn parse_timeout(value: &str) -> Result<Duration, String> {
    parse_duration(value).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interval_is_positive_and_at_most_one_hour() {
        assert_eq!(parse_interval("1ms").unwrap(), Duration::from_millis(1));
        assert_eq!(parse_interval("1h").unwrap(), MAX_INTERVAL);
        for value in ["0", "3600001ms"] {
            assert!(parse_interval(value).unwrap_err().contains("--interval"));
        }
    }
    #[test]
    fn timeout_accepts_zero_and_has_no_policy_maximum() {
        assert_eq!(parse_timeout("0").unwrap(), Duration::ZERO);
        assert_eq!(
            parse_timeout("10000h").unwrap(),
            Duration::from_secs(36_000_000)
        );
    }
}
