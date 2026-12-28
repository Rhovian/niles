//! One read-only classification per captured launch, before cutover.
//! The caller preserves original cache bytes independently of this result.
use super::TranscriptIssue;
use crate::{
    diagnostics::Cause,
    telemetry::{self, Buckets},
};
use anyhow::Result;
use serde::Serialize;
use std::str;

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

pub(crate) fn journal(bytes: &[u8]) -> Result<Option<Buckets>> {
    telemetry::complete_acp_usage(telemetry::parse_acp_usage(str::from_utf8(bytes)?)?)
}

pub(crate) fn classify(prior: Prior, verified: Result<Option<Buckets>>) -> Classification {
    use Classification::{Ambiguous, Gap, Recalculated, Retained};
    match verified {
        // A bare cache can supply totals only when independent launch evidence
        // reproduces every time bucket. Matching the grand total is insufficient.
        Ok(Some(buckets)) if buckets.iter().next().is_none() => Gap(Cause::NotFound),
        Ok(Some(buckets)) if matches!(prior, Prior::Cache(ref saved) if *saved == buckets) => {
            Retained(buckets)
        }
        Ok(Some(buckets)) => Recalculated(buckets),
        Ok(None) if matches!(prior, Prior::Absent) => Gap(Cause::NotFound),
        Ok(None) => Ambiguous,
        Err(error) if error.is::<TranscriptIssue>() => Ambiguous,
        Err(error) => Gap(Cause::from_error(&error)),
    }
}
