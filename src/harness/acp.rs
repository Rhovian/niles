use super::operations::{InputDisposition, PermissionAnswer};
use super::{Adapter, Capabilities, Execution, Mode, Prompt, SessionId, Turn};
use crate::agents::gateway::Route;
use crate::agents::{AgentSpec, SessionConfig};
use crate::session::SessionMeta;
use crate::telemetry::transcript::{Opening, TextBlock, TextRole, TextTurn};
use crate::worker::meta::{self, Generation};
use crate::{mux::OwnershipError, store, util, wake, watch::Checkin};
use agent_client_protocol::v1::schema::{CreateElicitationResponse, PermissionOptionKind};
use anyhow::{Context, Result, ensure};
use camino::{Utf8Path, Utf8PathBuf};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use socket2::{Domain, SockAddr, Socket, Type};
use std::fs;
#[cfg(feature = "remote")]
use std::io::Error;
use std::io::{BufReader, ErrorKind, Write};
use std::net::Shutdown;
use std::os::unix::{
    fs::{DirBuilderExt, MetadataExt},
    net::UnixStream,
};
use std::time::Duration;
use uuid::Uuid;

mod runner;
mod view;
pub(crate) use runner::run;
pub(crate) use view::clean;

// Keep the original launch even when reopening the view to report runner failure.
#[derive(Clone)]
struct SessionDir {
    path: Utf8PathBuf,
    generation: Option<Generation>,
}

impl SessionDir {
    fn open(path: &Utf8Path) -> Result<Self> {
        let generation = if wake::status_log_path(path).try_exists()? {
            let meta = meta::read_meta_if_exists(path)?.context("missing ACP worker metadata")?;
            Some(meta.generation())
        } else {
            None
        };
        Ok(Self {
            path: path.into(),
            generation,
        })
    }

    #[cfg(test)]
    fn fixture(project: &Utf8Path) -> Self {
        use crate::test_support;
        test_support::write_worker_meta(project, "job", "demo:job", chrono::Utc::now(), None);
        let dir = store::workers_dir(project).unwrap().join("job");
        store::atomic_write(wake::status_log_path(&dir), "").unwrap();
        test_support::replace_generation(&dir, "active");
        Self::open(&dir).unwrap()
    }

    fn lock(&self) -> Result<Option<fs::File>> {
        self.generation
            .map(|generation| {
                Checkin::lock_current(&self.path, Some(generation))?
                    .context(OwnershipError::StaleWorker)
            })
            .transpose()
    }
}

#[derive(Serialize, Deserialize)]
struct Binding {
    session: SessionId,
    generation: Option<Uuid>,
}

#[derive(Serialize, Deserialize)]
struct JournalEntry {
    #[serde(flatten)]
    turn: TextTurn,
    #[serde(
        default,
        deserialize_with = "submitted_binding",
        skip_serializing_if = "Option::is_none"
    )]
    binding: Option<Binding>,
}

// serde 1.0.229 treats null as an absent Option and accepts positional
// structs. Require a map and both keys, including generation: null for leads.
fn submitted_binding<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<Binding>, D::Error> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Submitted {
        session: SessionId,
        #[serde(flatten)]
        launch: Launch,
    }
    #[derive(Deserialize)]
    struct Launch {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        generation: Option<Uuid>,
    }
    let bound = Submitted::deserialize(de)?;
    Ok(Some(Binding {
        session: bound.session,
        generation: bound.launch.generation,
    }))
}

fn append(
    dir: &SessionDir,
    role: TextRole,
    content: TextBlock,
    binding: Option<Binding>,
) -> Result<()> {
    let turn = TextTurn {
        role,
        timestamp: Some(chrono::Utc::now()),
        content,
    };
    let _launch = dir.lock()?;
    util::append_line(
        &dir.path.join("transcript.jsonl"),
        &serde_json::to_string(&JournalEntry { turn, binding })?,
    )
}

