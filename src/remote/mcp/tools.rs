use crate::config::user::Access::{self, Operate, Read};
use crate::diagnostics::{self, Cause, Context as DiagnosticContext, Operation};
use crate::projects::lifecycle::{self, Closed, Start, Stop};
use crate::projects::{navigation, status};
use crate::remote::chat::{Chat, find_worker, project_lead, with_worker_input};
use crate::remote::message::Delivery;
use crate::remote::oidc::Grants;
use crate::remote::{Session, blocking, feed, message};
use crate::{mux::OwnershipError, store::Scope};
use anyhow::Result;
use axum::http::request::Parts;
use rmcp::handler::server::{router::tool::ToolRouter, wrapper::Parameters};
use rmcp::model::{CallToolResult, ContentBlock, ErrorData};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::{ServerHandler, schemars, tool, tool_handler, tool_router};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;

type Context = RequestContext<RoleServer>;
type ToolResult = Result<CallToolResult, ErrorData>;

#[derive(Clone)]
pub(in crate::remote) struct LeadTools {
    tool_router: ToolRouter<Self>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct StartProject {
    /// Registered project name.
    project: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct StopProject {
    project: String,
    candidate: Option<String>,
    /// Worker IDs mapped to their generation UUIDs from list_projects. Use {} for an empty session.
    #[schemars(with = "BTreeMap<String, String>")]
    workers: BTreeMap<String, uuid::Uuid>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Project {
    /// Registered project name.
    project: String,
    /// Session candidate ID from list_projects, scoped to this request.
    candidate: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Worker {
    /// Registered project name.
    project: String,
    /// Session candidate ID from list_projects, scoped to this request.
    candidate: Option<String>,
    /// Worker ID from list_projects.
    worker_id: String,
    /// Launch UUID from the same list_projects worker row.
    #[schemars(with = "String")]
    generation: uuid::Uuid,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct LeadMessage {
    /// Registered project name.
    project: String,
    /// Session candidate ID from list_projects, scoped to this request.
    candidate: Option<String>,
    /// Text to send to the lead.
    text: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct WorkerMessage {
    /// Registered project name.
    project: String,
    /// Session candidate ID from list_projects, scoped to this request.
    candidate: Option<String>,
    /// Worker ID from list_projects.
    worker_id: String,
    /// Launch UUID from the same list_projects worker row.
    #[schemars(with = "String")]
    generation: uuid::Uuid,
    /// Text to send to the worker.
    text: String,
}

#[tool_handler(router = self.tool_router, name = "Niles")]
impl ServerHandler for LeadTools {}

impl LeadTools {
    pub(in crate::remote) fn new() -> Self {
        Self {
            tool_router: Self::tool_router(),
        }
    }
}

#[tool_router]
impl LeadTools {
    #[tool(
        description = "List authorized registered projects and their workers",
        annotations(read_only_hint = true)
    )]
    async fn list_projects(&self, context: Context) -> ToolResult {
        let access = grants(&context)?;
        Ok(success(json!({"projects":
            blocking(move || navigation::collect_for(|name| access.allows(name, Read)))
                .await.map_err(internal)?
        })))
    }

    #[tool(
        description = "List authorized active lead sessions",
        annotations(read_only_hint = true)
    )]
    async fn list_sessions(&self, context: Context) -> ToolResult {
        let access = grants(&context)?;
        let sessions = blocking(move || {
            Ok(navigation::sessions_for(|name| access.allows(name, Read))?
                .iter()
                .map(Session::from_record)
                .collect::<Vec<_>>())
        })
        .await
        .map_err(internal)?;
        Ok(success(json!({"sessions": sessions})))
    }

    #[tool(description = "Start the project's saved lead session")]
    async fn start_lead(
        &self,
        context: Context,
        Parameters(input): Parameters<StartProject>,
    ) -> ToolResult {
        for_project(&context, input.project, Operate, |project| {
            Ok(match lifecycle::start(project)? {
                Start::Running => success(json!({"status": "running"})),
                Start::Unregistered => failure("Unregistered project"),
                Start::Conflict(reason) => failure(reason),
            })
        })
        .await
    }

    #[tool(description = "Stop the project's lead session and close its workers")]
    async fn stop_lead(
        &self,
        context: Context,
        Parameters(input): Parameters<StopProject>,
    ) -> ToolResult {
        for_project(
            &context,
            input.project,
            Operate,
            move |project| match lifecycle::stop(
                project,
                input.candidate.as_deref(),
                &input.workers,
            )? {
                Stop::Stopped => Ok(success(json!({"status": "stopped"}))),
                Stop::NotRunning => missing(project, "No running lead session"),
            },
        )
        .await
    }

    #[tool(
        description = "Read the project's lead status and recent transcript turns. Call again to refresh.",
        annotations(read_only_hint = true)
    )]
    async fn read_lead_events(
        &self,
        context: Context,
        Parameters(input): Parameters<Project>,
    ) -> ToolResult {
        for_project(&context, input.project, Read, move |project| {
            with_lead_chat(project, input.candidate.as_deref(), snapshot)
        })
        .await
    }

