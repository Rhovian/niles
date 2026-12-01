use super::{mcp, oidc::Verifier, web_resource};
use crate::config::user::{FileConfig, FileGrant, FileIntrospection, FileWeb};
use crate::{store, util};
use anyhow::{Context, Result, ensure};
use camino::Utf8Path;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::{stdin, stdout};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Overlay {
    web: FileWeb,
    introspection: Option<FileIntrospection>,
    issuer: String,
    grants: Vec<FileGrant>,
}

pub(crate) async fn prepare(path: &Utf8Path, legacy: bool) -> Result<()> {
    let original = util::read_optional_string(path)?;
    let overlay = serde_json::from_reader(stdin().lock()).context("read approved web overlay")?;
    let config = merge(original.as_deref(), overlay, legacy)?;
    let verifier = Verifier::load(
        config.remote.issuers.clone(),
        config.remote.introspection.clone(),
    )
    .await?;
    if let Some(mcp) = &config.remote.mcp {
        mcp::resource(&verifier, mcp)?;
    }
    serde_json::to_writer_pretty(stdout().lock(), &config)?;
    Ok(())
}

fn merge(original: Option<&str>, overlay: Overlay, legacy: bool) -> Result<FileConfig> {
    let mut config = match original {
        Some(body) if legacy => migrate(body)?,
        Some(body) => store::parse_yaml(body)?,
        None => FileConfig::default(),
    };
    web_resource(&overlay.web)?;
    ensure!(
        overlay
            .introspection
            .as_ref()
            .is_none_or(|settings| settings.issuer == overlay.issuer),
        "the new introspection client must belong to the selected web issuer"
    );
    if let (Some(old), Some(new)) = (&config.remote.introspection, &overlay.introspection) {
        ensure!(
            old.issuer == new.issuer,
            "the host already uses introspection for another issuer"
        );
    }
    config.remote.web = Some(overlay.web);
    if overlay.introspection.is_some()
        || config
            .remote
            .introspection
            .as_ref()
            .is_some_and(|old| old.issuer == overlay.issuer)
    {
        config.remote.introspection = overlay.introspection;
    }
    let current = config.remote.issuers.entry(overlay.issuer).or_default();
    for grant in overlay.grants {
        ensure!(
            !grant.subject.trim().is_empty() && !grant.project.trim().is_empty(),
            "empty grant subject or project"
        );
        current.retain(|existing| !same_scope(existing, &grant));
        current.push(grant);
    }
    Ok(config)
}

fn migrate(body: &str) -> Result<FileConfig> {
    let mut value: Value = store::parse_yaml(body)?;
    let root = value.as_object_mut().context("expected a config mapping")?;
    let Some(remote) = root.get_mut("remote") else {
        return Ok(serde_json::from_value(value)?);
    };
    let remote = remote
        .as_object_mut()
        .context("expected a remote mapping")?;
    for key in ["relay_node", "allowed_users", "wake_hosts"] {
        remote.remove(key);
    }
    let old = match remote.get_mut("mcp") {
        Some(mcp) => mcp
            .as_object_mut()
            .context("expected an MCP mapping")?
            .remove("issuers"),
        None => None,
    };
    let mut config: FileConfig = serde_json::from_value(value)?;
    if let Some(old) = old {
        let old: BTreeMap<String, Vec<FileGrant>> = serde_json::from_value(old)?;
        for (issuer, grants) in old {
            let current = config.remote.issuers.entry(issuer).or_default();
            for grant in grants {
                if let Some(existing) = current.iter().find(|existing| same_scope(existing, &grant))
                {
                    ensure!(
                        existing.access == grant.access,
                        "conflicting legacy MCP grants for one subject and project"
                    );
                } else {
                    current.push(grant);
                }
            }
        }
    }
    Ok(config)
}

fn same_scope(left: &FileGrant, right: &FileGrant) -> bool {
    left.subject == right.subject && left.project == right.project
}
