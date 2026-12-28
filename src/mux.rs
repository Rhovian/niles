use crate::{config::user, herdr::Herdr, theme::Theme, tmux::Tmux};
use anyhow::{Context, Result, bail, ensure};
use camino::Utf8Path;
use ratatui::style::Style;
use serde::{Deserialize, Serialize};
use std::{env, error, fmt, iter, sync::OnceLock, time::Duration};
use uuid::Uuid;

mod connections;
pub(crate) mod send;
mod target;
pub(crate) use connections::{connections, owner, tmux_connections};
pub(crate) use target::{SessionName, Target, TargetState, WindowTarget, local_name};

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Name {
    Tmux,
    Herdr,
}

pub(crate) const DEFAULT_BACKEND: &str = "tmux";

struct Selection {
    herdr: Option<Herdr>,
    tmux: Tmux,
    source: &'static str,
}

static SELECTED: OnceLock<Selection> = OnceLock::new();
static BUILTIN: Selection = Selection {
    herdr: None,
    tmux: Tmux::AMBIENT,
    source: "builtin",
};

pub(crate) fn select() -> Result<()> {
    let (name, source) = match env::var("NILES_BACKEND") {
        Ok(name) => (
            match name.as_str() {
                DEFAULT_BACKEND => Name::Tmux,
                "herdr" => Name::Herdr,
                _ => bail!("invalid NILES_BACKEND {name:?}, expected tmux or herdr"),
            },
            "NILES_BACKEND",
        ),
        Err(env::VarError::NotPresent) => match user::load_backend()? {
            Some(name) => (name, "config.yaml"),
            None => (Name::Tmux, BUILTIN.source),
        },
        Err(err) => return Err(err).context("invalid NILES_BACKEND"),
    };
    let herdr = match name {
        Name::Tmux => None,
        Name::Herdr => Some(Herdr::new(env::var_os("HERDR_SOCKET_PATH").as_deref())?),
    };
    ensure!(
        SELECTED
            .set(Selection {
                herdr,
                tmux: Tmux::ambient()?,
                source
            })
            .is_ok(),
        "backend already selected"
    );
    Ok(())
}

fn selected() -> &'static Selection {
    match SELECTED.get() {
        Some(selection) => selection,
        None => &BUILTIN,
    }
}

pub(crate) fn backend() -> &'static dyn Backend {
    match &selected().herdr {
        Some(server) => server,
        None => &selected().tmux,
    }
}

pub(crate) fn source() -> &'static str {
    selected().source
}

/// Pin backend and socket for children even if the config file changes.
pub(crate) fn environment() -> impl Iterator<Item = (&'static str, &'static str)> {
    let server = backend();
    iter::once(("NILES_BACKEND", server.binary())).chain(server.socket_environment())
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum OwnershipError {
    StaleWorker,
    WorkerUnavailable,
    Ambiguous,
    Unavailable,
}

impl fmt::Display for OwnershipError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::WorkerUnavailable => {
                "Worker unavailable. Inspect worker errors locally before stopping the project"
            }
            Self::StaleWorker => "Worker selection is stale",
            Self::Ambiguous => "Session ownership is ambiguous",
            Self::Unavailable => "Session ownership is unavailable",
        })
    }
}

impl error::Error for OwnershipError {}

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

pub(crate) type WorkerLookup<'a> =
    dyn Fn(&WindowTarget, WorkerOwner<'_>) -> Result<TargetState> + 'a;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkerPane {
    pub id: String,
    pub window_id: String,
    pub activity_root: Option<u32>,
}

impl WorkerPane {
    pub fn target(&self) -> Target {
        Target::Pane(self.id.clone())
    }
}

pub(crate) struct Window {
    pub id: String,
    pub index: u32,
    pub name: String,
}

#[derive(Clone, Copy)]
pub(crate) struct WorkerOwner<'a> {
    pub project: &'a Utf8Path,
    pub id: &'a str,
    pub generation: Uuid,
    pub launcher: &'a Utf8Path,
}

