use super::{Billing, Config, Control, DecisionResult, SessionDir, view::View};
use crate::agents::gateway;
use crate::harness::operations::{InputDisposition, PermissionAnswer};
use crate::harness::{Capabilities, Execution, SessionId, StopReason, TurnState};
use crate::worker::{agent_status, meta::Generation};
use crate::{agents, store, util, watch};
use agent_client_protocol as sdk;
use anyhow::{Context, Result, bail, ensure};
use blocking::Unblock;
use camino::Utf8Path;
use futures::{AsyncBufReadExt, StreamExt, future, io::BufReader};
use sdk::schema::ProtocolVersion;
use sdk::v1::{ConnectionTo, Responder, schema as acp};
use std::collections::VecDeque;
use std::fs;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::time::{Duration, Instant};
use tokio::net::unix::OwnedWriteHalf;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::timeout;

mod socket;
use socket::{Reply, read_control, send_reply};

type PromptFuture = Pin<Box<dyn Future<Output = sdk::Result<acp::PromptResponse>> + Send>>;
enum Event {
    Update(acp::SessionNotification),
    Withdraw(acp::CancelRequestNotification),
    Auth(Result<()>),
    Elicitation(
        acp::CreateElicitationRequest,
        Responder<acp::CreateElicitationResponse>,
    ),
    Permission(
        acp::RequestPermissionRequest,
        Responder<acp::RequestPermissionResponse>,
    ),
}
pub(crate) async fn run(
    dir: &Utf8Path,
    prompt: String,
    nudges: Option<watch::Nudges>,
) -> Result<()> {
    let session = SessionDir::open(dir)?;
    if let Some(id) = agent_status::generation_from_env()? {
        ensure!(
            session.generation == Some(Generation::Launch(id)),
            "ACP worker generation changed"
        );
    }
    let launch = session
        .generation
        .map(|_| watch::Checkin::lock(dir))
        .transpose()?;
    let (mut config, execution) = Config::open(&session)?;
    let lock = store::open_lock_file(&dir.join("acp.lock"))?;
    lock.try_lock().context("ACP runner is already active")?;
    drop(launch);
    let mut profile = agents::profile_for(&config.family)
        .and_then(|profile| profile.acp)
        .context("no qualified ACP adapter")?;
    let adapter_binary = profile.binary;
    if let Billing::Gateway { agent, route } = &config.billing {
        route.authorize(agent)?;
        profile.auth = agents::AuthSource::Gateway;
        if let Some((target, key)) = profile.adapter.credential(route) {
            config
                .session
                .env
                .push((target.into(), gateway::Route::key(key)?));
        }
    }
    println!("Headless ACP · {adapter_binary}");
    // SDK 5.6.1 acp_agent.rs exposes env setters, not removals. env -u runs
    // after those setters, so retain the gateway's explicit launch values.
    let removals = profile
        .remove_env
        .iter()
        .filter(|key| match &config.billing {
            Billing::Subscription => true,
            Billing::Gateway { route, .. } => {
                route.key_env.as_deref() != Some(**key)
                    && !config.session.env.iter().any(|(name, _)| name == **key)
            }
        })
        .flat_map(|key| ["-u", *key]);
    let agent = sdk::AcpAgent::new(
        sdk::AcpAgentConfig::new("env")
            .args(removals)
            .arg(adapter_binary)
            .envs(config.session.env.clone()),
    );
    let (events, incoming) = mpsc::unbounded_channel();
    let updates = events.clone();
    let withdrawals = events.clone();
    let auth = events.clone();
    let questions = events.clone();
    let client = sdk::Client
        .v1()
        .on_receive_notification(
            async move |message: acp::SessionNotification, _| {
                updates
                    .send(Event::Update(message))
                    .map_err(sdk::Error::into_internal_error)
            },
            sdk::on_receive_notification!(),
        )
        .on_receive_notification(
            async move |message: acp::CancelRequestNotification, _| {
                withdrawals
                    .send(Event::Withdraw(message))
                    .map_err(sdk::Error::into_internal_error)
            },
            sdk::on_receive_notification!(),
        )
        .on_receive_request(
            async move |request: acp::RequestPermissionRequest, responder, _| {
                events
                    .send(Event::Permission(request, responder))
                    .map_err(sdk::Error::into_internal_error)
            },
            sdk::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: acp::CreateElicitationRequest, responder, _| {
                questions
                    .send(Event::Elicitation(request, responder))
                    .map_err(sdk::Error::into_internal_error)
            },
            sdk::on_receive_request!(),
        );
    let original = session.clone();
    let run = async move |connection: ConnectionTo<sdk::Agent>| {
        let mut runner = Runner {
            view: View::open(session, profile)?,
            execution,
            connection,
            events: incoming,
            authenticated: !matches!(profile.auth, agents::AuthSource::Notification(_)),
            profile,
            session: config.session,
            prompt: None,
            queue: VecDeque::new(),
        };
        let result = runner.serve(prompt, nudges).await;
        runner.view.flush_reply()?;
        let cleanup = runner.view.cancel_requests();
        result.and(cleanup).map_err(Into::into)
    };
    let result = match profile.auth {
        agents::AuthSource::Gateway => client.connect_with(agent, run).await,
        agents::AuthSource::Notification(kind) => {
            client
                .on_receive_notification(
                    async move |status: agents::SubscriptionStatus, _| {
                        auth.send(Event::Auth(status.verify(kind)))
                            .map_err(sdk::Error::into_internal_error)
                    },
                    sdk::on_receive_notification!(),
                )
                .connect_with(agent, run)
                .await
        }
        agents::AuthSource::Command(readiness) => match readiness.check().await {
            Ok(()) => client.connect_with(agent, run).await,
            Err(err) => Err(err.into()),
        },
    };
    if let Err(err) = &result {
        View::open(original, profile)?.failed(err.to_string())?;
    }
    result.map_err(Into::into)
}
struct Runner {
    execution: Execution,
    view: View,
    connection: ConnectionTo<sdk::Agent>,
    events: mpsc::UnboundedReceiver<Event>,
    authenticated: bool,
    profile: agents::AcpProfile,
    session: agents::SessionConfig,
    prompt: Option<PromptFuture>,
    queue: VecDeque<String>,
}
impl Runner {
    fn event(&mut self, event: Event) -> Result<()> {
        match event {
            Event::Elicitation(request, responder) => {
                self.view
                    .elicitation(request, responder, self.prompt.is_some())
            }
            Event::Update(update) => self.view.notification(update),
            Event::Withdraw(cancel) => self
                .view
                .answer(serde_json::to_string(&cancel.request_id)?, None)
                .map(drop),
            Event::Auth(auth) => {
                auth?;
                self.authenticated = true;
                Ok(())
            }
            Event::Permission(request, responder) => {
                self.view
                    .permission(request, responder, self.prompt.is_some())
            }
        }
    }
    fn drain(&mut self) -> Result<()> {
        while let Ok(event) = self.events.try_recv() {
            self.event(event)?;
        }
        Ok(())
    }
    // SDK 5.3.0 concepts/ordering.rs: callbacks run sequentially before routing
    // the response. Drain their queued events before leaving replay/initialization.
    async fn until<T>(&mut self, response: impl Future<Output = sdk::Result<T>>) -> Result<T> {
        tokio::pin!(response);
        loop {
            tokio::select! {
                result = &mut response => { self.drain()?; return Ok(result?); }
                event = self.events.recv() => self.event(event.context("ACP events closed")?)?,
            }
        }
    }
    async fn serve(&mut self, prompt: String, mut nudges: Option<watch::Nudges>) -> Result<()> {
        let init = self
            .until(
                self.connection
                    .send_request(
                        acp::InitializeRequest::new(ProtocolVersion::V1)
                            .client_capabilities(
                                acp::ClientCapabilities::new().elicitation(
                                    acp::ElicitationCapabilities::new()
                                        .form(acp::ElicitationFormCapabilities::new()),
                                ),
                            )
                            .client_info(acp::Implementation::new(
                                "niles",
                                env!("CARGO_PKG_VERSION"),
                            )),
                    )
                    .block_task(),
            )
            .await?;
        ensure!(
            init.protocol_version == ProtocolVersion::V1,
            "adapter did not negotiate ACP v1"
        );
        self.profile.verify_initialize(&init)?;
        self.view.state.capabilities = Capabilities::acp(
            self.execution.allows_resume() && init.agent_capabilities.load_session,
        );
        timeout(Duration::from_secs(20), async {
            while !self.authenticated {
                let event = self.events.recv().await.context("ACP events closed")?;
                self.event(event)?;
            }
            Ok::<_, anyhow::Error>(())
        })
        .await
        .context("adapter did not report authentication")??;
        let launch = self.view.dir.lock()?;
        store::write_json(&self.view.dir.path.join("acp-state.json"), &self.view.state)?;
        // Bind before persisting a conversation: a bad socket must not leave an
        // empty session which restart mistakes for an already submitted assignment.
        let (listener, _socket) = socket::bind(&self.view.dir)?;
        let submitted = self.view.state.assignment_submitted;
        if !submitted {
            // A crash between journaling and submission leaves an earlier attempt.
            let dir = &self.view.dir.path;
            let transcript = dir.join("transcript.jsonl");
            if transcript.try_exists()? {
                let attempt = uuid::Uuid::new_v4();
                fs::rename(transcript, dir.join(format!("interrupted-{attempt}.jsonl")))?;
            }
        }
        drop(launch);
        // codex-acp 2.9.0 does not persist an unprompted thread (live retry probe).
        if submitted {
            self.load().await?;
        } else {
            let session = self
                .until(
                    self.connection
                        .send_request(
                            acp::NewSessionRequest::new(
                                util::current_dir_utf8()?.into_std_path_buf(),
                            )
                            .meta(self.session.meta.clone()),
                        )
                        .block_task(),
                )
                .await?;
            self.view.state.session = Some(SessionId::new(session.session_id.to_string())?);
            self.set_mode().await?;
            self.view.set_state(TurnState::Idle(StopReason::EndTurn))?;
        }
        // SDK 5.3.0 stdio.rs uses Unblock too: terminal reads stay off executor
        // threads, without making Tokio shutdown wait on an uncancellable stdin read.
        let mut input = BufReader::new(Unblock::new(io::stdin())).lines();
        let mut reads = JoinSet::new();
        println!(
            "Type a prompt, :cancel, :resume, :approve <request-id> <option-id>, or :answer <request-id> <JSON response>."
        );
        if !submitted && !prompt.is_empty() {
            self.start(prompt)?;
        }
        let mut idle_since = Instant::now();
        loop {
            // Completion wins over late permissions; window/socket input stays
            // ahead of a continuously streaming adapter's queued updates.
            tokio::select! {
                biased;
                response = async { match &mut self.prompt { Some(prompt) => prompt.await, None => future::pending().await } } => {
                    self.prompt = None;
                    self.drain()?;
                    self.view.completed(response)?;
                    idle_since = Instant::now();
                    if let Some(text) = self.queue.pop_front() { self.start(text)?; }
                }
                _ = self.connection.incoming_closed() => anyhow::bail!("ACP adapter closed its output"),
                accepted = listener.accept() => { reads.spawn(read_control(accepted?.0)); }
                Some(command) = reads.join_next() => {
                    let (control, reply) = command?;
                    match control {
                        Ok(control) => self.control(control, Some(reply)).await?,
                        Err(err) => send_reply(Some(reply), Err(err))?,
                    }
                }
                line = input.next() => match line {
                    Some(Ok(line)) => match self.window_command(line) {
                        Ok(control) => self.control(control, None).await?,
                        Err(err) => eprintln!("ACP command: {err:#}"),
                    },
                    Some(Err(err)) => return Err(err.into()),
                    None => { ensure!(self.prompt.is_none(), "window closed during an active turn"); return Ok(()); }
                },
                nudge = async {
                    match &mut nudges {
                        Some(nudges) => nudges.recv().await,
                        None => future::pending().await,
                    }
                } => {
                    let nudge = nudge.context("watcher disconnected")?;
                    // ACP 5.6.1 session.rs sends each prompt separately. A turn can
                    // run wait even after the watcher took its snapshot. Let the next
                    // tick rebuild the batch instead of queuing a stale digest.
                    nudge.deliver(self.prompt.is_none().then_some(idle_since), |text| self.start(text))?;
                }
                event = self.events.recv() => self.event(event.context("ACP events closed")?)?,
            }
        }
    }
    fn start(&mut self, text: String) -> Result<()> {
        // SDK 5.3.0 jsonrpc.rs enqueues before the dispatch marker is persisted.
        self.prompt = Some(Box::pin(
            self.connection
                .send_request(acp::PromptRequest::new(
                    self.view.protocol_session()?,
                    vec![text.clone().into()],
                ))
                .block_task(),
        ));
        self.view.start(&text)
    }
    async fn load(&mut self) -> Result<()> {
        ensure!(
            self.view.state.capabilities.resume,
            "adapter does not support resume"
        );
        self.view.replaying = true;
        let request = acp::LoadSessionRequest::new(
            self.view.protocol_session()?,
            util::current_dir_utf8()?.into_std_path_buf(),
        )
        .meta(self.session.meta.clone());
        let result = self
            .until(self.connection.send_request(request).block_task())
            .await;
        self.view.replaying = false;
        result?;
        self.set_mode().await?;
        self.view.set_state(TurnState::Idle(StopReason::EndTurn))
    }
    async fn set_mode(&mut self) -> Result<()> {
        if let Some(mode) = &self.session.mode {
            self.until(
                self.connection
                    .send_request(acp::SetSessionModeRequest::new(
                        self.view.protocol_session()?,
                        mode.clone(),
                    ))
                    .block_task(),
            )
            .await?;
        }
        Ok(())
    }
    fn window_command(&self, line: String) -> Result<Control> {
        let line = line.replace("\x1b[200~", "").replace("\x1b[201~", "");
        if let Some(answer) = line.strip_prefix(":answer ") {
            let (id, answer) = answer
                .split_once(' ')
                .context("use :answer <request-id> <JSON response>")?;
            return Ok(Control::Answer {
                id: id.into(),
                answer: serde_json::from_str(answer)?,
            });
        }
        if let Some(answer) = line.strip_prefix(":approve ") {
            let (id, answer) = answer
                .split_once(' ')
                .context("use :approve <request-id> <option-id>")?;
            return Ok(Control::Permission {
                id: id.into(),
                answer: PermissionAnswer::Selected(answer.into()),
            });
        }
        Ok(match line.as_str() {
            ":cancel" => Control::Cancel,
            ":resume" => Control::Resume(
                self.view
                    .state
                    .session
                    .clone()
                    .context("session is not initialized")?,
            ),
            _ => Control::Prompt(line),
        })
    }
    async fn control(&mut self, control: Control, reply: Option<OwnedWriteHalf>) -> Result<()> {
        let result = async {
            match control {
                Control::Prompt(text) => {
                    if self.prompt.is_some() {
                        self.queue.push_back(text);
                        return Ok(Reply::Input(InputDisposition::Queued));
                    }
                    self.start(text)?;
                }
                Control::Cancel => {
                    ensure!(self.prompt.is_some(), "no active turn to cancel");
                    self.view.cancelling = true;
                    self.queue.clear();
                    self.connection
                        .send_notification(acp::CancelNotification::new(
                            self.view.protocol_session()?,
                        ))?;
                    self.view.cancel_requests()?;
                    println!("Cancel requested; waiting for cancellation confirmation.");
                }
                Control::Answer { id, answer } => self.view.answer_question(&id, answer)?,
                Control::Permissions => return Ok(Reply::Permissions(self.view.permissions())),
                Control::Decide(decision) => {
                    return Ok(Reply::Decision(self.view.decide(decision)?));
                }
                Control::Permission { id, answer } => match self.view.answer(id, Some(answer))? {
                    DecisionResult::Answered => (),
                    DecisionResult::Stale => bail!("permission is no longer pending"),
                    DecisionResult::UnknownOption => bail!("unknown permission option"),
                },
                Control::Resume(session) => {
                    ensure!(
                        self.prompt.is_none(),
                        "cancel and wait for idle before resuming"
                    );
                    ensure!(
                        self.view.state.session.as_ref() == Some(&session),
                        "resume identity does not match this conversation"
                    );
                    self.load().await?;
                }
            }
            Ok(Reply::Input(InputDisposition::Unconfirmed))
        }
        .await;
        send_reply(reply, result)
    }
}
