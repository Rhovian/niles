use super::{Tier, WorkspaceManifest};
use std::{fmt, iter};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AgentField {
    Entry,
    Primary(Tier),
    Secondary(Tier, usize),
}

impl fmt::Display for AgentField {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Entry => f.write_str("entry_agent"),
            Self::Primary(tier) => write!(f, "tiers.{}.primary", tier.as_str()),
            Self::Secondary(tier, index) => {
                write!(f, "tiers.{}.secondaries[{index}]", tier.as_str())
            }
        }
    }
}

impl WorkspaceManifest {
    pub(crate) fn agent_fields(&self) -> impl Iterator<Item = (AgentField, &str)> {
        iter::once((AgentField::Entry, self.entry_agent.as_str())).chain(
            self.tiers.iter().flat_map(|(tier, binding)| {
                iter::once((AgentField::Primary(tier), binding.primary.as_str())).chain(
                    binding
                        .secondaries
                        .iter()
                        .enumerate()
                        .map(move |(index, agent)| {
                            (AgentField::Secondary(tier, index), agent.as_str())
                        }),
                )
            }),
        )
    }
}

impl AgentField {
    pub(crate) fn set(self, manifest: &mut WorkspaceManifest, value: String) -> anyhow::Result<()> {
        use anyhow::Context;
        let target = match self {
            Self::Entry => &mut manifest.entry_agent,
            Self::Primary(tier) => {
                &mut manifest
                    .tiers
                    .binding_mut(tier)
                    .context("primary tier missing")?
                    .primary
            }
            Self::Secondary(tier, index) => manifest
                .tiers
                .binding_mut(tier)
                .and_then(|binding| binding.secondaries.get_mut(index))
                .context("secondary field missing")?,
        };
        *target = value;
        Ok(())
    }
}
