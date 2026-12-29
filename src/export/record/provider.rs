use super::{Bundle, Exclusion, Pending, Record, Selection};
use crate::export::{Source, source};
use crate::{
    diagnostics::Cause,
    harness::acp,
    telemetry::{
        self, SessionLink, Usage,
        transcript::{
            Catalog, Opening,
            baseline::{self, Classification, Prior},
        },
    },
};
use anyhow::{Context, Result};
use camino::Utf8PathBuf;
use serde::Serialize;
use std::{io::BufRead, mem};

mod discovery;

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Cache {
    AbsentOrEmpty,
    Equal,
    Different,
    Unverified,
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum Role {
    Main,
    Journal,
    Subagent,
}

#[derive(Serialize)]
pub(super) struct Observation {
    sources: Vec<Reference>,
    usage: Option<Categories>,
    cache: Cache,
    #[serde(skip_serializing_if = "Option::is_none")]
    transcript_gap: Option<Cause>,
}

#[derive(Serialize)]
struct Categories {
    input_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: Option<u64>,
    output_tokens: u64,
    reasoning_output_tokens: Option<u64>,
}

#[derive(Serialize)]
struct Reference {
    role: Role,
    path: String,
}

struct Payload {
    role: Role,
    path: Utf8PathBuf,
    bytes: Vec<u8>,
}

#[derive(Default)]
struct Snapshot {
    files: Vec<Payload>,
    transcript_gap: Option<Cause>,
    usage: Option<Usage>,
    gap: Option<Cause>,
}

impl Snapshot {
    fn gap(cause: Cause) -> Self {
        Self {
            gap: Some(cause),
            ..Self::default()
        }
    }

    fn normalize(&mut self, result: Result<Option<Usage>>) {
        match result {
            Ok(usage) => self.usage = usage,
            Err(error) => self.gap = Some(Cause::from_error(&error)),
        }
    }
}

impl Bundle {
    pub(in crate::export) fn collect_sessions(&mut self) -> Result<()> {
        let mut rows = mem::take(&mut self.inventory);
        let duplicates = self.source.discover(&mut rows)?;
        for (index, row) in rows.iter_mut().enumerate() {
            if let Some(request) = row.pending.take() {
                let snapshot = match self.source.snapshot(&request, row) {
                    Ok(s) if duplicates.contains(&index) => Snapshot {
                        gap: s.gap.or(Some(Cause::AmbiguousTranscript)),
                        ..Snapshot::default()
                    },
                    Ok(s) => s,
                    Err(error) => Snapshot::gap(source::optional(error)?),
                };
                self.attach(index, row, request, snapshot)?;
            }
            for _ in 0..row.provider_entries {
                self.exclude(Exclusion::Provider);
                row.excluded_entries = row.excluded_entries.saturating_add(1);
            }
        }
        self.inventory = rows;
        Ok(())
    }

    fn attach(
        &mut self,
        index: usize,
        row: &mut Record,
        request: Pending,
        mut snapshot: Snapshot,
    ) -> Result<()> {
        let size = telemetry::sum(snapshot.files.iter().map(|file| file.bytes.len() as u64))?;
        if !self.source.reserve_payload(size) {
            snapshot = Snapshot::gap(Cause::ReadLimit);
        }
        let mut sources = Vec::new();
        for file in snapshot.files {
            let suffix = if file.path.extension() == Some("zst") {
                "jsonl.zst"
            } else {
                "jsonl"
            };
            let path = format!("record-{index}/provider-{}.{suffix}", sources.len());
            self.source.retain(&file.path, &file.bytes)?;
            self.write(&path, &file.bytes)?;
            if file.path.starts_with(&request.dir) {
                row.provider_entries = row
                    .provider_entries
                    .checked_sub(1)
                    .context("unlisted provider file")?;
            }
            sources.push(Reference {
                role: file.role,
                path,
            });
        }
        let usage = snapshot.usage.as_ref().map(|u| Categories {
            input_tokens: u.input_tokens,
            cache_read_tokens: u.cache_read_tokens,
            cache_write_tokens: u.cache_write_tokens,
            output_tokens: u.output_tokens,
            reasoning_output_tokens: u.reasoning_tokens,
        });
        let outcome = match snapshot.gap {
            Some(Cause::AmbiguousTranscript) => Classification::Ambiguous,
            Some(cause) => Classification::Gap(cause),
            None => baseline::classify(&request.prior, snapshot.usage.map(|u| u.buckets)),
        };
        let cache = match (&request.prior, &outcome) {
            (Prior::Absent, _) => Cache::AbsentOrEmpty,
            (Prior::Cache(_), Classification::Retained(_)) => Cache::Equal,
            (Prior::Cache(_), Classification::Recalculated(_)) => Cache::Different,
            (Prior::Unbound | Prior::Cache(_), _) => Cache::Unverified,
        };
        row.observation = Some(Observation {
            sources,
            usage,
            cache,
            transcript_gap: snapshot.transcript_gap,
        });
        row.historical_usage = Some(outcome);
        Ok(())
    }
}

impl Source {
    fn acp(&mut self, request: &Pending) -> Result<Snapshot> {
        let state = request.dir.join("acp-state.json");
        let path = request.dir.join("transcript.jsonl");
        if !self.present(&state)? || !self.present(&path)? {
            return Ok(Snapshot::default());
        }
        let Some(state) = self.usage_input(&state)? else {
            return Ok(Snapshot::gap(Cause::ReadLimit));
        };
        let transcript = self.candidate(&path)?;
        let mut first = Vec::new();
        if let Some(bytes) = &transcript {
            bytes.as_slice().read_until(b'\n', &mut first)?;
        } else if self
            .prefix(&path, |reader| Ok(reader.read_until(b'\n', &mut first)?))?
            .is_none()
        {
            return Ok(Snapshot::gap(Cause::ReadLimit));
        }
        match acp::baseline_opening(&state, &first, &request.opening, request.legacy.as_deref()) {
            Ok(true) => (),
            Ok(false) => return Ok(Snapshot::gap(Cause::AmbiguousTranscript)),
            Err(error) => return Ok(Snapshot::gap(Cause::from_error(&error))),
        }
        let mut snapshot = Snapshot::default();
        let journal = request.dir.join("usage.jsonl");
        if self.present(&journal)? {
            if let Some(bytes) = self.candidate(&journal)? {
                snapshot.normalize(baseline::journal(&bytes));
                snapshot.files.push(Payload {
                    role: Role::Journal,
                    path: journal,
                    bytes,
                });
            } else {
                snapshot.gap = Some(Cause::ReadLimit);
            }
        }
        if let Some(bytes) = transcript {
            snapshot.files.push(Payload {
                role: Role::Main,
                path,
                bytes,
            });
        } else {
            self.retain(&path, &first)?;
            snapshot.transcript_gap = Some(Cause::ReadLimit);
        }
        Ok(snapshot)
    }

    fn snapshot(&mut self, request: &Pending, row: &mut Record) -> Result<Snapshot> {
        let (paths, pin) = match &request.link {
            SessionLink::Acp { .. } => return self.acp(request),
            SessionLink::Codex => match &request.selection {
                Selection::Missing => return Ok(Snapshot::default()),
                Selection::Gap(cause) => return Ok(Snapshot::gap(*cause)),
                Selection::Rollout(path, id) => (vec![path.clone()], *id),
            },
            SessionLink::Pi { session_dir } => {
                let mut paths = self.paths(session_dir)?;
                // A nonempty listing replaces the single directory exclusion.
                let extra = paths.len().saturating_sub(1);
                row.provider_entries = row.provider_entries.saturating_add(extra);
                paths.retain(|path| path.extension() == Some("jsonl"));
                (paths, None)
            }
            SessionLink::Claude { .. } => {
                let home = self.home().to_owned();
                let link = &request.link;
                let paths = link.candidates(&home, &request.opening, request.created_at, self)?;
                (paths, None)
            }
        };
        let mut snapshot = Snapshot::default();
        let mut main = None;
        let mut children = Vec::new();
        let subagents = match (&request.link, paths.as_slice()) {
            (SessionLink::Claude { .. }, [main]) => self.subagents(main)?,
            _ => Vec::new(),
        };
        let files = paths
            .into_iter()
            .map(|p| (Role::Main, p))
            .chain(subagents.into_iter().map(|p| (Role::Subagent, p)));
        for (role, path) in files {
            let Some(bytes) = self.candidate(&path)? else {
                return Ok(Snapshot::gap(Cause::ReadLimit));
            };
            let body = match self.decode(&path, &bytes) {
                Ok(body) => body,
                Err(cause) => return Ok(Snapshot::gap(cause)),
            };
            match baseline::bound(
                &request.link,
                &request.workspace,
                &request.opening,
                &body,
                pin,
                request.legacy.as_deref(),
            ) {
                Ok(true) if matches!(role, Role::Subagent) => children.push(body),
                Ok(true) if main.is_none() => main = Some(body),
                Ok(false) if matches!(request.link, SessionLink::Pi { .. }) => continue,
                Err(error) => return Ok(Snapshot::gap(Cause::from_error(&error))),
                Ok(_) => return Ok(Snapshot::gap(Cause::AmbiguousTranscript)),
            }
            snapshot.files.push(Payload { role, path, bytes });
        }
        if let Some(main) = main {
            snapshot.normalize(baseline::native(&request.link, &main, &children));
        }
        Ok(snapshot)
    }
}
