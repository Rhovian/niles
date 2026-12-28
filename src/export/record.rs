use super::{
    Bundle,
    coverage::{Exclusion, LegacyUsage, Mode},
};
use crate::diagnostics::Cause;
use crate::harness::acp;
use crate::session::{self, SessionMeta};
use crate::skills::SkillName;
use crate::store::ArchiveName;
use crate::telemetry::transcript::{
    Opening, TranscriptIssue,
    baseline::{self, Classification, Prior},
};
use crate::telemetry::{Buckets, SessionLink};
use crate::worker::meta::{LaunchPhase, WorkerMeta};
use crate::{store, util, worker};
use anyhow::{Context, Result};
use camino::{Utf8Path, Utf8PathBuf};
use chrono::{DateTime, Utc};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};
use std::fs::DirBuilder;
use std::os::unix::fs::DirBuilderExt;

#[derive(Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Kind {
    Lead,
    Worker,
    Archive,
}

impl Kind {
    fn expected(self) -> &'static [&'static str] {
        match self {
            Self::Lead => &["session.json", "lead.md", "decisions.log"],
            Self::Worker | Self::Archive => &["meta.json", "brief.md", "status.log", "gates.json"],
        }
    }
}

#[derive(Default)]
struct GateCoverage {
    rounds: Option<usize>,
    configured: Option<BTreeSet<SkillName>>,
    observed: Vec<(usize, SkillName)>,
}

impl GateCoverage {
    fn missing(&self) -> Option<usize> {
        let configured = self.configured.as_ref()?;
        if configured.is_empty() {
            return Some(0);
        }
        let rounds = self.rounds?;
        let present = self
            .observed
            .iter()
            .filter(|(round, name)| *round <= rounds && configured.contains(name))
            .count();
        rounds.checked_mul(configured.len())?.checked_sub(present)
    }
}

#[derive(Serialize)]
#[serde(tag = "state", rename_all = "lowercase")]
enum Evidence {
    Missing,
    Unresolved { reason: String },
    Included { path: String },
    Invalid { path: String },
    Mismatch { path: String },
    Partial { path: String },
}

#[derive(Serialize)]
pub(super) struct Record {
    project: String,
    kind: Kind,
    source: String,
    id: Option<String>,
    launch_id: Option<String>,
    launch_phase: Option<LaunchPhase>,
    created_at: Option<DateTime<Utc>>,
    ended_at: Option<DateTime<Utc>>,
    archived_at: Option<DateTime<Utc>>,
    missing_gate_logs: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    report_source: Option<Utf8PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    historical_usage: Option<Classification>,
    #[serde(skip)]
    opening: Option<Opening>,
    excluded_entries: usize,
    files: BTreeMap<String, Evidence>,
}

pub(super) struct Capture<'a> {
    record: Record,
    key: &'a str,
    gates: GateCoverage,
    legacy_header: Option<String>,
}

impl<'a> Capture<'a> {
    pub(super) fn new(alias: &str, kind: Kind, name: &'a str) -> Option<Self> {
        let (key, archived_at) = match kind {
            Kind::Lead => {
                util::parse_timestamp_id(name)?;
                (name, None)
            }
            Kind::Worker => {
                if worker::validate_id(name).is_err() {
                    return None;
                }
                (name, None)
            }
            Kind::Archive => {
                let archive = ArchiveName::parse(name)?;
                if !archive.hashed_key() && worker::validate_id(archive.key).is_err() {
                    return None;
                }
                (archive.key, Some(archive.time))
            }
        };
        let record = Record {
            missing_gate_logs: None,
            report_source: None,
            historical_usage: None,
            opening: None,
            excluded_entries: 0,
            project: alias.to_owned(),
            kind,
            source: name.to_owned(),
            id: None,
            launch_id: None,
            launch_phase: None,
            created_at: None,
            ended_at: None,
            archived_at,
            files: kind
                .expected()
                .iter()
                .map(|name| (name.to_string(), Evidence::Missing))
                .collect(),
        };
        Some(Self {
            record,
            key,
            gates: GateCoverage::default(),
            legacy_header: None,
        })
    }

