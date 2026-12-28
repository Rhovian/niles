use super::{
    CursorPosition, SessionName, Target, Tmux, TmuxTarget, WindowPresence, WindowTarget,
    capture_start, format_capture, normalize_stderr,
    target::{self, LIVE_WINDOW_FORMAT, window_presence},
};
use crate::util;
use anyhow::{Context, Result, bail, ensure};
use camino::Utf8PathBuf;
use sha2::{Digest, Sha256};
use std::{
    env,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

impl Tmux {
    pub(crate) const AMBIENT: Self = Self {
        socket: None,
        socket_id: String::new(),
    };

    pub(crate) fn new(socket: Utf8PathBuf) -> Result<Self> {
        ensure!(socket.is_absolute(), "tmux socket path must be absolute");
        Ok(Self {
            socket_id: socket_id(socket.as_str()),
            socket: Some(socket),
        })
    }

    pub(crate) fn ambient() -> Result<Self> {
        if let Some(socket) = env::var_os("NILES_TMUX_SOCKET") {
            return Self::new(util::utf8_path(socket.into(), "NILES_TMUX_SOCKET")?);
        }
        let socket = match env::var_os("TMUX") {
            Some(value) => value
                .into_string()
                .map_err(|_| anyhow::anyhow!("invalid TMUX"))?
                .split_once(',')
                .map(|(path, _)| path.to_owned()),
            None => None,
        };
        // With neither -S nor -L, tmux uses TMUX or the default socket under TMUX_TMPDIR.
        // https://github.com/tmux/tmux/blob/3.8a/tmux.c
        let socket = match socket {
            Some(path) => path,
            None => {
                // tmux resolves its first existing base directory before appending tmux-UID.
                let tmpdir = env::var_os("TMUX_TMPDIR").filter(|dir| Path::new(dir).is_dir());
                let dir = tmpdir
                    .map_or_else(|| "/tmp".into(), PathBuf::from)
                    .canonicalize()?;
                // SAFETY: getuid takes no arguments and returns the caller's real uid.
                let uid = unsafe { libc::getuid() };
                util::utf8_path(
                    dir.join(format!("tmux-{uid}/default")),
                    "default tmux socket",
                )?
                .into_string()
            }
        };
        Ok(Self {
            socket: None,
            socket_id: socket_id(&socket),
        })
    }

    pub(super) fn command(&self) -> Command {
        let mut command = Command::new("tmux");
        // Without -u, tmux may sanitize even tab delimiters.
        // https://github.com/tmux/tmux/blob/3.8a/tmux.1
        command.arg("-u");
        if let Some(socket) = &self.socket {
            command.arg("-S").arg(socket);
        }
        command
    }

    /// Runs a tmux command whose output nobody reads.
    ///
    /// Captured rather than inherited: the watcher types into the lead's pane from inside the lead's
    /// own process, so anything tmux printed here would land in the middle of the TUI it is nudging.
    /// tmux's own message belongs in the error either way — that is where the caller reads it.
    pub(super) fn run(&self, args: &[&str]) -> Result<()> {
        let output = self.output(args)?;
        if !output.status.success() {
            bail!(
                "tmux {} exited with {}: {}",
                args.join(" "),
                output.status,
                normalize_stderr(&output.stderr)
            );
        }
        Ok(())
    }

    /// Runs a tmux command for what it prints.
    pub(super) fn query(&self, args: &[&str]) -> Result<String> {
        let output = self.output(args)?;
        if !output.status.success() {
            bail!(
                "tmux {} exited with {}: {}",
                args.join(" "),
                output.status,
                normalize_stderr(&output.stderr)
            );
        }
        String::from_utf8(output.stdout)
            .with_context(|| format!("tmux {} printed non-UTF-8", args.join(" ")))
    }

    pub(super) fn output(&self, args: &[&str]) -> Result<Output> {
        self.command()
            .args(args)
            .stdin(Stdio::null())
            .output()
            .with_context(|| format!("failed to run tmux {}", args.join(" ")))
    }

    pub(super) fn session_output(&self, args: &[&str]) -> Result<Option<Output>> {
        let output = self.output(args)?;
        if !output.status.success() {
            let error = normalize_stderr(&output.stderr);
            if output.stdout.is_empty() && target::is_missing_session_error(&error) {
                return Ok(None);
            }
            bail!("tmux {} failed: {error}", args.join(" "));
        }
        Ok(Some(output))
    }

    pub(super) fn capture_pane(&self, target: &TmuxTarget, lines: usize) -> Result<String> {
        let start = capture_start(lines);
        let arg = target.as_str();
        self.capture(target, &["capture-pane", "-p", "-t", arg, "-S", &start])
    }

    /// Captures only the pane's currently visible screen, excluding scrollback.
    pub(super) fn capture_visible_pane(&self, target: &TmuxTarget) -> Result<String> {
        self.capture(target, &["capture-pane", "-p", "-J", "-t", target.as_str()])
    }

    /// The visible screen with wrapped lines left unjoined, so each row lines up with `cursor_y`.
    pub(super) fn capture_visible_rows(&self, target: &TmuxTarget) -> Result<String> {
        self.capture(target, &["capture-pane", "-p", "-t", target.as_str()])
    }

    pub(super) fn cursor_position(&self, target: &TmuxTarget) -> Result<CursorPosition> {
        let value = self.display(target.as_str(), "#{cursor_x} #{cursor_y} #{cursor_flag}")?;
        let [x, y, flag] = value.split_whitespace().collect::<Vec<_>>()[..] else {
            bail!("unexpected tmux cursor position {value:?}");
        };
        Ok(CursorPosition {
            x: x.parse()
                .with_context(|| format!("unexpected tmux cursor position {value:?}"))?,
            y: y.parse()
                .with_context(|| format!("unexpected tmux cursor position {value:?}"))?,
            visible: flag == "1",
        })
    }

    fn capture(&self, target: &TmuxTarget, args: &[&str]) -> Result<String> {
        let output = self
            .output(args)
            .with_context(|| format!("failed to run tmux capture-pane for {target}"))?;

        if !output.status.success() {
            bail!(
                "tmux capture-pane failed for {target}: {}",
                normalize_stderr(&output.stderr)
            );
        }

        Ok(format_capture(&String::from_utf8_lossy(&output.stdout)))
    }

    pub(super) fn pane_pid(&self, target: &TmuxTarget) -> Result<u32> {
        self.display(target.as_str(), "#{pane_pid}")?
            .trim()
            .parse()
            .context("invalid tmux pane PID")
    }

    pub(super) fn display(&self, target: &str, format: &str) -> Result<String> {
        let output = self.output(&["display", "-p", "-t", target, format])?;
        if !output.status.success() {
            bail!(
                "tmux display failed for {target}: {}",
                normalize_stderr(&output.stderr)
            );
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    pub(super) fn window_presence_in(
        &self,
        session: &SessionName,
        window: &str,
    ) -> Result<WindowPresence> {
        let Some(output) = self.session_output(&[
            "list-windows",
            "-t",
            &target::exact(session.as_str()),
            "-F",
            LIVE_WINDOW_FORMAT,
        ])?
        else {
            return Ok(WindowPresence::Absent);
        };
        Ok(window_presence(&output.stdout, window))
    }

    pub(super) fn kill_pane(&self, target: &Target) -> Result<()> {
        self.run(&["kill-pane", "-t", TmuxTarget::resolve(target).as_str()])
    }

    pub(super) fn set_window_option(
        &self,
        target: &WindowTarget,
        option: &str,
        value: &str,
    ) -> Result<()> {
        self.run(&[
            "set-option",
            "-w",
            "-t",
            &target.target_arg(),
            option,
            value,
        ])
    }
}

fn socket_id(path: &str) -> String {
    hex::encode(Sha256::digest(path.as_bytes()))
}
