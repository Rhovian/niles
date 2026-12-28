use crate::agent_window::shell_quote;
use crate::diagnostics::{self, Cause, Context as DiagnosticContext, Operation};
use anyhow::{Context, Result, bail};
use camino::Utf8Path;
use std::{cell::LazyCell, env, fmt, io};

mod connection;
mod home;
mod panels;
mod session;
mod target;
use crate::mux::{
    Backend, CursorPosition, Highlight, LeadPane, LeadStart, PaneState, SessionName, Target,
    TargetState, UnconfirmedLaunch, Window, WindowTarget, WorkerLookup, WorkerOwner, WorkerPane,
    WorkerStart, format_capture,
    send::{self, Pane},
};
use crate::theme::{StyleRender, Theme};
use panels::open_panel;
use ratatui::style::Style;
use std::time::Duration;
use target::{TmuxTarget, WindowPresence};

pub(crate) struct Tmux {
    socket: Option<camino::Utf8PathBuf>,
    socket_id: String,
}

pub(crate) const TESTED_VERSION: &str = "3.8a";
const WORKER_LAUNCH_ENV: &str = "NILES_WORKER_LAUNCH";
const BACKEND_ENV: &str = "NILES_BACKEND=tmux";

fn capture_start(lines: usize) -> String {
    if lines == 0 {
        "-".to_owned()
    } else {
        format!("-{lines}")
    }
}

fn normalize_stderr(stderr: &[u8]) -> String {
    String::from_utf8_lossy(stderr)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

struct Terminal<'a>(&'a Tmux, TmuxTarget);

impl fmt::Display for Terminal<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.1.fmt(formatter)
    }
}

