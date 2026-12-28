use super::{SessionName, Target, TargetState, Tmux, WORKER_LAUNCH_ENV, WindowTarget};
use crate::mux::{WorkerOwner, WorkerPane};
use anyhow::{Context, Result, bail, ensure};
use std::{fmt, str};

impl WindowTarget {
    /// The form to hand tmux after `-t`. See [`exact`].
    pub(crate) fn target_arg(&self) -> String {
        format!(
            "{}:{}",
            exact(self.session().as_str()),
            exact(self.window())
        )
    }
}

/// A tmux `-t` target: an anchored session or window, or a `%N` pane id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TmuxTarget(String);

impl TmuxTarget {
    pub(crate) fn session(session: &SessionName) -> Self {
        Self(format!("{}:", exact(session.as_str())))
    }

    pub(crate) fn window(target: &WindowTarget) -> Self {
        Self(target.target_arg())
    }

    pub(super) fn resolve(target: &Target) -> Self {
        match target {
            Target::Window(window) => Self::window(window),
            Target::Pane(id) => Self(id.clone()),
        }
    }

    /// A `%N` pane id, as tmux reports it in `$TMUX_PANE`.
    pub(crate) fn pane(id: &str) -> Result<Self> {
        let id = id.trim();
        if id.is_empty() {
            bail!("tmux pane id cannot be empty");
        }
        Ok(Self(id.to_owned()))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TmuxTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// tmux resolves a `-t` component exact, then by glob, then by *prefix*, and
/// it does so independently for the session and window halves. Unanchored,
/// `-t niles:niles-auth` reaches `niles-auth-fix` once `niles-auth` is gone —
/// exit 0, wrong window, no warning. `=` pins the component to an exact match.
pub(super) fn exact(name: &str) -> String {
    format!("={name}")
}

pub(super) struct Row {
    session: Vec<u8>,
    window: Vec<u8>,
    pane: WorkerPane,
    dead: bool,
    project: Vec<u8>,
    worker: Vec<u8>,
    launch: Vec<u8>,
}

// tmux 3.8a tmux.1 FORMATS: list-panes emits raw option values. Escape % before
// newlines in the project tag so literal %0A stays distinct. Reject shifted rows.
pub(super) fn inventory(server: &Tmux) -> Result<Vec<Row>> {
    let Some(output) = server.session_output(&[
        "list-panes", "-a", "-F",
        "#{session_name}\t#{window_name}\t#{pane_id}\t#{pane_dead}\t#{s|%|%25|;s|\n|%0A|:@niles-project}\t#{@niles-worker-id}\t#{pane_start_command}\t#{window_id}\t#{pane_pid}",
    ])? else { return Ok(Vec::new()) };
    let malformed = "malformed tmux worker pane inventory";
    ensure!(output.stderr.is_empty(), "{malformed}");
    let body = output.stdout.strip_suffix(b"\n").context(malformed)?;
    body.split(|b| *b == b'\n').map(Row::parse).collect()
}

impl Row {
    fn parse(line: &[u8]) -> Result<Self> {
        let malformed = "malformed tmux worker pane row";
        let fields = line.split(|b| *b == b'\t').collect::<Vec<_>>();
        let [session, window, id, dead, project, worker, launch, wid, pid] = fields[..] else {
            bail!("{malformed}");
        };
        fn identity(id: &[u8], prefix: u8) -> bool {
            matches!(id, [first, digits @ ..] if *first == prefix && !digits.is_empty() && digits.iter().all(u8::is_ascii_digit))
        }
        ensure!(
            !session.is_empty()
                && !window.is_empty()
                && identity(id, b'%')
                && identity(wid, b'@')
                && matches!(dead, b"0" | b"1"),
            "{malformed}"
        );
        Ok(Self {
            session: session.to_vec(),
            window: window.to_vec(),
            pane: WorkerPane {
                id: str::from_utf8(id)?.to_owned(),
                window_id: str::from_utf8(wid)?.to_owned(),
                // tmux 3.8a format.c format_cb_pane_pid omits the PID after PTY close.
                activity_root: if pid.is_empty() {
                    None
                } else {
                    Some(str::from_utf8(pid)?.parse().context(malformed)?)
                },
            },
            dead: dead == b"1",
            project: project.to_vec(),
            worker: worker.to_vec(),
            launch: launch.to_vec(),
        })
    }

    fn location(&self) -> Result<WindowTarget> {
        WindowTarget::new(
            SessionName::new(str::from_utf8(&self.session)?)?,
            str::from_utf8(&self.window)?,
        )
    }
}

pub(super) fn resolve_worker(
    rows: &[Row],
    recorded: &WindowTarget,
    owner: WorkerOwner<'_>,
) -> TargetState {
    // Respawn preserves options and pane ID but replaces argv (tmux 3.8a spawn.c).
    let marker = format!("env {WORKER_LAUNCH_ENV}={} ", owner.generation);
    let project = owner.project.as_str();
    let project = project.replace('%', "%25").replace('\n', "%0A");
    let mut found = None;
    let mut occupied = false;
    let mut session_exists = false;
    let mut conflicting = false;
    let unknown = |reason: &str| TargetState::Unknown {
        error: format!("{reason} for {}", owner.id),
    };
    for row in rows {
        let here = row.session == recorded.session().as_str().as_bytes();
        session_exists |= here;
        occupied |= here && row.window == recorded.window().as_bytes();
        let tagged = row.project == project.as_bytes() && row.worker == owner.id.as_bytes();
        let marked = row.launch.starts_with(marker.as_bytes());
        if !tagged || !marked {
            conflicting |= tagged || marked;
            continue;
        }
        if found.replace(row).is_some() {
            return unknown("multiple tmux panes carry worker tags");
        }
    }
    if conflicting || (found.is_none() && occupied) {
        return unknown("unproven tmux worker ownership");
    }
    let Some(row) = found else {
        return if session_exists {
            TargetState::WindowDead
        } else {
            TargetState::OrphanGone
        };
    };
    let Ok(actual) = row.location() else {
        return unknown("invalid tmux worker location");
    };
    let pane = row.pane.clone();
    if row.dead {
        TargetState::PaneExited { pane, actual }
    } else if actual == *recorded {
        TargetState::Live { pane }
    } else {
        TargetState::OrphanRecovered { actual, pane }
    }
}

/// `name\tpane_dead`. Worker windows are kept after their agent exits so the pane stays
/// readable, so presence in the listing is no longer the same question as being alive.
pub(super) const LIVE_WINDOW_FORMAT: &str = "#{window_name}\t#{pane_dead}";

/// Whether the window is listed, and whether anything is still running in it. These are
/// different questions: a window whose agent has exited is kept so its output stays readable,
/// and it still occupies its name until the worker is closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WindowPresence {
    Live,
    PaneExited,
    Absent,
}

pub(super) fn window_presence(stdout: &[u8], window_name: &str) -> WindowPresence {
    for line in String::from_utf8_lossy(stdout).lines() {
        if let Some((name, dead)) = line.split_once('\t')
            && name == window_name
        {
            return if is_dead_pane(dead) {
                WindowPresence::PaneExited
            } else {
                WindowPresence::Live
            };
        }
    }
    WindowPresence::Absent
}

pub(super) fn is_dead_pane(field: &str) -> bool {
    field.trim() == "1"
}

pub(super) fn is_missing_session_error(stderr: &str) -> bool {
    stderr.contains("can't find session")
        || stderr.contains("no server running")
        || (stderr.starts_with("error connecting to ")
            && stderr.ends_with("(No such file or directory)"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support;

    #[test]
    fn recorded_session_names_stay_permissive() {
        // Workers already running inside a dotted session recorded that name;
        // tightening `new` would strand them.
        assert!(SessionName::new("my.proj").is_ok());
    }

    #[test]
    fn targets_anchor_tmux_arguments_and_round_trip_metadata() {
        let target = WindowTarget::parse("niles:niles-auth").unwrap();
        assert_eq!(target.target_arg(), "=niles:=niles-auth");
        assert_eq!(target.render(), "niles:niles-auth");
        assert_eq!(
            WindowTarget::parse(&target.render()).unwrap().render(),
            "niles:niles-auth"
        );
    }

    #[test]
    fn rejects_invalid_window_targets() {
        for (input, message) in [
            ("niles-auth-fix", "session:window"),
            (":niles-auth-fix", "session name cannot be empty"),
            ("aquila:", "window name cannot be empty"),
        ] {
            test_support::assert_err_contains(WindowTarget::parse(input), message);
        }
    }

    /// Worker windows outlive their agent, so listed and live are different states.
    #[test]
    fn a_dead_pane_is_present_but_not_live() {
        assert_eq!(
            window_presence(b"niles-run\t0\n", "niles-run"),
            WindowPresence::Live
        );
        // Present, so still to be cleaned up — not the same as absent.
        assert_eq!(
            window_presence(b"niles-run\t1\n", "niles-run"),
            WindowPresence::PaneExited
        );
        assert_eq!(
            window_presence(b"niles-run\t0\n", "run"),
            WindowPresence::Absent
        );
    }
}
