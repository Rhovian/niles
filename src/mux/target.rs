use super::backend;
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
        let value = local_name(value)?;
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
        recorded(self.session(), self.window())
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
    Live,
    LaunchPending {
        #[serde(skip)]
        ticket: Utf8PathBuf,
    },
    /// The recorded window is still there, but its agent has exited. The pane is kept so its
    /// output stays readable, so this is a window to clean up — not one that is already gone.
    PaneExited,
    WindowDead,
    OrphanRecovered {
        #[serde(rename = "target")]
        actual: WindowTarget,
    },
    OrphanGone,
    Unknown {
        error: String,
    },
}

impl TargetState {
    pub(crate) fn liveness(&self) -> Option<bool> {
        match self {
            Self::Live | Self::OrphanRecovered { .. } => Some(true),
            Self::PaneExited | Self::WindowDead | Self::OrphanGone => Some(false),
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
            Self::Live => f.write_str("live"),
            Self::LaunchPending { .. } => f.write_str("launch-pending"),
            Self::PaneExited => f.write_str("agent-exited"),
            Self::WindowDead => f.write_str("window-dead"),
            Self::OrphanRecovered { actual } => write!(f, "orphan-recovered:{actual}"),
            Self::OrphanGone => f.write_str("orphan-gone"),
            Self::Unknown { error } => write!(f, "unknown:{error}"),
        }
    }
}

pub(crate) fn recorded(session: &SessionName, window: &str) -> String {
    format!("{}{session}:{window}", backend().namespace())
}

pub(crate) fn local_name(value: &str) -> Result<&str> {
    let local = value.strip_prefix(backend().namespace());
    local
        .filter(|name| !name.starts_with("herdr://"))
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
        let id = local_name(id.trim())?;
        anyhow::ensure!(!id.is_empty(), "pane id cannot be empty");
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
