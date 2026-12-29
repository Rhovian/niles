//! Background diagnostics cross this boundary as typed categories, without display text.
use crate::{mux::OwnershipError, telemetry::transcript::TranscriptIssue, util};
use camino::Utf8Path;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    env, io,
    sync::{
        OnceLock,
        mpsc::{self, SyncSender},
    },
    thread,
    time::Duration,
};

mod sink;

#[derive(Clone, Copy, Eq, Hash, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Operation {
    ExplorerRefresh,
    ProjectStatus,
    LeadHistory,
    StatusLead,
    StatusProjects,
    PanelTelemetry,
    WorkerActivity,
    WorkerCost,
    Transcript,
    AcpUsage,
    AcpUsageRecord,
    ProjectStartRace,
    GatewayMetadata,
    AcpSocketCleanup,
    AcpSocketReply,
    #[cfg(feature = "remote")]
    RemoteProject,
    #[cfg(feature = "remote")]
    RemoteWorker,
    #[cfg(feature = "remote")]
    RemoteTelemetry,
    #[cfg(feature = "remote")]
    WorkerChatTarget,
    #[cfg(feature = "remote")]
    RemoteRequest,
    #[cfg(feature = "remote")]
    RemoteStream,
    #[cfg(feature = "remote")]
    McpTool,
    #[cfg(feature = "remote")]
    PushTranscript,
    #[cfg(feature = "remote")]
    PushPermissions,
    #[cfg(feature = "remote")]
    PushDelivery,
    #[cfg(feature = "remote")]
    OidcKeys,
}

impl Operation {
    fn component(self) -> &'static str {
        match self {
            Self::ExplorerRefresh | Self::ProjectStatus => "explorer",
            Self::LeadHistory => "session",
            Self::StatusLead | Self::StatusProjects => "status",
            Self::PanelTelemetry => "panels",
            Self::WorkerActivity | Self::WorkerCost => "workers",
            Self::Transcript | Self::AcpUsage | Self::AcpUsageRecord => "telemetry",
            Self::ProjectStartRace => "multiplexer",
            Self::GatewayMetadata => "gateway",
            Self::AcpSocketCleanup | Self::AcpSocketReply => "acp",
            #[cfg(feature = "remote")]
            Self::RemoteProject
            | Self::RemoteWorker
            | Self::RemoteTelemetry
            | Self::WorkerChatTarget
            | Self::RemoteRequest
            | Self::RemoteStream
            | Self::McpTool
            | Self::PushTranscript
            | Self::PushPermissions
            | Self::PushDelivery
            | Self::OidcKeys => "remote",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Cause {
    AmbiguousTranscript,
    ChangedTranscript,
    AmbiguousOwnership,
    OwnershipUnavailable,
    StaleWorker,
    WorkerUnavailable,
    Io,
    PermissionDenied,
    NotFound,
    Timeout,
    InvalidJson,
    IncompleteJson,
    ReadLimit,
    Other,
}

impl Cause {
    pub(crate) fn from_error(error: &anyhow::Error) -> Self {
        if let Some(issue) = error.downcast_ref::<TranscriptIssue>() {
            return match issue {
                TranscriptIssue::Ambiguous => Self::AmbiguousTranscript,
                TranscriptIssue::Changed => Self::ChangedTranscript,
                TranscriptIssue::Incomplete => Self::IncompleteJson,
            };
        }
        if let Some(ownership) = error.downcast_ref::<OwnershipError>() {
            return match ownership {
                OwnershipError::Ambiguous => Self::AmbiguousOwnership,
                OwnershipError::StaleWorker => Self::StaleWorker,
                OwnershipError::Unavailable => Self::OwnershipUnavailable,
                OwnershipError::WorkerUnavailable => Self::WorkerUnavailable,
            };
        }
        match error.downcast_ref::<io::Error>().map(io::Error::kind) {
            Some(io::ErrorKind::PermissionDenied) => Self::PermissionDenied,
            Some(io::ErrorKind::NotFound) => Self::NotFound,
            Some(io::ErrorKind::TimedOut) => Self::Timeout,
            Some(_) => Self::Io,
            None => error
                .downcast_ref::<serde_json::Error>()
                .map_or(Self::Other, |json| {
                    if json.is_eof() {
                        Self::IncompleteJson
                    } else {
                        Self::InvalidJson
                    }
                }),
        }
    }

    pub(crate) fn status_label(self) -> &'static str {
        match self {
            Self::AmbiguousTranscript => "ambiguous provider transcript",
            Self::ChangedTranscript => "source transcript changed",
            Self::AmbiguousOwnership => "ambiguous session ownership",
            Self::WorkerUnavailable => "worker unavailable",
            Self::StaleWorker => "stale worker selection",
            Self::OwnershipUnavailable => "session ownership unavailable",
            Self::Io
            | Self::PermissionDenied
            | Self::NotFound
            | Self::Timeout
            | Self::InvalidJson
            | Self::ReadLimit
            | Self::IncompleteJson
            | Self::Other => "status unavailable",
        }
    }
}

#[derive(Clone, Default, Eq, Hash, PartialEq, Deserialize, Serialize)]
pub(crate) struct Context {
    #[serde(skip_serializing_if = "Option::is_none")]
    project: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session: Option<String>,
}

impl Context {
    pub(crate) fn project(path: &Utf8Path) -> Self {
        Self {
            project: Some(fingerprint(path.as_str())),
            session: None,
        }
    }

