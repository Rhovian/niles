use super::{Capabilities, acp};
use crate::agent_window::shell_quote;
use crate::agents::gateway::{Billing, Route};
use crate::{agents, telemetry::SessionLink, util};
use anyhow::{Context, Result, bail, ensure};
use camino::Utf8Path;
use serde::{Deserialize, Serialize};
use std::env;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Mode {
    NativeTui,
    Headless,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum BillingEvidence {
    Undeclared,
    Subscription,
    Gateway(Billing),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Resume {
    #[default]
    Unavailable,
    Negotiated,
}

/// Adapter support at publication. Only the authenticated runner knows loadSession.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Execution {
    pub(crate) mode: Mode,
    capabilities: Capabilities<Resume>,
    billing: BillingEvidence,
}

impl Execution {
    pub(crate) fn new(mode: Mode, route: Option<&Route>) -> Self {
        let capabilities = match mode {
            Mode::NativeTui => Capabilities::default(),
            Mode::Headless => Capabilities::acp(Resume::Negotiated),
        };
        let billing = match (route, mode) {
            (Some(route), _) => BillingEvidence::Gateway(route.billing),
            (None, Mode::Headless) => BillingEvidence::Subscription,
            (None, Mode::NativeTui) => BillingEvidence::Undeclared,
        };
        Self {
            mode,
            capabilities,
            billing,
        }
    }

    pub(crate) fn session_link(
        self,
        spec: &agents::AgentSpec,
        dir: &Utf8Path,
    ) -> Option<SessionLink> {
        if self.mode == Mode::Headless {
            Some(SessionLink::Acp {
                dir: dir.to_owned(),
            })
        } else {
            agents::session_link(spec.family(), dir)
        }
    }

    pub(crate) fn allows_cancel(self) -> bool {
        self.mode == Mode::Headless && self.capabilities.cancel
    }

    pub(crate) fn allows_resume(self) -> bool {
        self.mode == Mode::Headless && self.capabilities.resume == Resume::Negotiated
    }

    pub(crate) fn allows_attention(self) -> bool {
        self.mode == Mode::Headless && self.capabilities.attention
    }

    pub(crate) fn check_headless_billing(self, route: Option<&Route>) -> Result<()> {
        let matches = match self.billing {
            BillingEvidence::Subscription => route.is_none(),
            BillingEvidence::Gateway(billing) => {
                route.is_some_and(|route| route.billing == billing)
            }
            BillingEvidence::Undeclared => false,
        };
        ensure!(matches, "headless billing disagrees with launch");
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, clap::Args)]
pub(crate) struct LaunchArgs {
    /// Launch mode. Defaults to native-tui, or the workspace's workers setting for spawn.
    #[arg(long, value_enum)]
    mode: Option<Mode>,
    /// Headless billing must be declared here or in the workspace's workers setting for spawn.
    #[arg(long, value_enum)]
    billing: Option<Billing>,
}

impl LaunchArgs {
    pub(crate) fn resolve(self, default: Launch) -> Result<Launch> {
        let mode = self.mode.unwrap_or_else(|| default.mode());
        match (mode, self.billing) {
            (Mode::NativeTui, None) => Ok(Launch::NativeTui {}),
            (Mode::Headless, Some(billing)) => Ok(Launch::Headless { billing }),
            (Mode::Headless, None) if default.is_headless() => Ok(default),
            (Mode::NativeTui, Some(_)) | (Mode::Headless, None) => bail!(
                "headless launch requires --billing subscription or a configured API-key gateway with --billing api-key"
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum Launch {
    NativeTui {},
    Headless { billing: Billing },
}

impl Launch {
    fn mode(self) -> Mode {
        match self {
            Self::NativeTui {} => Mode::NativeTui,
            Self::Headless { .. } => Mode::Headless,
        }
    }
    pub(crate) fn is_headless(self) -> bool {
        self.mode() == Mode::Headless
    }
    pub(crate) fn qualify(self, invocation: &agents::AgentInvocation) -> Result<Execution> {
        if let Self::Headless { billing } = self {
            match &invocation.route {
                Some(route) => ensure!(
                    route.billing == billing,
                    "headless billing disagrees with the configured route"
                ),
                None => ensure!(
                    billing == Billing::Subscription,
                    "API-key adapters are not qualified without a gateway"
                ),
            }
            let profile = invocation
                .spec
                .profile()
                .acp
                .context("this agent has no qualified headless ACP adapter")?;
            ensure!(
                util::find_on_path(profile.binary).is_some(),
                "ACP adapter {} not found on PATH",
                profile.binary
            );
        }
        Ok(Execution::new(self.mode(), invocation.route.as_ref()))
    }
    pub(crate) fn configure(
        self,
        invocation: &mut agents::AgentInvocation,
        dir: &Utf8Path,
        primary: &str,
        worker: bool,
    ) -> Result<()> {
        invocation.configure_route(dir, self.is_headless())?;
        if self.is_headless() {
            let mut session = invocation
                .spec
                .profile()
                .acp
                .context("missing ACP profile")?
                .adapter
                .configure(&invocation.spec, invocation.route.as_ref(), primary, worker)?;
            if invocation.route.is_some() {
                session.env.splice(..0, invocation.env.clone());
            } else {
                session.env.extend(invocation.env.clone());
            }
            acp::prepare(dir, &invocation.spec, invocation.route.take(), session)?;
            let executable = env::current_exe()?;
            invocation.binary = "sh";
            invocation.args = vec![
                "-c".into(),
                format!(
                    "exec {} acp {} \"$@\"",
                    shell_quote(executable.to_str().context("non-UTF8 executable")?),
                    shell_quote(dir.as_str())
                ),
                "niles-acp".into(),
            ];
        }
        Ok(())
    }
}
