use super::{Bundle, record::Kind};
use crate::worker::meta;
use camino::Utf8PathBuf;
use serde::Serialize;

#[derive(Serialize)]
#[serde(tag = "mode", rename_all = "lowercase")]
pub(super) enum Mode {
    Regular,
    Baseline { legacy_usage: Vec<LegacyUsage> },
}

impl Mode {
    pub(super) fn report_path(&self, meta: &meta::WorkerMeta) -> anyhow::Result<Utf8PathBuf> {
        match self {
            Self::Baseline { .. } => meta.baseline_report_path(),
            Self::Regular => meta.captured_report_path(),
        }
    }
}

#[derive(Serialize)]
pub(super) struct LegacyUsage {
    pub project: String,
    pub kind: Kind,
    pub source: String,
    pub name: String,
    pub path: String,
}

#[derive(Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub(super) enum Exclusion {
    UnpublishedArchive,
    UnrecognizedEntry,
    UsageCache,
    LegacyReport,
    Provider,
    Pane,
    LaunchScript,
    Environment,
    Credentials,
    Configuration,
    Other,
}

impl Exclusion {
    pub(super) fn file(name: &str) -> Self {
        match name {
            "report.md" => Self::LegacyReport,
            "usage.json" | "pi-usage.json" | "usage-v2.json" => Self::UsageCache,
            "usage.jsonl" | "transcript.jsonl" | "pi" => Self::Provider,
            "final-pane.txt" => Self::Pane,
            "launch.sh" => Self::LaunchScript,
            "env" | ".env" | "env.log" | "env.json" => Self::Environment,
            "credentials.json" | "auth.json" => Self::Credentials,
            "acp.json" | "acp-state.json" | "exec.json" => Self::Configuration,
            _ => Self::Other,
        }
    }
}

impl Bundle {
    pub(super) fn exclude(&mut self, category: Exclusion) {
        let count = self.excluded.entry(category).or_default();
        *count = count.saturating_add(1);
    }
}