    pub(crate) fn session(path: &Utf8Path, id: &str) -> Self {
        Self::project(path).with_session(id)
    }

    pub(crate) fn session_only(id: &str) -> Self {
        Self::default().with_session(id)
    }

    fn with_session(mut self, id: &str) -> Self {
        self.session = Some(fingerprint(id));
        self
    }
}

fn fingerprint(input: &str) -> String {
    hex::encode(Sha256::digest(input.as_bytes()))
}

#[derive(Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Level {
    Warn,
    Info,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Event {
    Failed,
    Recovered,
    Advisory,
}

#[derive(Deserialize, Serialize)]
struct Record {
    timestamp: DateTime<Utc>,
    level: Level,
    #[serde(skip_deserializing)]
    component: &'static str,
    operation: Operation,
    #[serde(flatten)]
    context: Context,
    event: Event,
    cause: Cause,
}

enum Observation {
    Poll(Option<Cause>),
    Warning(Cause),
    Advisory(Cause),
}

enum Message {
    Observe(Operation, Context, Observation),
    Flush(mpsc::Sender<()>),
}

static LEVEL: OnceLock<Option<Level>> = OnceLock::new();
static LOGGER: OnceLock<Option<SyncSender<Message>>> = OnceLock::new();

pub(crate) fn configure() -> anyhow::Result<()> {
    let level = match env::var("NILES_LOG").as_deref() {
        Ok("off") => None,
        Ok("warn") => Some(Level::Warn),
        Ok("info") | Err(env::VarError::NotPresent) => Some(Level::Info),
        Ok(_) | Err(env::VarError::NotUnicode(_)) => {
            anyhow::bail!("NILES_LOG must be info, warn, or off")
        }
    };
    anyhow::ensure!(LEVEL.set(level).is_ok(), "diagnostics already configured");
    Ok(())
}

fn logger() -> Option<&'static SyncSender<Message>> {
    LOGGER
        .get_or_init(|| {
            let level = LEVEL.get().copied().flatten()?;
            let Ok(home) = util::home_dir() else {
                return None;
            };
            let mut sink = sink::Sink::new(home, level);
            // Rust 1.89 sync_channel + try_send bound the queue without waiting on disk.
            // https://doc.rust-lang.org/1.89.0/std/sync/mpsc/struct.SyncSender.html#method.try_send
            let (queue, input) = mpsc::sync_channel(128);
            let Ok(_writer) = thread::Builder::new()
                .name("niles-diagnostics".to_owned())
                .spawn(move || {
                    while let Ok(message) = input.recv() {
                        match message {
                            Message::Observe(operation, context, observation) => {
                                drop(sink.observe(operation, context, observation));
                            }
                            Message::Flush(done) => drop(done.send(())),
                        }
                    }
                })
            else {
                return None;
            };
            Some(queue)
        })
        .as_ref()
}

pub(crate) fn flush() {
    if let Some(Some(logger)) = LOGGER.get() {
        let (done, flushed) = mpsc::channel();
        if logger.try_send(Message::Flush(done)).is_ok() {
            let _flushed = flushed.recv_timeout(Duration::from_millis(200));
        }
    }
}

pub(crate) fn observe(operation: Operation, context: Context, cause: Option<Cause>) {
    submit(operation, context, Observation::Poll(cause));
}

pub(crate) fn observe_result<T>(
    operation: Operation,
    context: Context,
    result: &anyhow::Result<T>,
) {
    observe(
        operation,
        context,
        result.as_ref().err().map(Cause::from_error),
    );
}

#[expect(
    clippy::disallowed_methods,
    reason = "the diagnostic records failure before discarding the optional value"
)]
pub(crate) fn observe_optional<T>(
    operation: Operation,
    context: Context,
    result: anyhow::Result<Option<T>>,
) -> Option<T> {
    observe_result(operation, context, &result);
    result.ok().flatten()
}

pub(crate) fn warn(operation: Operation, context: Context, cause: Cause) {
    submit(operation, context, Observation::Warning(cause));
}

pub(crate) fn advisory(operation: Operation, context: Context, cause: Cause) {
    submit(operation, context, Observation::Advisory(cause));
}

fn submit(operation: Operation, context: Context, observation: Observation) {
    if let Some(queue) = logger() {
        drop(queue.try_send(Message::Observe(operation, context, observation)));
    }
}