    fn inspect(
        &mut self,
        mode: &Mode,
        workspace: &Utf8Path,
        name: &str,
        path: String,
        bytes: &[u8],
    ) -> Evidence {
        match name {
            "session.json" => {
                let Ok(meta) = serde_json::from_slice::<SessionMeta>(bytes) else {
                    return Evidence::Invalid { path };
                };
                if meta.workspace != workspace || meta.id != self.key {
                    return Evidence::Mismatch { path };
                }
                if matches!(mode, Mode::Baseline { .. })
                    && meta.ended_at.is_some()
                    && meta.brief.is_absolute()
                    && meta
                        .brief
                        .ends_with(format!("sessions/{}/lead.md", meta.id))
                    && let Some(dir) = meta.brief.parent()
                    && let Some(SessionLink::Acp { dir: recorded }) = meta.session_link
                    && recorded == dir
                {
                    self.legacy_header = Some(session::entry_prompt(&recorded));
                    self.record.opening = Some(Opening::Lead(recorded));
                }
                self.record.id = Some(meta.id);
                self.record.launch_id = meta.lead_launch;
                self.record.created_at = Some(meta.created_at);
                self.record.ended_at = meta.ended_at;
            }
            "meta.json" => {
                let Ok(meta) = serde_json::from_slice::<WorkerMeta>(bytes) else {
                    return Evidence::Invalid { path };
                };
                if meta.project != workspace
                    || worker::validate_id(&meta.id).is_err()
                    || (meta.id != self.key
                        && (self.record.kind != Kind::Archive
                            || self.key != store::archive_key(&meta.id)))
                {
                    return Evidence::Mismatch { path };
                }
                let report = match mode.report_path(&meta) {
                    Ok(report) => {
                        self.record.report_source = Some(report);
                        Evidence::Missing
                    }
                    Err(error) => Evidence::Unresolved {
                        reason: error.to_string(),
                    },
                };
                self.record.files.insert("report.md".into(), report);
                self.record.launch_phase = meta.launch_phase();
                self.record.launch_id = meta.launch_id().map(|id| id.to_string());
                if matches!(mode, Mode::Baseline { .. })
                    && self.record.kind == Kind::Archive
                    && let Some(id) = meta.launch_id()
                    && let Some(SessionLink::Acp { ref dir }) = meta.session_link
                    && meta.recorded_root().is_ok_and(|root| root == dir)
                {
                    if self.record.report_source.as_deref() == Some(Utf8Path::new("report.md")) {
                        self.legacy_header = Some(meta.baseline_header(dir, id));
                    }
                    self.record.opening = Some(Opening::Worker(Some(id), dir.clone()));
                }
                self.gates.configured = Some(
                    meta.gates
                        .into_iter()
                        .flat_map(|g| g.post)
                        .map(|gate| gate.name)
                        .collect(),
                );
                self.record.id = Some(meta.id);
                self.record.created_at = Some(meta.created_at);
            }
            "gates.json" => {
                let Ok(rounds) = serde_json::from_slice::<Vec<worker::GateRound>>(bytes) else {
                    return Evidence::Invalid { path };
                };
                self.gates.rounds = Some(rounds.len());
            }
            "status.log" | "decisions.log" if !bytes.is_empty() && !bytes.ends_with(b"\n") => {
                return Evidence::Partial { path };
            }
            "brief.md" | "lead.md" | "report.md" if bytes.is_empty() => {
                return Evidence::Partial { path };
            }
            _ => return Evidence::Included { path },
        }
        Evidence::Included { path }
    }
}

impl Bundle {
    pub(super) fn exclude_duplicate_usage(&mut self) {
        let mut seen = BTreeMap::new();
        for row in &mut self.inventory {
            let key = match &row.opening {
                Some(Opening::Lead(dir)) => Some(dir.as_str()),
                Some(Opening::Worker(..)) | None => row.launch_id.as_deref(),
            };
            let (Some(key), Some(outcome)) = (key, &mut row.historical_usage) else {
                continue;
            };
            match seen.entry(key) {
                Entry::Vacant(entry) => {
                    entry.insert(outcome);
                }
                Entry::Occupied(entry) => {
                    let previous: &mut Classification = entry.into_mut();
                    for duplicate in [previous, outcome] {
                        if !matches!(duplicate, Classification::Gap(_)) {
                            *duplicate = Classification::Ambiguous;
                        }
                    }
                }
            }
        }
    }