pub(crate) fn matches_binding(
    dir: &Utf8Path,
    binding: &serde_json::Value,
    opening: &Opening,
) -> Result<bool> {
    Ok(Binding::deserialize(binding)?.matches(&session(dir)?, opening))
}

impl Binding {
    fn matches(&self, session: &SessionId, opening: &Opening) -> bool {
        &self.session == session
            && match opening {
                Opening::Worker(generation, _) => *generation == self.generation,
                Opening::Lead(_) => self.generation.is_none(),
            }
    }
}

pub(crate) fn baseline_opening(
    state: &[u8],
    first: &[u8],
    opening: &Opening,
    legacy_header: Option<&str>,
) -> Result<bool> {
    let state: State = serde_json::from_slice(state)?;
    let Ok(prompt) = serde_json::from_slice::<JournalEntry>(first) else {
        return Ok(false);
    };
    let (Some(session), TextBlock::Text { text }) = (state.session, prompt.turn.content) else {
        return Ok(false);
    };
    Ok(state.assignment_submitted
        && first.ends_with(b"\n")
        && prompt.turn.role == TextRole::User
        && opening.matches(&text)
        && match prompt.binding {
            Some(binding) => binding.matches(&session, opening),
            None => {
                prompt.turn.timestamp.is_some()
                    && legacy_header.is_some_and(|header| match opening {
                        Opening::Lead(_) => text == header,
                        Opening::Worker(..) => text
                            .strip_prefix(header)
                            .is_some_and(|rest| rest.starts_with("## ")),
                    })
            }
        })
}

#[derive(Default, Serialize, Deserialize)]
enum Billing {
    #[default]
    Subscription,
    Gateway {
        agent: String,
        route: Route,
    },
}

#[derive(Serialize, Deserialize)]
struct Config {
    family: String,
    // Saved configurations from before gateway routing were subscription-only.
    #[serde(default)]
    billing: Billing,
    #[serde(flatten)]
    session: SessionConfig,
}

impl Config {
    fn open(dir: &SessionDir) -> Result<(Self, Execution)> {
        let (execution, agent, route) = if let Some(generation) = dir.generation {
            generation.require_launch()?;
            let meta =
                meta::read_meta_if_exists(&dir.path)?.context("missing ACP worker metadata")?;
            ensure!(meta.generation() == generation, OwnershipError::StaleWorker);
            (meta.execution, meta.agent, meta.route)
        } else {
            let meta: SessionMeta = store::read_optional_json(&dir.path.join("session.json"))?
                .context("missing ACP lead metadata")?;
            (meta.execution, meta.agent, meta.route)
        };
        let execution = execution
            .filter(|record| record.mode == Mode::Headless)
            .context("ACP requires a headless launch")?;
        execution.check_headless_billing(route.as_ref())?;
        let config: Self = store::read_optional_json(&dir.path.join("acp.json"))?
            .context("missing ACP launch configuration")?;
        let spec = AgentSpec::parse(&agent)?;
        let matches = match &config.billing {
            Billing::Subscription => route.is_none(),
            Billing::Gateway {
                agent,
                route: saved,
            } => *agent == spec.canonical() && route.as_ref() == Some(saved),
        };
        ensure!(
            config.family == spec.family() && matches,
            "ACP configuration disagrees with launch"
        );
        Ok((config, execution))
    }
}

