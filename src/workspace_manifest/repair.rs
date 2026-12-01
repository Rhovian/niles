use super::WorkspaceManifest;
use crate::agents::{self, AgentSpec, ModelCatalogue};
use anyhow::{Result, bail};

pub(crate) fn reason(value: &str, catalogue: &ModelCatalogue) -> Option<&'static str> {
    if agents::profile_for(value).is_some() {
        return Some("missing model");
    }
    let Ok(spec) = AgentSpec::parse(value) else {
        return None;
    };
    if spec.effort().is_some() {
        return None;
    }
    // An unavailable catalogue cannot establish that a saved model requires effort.
    let Ok(Some(models)) = catalogue.inventory(spec.family()) else {
        return None;
    };
    models
        .get(spec.model())
        .filter(|model| !model.hidden && !model.efforts.is_empty())
        .map(|_| "missing effort")
}

pub(crate) fn require_complete(
    manifest: &WorkspaceManifest,
    catalogue: &ModelCatalogue,
) -> Result<()> {
    if let Some((field, value, reason)) = manifest
        .agent_fields()
        .find_map(|(field, value)| reason(value, catalogue).map(|reason| (field, value, reason)))
    {
        bail!("{field}: {value:?}: {reason}");
    }
    Ok(())
}
