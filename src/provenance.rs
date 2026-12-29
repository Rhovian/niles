use crate::build_info;
use crate::skills::{Origin, Skill, SkillName, Source, reference::PinnedRef};
use crate::workspace_manifest::Tier;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Provenance {
    build: build_info::Build,
    selection: Selection,
    skills: Vec<SuppliedSkill>,
    prompt_sha256: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Selection {
    EntryAgent,
    ExplicitAgent,
    DefaultStandard,
    Tier(Tier),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct SuppliedSkill {
    name: SkillName,
    source: SkillSource,
    body_sha256: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum SkillSource {
    Local(Origin),
    Import(PinnedRef),
}

impl From<&Skill> for SuppliedSkill {
    fn from(skill: &Skill) -> Self {
        Self {
            name: skill.name.clone(),
            source: match &skill.source {
                Source::Local { origin, .. } => SkillSource::Local(*origin),
                Source::Import { reference, .. } => SkillSource::Import(reference.clone()),
            },
            body_sha256: hex::encode(Sha256::digest(&skill.body)),
        }
    }
}

impl Provenance {
    pub(crate) fn new(selection: Selection, skills: Vec<SuppliedSkill>, prompt: &str) -> Self {
        Self {
            build: build_info::current(),
            selection,
            skills,
            prompt_sha256: hex::encode(Sha256::digest(prompt)),
        }
    }
}
