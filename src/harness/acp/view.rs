use super::{Choice, Decision, DecisionResult, Permission, State};
use crate::harness::operations::PermissionAnswer;
use crate::harness::{Capabilities, SessionFailure, StopReason, Turn, TurnState};
use crate::telemetry::transcript::{TextBlock, TextRole, TextTurn};
use crate::{agents::AcpProfile, store, telemetry, util, wake};
use agent_client_protocol as sdk;
use anyhow::{Context, Result, bail, ensure};
use camino::{Utf8Path, Utf8PathBuf};
use chrono::Utc;
use sdk::v1::{Responder, schema as acp};
use std::collections::{BTreeMap, HashMap, btree_map::Entry};
use std::io::{self, Write};
use std::mem;
use uuid::Uuid;

type PermissionResponder = Responder<acp::RequestPermissionResponse>;
pub(super) struct View {
    dir: Utf8PathBuf,
    profile: AcpProfile,
    pub(super) state: State,
    pub(super) replaying: bool,
    pub(super) cancelling: bool,
    permissions: BTreeMap<String, (Permission, PermissionResponder)>,
    questions: BTreeMap<String, Responder<acp::CreateElicitationResponse>>,
    tools: HashMap<acp::ToolCallId, acp::ToolCall>,
    // Schema 1.18.0 v1/client.rs ContentChunk is a delta. The shared transcript
    // needs a complete message block, while the window streams each delta.
    reply: String,
}
impl View {
    pub(super) fn open(dir: &Utf8Path, profile: AcpProfile) -> Result<Self> {
        let state = match super::read_state(dir)? {
            Some(state) => state,
            None => State {
                session: None,
                assignment_submitted: false,
                permission_pending: false,
                capabilities: Capabilities::default(),
                turn: Turn {
                    state: TurnState::Running,
                    started_at: None,
                },
            },
        };
        Ok(Self {
            dir: dir.into(),
            profile,
            state,
            replaying: false,
            cancelling: false,
            permissions: BTreeMap::new(),
            questions: BTreeMap::new(),
            tools: HashMap::new(),
            reply: String::new(),
        })
    }
    pub(super) fn protocol_session(&self) -> Result<acp::SessionId> {
        Ok(self
            .state
            .session
            .as_ref()
            .context("session is not initialized")?
            .0
            .clone()
            .into())
    }
    pub(super) fn start(&mut self, text: &str) -> Result<()> {
        self.render(format!("\n[user] {text}\n"))?;
        self.record(TextRole::User, TextBlock::Text { text: clean(text) })?;
        self.cancelling = false;
        self.state.assignment_submitted = true;
        self.set_state(TurnState::Running)
    }
    pub(super) fn cancel_requests(&mut self) -> Result<()> {
        for (_, responder) in mem::take(&mut self.questions) {
            responder.respond(acp::CreateElicitationResponse::new(
                acp::ElicitationAction::Cancel,
            ))?;
        }
        for (_, (_, responder)) in mem::take(&mut self.permissions) {
            responder.respond(acp::RequestPermissionResponse::new(
                acp::RequestPermissionOutcome::Cancelled,
            ))?;
        }
        Ok(())
    }
    pub(super) fn permissions(&self) -> Vec<&Permission> {
        self.permissions
            .values()
            .filter(|(_, responder)| !responder.cancellation().is_cancelled())
            .map(|(request, _)| request)
            .collect()
    }
    pub(super) fn decide(&mut self, decision: Decision) -> Result<DecisionResult> {
        let Some((id, (request, _))) = self
            .permissions
            .iter()
            .find(|(_, (request, _))| request.instance == decision.instance)
        else {
            return Ok(DecisionResult::Stale);
        };
        let answer = match decision.answer {
            PermissionAnswer::Cancelled => PermissionAnswer::Cancelled,
            PermissionAnswer::Selected(index) => {
                let Some(option) = request.options.get(index) else {
                    return Ok(DecisionResult::UnknownOption);
                };
                PermissionAnswer::Selected(option.id.clone())
            }
        };
        self.answer(id.clone(), Some(answer))
    }
    pub(super) fn answer(
        &mut self,
        id: String,
        answer: Option<PermissionAnswer>,
    ) -> Result<DecisionResult> {
        let Entry::Occupied(entry) = self.permissions.entry(id) else {
            return Ok(DecisionResult::Stale);
        };
        let (request, responder) = entry.get();
        // SDK 5.6.1 jsonrpc.rs Responder::cancellation is cooperative. A
        // socket answer may precede the notification, which itself can arrive
        // after ID reuse. Only the marker on this responder can withdraw it.
        let (result, answer) = if responder.cancellation().is_cancelled() {
            (DecisionResult::Stale, PermissionAnswer::Cancelled)
        } else if let Some(answer) = answer {
            (DecisionResult::Answered, answer)
        } else {
            return Ok(DecisionResult::Stale);
        };
        let outcome = match answer {
            PermissionAnswer::Cancelled => acp::RequestPermissionOutcome::Cancelled,
            PermissionAnswer::Selected(id) => {
                if !request.options.iter().any(|option| option.id == id) {
                    return Ok(DecisionResult::UnknownOption);
                }
                acp::RequestPermissionOutcome::Selected(acp::SelectedPermissionOutcome::new(id))
            }
        };
        let (_, responder) = entry.remove();
        responder.respond(acp::RequestPermissionResponse::new(outcome))?;
        if self.permissions.is_empty() {
            self.set_state(if self.questions.is_empty() {
                TurnState::Running
            } else {
                TurnState::RequiresAction
            })?;
        }
        Ok(result)
    }
    pub(super) fn permission(
        &mut self,
        request: acp::RequestPermissionRequest,
        responder: PermissionResponder,
        active: bool,
    ) -> Result<()> {
        ensure!(
            self.state
                .session
                .as_ref()
                .is_some_and(|session| session.0 == request.session_id.to_string()),
            "permission belongs to another session"
        );
        if self.cancelling || !active {
            responder.respond(acp::RequestPermissionResponse::new(
                acp::RequestPermissionOutcome::Cancelled,
            ))?;
        } else {
            let id = serde_json::to_string(responder.id())?;
            const UNTITLED_REQUEST: &str = "Operator input required";
            #[expect(
                clippy::disallowed_methods,
                reason = "the window owns the label for an untitled ACP request"
            )]
            let title = request
                .tool_call
                .fields
                .title
                .as_deref()
                .unwrap_or(UNTITLED_REQUEST);
            let mut display = format!("\n[permission {id}] {title}\n");
            for option in &request.options {
                display.push_str(&format!("  {}: {}\n", option.option_id, option.name));
            }
            display.push_str(&format!("Use :approve {id} <option-id>\n"));
            let permission = Permission {
                instance: Uuid::new_v4().to_string(),
                title: clean(title),
                options: request
                    .options
                    .into_iter()
                    .map(|option| Choice {
                        id: option.option_id.to_string(),
                        name: clean(&option.name),
                        kind: option.kind,
                    })
                    .collect(),
            };
            self.permissions.insert(id, (permission, responder));
            self.attention(display)?;
        }
        Ok(())
    }
    // claude-agent-acp 0.109.1 elicitation.ts maps AskUserQuestion to SDK forms.
    pub(super) fn elicitation(
        &mut self,
        request: acp::CreateElicitationRequest,
        responder: Responder<acp::CreateElicitationResponse>,
        active: bool,
    ) -> Result<()> {
        let acp::ElicitationMode::Form(form) = request.mode else {
            bail!("elicitation mode is not supported");
        };
        let acp::ElicitationScope::Session(scope) = form.scope else {
            bail!("request-scoped form elicitation is not supported");
        };
        ensure!(
            self.state
                .session
                .as_ref()
                .is_some_and(|id| id.0 == scope.session_id.to_string()),
            "question belongs to another session"
        );
        if self.cancelling || !active {
            responder.respond(acp::CreateElicitationResponse::new(
                acp::ElicitationAction::Cancel,
            ))?;
        } else {
            let id = serde_json::to_string(responder.id())?;
            let display = format!(
                "\n[question {id}] {}\n{}\nUse :answer {id} {{\"action\":\"accept\",\"content\":{{<field>:<value>}}}} or {{\"action\":\"cancel\"}}\n",
                request.message,
                serde_json::to_string_pretty(&form.requested_schema)?
            );
            self.questions.insert(id, responder);
            self.attention(display)?;
        }
        Ok(())
    }
    pub(super) fn answer_question(
        &mut self,
        id: &str,
        answer: acp::CreateElicitationResponse,
    ) -> Result<()> {
        self.questions
            .remove(id)
            .context("question is no longer pending")?
            .respond(answer)?;
        if self.questions.is_empty() && self.permissions.is_empty() {
            self.set_state(TurnState::Running)?;
        }
        Ok(())
    }
    fn attention(&mut self, display: String) -> Result<()> {
        self.flush_reply()?;
        self.render(display)?;
        self.set_state(TurnState::RequiresAction)?;
        if self.dir.join("status.log").exists() {
            util::append_line(
                &wake::status_log_path(&self.dir),
                &wake::line(
                    wake::WakeKind::Attention,
                    "headless request requires operator input",
                ),
            )?;
        }
        Ok(())
    }
    pub(super) fn failed(&mut self, message: String) -> Result<()> {
        self.show_state(TurnState::Idle(StopReason::Error(SessionFailure {
            at: Utc::now(),
            message,
        })))
    }
    pub(super) fn completed(&mut self, response: sdk::Result<acp::PromptResponse>) -> Result<()> {
        self.cancel_requests()?;
        match response {
            Ok(response) => {
                if let Some(usage) = response.usage {
                    telemetry::record_acp_usage(&self.dir, usage)?;
                }
                self.show_state(response.stop_reason.into())
            }
            Err(err) => self.failed(err.to_string()),
        }
    }
    pub(super) fn notification(&mut self, notification: acp::SessionNotification) -> Result<()> {
        ensure!(
            self.state
                .session
                .as_ref()
                .is_none_or(|session| session.0 == notification.session_id.to_string()),
            "update belongs to another session"
        );
        match notification.update {
            acp::SessionUpdate::AgentMessageChunk(chunk) => {
                if let acp::ContentBlock::Text(text) = chunk.content {
                    if !self.replaying {
                        self.reply.push_str(&text.text);
                    }
                    self.render(text.text)?;
                }
            }
            acp::SessionUpdate::AgentThoughtChunk(chunk)
            | acp::SessionUpdate::UserMessageChunk(chunk) => {
                if let acp::ContentBlock::Text(text) = chunk.content {
                    self.render(text.text)?;
                }
            }
            acp::SessionUpdate::ToolCall(call) => {
                self.flush_reply()?;
                self.record(
                    TextRole::Assistant,
                    TextBlock::ToolUse {
                        name: clean(&call.title),
                        input: call.raw_input.clone().into(),
                    },
                )?;
                self.tool(call.into())?;
            }
            acp::SessionUpdate::ToolCallUpdate(update) => self.tool(update)?,
            acp::SessionUpdate::Plan(plan) => self.plan(plan.entries)?,
            // Niles does not advertise the ACP plan or subagents capabilities.
            acp::SessionUpdate::PlanUpdate(_)
            | acp::SessionUpdate::PlanRemoved(_)
            | acp::SessionUpdate::SubagentUpdate(_)
            | acp::SessionUpdate::SessionMessage(_)
            | acp::SessionUpdate::SessionMessageChunk(_)
            | acp::SessionUpdate::AvailableCommandsUpdate(_)
            | acp::SessionUpdate::CurrentModeUpdate(_)
            | acp::SessionUpdate::ConfigOptionUpdate(_)
            | acp::SessionUpdate::SessionInfoUpdate(_)
            | acp::SessionUpdate::UsageUpdate(_)
            | acp::SessionUpdate::Notice(_)
            | acp::SessionUpdate::CompactionUpdate(_)
            | acp::SessionUpdate::CompactionSummaryChunk(_) => {}
            _ => return Ok(()),
        }
        Ok(())
    }
    fn tool(&mut self, update: acp::ToolCallUpdate) -> Result<()> {
        // ToolCall::update merges sparse fields. Keep only identity through completion
        // and leave interleaved assistant chunks together for Markdown filtering.
        // https://docs.rs/agent-client-protocol-schema/1.22.0/agent_client_protocol_schema/struct.ToolCall.html#method.update
        let id = &update.tool_call_id;
        let fields = &update.fields;
        self.tools
            .entry(id.clone())
            .or_insert_with(|| acp::ToolCall::new(id.clone(), ""))
            .update(
                acp::ToolCallUpdateFields::new()
                    .kind(fields.kind)
                    .title(fields.title.clone()),
            );
        if let Some(status @ (acp::ToolCallStatus::Completed | acp::ToolCallStatus::Failed)) =
            fields.status
            && let Some(call) = self.tools.remove(id)
            && call.kind == acp::ToolKind::Execute
        {
            self.record(
                TextRole::Assistant,
                TextBlock::CommandOutcome {
                    title: clean(&call.title),
                    failed: status == acp::ToolCallStatus::Failed,
                },
            )?;
        }
        let output = self.profile.terminal_output(&update).map(str::to_owned);
        let title = match update.fields.title {
            Some(title) => title,
            None => update.tool_call_id.to_string(),
        };
        let title = match update.fields.status {
            Some(status) => format!("{status:?}: {title}"),
            None => title,
        };
        self.render(format!("\n[tool {}] {title}\n", update.tool_call_id))?;
        for content in update.fields.content.into_iter().flatten() {
            if let acp::ToolCallContent::Content(content) = content
                && let acp::ContentBlock::Text(text) = content.content
            {
                self.render(text.text)?;
            }
        }
        if let Some(text) = output {
            self.render(text)?;
        }
        Ok(())
    }
    pub(super) fn set_state(&mut self, state: TurnState) -> Result<()> {
        if matches!(state, TurnState::Idle(_)) {
            self.flush_reply()?;
        }
        self.state.turn.state = state;
        self.state.permission_pending = !self.permissions.is_empty();
        store::write_json(&self.dir.join("acp-state.json"), &self.state)
    }
    fn render(&self, text: String) -> Result<()> {
        print!("{}", clean(&text));
        io::stdout().flush()?;
        Ok(())
    }
    fn record(&self, role: TextRole, content: TextBlock) -> Result<()> {
        if !self.replaying {
            util::append_line(
                &self.dir.join("transcript.jsonl"),
                &serde_json::to_string(&TextTurn {
                    role,
                    timestamp: Some(Utc::now()),
                    content,
                })?,
            )?;
        }
        Ok(())
    }
    pub(super) fn flush_reply(&mut self) -> Result<()> {
        if !self.reply.is_empty() {
            let text = mem::take(&mut self.reply);
            self.record(TextRole::Assistant, TextBlock::Text { text: clean(&text) })?;
        }
        Ok(())
    }
    fn plan(&self, entries: Vec<acp::PlanEntry>) -> Result<()> {
        let mut text = "\n[plan]\n".to_owned();
        for entry in entries {
            text.push_str(&format!("  [{:?}] {}\n", entry.status, entry.content));
        }
        self.render(text)
    }
    fn show_state(&mut self, state: TurnState) -> Result<()> {
        self.render(format!("\n[{state:?}]\n"))?;
        self.set_state(state)
    }
}

