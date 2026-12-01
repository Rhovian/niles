use super::Project;
use crate::agents::AgentSpec;
use crate::workspace_manifest::setup::SetupSelection;
use crate::workspace_manifest::{self, AgentField, Snapshot, WorkspaceManifest};
use anyhow::{Context, Result};
use camino::Utf8PathBuf;
use std::collections::{BTreeMap, BTreeSet};
use std::{fmt, str::FromStr};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ModelId {
    family: String,
    model: String,
}

impl FromStr for ModelId {
    type Err = anyhow::Error;
    fn from_str(value: &str) -> Result<Self> {
        let (family, model) = value.split_once(':').context("expected FAMILY:MODEL")?;
        Ok(Self::from(&AgentSpec::from_parts(family, model, None)?))
    }
}

impl From<&AgentSpec> for ModelId {
    fn from(spec: &AgentSpec) -> Self {
        Self {
            family: spec.family().to_owned(),
            model: spec.model().to_owned(),
        }
    }
}

impl fmt::Display for ModelId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.family, self.model)
    }
}

impl ModelId {
    fn matches(&self, spec: &AgentSpec) -> bool {
        self.family == spec.family() && self.model == spec.model()
    }

    pub fn spec(&self, effort: Option<&str>) -> Result<AgentSpec> {
        AgentSpec::from_parts(&self.family, &self.model, effort)
    }
}

pub(super) struct Batch {
    files: BTreeMap<Utf8PathBuf, SelectedFile>,
    skipped: Vec<String>,
}

struct SelectedFile {
    snapshot: Snapshot,
    projects: Vec<String>,
}

impl Batch {
    pub(super) fn load(projects: Vec<Project>, selection: Option<&SetupSelection>) -> Self {
        let mut files = BTreeMap::new();
        let mut skipped = Vec::new();
        for Project { name, root } in projects {
            match Snapshot::load(&root, selection) {
                Ok(Some(snapshot)) => files
                    .entry(snapshot.path().to_owned())
                    .or_insert_with(|| SelectedFile {
                        snapshot,
                        projects: Vec::new(),
                    })
                    .projects
                    .push(name),
                Ok(None) => {
                    skipped.push(format!("Skipped {name:?} ({root:?}) — manifest is missing"))
                }
                Err(error) => skipped.push(format!("Skipped {name:?} — {error:#}")),
            }
        }
        Self { files, skipped }
    }

    pub(super) fn sources(&self) -> BTreeSet<ModelId> {
        self.files
            .values()
            .flat_map(|file| file.snapshot.manifest.agent_fields())
            .filter_map(|(_, value)| match AgentSpec::parse(value) {
                Ok(spec) => Some(ModelId::from(&spec)),
                Err(_) => None,
            })
            .collect()
    }

    pub(super) fn efforts(&self, source: &ModelId) -> BTreeSet<Option<String>> {
        self.files
            .values()
            .flat_map(|file| matches(&file.snapshot.manifest, source))
            .map(|(_, _, spec)| spec.effort().map(str::to_owned))
            .collect()
    }

    pub(super) fn preview(
        self,
        source: &ModelId,
        target: &ModelId,
        efforts: &BTreeMap<Option<String>, Option<String>>,
    ) -> Preview {
        let mut preview = Preview {
            changes: Vec::new(),
            skipped: self.skipped,
        };
        for (path, file) in self.files {
            let projects = file.projects.join(", ");
            match Draft::new(file.snapshot, source, target, efforts) {
                Ok(Some(draft)) => preview.changes.push((projects, draft)),
                Ok(None) => preview
                    .skipped
                    .push(format!("Skipped {projects} {path:?} — no matching changes")),
                Err(error) => preview
                    .skipped
                    .push(format!("Skipped {projects} {path:?} — {error:#}")),
            }
        }
        preview
    }

    pub(super) fn skipped(self) -> Vec<String> {
        self.skipped
    }
}

fn matches<'a>(
    manifest: &'a WorkspaceManifest,
    source: &'a ModelId,
) -> impl Iterator<Item = (AgentField, &'a str, AgentSpec)> {
    manifest.agent_fields().filter_map(|(field, value)| {
        let spec = match AgentSpec::parse(value) {
            Ok(spec) => spec,
            Err(_) => return None,
        };
        source.matches(&spec).then_some((field, value, spec))
    })
}

pub(super) struct Change {
    pub field: AgentField,
    pub before: String,
    pub after: String,
}

struct Draft {
    snapshot: Snapshot,
    manifest: WorkspaceManifest,
    changes: Vec<Change>,
}

impl Draft {
    fn new(
        snapshot: Snapshot,
        source: &ModelId,
        target: &ModelId,
        efforts: &BTreeMap<Option<String>, Option<String>>,
    ) -> Result<Option<Self>> {
        let mut manifest = snapshot.manifest.clone();
        let mut changes = Vec::new();
        for (field, before, spec) in matches(&snapshot.manifest, source) {
            let effort = efforts
                .get(&spec.effort().map(str::to_owned))
                .context("missing reviewed effort choice")?;
            let after = target.spec(effort.as_deref())?.canonical();
            if before != after {
                field.set(&mut manifest, after.clone())?;
                changes.push(Change {
                    field,
                    before: before.to_owned(),
                    after,
                });
            }
        }
        if changes.is_empty() {
            return Ok(None);
        }
        workspace_manifest::check(&manifest)
            .context("replacement would leave an invalid manifest")?;
        Ok(Some(Self {
            snapshot,
            manifest,
            changes,
        }))
    }
}

pub(super) struct Preview {
    changes: Vec<(String, Draft)>,
    pub skipped: Vec<String>,
}

impl Preview {
    pub(super) fn rows(&self) -> impl Iterator<Item = String> {
        self.changes.iter().flat_map(|(projects, draft)| {
            draft.changes.iter().map(move |change| {
                format!(
                    "{projects} · {}\nManifest {:?}\nBefore {:?}\nAfter  {:?}",
                    change.field,
                    draft.snapshot.path(),
                    change.before,
                    change.after
                )
            })
        })
    }

    pub(super) fn apply(self) -> Vec<String> {
        let mut results = self.skipped;
        for (projects, draft) in self.changes {
            let path = draft.snapshot.path();
            results.push(match draft.snapshot.save(&draft.manifest) {
                Ok(true) => format!(
                    "Applied {projects} {path:?} ({} fields)",
                    draft.changes.len()
                ),
                Ok(false) => {
                    format!("Skipped {projects} {path:?} — manifest changed since preview")
                }
                Err(error) => format!("Skipped {projects} {path:?} — {error:#}"),
            });
        }
        results
    }
}

#[cfg(test)]
mod tests;
