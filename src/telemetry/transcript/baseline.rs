//! One read-only classification per captured launch, before cutover.
//! The caller preserves original cache bytes independently of this result.
pub(crate) use super::codex::{Pin, earliest};
pub(crate) use super::discovery::{Lookup, codex_opening};
use super::{
    Opening, SessionLink,
    discovery::{self, Evidence},
};
use crate::{
    diagnostics::Cause,
    telemetry::{self, Buckets, Usage},
};
use anyhow::{Result, ensure};
use camino::Utf8Path;
use serde::Serialize;
use std::{iter, str};
use uuid::Uuid;

/// No legacy cache carries an independently verifiable launch identity.
pub(crate) enum Prior {
    Cache(Buckets),
    Unbound,
    Absent,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "status", content = "value", rename_all = "snake_case")]
pub(crate) enum Classification {
    Retained(Buckets),
    Recalculated(Buckets),
    Ambiguous,
    Gap(Cause),
}

pub(crate) fn journal(bytes: &[u8]) -> Result<Option<Usage>> {
    telemetry::complete_journal(telemetry::parse_acp_usage(str::from_utf8(bytes)?)?)
}

pub(crate) fn classify(prior: &Prior, verified: Option<Buckets>) -> Classification {
    use Classification::{Ambiguous, Gap, Recalculated, Retained};
    match verified {
        // A bare cache can supply totals only when independent launch evidence
        // reproduces every time bucket. Matching the grand total is insufficient.
        Some(buckets) if buckets.iter().next().is_none() => Gap(Cause::NotFound),
        Some(buckets) if matches!(prior, Prior::Cache(saved) if *saved == buckets) => {
            Retained(buckets)
        }
        Some(buckets) => Recalculated(buckets),
        None if matches!(prior, Prior::Absent) => Gap(Cause::NotFound),
        None => Ambiguous,
    }
}

impl SessionLink {
    pub(crate) fn valid_for(&self, root: &Utf8Path) -> bool {
        match self {
            Self::Pi { session_dir } => *session_dir == root.join("pi"),
            Self::Acp { dir } => dir == root,
            Self::Claude { session_id } => {
                Utf8Path::new(session_id).file_name() == Some(session_id.as_str())
            }
            Self::Codex => true,
        }
    }
}

pub(crate) fn native(link: &SessionLink, main: &str, children: &[String]) -> Result<Option<Usage>> {
    for body in iter::once(main).chain(children.iter().map(String::as_str)) {
        ensure!(
            body.is_empty() || body.ends_with('\n'),
            super::TranscriptIssue::Incomplete
        );
    }
    Ok(telemetry::session(link.family(), main, children)?.usage)
}

pub(crate) fn bound(
    link: &SessionLink,
    workspace: &Utf8Path,
    opening: &Opening,
    body: &str,
    pin: Option<Uuid>,
    legacy: Option<&str>,
) -> Result<bool> {
    let evidence = discovery::identify(
        body.as_bytes(),
        link,
        workspace,
        opening,
        discovery::Lookup::Captured { brief: legacy },
    )?;
    Ok(match evidence {
        Some(Evidence::Thread(id)) => pin.is_none_or(|saved| saved == id),
        Some(Evidence::Opening) => pin.is_none(),
        Some(Evidence::Directory) | None => false,
    })
}
