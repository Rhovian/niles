use anyhow::{Context, Result, bail};
use camino::Utf8Path;
use std::env;
use std::process::{Command, Output, Stdio};

mod home;
mod panels;
mod session;
mod target;
use crate::mux::{
    Backend, CursorPosition, Highlight, LeadStart, SessionName, Target, TargetState,
    UnconfirmedLaunch, Window, WindowTarget, WorkerStart, format_capture,
    send::{self, Pane},
};
use crate::theme::{StyleRender, Theme};
use panels::open_panel;
use ratatui::style::Style;
use std::time::Duration;
use target::{LIVE_WINDOW_FORMAT, TmuxTarget, WindowPresence, window_presence};

pub(crate) struct Tmux;

pub(crate) const TESTED_VERSION: &str = "3.8a";
const BACKEND_ENV: &str = "NILES_BACKEND=tmux";

/// Runs a tmux command whose output nobody reads.
///
/// Captured rather than inherited: the watcher types into the lead's pane from inside the lead's
/// own process, so anything tmux printed here would land in the middle of the TUI it is nudging.
/// tmux's own message belongs in the error either way — that is where the caller reads it.
fn run(args: &[&str]) -> Result<()> {
    let output = output(args)?;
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
fn query(args: &[&str]) -> Result<String> {
    let output = output(args)?;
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

fn output(args: &[&str]) -> Result<Output> {
    Command::new("tmux")
        // Without -u, tmux sanitizes even tab delimiters when the client has no UTF-8 locale.
        // https://github.com/tmux/tmux/blob/3.8/tmux.1 (-u)
        .arg("-u")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("failed to run tmux {}", args.join(" ")))
}

fn session_output(args: &[&str]) -> Result<Option<Output>> {
    let output = output(args)?;
    if !output.status.success() {
        let error = normalize_stderr(&output.stderr);
        if target::is_missing_session_error(&error) {
            return Ok(None);
        }
        bail!("tmux {} failed: {error}", args.join(" "));
    }
    Ok(Some(output))
}

fn capture_pane(target: &TmuxTarget, lines: usize) -> Result<String> {
    let start = capture_start(lines);
    let arg = target.as_str();
    capture(target, &["capture-pane", "-p", "-t", arg, "-S", &start])
}

/// Captures only the pane's currently visible screen, excluding scrollback.
fn capture_visible_pane(target: &TmuxTarget) -> Result<String> {
    capture(target, &["capture-pane", "-p", "-J", "-t", target.as_str()])
}

/// The visible screen with wrapped lines left unjoined, so each row lines up with `cursor_y`.
fn capture_visible_rows(target: &TmuxTarget) -> Result<String> {
    capture(target, &["capture-pane", "-p", "-t", target.as_str()])
}

fn cursor_position(target: &TmuxTarget) -> Result<CursorPosition> {
    let value = display(target.as_str(), "#{cursor_x} #{cursor_y} #{cursor_flag}")?;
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

fn capture(target: &TmuxTarget, args: &[&str]) -> Result<String> {
    let output =
        output(args).with_context(|| format!("failed to run tmux capture-pane for {target}"))?;

    if !output.status.success() {
        bail!(
            "tmux capture-pane failed for {target}: {}",
            normalize_stderr(&output.stderr)
        );
    }

    Ok(format_capture(&String::from_utf8_lossy(&output.stdout)))
}

fn pane_pid(target: &TmuxTarget) -> Result<u32> {
    display(target.as_str(), "#{pane_pid}")?
        .trim()
        .parse()
        .context("invalid tmux pane PID")
}

fn display(target: &str, format: &str) -> Result<String> {
    let output = output(&["display", "-p", "-t", target, format])?;
    if !output.status.success() {
        bail!(
            "tmux display failed for {target}: {}",
            normalize_stderr(&output.stderr)
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn capture_start(lines: usize) -> String {
    if lines == 0 {
        "-".to_owned()
    } else {
        format!("-{lines}")
    }
}

fn window_presence_in(session: &SessionName, window: &str) -> Result<WindowPresence> {
    let Some(output) = session_output(&[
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

fn kill_window(target: &WindowTarget) -> Result<()> {
    run(&["kill-window", "-t", &target.target_arg()])
}

fn set_window_option(target: &WindowTarget, option: &str, value: &str) -> Result<()> {
    run(&[
        "set-option",
        "-w",
        "-t",
        &target.target_arg(),
        option,
        value,
    ])
}

fn normalize_stderr(stderr: &[u8]) -> String {
    String::from_utf8_lossy(stderr)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

impl Pane for TmuxTarget {
    fn leave_copy_mode(&self) -> Result<()> {
        run(&["copy-mode", "-q", "-t", self.as_str()])
    }

    fn capture_watched_lines(&self) -> Result<String> {
        capture_pane(self, send::SEND_WATCH_LINES)
    }

    fn paste_literal(&self, line: &str) -> Result<()> {
        run(&["send-keys", "-t", self.as_str(), "-l", line])
    }

    fn send_submit_key(&self) -> Result<()> {
        run(&["send-keys", "-t", self.as_str(), "C-m"])
    }
}

impl Backend for Tmux {
    fn help(&self, first_run: bool) -> &'static str {
        if first_run {
            "With tmux.bindings enabled, M-\\ toggles explorer/view focus.\nDetach home from the explorer with prefix d (Ctrl-b d by default)."
        } else {
            "With tmux.bindings enabled, M-[ M-] M-; M-' cycle from any pane.\nM-\\ toggles explorer/view focus; detach home from the explorer with prefix d."
        }
    }

    // tmux expands cached output on redraw, so selection has to remain a format.
    // https://github.com/tmux/tmux/blob/3.8/format.c#L457
    fn status_field(&self, label: &str, style: Style, highlight: Highlight<'_>) -> String {
        let condition = match highlight {
            Highlight::Always => return format!("{}{label}#[default]", style.tmux()),
            Highlight::Project(name) => format!("#{{==:#{{session_name}},{name}}}"),
            Highlight::Window(index) => format!("#{{==:#{{window_index}},{index}}}"),
        };
        let pill = style.tmux().replace(',', "#,");
        let text = label.replace('#', "##");
        format!("#{{?{condition},{pill},}}{text}#[default]")
    }

    fn binary(&self) -> &'static str {
        "tmux"
    }

    fn namespace(&self) -> &str {
        ""
    }

    fn current_pane(&self) -> Result<Option<String>> {
        Ok(match env::var("TMUX_PANE") {
            Ok(id) if !id.trim().is_empty() => Some(id),
            Ok(_) | Err(env::VarError::NotPresent) => None,
            Err(err) => return Err(err).context("invalid TMUX_PANE"),
        })
    }

    /// The tmux session this process is running in.
    ///
    /// Project leads and workers run in the session named after their registry entry and tagged with
    /// the project path. Agent commands require that tmux session.
    fn current_session(&self) -> Result<SessionName> {
        if env::var_os("TMUX").is_none() {
            bail!(
                "niles agent commands must run inside tmux, and this process has no $TMUX. If you are \
             in a niles start or worker session, your agent session was moved out of its tmux pane (for \
             example into a background session): resume it in its pane. Otherwise run bare \
             `niles` to open a project session."
            );
        }

        let output = output(&["display-message", "-p", "#S"])
            .context("failed to query current tmux session")?;
        if !output.status.success() {
            bail!(
                "tmux display-message failed: {}",
                normalize_stderr(&output.stderr)
            );
        }
        SessionName::new(String::from_utf8_lossy(&output.stdout).trim().to_owned())
            .context("failed to determine the current tmux session name")
    }

    fn project_session(&self, session: &SessionName) -> Result<Option<String>> {
        session::project_session(session)
    }

    fn lead_running(&self, session: &SessionName) -> Result<bool> {
        session::lead_running(session)
    }

    fn lead_matches(
        &self,
        target: &WindowTarget,
        meta: &crate::session::SessionMeta,
    ) -> Result<bool> {
        session::lead_matches(target, meta)
    }

    fn open_session(
        &self,
        session: &SessionName,
        path: &Utf8Path,
        start: LeadStart,
        theme: &Theme,
    ) -> Result<()> {
        if let Err(error) = session::open_session(session, path, start) {
            // Another starter can win between lookup and exclusive session creation.
            if self.project_session(session)?.as_deref() != Some(path.as_str())
                || !self.lead_running(session)?
            {
                return Err(error);
            }
            eprintln!("concurrent project start: {error:#}");
        }
        session::configure_status(session, theme)
    }

    fn kill_session(&self, session: &SessionName) -> Result<()> {
        session::kill_session(session)
    }
    fn windows(&self, session: &SessionName) -> Result<Option<Vec<Window>>> {
        session::windows(session)
    }

    fn launch_worker(
        &self,
        target: &WindowTarget,
        cwd: &Utf8Path,
        command: &str,
        project: &Utf8Path,
        id: &str,
        start: WorkerStart,
    ) -> Result<()> {
        let command = format!("{BACKEND_ENV} {command}");
        if start == WorkerStart::Resume {
            return run(&[
                "respawn-window",
                "-k",
                "-t",
                &target.target_arg(),
                "-c",
                cwd.as_str(),
                &command,
            ]);
        }
        let session = target.session();
        let window_name = target.window();
        if window_presence_in(session, window_name)? != WindowPresence::Absent {
            bail!("tmux window {session}:{window_name} already exists");
        }
        run(&[
            "new-window",
            "-d",
            "-t",
            TmuxTarget::session(session).as_str(),
            "-n",
            window_name,
            "-c",
            cwd.as_str(),
            &command,
        ])?;
        for (option, value) in [
            ("@niles-project", project.as_str()),
            ("@niles-worker-id", id),
            ("remain-on-exit", "on"),
        ] {
            if let Err(error) = set_window_option(target, option, value) {
                kill_window(target)
                    .with_context(|| format!("failed to tag {target}: {error:#}"))
                    .with_context(|| UnconfirmedLaunch(target.clone()))?;
                return Err(error);
            }
        }
        Ok(())
    }
    fn pane_alive(&self, target: &Target) -> Result<Option<bool>> {
        let target = TmuxTarget::resolve(target);
        let output = output(&[
            "display-message",
            "-p",
            "-t",
            target.as_str(),
            "#{pane_dead}",
        ])?;
        let error = normalize_stderr(&output.stderr);
        let dead = String::from_utf8_lossy(&output.stdout);
        Ok(if output.status.success() {
            // tmux 3.8 exits 0 with an empty format for a missing pane instead of "can't find pane".
            Some(!dead.trim().is_empty() && !target::is_dead_pane(&dead))
        } else if error.contains("can't find pane") || target::is_missing_session_error(&error) {
            Some(false)
        } else {
            None
        })
    }

    fn close_worker_window(&self, target: &WindowTarget) -> Result<Option<String>> {
        // Legacy tmux close archives even a lost window, reporting any kill error.
        Ok(kill_window(target).err().map(|err| err.to_string()))
    }

    fn target_state(
        &self,
        recorded: &WindowTarget,
        project: &Utf8Path,
        id: &str,
    ) -> Result<TargetState> {
        Ok(target::target_state(recorded, project, id))
    }
    fn pane_process_root(
        &self,
        target: &Target,
        _worker_launcher: Option<&Utf8Path>,
    ) -> Result<u32> {
        pane_pid(&TmuxTarget::resolve(target))
    }
    fn capture_pane(&self, target: &Target, lines: usize) -> Result<String> {
        capture_pane(&TmuxTarget::resolve(target), lines)
    }
    fn capture_visible_pane(&self, target: &Target) -> Result<String> {
        capture_visible_pane(&TmuxTarget::resolve(target))
    }
    fn composer(&self, target: &Target) -> Result<(String, CursorPosition)> {
        let pane = TmuxTarget::resolve(target);
        Ok((capture_visible_rows(&pane)?, cursor_position(&pane)?))
    }
    fn send_line(&self, target: &Target, text: &str) -> Result<()> {
        let pane = TmuxTarget::resolve(target);
        let identity = query(&["display", "-pt", pane.as_str(), "#{socket_path}:#{pane_id}"])?;
        send::send_line(&pane, identity.trim(), text)
    }

    fn home(
        &self,
        cwd: &Utf8Path,
        initial: Option<&WindowTarget>,
        theme: &Theme,
        refresh: Duration,
        bindings: bool,
    ) -> Result<()> {
        let home = home::open_home(cwd)?;
        home::configure_home(&home, theme, refresh)?;
        if bindings {
            home::install_home_bindings()?;
        }
        if let Some(target) = initial {
            home::show_in_view(&TmuxTarget::pane(&home::explorer_pane())?, target)?;
        }
        session::switch_or_attach(&TmuxTarget::session(&home))
    }

    fn show_in_view(&self, explorer: &Target, target: &WindowTarget) -> Result<()> {
        home::show_in_view(&TmuxTarget::resolve(explorer), target)
    }
    fn close_view(&self, explorer: &Target) -> Result<()> {
        home::close_view(&TmuxTarget::resolve(explorer))
    }
    fn focus_explorer(&self) -> Result<()> {
        home::focus_explorer()
    }
    fn open_panel(&self, name: &str, flags: &[&str]) -> Result<WindowTarget> {
        open_panel(name, flags)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_capture_trims_tmux_padding_and_restores_single_newline() {
        assert_eq!(format_capture("line 1\nline 2\n\n\n"), "line 1\nline 2\n");
        assert_eq!(format_capture("\n\n"), "");
    }

    #[test]
    fn capture_start_uses_full_history_for_zero_lines() {
        assert_eq!(capture_start(0), "-");
        assert_eq!(capture_start(2000), "-2000");
    }
}
