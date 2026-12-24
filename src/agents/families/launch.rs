use super::AcpAdapter;
use crate::agents::acp::{ChildCommand, CommandFile, SessionConfig};
use crate::agents::gateway::{Registry, Route};
use crate::agents::system_prompt::toml_basic_string;
use crate::agents::{AgentInvocation, AgentSpec, InvocationDefaults, ModelId};
use crate::diagnostics::{self, Cause, Context as DiagnosticContext, Operation};
use anyhow::{Context, Result};
use camino::Utf8Path;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

impl AcpAdapter {
    // codex-acp 2.9.0 src/index.ts and CodexAcpServer.ts consume this session config.
    pub(crate) fn configure(
        self,
        spec: &AgentSpec,
        route: Option<&Route>,
        primary: &str,
        worker: bool,
    ) -> Result<SessionConfig> {
        Ok(match self {
            Self::Codex => {
                let mut config = Map::from_iter([
                    ("developer_instructions".into(), primary.into()),
                    ("approvals_reviewer".into(), "user".into()),
                    ("model".into(), spec.model().into()),
                ]);
                if let Some(route) = route {
                    config.insert("model_provider".into(), "niles".into());
                    config.insert(
                        "model_providers".into(),
                        json!({"niles":codex_provider(route)}),
                    );
                } else {
                    config.insert("forced_login_method".into(), "chatgpt".into());
                    config.insert("model_provider".into(), "openai".into());
                }
                config.extend(
                    spec.effort()
                        .map(|effort| ("model_reasoning_effort".into(), effort.into())),
                );
                SessionConfig {
                    env: vec![
                        ("CODEX_CONFIG".into(), Value::Object(config).to_string()),
                        (
                            "INITIAL_AGENT_MODE".into(),
                            if worker {
                                "agent-full-access"
                            } else {
                                "workspace-write"
                            }
                            .into(),
                        ),
                    ],
                    ..Default::default()
                }
            }
            // claude-agent-acp 0.109.1 new-session-meta.ts / session-mode.ts.
            // permissionMode in SDK options is ignored; use ACP session/set_mode.
            Self::Claude => {
                let mut options = Map::from_iter([("model".into(), spec.model().into())]);
                options.extend(spec.effort().map(|value| ("effort".into(), value.into())));
                SessionConfig {
                    meta: Some(Map::from_iter([
                        (
                            "systemPrompt".into(),
                            serde_json::json!({"type":"preset", "preset":"claude_code", "append":primary}),
                        ),
                        ("claudeCode".into(), serde_json::json!({"options": options})),
                    ])),
                    mode: Some(
                        if worker {
                            "bypassPermissions"
                        } else {
                            "default"
                        }
                        .into(),
                    ),
                    ..Default::default()
                }
            }
            Self::Pi => {
                anyhow::ensure!(
                    route.is_some() || spec.model().starts_with("openai/"),
                    "headless pi requires an explicit openai/<model> and pi's own ChatGPT login"
                );
                let mut invocation =
                    AgentInvocation::new(spec.clone(), InvocationDefaults::Foreground);
                let provider = if route.is_some() { "niles" } else { "openai" };
                invocation
                    .args
                    .extend(["--provider".into(), provider.into()]);
                invocation.pass_primary(primary)?;
                SessionConfig {
                    child: Some(ChildCommand {
                        env_key: "PI_ACP_PI_COMMAND",
                        invocation,
                        file: pi_extension(route),
                    }),
                    ..Default::default()
                }
            }
        })
    }
}

// Codex rust-v0.172.0 ModelProviderInfo. codex-acp 2.9.0 providerStartupConfig
// also passes the selected model_providers entry through to the app server.
fn codex_provider(route: &Route) -> BTreeMap<&'static str, String> {
    let mut provider = BTreeMap::from([
        ("name", "Niles".to_owned()),
        ("base_url", route.api()),
        ("wire_api", "responses".to_owned()),
    ]);
    if let Some(key) = &route.key_env {
        provider.insert("env_key", key.clone());
    }
    provider
}

fn pi_extension(route: Option<&Route>) -> CommandFile {
    CommandFile {
        flag: "--extension",
        body: if route.is_some() {
            include_str!("../pi-gateway.js")
        } else {
            include_str!("../pi-subscription.js")
        },
    }
}