#[derive(Serialize, Deserialize)]
struct State {
    session: Option<SessionId>,
    assignment_submitted: bool,
    // Runners predating permission queries never publish this flag.
    #[serde(default)]
    permission_pending: bool,
    capabilities: Capabilities,
    turn: Turn,
}
pub(crate) fn prepare(
    dir: &Utf8Path,
    spec: &AgentSpec,
    route: Option<Route>,
    mut session: SessionConfig,
) -> Result<()> {
    session.prepare(dir)?;
    store::write_json(
        &dir.join("acp.json"),
        &Config {
            family: spec.family().into(),
            billing: route.map_or(Billing::Subscription, |route| Billing::Gateway {
                agent: spec.canonical(),
                route,
            }),
            session,
        },
    )
}
fn read_state(dir: &Utf8Path) -> Result<Option<State>> {
    store::read_optional_json(&dir.join("acp-state.json"))
}
fn state(dir: &Utf8Path) -> Result<State> {
    read_state(dir)?.context("ACP runner has not initialized")
}
pub(crate) fn capabilities(dir: &Utf8Path) -> Result<Capabilities> {
    Ok(state(dir)?.capabilities)
}
pub(crate) fn turn(dir: &Utf8Path) -> Result<Option<Turn>> {
    Ok(read_state(dir)?.map(|state| state.turn))
}
// Hash state paths because sockaddr_un is limited to 104 bytes on macOS.
pub(crate) fn socket_dir(dir: &Utf8Path) -> Utf8PathBuf {
    let hash = hex::encode(Sha256::digest(dir.as_str().as_bytes()));
    Utf8PathBuf::from(format!("/tmp/niles-acp-{hash}"))
}
fn prepare_socket(dir: &Utf8Path) -> Result<Utf8PathBuf> {
    let root = socket_dir(dir);
    match fs::DirBuilder::new().mode(0o700).create(&root) {
        Ok(()) => (),
        Err(err) if err.kind() == ErrorKind::AlreadyExists => (),
        Err(err) => return Err(err.into()),
    }
    checked_socket(root)
}
fn checked_socket(root: Utf8PathBuf) -> Result<Utf8PathBuf> {
    let meta = fs::symlink_metadata(&root)?;
    // SAFETY: geteuid has no memory or argument preconditions.
    ensure!(
        meta.is_dir() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
        "unsafe ACP socket directory {root}"
    );
    Ok(root.join("rpc"))
}
#[derive(Serialize, Deserialize)]
pub(crate) struct Permission {
    // SDK 5.6.1 jsonrpc.rs Responder::id exposes only the reusable wire ID.
    // Bind remote answers to the particular responder too.
    pub(crate) instance: String,
    title: String,
    options: Vec<Choice>,
}

#[derive(Serialize, Deserialize)]
struct Choice {
    #[serde(skip)]
    id: String,
    name: String,
    kind: PermissionOptionKind,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Decision {
    instance: String,
    // ACP schema 1.22.0 v1/client.rs and rpc.rs allow unbounded string
    // IDs. Only the responder handle and option position cross the POST limit.
    answer: PermissionAnswer<usize>,
}

#[derive(Serialize, Deserialize)]
pub(crate) enum DecisionResult {
    Answered,
    Stale,
    UnknownOption,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "lowercase")]
