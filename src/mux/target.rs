use super::{Backend, WorkerPane, backend};
use anyhow::{Context, Result, bail};
use camino::Utf8PathBuf;
use serde::{Serialize, Serializer};
use std::{fmt, result};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct SessionName(String);

impl SessionName {
    pub(crate) fn new(value: impl Into<String>) -> Result<Self> {
        let value = value.into();
        if value.is_empty() {
            bail!("session name cannot be empty");
        }
        Ok(Self(value))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SessionName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WindowTarget {
    session: SessionName,
    window: String,
}

impl Serialize for WindowTarget {
    fn serialize<S>(&self, serializer: S) -> result::Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.render())
    }
}

impl WindowTarget {
    pub(crate) fn new(session: SessionName, window: impl Into<String>) -> Result<Self> {
        let window = window.into();
        if window.is_empty() {
            bail!("window name cannot be empty");
        }
        Ok(Self { session, window })
    }

    pub(crate) fn parse(value: &str) -> Result<Self> {
        Self::parse_on(backend(), value)
    }

    pub(crate) fn parse_on(server: &dyn Backend, value: &str) -> Result<Self> {
        let value = on_server(server, value)?;
        let Some((session, window)) = value.rsplit_once(':') else {
            bail!("window target `{value}` must be session:window");
        };
        Self::new(SessionName::new(session.to_owned())?, window.to_owned())
            .with_context(|| format!("invalid window target `{value}`"))
    }

    pub(crate) fn session(&self) -> &SessionName {
        &self.session
    }

    pub(crate) fn window(&self) -> &str {
        &self.window
    }

    /// Metadata uses the backend namespace and never includes command-line target syntax.
    pub(crate) fn render(&self) -> String {
        format!(
            "{}{}:{}",
            backend().namespace(),
            self.session(),
            self.window()
        )
    }
}

impl fmt::Display for WindowTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.render())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub(crate) enum TargetState {
    Live {
        #[serde(skip)]
        pane: WorkerPane,
    },
    LaunchPending {
        #[serde(skip)]
        ticket: Utf8PathBuf,
    },
    /// The recorded window is still there, but its agent has exited. The pane is kept so its
    /// output stays readable, so this is a window to clean up — not one that is already gone.
    PaneExited {
        #[serde(skip)]
        pane: WorkerPane,
        #[serde(skip)]
        actual: WindowTarget,
    },
    WindowDead,
    OrphanRecovered {
        #[serde(skip)]
        pane: WorkerPane,
        #[serde(rename = "target")]
        actual: WindowTarget,
    },
    OrphanGone,
    Unknown {
        error: String,
    },
}

impl TargetState {
    pub(crate) fn pane(&self) -> Option<&WorkerPane> {
        match self {
            Self::Live { pane }
            | Self::OrphanRecovered { pane, .. }
            | Self::PaneExited { pane, .. } => Some(pane),
            Self::WindowDead
            | Self::LaunchPending { .. }
            | Self::OrphanGone
            | Self::Unknown { .. } => None,
        }
    }

    pub(crate) fn location<'a>(&'a self, recorded: &'a WindowTarget) -> &'a WindowTarget {
        match self {
            Self::OrphanRecovered { actual, .. } | Self::PaneExited { actual, .. } => actual,
            Self::Live { .. }
            | Self::WindowDead
            | Self::LaunchPending { .. }
            | Self::OrphanGone
            | Self::Unknown { .. } => recorded,
        }
    }

    pub(crate) fn liveness(&self) -> Option<bool> {
        match self {
            Self::Live { .. } | Self::OrphanRecovered { .. } => Some(true),
            Self::PaneExited { .. } | Self::WindowDead | Self::OrphanGone => Some(false),
            Self::LaunchPending { .. } | Self::Unknown { .. } => None,
        }
    }

    /// Only a confirmed absence counts; a window recovered under a new name is still live.
    pub(crate) fn is_gone(&self) -> bool {
        self.liveness() == Some(false)
    }
}

impl fmt::Display for TargetState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Live { .. } => f.write_str("live"),
            Self::LaunchPending { .. } => f.write_str("launch-pending"),
            Self::PaneExited { .. } => f.write_str("agent-exited"),
            Self::WindowDead => f.write_str("window-dead"),
            Self::OrphanRecovered { actual, .. } => write!(f, "orphan-recovered:{actual}"),
            Self::OrphanGone => f.write_str("orphan-gone"),
            Self::Unknown { error } => write!(f, "unknown:{error}"),
        }
    }
}

pub(crate) fn local_name(value: &str) -> Result<&str> {
    on_server(backend(), value)
}

fn on_server<'a>(server: &dyn Backend, value: &'a str) -> Result<&'a str> {
    let local = value.strip_prefix(server.namespace());
    local
        .filter(|name| !name.contains("://"))
        .with_context(|| format!("target {value} belongs to a different multiplexer or socket"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Target {
    Window(WindowTarget),
    Pane(String),
}

impl Target {
    pub(crate) fn window(target: &WindowTarget) -> Self {
        Self::Window(target.clone())
    }
    pub(crate) fn pane(id: &str) -> Result<Self> {
        Self::pane_on(backend(), id)
    }

    pub(crate) fn pane_on(server: &dyn Backend, id: &str) -> Result<Self> {
        let id = on_server(server, id.trim())?;
        anyhow::ensure!(!id.is_empty(), "pane id cannot be empty");
        if server.recorded_socket_id().is_some() {
            anyhow::ensure!(
                id.strip_prefix('%')
                    .is_some_and(|number| !number.is_empty()
                        && number.bytes().all(|byte| byte.is_ascii_digit())),
                "invalid tmux pane ID"
            );
        }
        Ok(Self::Pane(id.to_owned()))
    }
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Window(target) => target.fmt(f),
            Self::Pane(id) => f.write_str(id),
        }
    }
}
