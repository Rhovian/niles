use crate::agents::{AgentSpec, ModelCatalogue};
use crate::skills::{self, SkillName};
use crate::theme::Theme;
use crate::workspace_manifest::{self, Tiers, WorkspaceManifest};
use crate::{mux, util};
use anyhow::{Result, ensure};
use clap::Args;
use std::iter;

#[derive(Debug, Args)]
pub(crate) struct Options {
    /// Installed or fetchable default skill; unknown names list the choices.
    #[arg(long, value_name = "SKILL")]
    entry_skill: SkillName,
    /// Exact agent spec listed in --tiers.
    #[arg(long, value_name = "AGENT")]
    entry_agent: String,
    /// Manifest YAML: standard is required; each tier has primary and secondaries.
    #[arg(long, value_name = "YAML", value_parser = crate::store::parse_yaml::<Tiers>)]
    tiers: Tiers,
    /// Installed or fetchable default skills; unknown names list the choices.
    #[arg(long, value_name = "SKILL", value_delimiter = ',')]
    starter_skills: Vec<SkillName>,
    /// Register this project and launch its entry agent in a detached session.
    #[arg(long, value_name = "PROJECT")]
    start: Option<String>,
}

pub(crate) fn run(options: Options) -> Result<()> {
    let cwd = util::current_dir_utf8()?;
    let path = workspace_manifest::manifest_path(&cwd, None)?;
    ensure!(!path.try_exists()?, "manifest already exists: {path}");
    let global = skills::global_dir()?;
    let fetchable = super::defaults::fetchable_names()?;
    let choices = fetchable
        .iter()
        .map(SkillName::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    for name in iter::once(&options.entry_skill).chain(&options.starter_skills) {
        ensure!(
            skills::find(name, &cwd, &global)?.is_some() || fetchable.contains(name),
            "unknown skill {name}; fetchable: {choices}; import custom skills first"
        );
    }
    let mut manifest = WorkspaceManifest {
        entry: options.entry_skill,
        entry_agent: options.entry_agent,
        tiers: options.tiers,
        bindings: Default::default(),
        source: None,
        checkin: None,
        recheck: None,
        worktree: None,
        workers: None,
    };
    let catalogue = ModelCatalogue::default();
    for agent in manifest.tiers.agents() {
        let spec = AgentSpec::parse(agent)?;
        let binary = spec.profile().binary;
        ensure!(
            util::find_on_path(binary).is_some(),
            "CLI not found on PATH: {binary}"
        );
        catalogue.check_effort(&spec)?;
    }
    workspace_manifest::check(&manifest)?;
    let project = options
        .start
        .map(|name| {
            let name = super::registry::ProjectName::parse(&name)?;
            let registration = super::registry::find(name.as_str())?;
            if let Some(existing) = &registration {
                ensure!(
                    existing.path == cwd,
                    "project name is already registered elsewhere"
                );
            }
            if let super::register::Directory::Registered(existing) =
                super::register::directory("", &cwd)?
            {
                ensure!(
                    existing.name == name,
                    "project directory is already registered as {}",
                    existing.name.as_str()
                );
            }
            Ok::<_, anyhow::Error>((name, registration))
        })
        .transpose()?;
    if project.is_some() {
        ensure!(
            util::find_on_path(mux::backend().binary()).is_some(),
            "CLI not found on PATH: {}",
            mux::backend().binary()
        );
    }
    let written = super::finish(&cwd, &global, &mut manifest, &options.starter_skills)?;
    ensure!(
        matches!(written, super::ManifestWrite::Written),
        "manifest already exists: {path}"
    );
    println!("manifest: {path}");
    if let Some((name, registration)) = project {
        let entry = match registration {
            Some(entry) => entry,
            None => super::register::register(name.as_str(), &cwd)?,
        };
        super::super::lifecycle::start_entry(&entry, mux::LeadStart::Unattended, &Theme::load()?)?;
        println!("entry session: {} (open with niles)", name.as_str());
    }
    Ok(())
}