enum Control {
    Prompt(String),
    Cancel,
    Answer {
        id: String,
        answer: CreateElicitationResponse,
    },
    Resume(SessionId),
    Permissions,
    Decide(Decision),
    Permission {
        id: String,
        answer: PermissionAnswer,
    },
}
pub(crate) struct Headless {
    capabilities: Capabilities,
    connection: UnixStream,
}
impl Headless {
    pub(crate) fn connect(dir: &Utf8Path) -> Result<Self> {
        let path = checked_socket(socket_dir(dir))
            .context("headless runner is not reachable; use niles resume")?;
        let capabilities = capabilities(dir)?;
        // Never block on the listener: refuse a full backlog, then use the normal
        // timeouts for the request. std has no nonblocking connect:
        // https://doc.rust-lang.org/1.89.0/std/os/unix/net/struct.UnixStream.html
        let socket = Socket::new(Domain::UNIX, Type::STREAM, None)?;
        socket.set_nonblocking(true)?;
        socket
            .connect(&SockAddr::unix(path)?)
            .context("headless runner is not reachable; use niles resume")?;
        socket.set_nonblocking(false)?;
        Ok(Self {
            capabilities,
            connection: socket.into(),
        })
    }
    #[cfg(feature = "remote")]
    pub(crate) fn live(dir: &Utf8Path) -> Result<Option<Self>> {
        // A killed runner can leave RequiresAction and a stale socket behind.
        match Self::connect(dir) {
            Ok(runner) => Ok(Some(runner)),
            Err(err) => match err.downcast_ref::<Error>().map(Error::kind) {
                Some(ErrorKind::NotFound | ErrorKind::ConnectionRefused) => Ok(None),
                _ => Err(err),
            },
        }
    }
    #[cfg(feature = "remote")]
    pub(crate) fn decide(mut self, decision: Decision) -> Result<DecisionResult> {
        self.request(Control::Decide(decision))
    }
    fn request<T: DeserializeOwned>(&mut self, command: Control) -> Result<T> {
        self.connection
            .set_write_timeout(Some(Duration::from_secs(10)))?;
        self.connection
            .set_read_timeout(Some(Duration::from_secs(10)))?;
        serde_json::to_writer(&mut self.connection, &command)?;
        self.connection.shutdown(Shutdown::Write)?;
        let reply: Result<T, String> = serde_json::from_reader(BufReader::new(
            &mut self.connection,
        ))
        .context(
            "headless control reply not confirmed (10s deadline); operation may still be pending",
        )?;
        reply.map_err(anyhow::Error::msg)
    }
}
#[cfg(feature = "remote")]
pub(crate) fn permissions(dir: &Utf8Path, generation: Option<Uuid>) -> Result<Vec<Permission>> {
    if read_state(dir)?.is_some_and(|state| state.permission_pending)
        && let Some(mut runner) = Headless::live(dir)?
    {
        let requests = runner.request(Control::Permissions)?;
        // The worker can be replaced between listing and connecting to its socket.
        if let Some(id) = generation {
            ensure!(
                meta::is_current(dir, Some(Generation::Launch(id)))?,
                OwnershipError::StaleWorker
            );
        }
        return Ok(requests);
    }
    Ok(Vec::new())
}

impl Adapter for Headless {
    fn negotiate(&mut self) -> Result<Capabilities> {
        Ok(self.capabilities)
    }
    fn prompt(&mut self, prompt: Prompt) -> Result<InputDisposition> {
        self.request(Control::Prompt(prompt.0))
    }

    fn cancel(&mut self) -> Result<()> {
        self.request::<InputDisposition>(Control::Cancel).map(drop)
    }
    fn resume(&mut self, session: &SessionId) -> Result<()> {
        self.request::<InputDisposition>(Control::Resume(session.clone()))
            .map(drop)
    }
    fn answer_permission(&mut self, request: &str, answer: PermissionAnswer) -> Result<()> {
        self.request::<InputDisposition>(Control::Permission {
            id: request.into(),
            answer,
        })
        .map(drop)
    }
}
pub(crate) fn session(dir: &Utf8Path) -> Result<SessionId> {
    state(dir)?.session.context("session is not initialized")
}
pub(crate) fn peek(dir: &Utf8Path, count: usize, output: &mut dyn Write) -> Result<()> {
    let body = util::read_optional_string(&dir.join("transcript.jsonl"))?
        .context("ACP transcript is not available yet")?;
    let text = wake::complete_lines(body.as_bytes())
        .map(|(_, line)| {
            let turn: TextTurn = serde_json::from_str(&line)?;
            Ok(match turn.content {
                TextBlock::Text { text } => text,
                TextBlock::ToolUse { name, input } => format!("[tool] {name}: {input}"),
                TextBlock::CommandOutcome { title, failed } => {
                    let status = if failed { "failed" } else { "completed" };
                    format!("[command {status}] {title}")
                }
            })
        })
        .collect::<Result<Vec<_>>>()?
        .join("\n");
    let lines = text.lines();
    let start = if count == 0 {
        0
    } else {
        lines.clone().count().saturating_sub(count)
    };
    for line in lines.skip(start) {
        writeln!(output, "{line}")?;
    }
    Ok(())
}
