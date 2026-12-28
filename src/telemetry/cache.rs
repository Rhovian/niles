use anyhow::{Context, Result};
use camino::Utf8Path;
use chrono::{DateTime, TimeDelta, Utc};

use super::transcript::Opening;
use super::{Buckets, SessionLink, with_transcript};
use crate::store;

/// An inactive session's buckets, read once and stored in its state directory.
///
/// Missing evidence can arrive after close. Only confirmed usage is final.
pub(crate) fn historical_buckets(
    dir: &Utf8Path,
    link: SessionLink,
    workspace: &Utf8Path,
    needle: &Opening,
    created_at: DateTime<Utc>,
) -> Result<Buckets> {
    // Earlier caches can contain a different conversation or a permanent
    // negative result. Never treat them as evidence for this launch.
    let path = dir.join("usage-v2.json");
    if let Some(buckets) = store::read_optional_json(&path)? {
        return Ok(buckets);
    }
    // Codex has no index of failed launches. Back off only for inactive
    // sessions, separately from confirmed counts so a racing miss cannot erase them.
    // https://github.com/openai/codex/blob/rust-v0.172.0/codex-rs/rollout/src/recorder.rs
    let retry = dir.join("codex-retry.json");
    if matches!(link, SessionLink::Codex)
        && store::read_optional_json::<DateTime<Utc>>(&retry)?.is_some_and(|at| at > Utc::now())
    {
        return Ok(Buckets::default());
    }
    let buckets = with_transcript(&link, workspace, needle, created_at, |reader| {
        reader.historical_usage(workspace)
    });
    // with_transcript records errors. Failed scans need the same backoff as misses.
    let Ok(Some(buckets)) = buckets else {
        if matches!(link, SessionLink::Codex) {
            let retry_at = Utc::now()
                .checked_add_signed(TimeDelta::minutes(5))
                .context("retry time overflow")?;
            store::write_json(&retry, &retry_at)?;
        }
        return Ok(Buckets::default());
    };
    store::write_json(&path, &buckets)?;
    Ok(buckets)
}