pub(crate) fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

#[tokio::test]
async fn withdrawal_beats_a_selection_before_the_notification_is_processed() {
    use crate::{
        agents,
        harness::SessionId,
        test_support::{only, temp_dir},
    };
    use futures::{StreamExt, channel::mpsc};
    use sdk::TransportFrame::Single;
    use serde_json::json;
    use std::time::Duration;
    use tokio::time::timeout;

    let (transport, mut peer) = sdk::Channel::duplex();
    let (tx, mut requests) = mpsc::unbounded();
    let client = sdk::Client.v1().on_receive_request(
        async move |request: acp::RequestPermissionRequest, responder, _| {
            tx.unbounded_send((request, responder)).unwrap();
            Ok(())
        },
        sdk::on_receive_request!(),
    );
    let run = client.connect_with(transport, async move |_| {
        let send = |message| {
            let frame = Single(serde_json::from_value(message).unwrap());
            peer.tx.unbounded_send(frame).unwrap();
        };
        send(
            json!({"jsonrpc":"2.0", "id":1, "method":"session/request_permission", "params":{
            "sessionId":"s", "toolCall":{"toolCallId":"cmd"},
            "options":[{"optionId":"yes","name":"Allow","kind":"allow_once"}]}}),
        );
        let (request, responder) = requests.next().await.unwrap();
        let marker = responder.cancellation();
        let dir = temp_dir("withdrawal");
        let profile = agents::profile_for("claude").unwrap().acp.unwrap();
        let mut view = View::open(&dir, profile).unwrap();
        view.state.session = Some(SessionId::new("s".into()).unwrap());
        view.permission(request, responder, true).unwrap();
        let instance = only(&view.permissions()).instance.clone();
        send(json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":1}}));
        marker.cancelled().await;
        let decision = Decision {
            instance,
            answer: PermissionAnswer::Selected(0),
        };
        assert!(matches!(
            view.decide(decision).unwrap(),
            DecisionResult::Stale
        ));
        let expected = json!({"jsonrpc":"2.0","id":1,"result":{"outcome":{"outcome":"cancelled"}}});
        let reply = peer.rx.next().await.unwrap();
        assert!(matches!(reply, Single(msg) if json!(msg) == expected));
        Ok(())
    });
    timeout(Duration::from_secs(3), run).await.unwrap().unwrap();
}