impl AgentInvocation {
    pub(crate) fn credential(&self) -> Option<(&'static str, &str)> {
        self.spec
            .profile()
            .acp?
            .adapter
            .credential(self.route.as_ref()?)
    }

    pub(crate) fn resolve_credential(&mut self) -> Result<()> {
        if let Some((target, key)) = self.credential() {
            self.env.push((target.into(), Route::key(key)?));
        }
        Ok(())
    }

    pub(crate) fn configure_route(&mut self, dir: &Utf8Path, headless: bool) -> Result<()> {
        let Some(route) = &self.route else {
            return Ok(());
        };
        let profile = self.spec.profile();
        let adapter = profile
            .acp
            .context("no gateway support for this family")?
            .adapter;
        match adapter {
            AcpAdapter::Claude => {
                self.env.extend([
                    ("ANTHROPIC_BASE_URL".into(), route.root().into()),
                    ("ANTHROPIC_MODEL".into(), self.spec.model().into()),
                    ("CLAUDE_CODE_USE_BEDROCK".into(), String::new()),
                    ("CLAUDE_CODE_USE_VERTEX".into(), String::new()),
                    ("CLAUDE_CODE_USE_FOUNDRY".into(), String::new()),
                ]);
                if route.key_env.as_deref() != Some("ANTHROPIC_API_KEY") {
                    self.env.push(("ANTHROPIC_API_KEY".into(), String::new()));
                }
                if route.key_env.is_none() {
                    self.env
                        .push(("ANTHROPIC_AUTH_TOKEN".into(), "niles-gateway".into()));
                }
            }
            AcpAdapter::Codex => {
                if !headless {
                    self.args
                        .extend(["-c".into(), r#"model_provider="niles""#.into()]);
                    for (key, value) in codex_provider(route) {
                        self.args.extend([
                            "-c".into(),
                            format!("model_providers.niles.{key}={}", toml_basic_string(&value)),
                        ]);
                    }
                }
            }
            AcpAdapter::Pi => {
                let metadata = match Registry::load()?.metadata(&ModelId::from(&self.spec), route) {
                    Ok(metadata) => metadata,
                    Err(err) => {
                        diagnostics::warn(
                            Operation::GatewayMetadata,
                            DiagnosticContext::session_only(dir.as_str()),
                            Cause::from_error(&err),
                        );
                        None
                    }
                };
                // pi-ai 1.7.0 models.js getSupportedThinkingLevels requires explicit
                // extended mappings. Only a known exclusion warrants a null entry.
                let levels = profile
                    .gateway_efforts
                    .iter()
                    .map(|&level| {
                        let allowed = metadata.and_then(|m| m.supports(level)) != Some(false);
                        (level, allowed.then_some(level))
                    })
                    .collect::<BTreeMap<_, _>>();
                let api_key = route
                    .key_env
                    .as_ref()
                    .map_or_else(|| "niles-gateway".into(), |name| format!("${name}"));
                self.env.push((
                    "NILES_PI_ROUTE".into(),
                    json!({
                        "baseUrl": route.api(), "apiKey": api_key, "id": self.spec.model(),
                        "usage": headless.then(||dir.join("usage.jsonl")),
                        "contextWindow": metadata.and_then(|m| m.context),
                        "maxTokens": metadata.and_then(|m| m.output),
                        "thinking": metadata.and_then(|m| m.reasoning).or_else(|| self.spec.effort().filter(|v| *v != "off").map(|_| true)),
                        "levels": levels,
                    })
                    .to_string(),
                ));
                if !headless {
                    self.args.extend(["--provider".into(), "niles".into()]);
                    pi_extension(Some(route)).install(&mut self.args, &dir.join("gateway.js"))?;
                }
            }
        }
        Ok(())
    }
}

impl AcpAdapter {
    pub(crate) fn credential(self, route: &Route) -> Option<(&'static str, &str)> {
        match self {
            Self::Claude => Some(("ANTHROPIC_AUTH_TOKEN", route.key_env.as_deref()?)),
            Self::Codex | Self::Pi => None,
        }
    }
}
