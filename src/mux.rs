use crate::{herdr::Herdr, theme::Theme, tmux::Tmux, util};
use anyhow::{Context, Result, bail, ensure};
use camino::Utf8Path;
use ratatui::style::Style;
use std::{env, fmt, sync::OnceLock, time::Duration};

pub(crate) mod send;
mod target;
pub(crate) use target::{SessionName, Target, TargetState, WindowTarget, local_name, recorded};

static HERDR: OnceLock<Herdr> = OnceLock::new();

/// A watcher, explorer or service must keep using the same socket even if PATH changes.
pub(crate) fn select(prefer_installed: bool) -> Result<()> {
    let explicit = match env::var("NILES_BACKEND") {
        Ok(name) if name == "tmux" => return Ok(()),
        Ok(name) if name == "herdr" => true,
        Ok(name) => bail!("invalid NILES_BACKEND {name:?}, expected tmux or herdr"),
        Err(env::VarError::NotPresent) => false,
        Err(err) => return Err(err).context("invalid NILES_BACKEND"),
    };
    if !explicit && env::var_os("TMUX").is_some() {
        return Ok(());
    }
    let socket = env::var_os("HERDR_SOCKET_PATH");
    if !explicit && socket.is_none() && util::find_on_path("herdr").is_none() {
        return Ok(());
    }
    let server = Herdr::new(socket.as_deref())?;
    if explicit || socket.is_some() || prefer_installed || server.socket.try_exists()? {
        ensure!(HERDR.set(server).is_ok(), "backend already selected");
    }
    Ok(())
}

pub(crate) fn backend() -> &'static dyn Backend {
    match HERDR.get() {
        Some(server) => server,
        None => &Tmux,
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum LeadStart {
    Attended,
    Unattended,
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum WorkerStart {
    Spawn,
    Resume,
}

#[derive(Debug)]
pub(crate) struct UnconfirmedLaunch(pub WindowTarget);

impl fmt::Display for UnconfirmedLaunch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "launch of {} could not be confirmed", self.0)
    }
}

pub(crate) struct Window {
    pub index: u32,
    pub name: String,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct CursorPosition {
    pub x: usize,
    pub y: usize,
    pub visible: bool,
}

pub(crate) enum Highlight<'a> {
    Always,
    Project(&'a str),
    Window(u32),
}

pub(crate) fn format_capture(text: &str) -> String {
    let trimmed = text.trim_end();
    if trimmed.is_empty() {
        String::new()
    } else {
        format!("{trimmed}\n")
    }
}

pub(crate) trait Backend {
    fn help(&self, first_run: bool) -> &'static str;
    fn status_field(&self, label: &str, style: Style, highlight: Highlight<'_>) -> String;
    fn binary(&self) -> &'static str;
    fn namespace(&self) -> &str;
    fn current_pane(&self) -> Result<Option<String>>;
    fn current_session(&self) -> Result<SessionName>;
    fn project_session(&self, session: &SessionName) -> Result<Option<String>>;
    fn lead_running(&self, session: &SessionName) -> Result<bool>;
    fn open_session(
        &self,
        session: &SessionName,
        path: &Utf8Path,
        start: LeadStart,
        theme: &Theme,
    ) -> Result<()>;
    fn kill_session(&self, session: &SessionName) -> Result<()>;
    fn windows(&self, session: &SessionName) -> Result<Option<Vec<Window>>>;
    fn can_relaunch(&self, state: &TargetState) -> bool {
        matches!(state, TargetState::PaneExited)
    }
    fn launch_worker(
        &self,
        target: &WindowTarget,
        cwd: &Utf8Path,
        command: &str,
        project: &Utf8Path,
        id: &str,
        start: WorkerStart,
    ) -> Result<()>;
    fn close_worker_window(&self, target: &WindowTarget) -> Result<Option<String>>;
    fn target_state(
        &self,
        target: &WindowTarget,
        project: &Utf8Path,
        id: &str,
    ) -> Result<TargetState>;
    fn pane_alive(&self, target: &Target) -> Result<Option<bool>>;
    fn pane_pid(&self, target: &Target) -> Result<u32>;
    fn capture_pane(&self, target: &Target, lines: usize) -> Result<String>;
    fn capture_visible_pane(&self, target: &Target) -> Result<String>;
    fn composer(&self, target: &Target) -> Result<(String, CursorPosition)>;
    fn send_line(&self, target: &Target, text: &str) -> Result<()>;

    fn home(
        &self,
        cwd: &Utf8Path,
        initial: Option<&WindowTarget>,
        theme: &Theme,
        refresh: Duration,
        bindings: bool,
    ) -> Result<()>;
    fn show_in_view(&self, explorer: &Target, target: &WindowTarget) -> Result<()>;
    fn close_view(&self, explorer: &Target) -> Result<()>;
    fn focus_explorer(&self) -> Result<()>;
    fn open_panel(&self, name: &str, flags: &[&str]) -> Result<WindowTarget>;
}
