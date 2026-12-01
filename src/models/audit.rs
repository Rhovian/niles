use super::Project;
use crate::agents::{AgentSpec, ModelCatalogue};
use crate::projects::registry;
use crate::workspace_manifest::{self, setup};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};

pub(super) fn check(all: bool, selection: Option<&setup::SetupSelection>) -> Result<()> {
    let projects = if all {
        registry::entries()?
            .into_iter()
            .map(Project::from)
            .collect()
    } else {
        vec![Project::current()?]
    };
    let catalogue = ModelCatalogue::default();
    for Project {
        name: project,
        root,
    } in projects
    {
        let result: Result<()> = (|| {
            let file = setup::active(&root, selection)?;
            let manifest = workspace_manifest::read(&file)?
                .with_context(|| format!("{} is missing", file.path()))?;
            let mut found = false;
            for (field, value) in manifest.agent_fields() {
                for reason in findings(&catalogue, value) {
                    println!("{project:?} {field} {value:?} — {reason}");
                    found = true;
                }
            }
            if !found {
                println!("{project:?} — no model findings");
            }
            Ok(())
        })();
        if let Err(error) = result {
            println!("{project:?} — manifest unknown: {error:#}");
        }
    }
    Ok(())
}

fn findings(catalogue: &ModelCatalogue, value: &str) -> Vec<String> {
    let spec = match AgentSpec::parse(value) {
        Ok(spec) => spec,
        Err(error) => return vec![format!("malformed spec: {error:#}")],
    };
    let family = spec.family();
    let models = match catalogue.inventory(family) {
        Ok(Some(models)) => models,
        Ok(None) => return vec![format!("{family} catalogue unknown: CLI not installed")],
        Err(error) => return vec![format!("{family} catalogue unknown: {error:#}")],
    };
    let Some(model) = models.get(spec.model()) else {
        return vec!["model ID is unlisted".into()];
    };
    let mut reasons = Vec::new();
    if model.hidden {
        reasons.push("model ID is unlisted".into());
    }
    match spec.effort() {
        None if !model.efforts.is_empty() => {
            reasons.push(format!(
                "missing effort (choose {})",
                model.efforts.join(", ")
            ));
        }
        Some(effort) if !model.efforts.iter().any(|value| value == effort) => {
            let available = if model.efforts.is_empty() {
                "no effort".to_owned()
            } else {
                model.efforts.join(", ")
            };
            reasons.push(format!(
                "effort {effort:?} is not supported (available: {available})"
            ));
        }
        None | Some(_) => {}
    }
    if let Some(upgrade) = &model.upgrade {
        let mut notice = match &upgrade.retirement_at {
            Some(date) => {
                let action = match date.parse::<DateTime<Utc>>() {
                    Ok(retirement) if retirement <= Utc::now() => "retired at",
                    Ok(_) | Err(_) => "retires at",
                };
                format!("provider says model {action} {date}")
            }
            None => "provider recommends an upgrade".to_owned(),
        };
        if let Some(successor) = &upgrade.model {
            notice.push_str(&format!(", successor {family}:{successor}"));
        }
        reasons.push(notice);
    }
    reasons
}