pub(crate) const LEAD_LAUNCH_ENV: &str = "NILES_LEAD_LAUNCH";

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PaneLaunch {
    /// This backend never reuses a pane ID for another launch.
    Stable,
    Marked(String),
    Legacy {
        session_created: i64,
    },
}

#[derive(PartialEq, Eq)]
pub(crate) struct LeadPane {
    pub id: String,
    pub launch: PaneLaunch,
    pub instance: String,
}

pub(crate) fn has_recorded_connection(target: &str, socket: Option<&str>) -> bool {
    socket.is_some() || target.starts_with("herdr://")
}

pub(crate) fn socket_matches(server: &dyn Backend, socket: Option<&str>) -> bool {
    socket.is_none_or(|id| server.recorded_socket_id() == Some(id))
}

pub(crate) type ServerKey<'a> = (&'static str, &'a str, Option<&'a str>);

pub(crate) fn server_key(server: &dyn Backend) -> ServerKey<'_> {
    (
        server.binary(),
        server.namespace(),
        server.recorded_socket_id(),
    )
}

pub(crate) fn same_server(left: &dyn Backend, right: &dyn Backend) -> bool {
    server_key(left) == server_key(right)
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

/// A missing target is enough to stop polling, but cannot prove an exit.
pub(crate) enum PaneState {
    Live,
    Exited,
    Missing,
    Unknown,
}

pub(crate) trait Backend: Sync {
    fn help(&self, first_run: bool) -> &'static str;
    fn status_field(&self, label: &str, style: Style, highlight: Highlight<'_>) -> String;
    fn binary(&self) -> &'static str;
    fn namespace(&self) -> &str;
    fn recorded_socket_id(&self) -> Option<&str> {
        None
    }
    fn socket_environment(&self) -> Option<(&'static str, &str)> {
        None
    }
    fn current_pane(&self) -> Result<Option<String>>;
    fn current_session(&self) -> Result<SessionName>;
    fn project_session(&self, session: &SessionName) -> Result<Option<String>>;
    fn lead_running(&self, session: &SessionName) -> Result<bool>;
    fn lead_pane(&self, target: &WindowTarget) -> Result<Option<LeadPane>>;
    fn open_session(
        &self,
        session: &SessionName,
        path: &Utf8Path,
        start: LeadStart,
        theme: &Theme,
    ) -> Result<()>;
    fn kill_session(
        &self,
        session: &SessionName,
        project: &Utf8Path,
        lead: Option<&LeadPane>,
    ) -> Result<()>;
    fn windows(&self, session: &SessionName) -> Result<Option<Vec<Window>>>;
    fn can_relaunch(&self, state: &TargetState) -> bool {
        matches!(state, TargetState::PaneExited { .. })
    }
    fn launch_worker(
        &self,
        target: &WindowTarget,
        cwd: &Utf8Path,
        command: &str,
        owner: WorkerOwner<'_>,
        start: WorkerStart,
    ) -> Result<()>;
    fn close_worker_pane(&self, pane: &WorkerPane) -> Result<Option<String>>;
    /// Share one inventory within a display refresh. Actions always take a fresh snapshot.
    fn worker_lookup(&self) -> Box<WorkerLookup<'_>>;
    fn target_state(&self, target: &WindowTarget, owner: WorkerOwner<'_>) -> Result<TargetState> {
        self.worker_lookup()(target, owner)
    }
    fn pane_state(&self, target: &Target) -> Result<PaneState>;
    fn pane_process_root(&self, target: &Target) -> Result<u32>;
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
    fn show_in_view(&self, explorer: &Target, target: &Target) -> Result<()>;
    fn focus_existing(&self, pane: &Target) -> Result<String>;
    fn close_view(&self, explorer: &Target) -> Result<()>;
    fn focus_explorer(&self) -> Result<()>;
    fn open_panel(&self, name: &str, flags: &[&str]) -> Result<WindowTarget>;
}