impl Pane for Terminal<'_> {
    fn leave_copy_mode(&self) -> Result<()> {
        self.0.run(&["copy-mode", "-q", "-t", self.1.as_str()])
    }

    fn capture_watched_lines(&self) -> Result<String> {
        self.0.capture_pane(&self.1, send::SEND_WATCH_LINES)
    }

    fn paste_literal(&self, line: &str) -> Result<()> {
        self.0
            .run(&["send-keys", "-t", self.1.as_str(), "-l", line])
    }

    fn send_submit_key(&self) -> Result<()> {
        self.0.run(&["send-keys", "-t", self.1.as_str(), "C-m"])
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

    fn socket_environment(&self) -> Option<(&'static str, &str)> {
        self.socket
            .as_deref()
            .map(|path| ("NILES_TMUX_SOCKET", path.as_str()))
    }

    fn recorded_socket_id(&self) -> Option<&str> {
        Some(&self.socket_id)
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

        let output = self
            .output(&["display-message", "-p", "#S"])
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
        match session::project_session(self, session) {
            Err(error)
                if error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|error| error.kind() == io::ErrorKind::NotFound) =>
            {
                Ok(None)
            }
            result => result,
        }
    }

    fn lead_running(&self, session: &SessionName) -> Result<bool> {
        session::lead_running(self, session)
    }

    fn lead_pane(&self, target: &WindowTarget) -> Result<Option<LeadPane>> {
        session::lead_pane(self, target)
    }

    fn open_session(
        &self,
        session: &SessionName,
        path: &Utf8Path,
        start: LeadStart,
        theme: &Theme,
    ) -> Result<()> {
        if let Err(error) = session::open_session(self, session, path, start) {
            // Another starter can win between lookup and exclusive session creation.
            if self.project_session(session)?.as_deref() != Some(path.as_str())
                || !self.lead_running(session)?
            {
                return Err(error);
            }
            diagnostics::advisory(
                Operation::ProjectStartRace,
                DiagnosticContext::project(path),
                Cause::from_error(&error),
            );
        }
        session::configure_status(self, session, theme)
    }

    fn kill_session(
        &self,
        session: &SessionName,
        project: &Utf8Path,
        lead: Option<&LeadPane>,
    ) -> Result<()> {
        session::kill_session(self, session, project, lead)
    }
    fn windows(&self, session: &SessionName) -> Result<Option<Vec<Window>>> {
        session::windows(self, session)
    }

    fn launch_worker(
        &self,
        target: &WindowTarget,
        cwd: &Utf8Path,
        command: &str,
        owner: WorkerOwner<'_>,
        start: WorkerStart,
    ) -> Result<()> {
        let marker = format!("{WORKER_LAUNCH_ENV}={}", owner.generation);
        let launch = [
            "-c",
            cwd.as_str(),
            "env",
            &marker,
            BACKEND_ENV,
            "sh",
            "-c",
            command,
        ];
        if start == WorkerStart::Resume {
            let TargetState::PaneExited { pane, .. } = self.target_state(target, owner)? else {
                bail!("worker pane is no longer available for resume")
            };
            let mut args = vec!["respawn-pane", "-t", &pane.id];
            args.extend(launch);
            return self.run(&args);
        }
        let session = target.session();
        let window_name = target.window();
        if self.window_presence_in(session, window_name)? != WindowPresence::Absent {
            bail!("tmux window {session}:{window_name} already exists");
        }
        let session = TmuxTarget::session(session);
        let mut args = vec![
            "new-window",
            "-d",
            "-t",
            session.as_str(),
            "-n",
            window_name,
            "-P",
            "-F",
            "#{pane_id}",
        ];
        args.extend(launch);
        let created = self.query(&args)?;
        let pane =
            Target::pane_on(self, &created).with_context(|| UnconfirmedLaunch(target.clone()))?;
        let arg = TmuxTarget::resolve(&pane);
        for (option, value) in [
            ("@niles-project", owner.project.as_str()),
            ("@niles-worker-id", owner.id),
            ("remain-on-exit", "on"),
        ] {
            if let Err(error) = self.run(&["set-option", "-p", "-t", arg.as_str(), option, value]) {
                self.kill_pane(&pane)
                    .with_context(|| format!("failed to tag {target}: {error:#}"))
                    .with_context(|| UnconfirmedLaunch(target.clone()))?;
                return Err(error);
            }
        }
        Ok(())
    }
    fn pane_state(&self, target: &Target) -> Result<PaneState> {
        let target = TmuxTarget::resolve(target);
        let output = self.output(&[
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
            if target::is_dead_pane(&dead) {
                PaneState::Exited
            } else if dead.trim().is_empty() {
                PaneState::Missing
            } else {
                PaneState::Live
            }
        } else if error.contains("can't find pane") || target::is_missing_session_error(&error) {
            PaneState::Missing
        } else {
            PaneState::Unknown
        })
    }

    fn close_worker_pane(&self, pane: &WorkerPane) -> Result<Option<String>> {
        Ok(self
            .kill_pane(&pane.target())
            .err()
            .map(|err| err.to_string()))
    }

    fn worker_lookup(&self) -> Box<WorkerLookup<'_>> {
        let rows = LazyCell::new(|| target::inventory(self));
        Box::new(move |recorded, owner| {
            let rows = rows.as_ref().map_err(|err| anyhow::anyhow!("{err:#}"))?;
            Ok(target::resolve_worker(rows, recorded, owner))
        })
    }

    fn pane_process_root(&self, target: &Target) -> Result<u32> {
        self.pane_pid(&TmuxTarget::resolve(target))
    }
    fn capture_pane(&self, target: &Target, lines: usize) -> Result<String> {
        self.capture_pane(&TmuxTarget::resolve(target), lines)
    }
    fn capture_visible_pane(&self, target: &Target) -> Result<String> {
        self.capture_visible_pane(&TmuxTarget::resolve(target))
    }
    fn composer(&self, target: &Target) -> Result<(String, CursorPosition)> {
        let pane = TmuxTarget::resolve(target);
        Ok((
            self.capture_visible_rows(&pane)?,
            self.cursor_position(&pane)?,
        ))
    }
    fn send_line(&self, target: &Target, text: &str) -> Result<()> {
        let pane = TmuxTarget::resolve(target);
        let identity =
            self.query(&["display", "-pt", pane.as_str(), "#{socket_path}:#{pane_id}"])?;
        send::send_line(&Terminal(self, pane), identity.trim(), text)
    }

    fn home(
        &self,
        cwd: &Utf8Path,
        initial: Option<&WindowTarget>,
        theme: &Theme,
        refresh: Duration,
        bindings: bool,
    ) -> Result<()> {
        let home = home::open_home(self, cwd)?;
        home::configure_home(self, &home, theme, refresh)?;
        if bindings {
            home::install_home_bindings(self)?;
        }
        if let Some(target) = initial {
            home::show_in_view(
                self,
                &TmuxTarget::pane(&home::explorer_pane())?,
                &TmuxTarget::window(target),
            )?;
        }
        session::switch_or_attach(self, &TmuxTarget::session(&home))
    }

    fn show_in_view(&self, explorer: &Target, target: &Target) -> Result<()> {
        home::show_in_view(
            self,
            &TmuxTarget::resolve(explorer),
            &TmuxTarget::resolve(target),
        )
    }
    fn focus_existing(&self, pane: &Target) -> Result<String> {
        let target = TmuxTarget::resolve(pane);
        self.run(&["select-pane", "-t", target.as_str()])?;
        let socket = self.display(target.as_str(), "#{socket_path}")?;
        let session = self.display(target.as_str(), "#{session_id}")?;
        Ok(format!(
            "attach with tmux -S {} attach -t {}",
            shell_quote(socket.trim_end()),
            shell_quote(session.trim_end())
        ))
    }

    fn close_view(&self, explorer: &Target) -> Result<()> {
        home::close_view(self, &TmuxTarget::resolve(explorer))
    }
    fn focus_explorer(&self) -> Result<()> {
        home::focus_explorer(self)
    }
    fn open_panel(&self, name: &str, flags: &[&str]) -> Result<WindowTarget> {
        open_panel(self, name, flags)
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
