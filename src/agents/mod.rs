use anyhow::{Context, Result, ensure};

mod acp;
pub(crate) use acp::{AuthSource, SessionConfig, SubscriptionStatus};
pub(crate) mod catalogue;
mod families;
pub(crate) mod gateway;
mod model_id;
pub(crate) use model_id::ModelId;
pub(crate) mod picker;
mod system_prompt;
pub(crate) use system_prompt::MAX_EXEC_BYTES;
#[cfg(test)]
mod tests;

pub use catalogue::ModelCatalogue;
pub(crate) use families::{AcpProfile, session_link};
pub use families::{SystemPromptArg, known_agent_ids, profile_for, profiles};

#[derive(Debug, Clone, Copy)]
pub enum InvocationDefaults {
    Foreground,
    Worker,
    Headless,
}

#[derive(Debug, Clone)]
pub struct AgentInvocation {
    pub binary: &'static str,
    pub args: Vec<String>,
    pub system_prompt: SystemPromptArg,
    pub spec: AgentSpec,
    pub(crate) route: Option<gateway::Route>,
    pub env: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub struct AgentSpec {
    profile: &'static families::AgentProfile,
    model: String,
    effort: Option<String>,
}

impl PartialEq for AgentSpec {
    fn eq(&self, other: &Self) -> bool {
        self.family() == other.family() && self.model == other.model && self.effort == other.effort
    }
}
impl Eq for AgentSpec {}

pub fn invocation(agent: &str, defaults: InvocationDefaults) -> Result<AgentInvocation> {
    let spec = AgentSpec::parse(agent)?;
    let route = gateway::Registry::load()?
        .resolve(&ModelId::from(&spec))
        .cloned();
    let mut invocation = AgentInvocation::new(spec, defaults);
    invocation.route = route;
    Ok(invocation)
}

impl AgentInvocation {
    pub(crate) fn new(spec: AgentSpec, defaults: InvocationDefaults) -> Self {
        let profile = spec.profile();
        let args = match defaults {
            InvocationDefaults::Foreground => profile.foreground_args,
            InvocationDefaults::Worker | InvocationDefaults::Headless => profile.worker_args,
        };
        let mut args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        if matches!(defaults, InvocationDefaults::Headless) {
            args.extend(profile.headless.iter().map(|arg| (*arg).to_owned()));
        }
        args.extend(families::tier_args(profile, spec.model(), spec.effort()));
        Self {
            binary: profile.binary,
            args,
            system_prompt: profile.system_prompt,
            env: profile
                .launch_env
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
            route: None,
            spec,
        }
    }
}

/// Split a spec into family, model and effort. A spec without a model yields an empty model,
/// which `AgentSpec::from_parts` rejects after it has checked the family.
fn parts(agent: &str) -> (&str, &str, Option<&str>) {
    let Some((family, rest)) = agent.split_once(':') else {
        return (agent, "", None);
    };
    match rest.rsplit_once(':') {
        Some((model, effort)) => (family, model, (!effort.is_empty()).then_some(effort)),
        None => (family, rest, None),
    }
}

/// Historical sessions can record only a family or predate catalogue effort requirements.
pub(crate) fn recorded_model(agent: &str) -> Result<(&'static str, Option<&str>)> {
    let (family, model, _) = parts(agent);
    let profile =
        profile_for(family).with_context(|| format!("unknown agent family `{family}`"))?;
    Ok((profile.id, (!model.trim().is_empty()).then_some(model)))
}

impl AgentSpec {
    /// Parse the spec syntax. Manifest builders and conformance verify omitted effort using the catalogue.
    pub fn parse(agent: &str) -> Result<Self> {
        let (family, model, effort) = parts(agent);
        Self::from_parts(family, model, effort)
    }

    pub fn from_parts(family: &str, model: &str, effort: Option<&str>) -> Result<Self> {
        let profile =
            profile_for(family).with_context(|| format!("unknown agent family `{family}`"))?;
        ensure!(!model.trim().is_empty(), "missing model for `{family}`");
        ensure!(
            effort.is_none_or(|effort| !effort.trim().is_empty()),
            "missing effort for `{family}:{model}`"
        );
        let model = model.to_owned();
        let effort = effort.map(str::to_owned);

        Ok(Self {
            profile,
            model,
            effort,
        })
    }

    pub fn profile(&self) -> &'static families::AgentProfile {
        self.profile
    }

    pub fn family(&self) -> &str {
        self.profile.id
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub(crate) fn provider(&self) -> Option<&str> {
        self.profile
            .provider
            .or_else(|| self.model.split_once('/').map(|(provider, _)| provider))
    }

    pub fn effort(&self) -> Option<&str> {
        self.effort.as_deref()
    }

    pub fn canonical(&self) -> String {
        let mut spec = format!("{}:{}", self.family(), self.model);
        if let Some(effort) = &self.effort {
            spec.push(':');
            spec.push_str(effort);
        } else if self.model.contains(':') {
            // The empty effort slot disambiguates colons belonging to the model.
            spec.push(':');
        }
        spec
    }
}
