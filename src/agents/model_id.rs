use super::AgentSpec;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};
use std::{fmt, str::FromStr};
use unicode_general_category::{
    GeneralCategory::{Control, Format, LineSeparator, ParagraphSeparator},
    get_general_category,
};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ModelId {
    pub(super) family: String,
    pub(super) model: String,
}

pub(super) fn check_id(id: &str) -> Result<()> {
    ensure!(
        !id.trim().is_empty()
            && !id.contains(',')
            && !id.chars().any(|ch| matches!(
                get_general_category(ch),
                Control | Format | LineSeparator | ParagraphSeparator
            )),
        "invalid model ID"
    );
    Ok(())
}

impl FromStr for ModelId {
    type Err = anyhow::Error;
    fn from_str(value: &str) -> Result<Self> {
        let (family, model) = value.split_once(':').context("expected FAMILY:MODEL")?;
        check_id(model)?;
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
    pub(crate) fn matches(&self, spec: &AgentSpec) -> bool {
        self.family == spec.family() && self.model == spec.model()
    }

    pub fn spec(&self, effort: Option<&str>) -> Result<AgentSpec> {
        AgentSpec::from_parts(&self.family, &self.model, effort)
    }
}

impl Serialize for ModelId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for ModelId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(D::Error::custom)
    }
}