    #[tool(
        description = "Read the worker's recent transcript turns. Call again to refresh.",
        annotations(read_only_hint = true)
    )]
    async fn read_worker_events(
        &self,
        context: Context,
        Parameters(input): Parameters<Worker>,
    ) -> ToolResult {
        for_project(&context, input.project, Read, move |project| {
            with_chat(
                project,
                find_worker(
                    project,
                    &input.worker_id,
                    input.generation,
                    input.candidate.as_deref(),
                )?,
                "Unknown worker",
                snapshot,
            )
        })
        .await
    }

    #[tool(description = "Send a message to the project's foreground lead session")]
    async fn message_lead(
        &self,
        context: Context,
        Parameters(input): Parameters<LeadMessage>,
    ) -> ToolResult {
        for_project(&context, input.project, Operate, move |project| {
            let Some(workspace) = status::project(project)? else {
                return missing(project, "No running lead session");
            };
            let _session = Scope::ProjectSession(&workspace).reserve()?;
            with_lead_chat(project, input.candidate.as_deref(), |chat| {
                send(chat, input.text)
            })
        })
        .await
    }

    #[tool(description = "Send a message to the specified worker")]
    async fn message_worker(
        &self,
        context: Context,
        Parameters(input): Parameters<WorkerMessage>,
    ) -> ToolResult {
        for_project(&context, input.project, Operate, move |project| {
            with_worker_input(
                project,
                &input.worker_id,
                input.generation,
                input.candidate.as_deref(),
                |chat| {
                    with_chat(project, chat, "Unknown worker", |chat| {
                        send(chat, input.text)
                    })
                },
            )
        })
        .await
    }

    #[tool(description = "Close the specified worker")]
    async fn close_worker(
        &self,
        context: Context,
        Parameters(input): Parameters<Worker>,
    ) -> ToolResult {
        for_project(
            &context,
            input.project,
            Operate,
            move |project| match lifecycle::close_worker(
                project,
                &input.worker_id,
                input.generation,
                input.candidate.as_deref(),
            )? {
                Closed::Closed => Ok(success(json!({"status": "closed"}))),
                Closed::NotFound => missing(project, "Unknown worker"),
            },
        )
        .await
    }
}

fn grants(context: &Context) -> Result<Arc<Grants>, ErrorData> {
    context
        .extensions
        .get::<Parts>()
        .and_then(|parts| parts.extensions.get::<Arc<Grants>>())
        .cloned()
        .ok_or_else(|| ErrorData::internal_error("Missing request authorization", None))
}

async fn for_project(
    context: &Context,
    project: String,
    access: Access,
    operation: impl FnOnce(&str) -> Result<CallToolResult> + Send + 'static,
) -> ToolResult {
    if !grants(context)?.allows(&project, access) {
        let level = match access {
            Read => "A read",
            Operate => "An operate",
        };
        return Ok(failure(format!(
            "{level} grant is required for project {project}"
        )));
    }
    match blocking(move || operation(&project)).await {
        Ok(result) => Ok(result),
        Err(error) => match error.downcast_ref::<OwnershipError>() {
            Some(reason) => Ok(failure(reason.to_string())),
            None => Err(internal(error)),
        },
    }
}

fn with_lead_chat(
    project: &str,
    selection: Option<&str>,
    operation: impl FnOnce(Chat) -> Result<CallToolResult>,
) -> Result<CallToolResult> {
    with_chat(
        project,
        project_lead(project, selection)?,
        "No running lead session",
        operation,
    )
}

fn with_chat(
    project: &str,
    chat: Option<Chat>,
    absent: &str,
    operation: impl FnOnce(Chat) -> Result<CallToolResult>,
) -> Result<CallToolResult> {
    match chat {
        Some(chat) => operation(chat),
        None => missing(project, absent),
    }
}

fn snapshot(chat: Chat) -> Result<CallToolResult> {
    const MAX_TEXT_BYTES: usize = 24 * 1024;
    let status = chat.status.clone();
    let (_, mut snapshot) = feed::Feed::open(chat)?;
    snapshot.bound_text(MAX_TEXT_BYTES);
    Ok(success(json!({"status": status, "snapshot": snapshot})))
}

fn send(chat: Chat, text: String) -> Result<CallToolResult> {
    let message = match message::Message::from_text(text) {
        Ok(message) => message,
        Err(error) => return Ok(failure(error.to_string())),
    };
    Ok(
        match message::deliver(chat, message, None, |server, target, text| {
            server.send_line(target, text)
        })? {
            Delivery::Sent => success(json!({"status": "sent"})),
            Delivery::PaneUnavailable => failure("Agent pane is unavailable"),
        },
    )
}

fn missing(project: &str, if_registered: &str) -> Result<CallToolResult> {
    Ok(failure(if status::project(project)?.is_some() {
        if_registered
    } else {
        "Unregistered project"
    }))
}

fn success(data: Value) -> CallToolResult {
    CallToolResult::structured(data)
}

fn failure(message: impl Into<String>) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(message)])
}

fn internal(error: anyhow::Error) -> ErrorData {
    diagnostics::warn(
        Operation::McpTool,
        DiagnosticContext::default(),
        Cause::from_error(&error),
    );
    ErrorData::internal_error("Niles operation failed", None)
}