    pub(super) fn capture(
        &mut self,
        workspace: &Utf8Path,
        mut capture: Capture<'_>,
        dir: &Utf8Path,
    ) -> Result<()> {
        let mut names = self.source.names(dir)?.context("record disappeared")?;
        let folder = format!("record-{}", self.inventory.len());
        let root = self.root.join(&folder);
        DirBuilder::new().mode(0o700).create(&root)?;
        let mut prior = Prior::Absent;
        // Only validated metadata may expand the allowlist within this record.
        names.sort_by_key(|name| !matches!(name.as_str(), "session.json" | "meta.json"));
        for mut name in names.iter().cloned() {
            let mut source = dir.join(&name);
            if name == "report.md"
                && capture.record.report_source.as_deref() != Some(Utf8Path::new("report.md"))
            {
                self.skip(&mut capture, &name);
                continue;
            }
            if let Some(report) = &capture.record.report_source
                && report.parent() == Some(Utf8Path::new(&name))
            {
                source = dir.join(report);
                let children = self
                    .source
                    .names(&dir.join(&name))?
                    .context("launch disappeared")?;
                name = report
                    .file_name()
                    .context("report has no filename")?
                    .to_owned();
                for child in children.iter().filter(|child| **child != name) {
                    self.skip(&mut capture, child);
                }
                if !children.contains(&name) {
                    continue;
                }
            }
            let path = format!("{folder}/{name}");
            if !capture.record.files.contains_key(&name) {
                if Exclusion::file(&name) == Exclusion::UsageCache
                    && let Mode::Baseline { legacy_usage } = &mut self.mode
                {
                    let bytes = self.source.read(&source)?;
                    prior = match serde_json::from_slice::<Buckets>(&bytes) {
                        Ok(buckets) if buckets.iter().next().is_none() => prior,
                        Ok(buckets) if matches!(prior, Prior::Absent) && name == "usage.json" => {
                            Prior::Cache(buckets)
                        }
                        Ok(_) | Err(_) => Prior::Unbound,
                    };
                    legacy_usage.push(LegacyUsage {
                        project: capture.record.project.clone(),
                        kind: capture.record.kind,
                        source: capture.record.source.clone(),
                        name,
                        path: path.clone(),
                    });
                    self.write(&path, &bytes)?;
                    continue;
                }
                if capture.record.kind != Kind::Lead
                    && let Some(log) = worker::gate_log(&name)
                {
                    capture.gates.observed.push(log);
                } else {
                    self.skip(&mut capture, &name);
                    continue;
                }
            }
            let bytes = self.source.read(&source)?;
            self.write(&path, &bytes)?;
            let state = capture.inspect(&self.mode, workspace, &name, path, &bytes);
            capture.record.files.insert(name, state);
        }
        if capture.record.kind != Kind::Lead {
            capture
                .record
                .files
                .entry("report.md".into())
                .or_insert_with(|| Evidence::Unresolved {
                    reason: "no validated worker metadata".into(),
                });
        }
        if matches!(self.mode, Mode::Baseline { .. }) {
            capture.record.historical_usage =
                Some(self.baseline_usage(dir, &names, &capture, prior)?);
        }
        capture.record.missing_gate_logs = capture.gates.missing();
        self.inventory.push(capture.record);
        Ok(())
    }

    // Never stage private runner files, even in an unfinished bundle.
    fn baseline_usage(
        &mut self,
        dir: &Utf8Path,
        names: &[String],
        capture: &Capture<'_>,
        prior: Prior,
    ) -> Result<Classification> {
        let present = |file: &str| names.iter().any(|name| name == file);
        let Some(opening) = capture
            .record
            .opening
            .as_ref()
            .filter(|_| present("acp-state.json") && present("transcript.jsonl"))
        else {
            return Ok(baseline::classify(prior, Ok(None)));
        };
        let Some(state) = self.source.usage_input(&dir.join("acp-state.json"))? else {
            return Ok(Classification::Gap(Cause::ReadLimit));
        };
        let Some(first) = self.source.usage_input(&dir.join("transcript.jsonl"))? else {
            return Ok(Classification::Gap(Cause::ReadLimit));
        };
        let verified = match acp::baseline_opening(
            &state,
            &first,
            opening,
            capture.legacy_header.as_deref(),
        ) {
            Ok(true) if present("usage.jsonl") => {
                let Some(bytes) = self.source.usage_input(&dir.join("usage.jsonl"))? else {
                    return Ok(Classification::Gap(Cause::ReadLimit));
                };
                baseline::journal(&bytes)
            }
            Ok(true) => Ok(None),
            Ok(false) => Err(TranscriptIssue::Ambiguous.into()),
            Err(error) => Err(error),
        };
        Ok(baseline::classify(prior, verified))
    }

    fn skip(&mut self, capture: &mut Capture<'_>, name: &str) {
        self.exclude(Exclusion::file(name));
        capture.record.excluded_entries = capture.record.excluded_entries.saturating_add(1);
    }
}
