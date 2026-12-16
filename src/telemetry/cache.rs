use anyhow::Result;
use camino::Utf8Path;
use chrono::{DateTime, Utc};

use super::{Buckets, SessionLink, read_acp_usage, read_session};
use crate::store;

/// A closed session's buckets, read once and stored in its state directory.
///
/// A session whose transcript is gone stores empty buckets, so it is not searched for again.
pub(crate) fn closed_buckets(
    dir: &Utf8Path,
    moved_from: Option<&Utf8Path>,
    mut link: SessionLink,
    workspace: &Utf8Path,
    needle: &Utf8Path,
    created_at: DateTime<Utc>,
) -> Result<Buckets> {
    // A worker-local Pi transcript moves with its directory. Older caches can hold
    // counts from a replacement worker, so only reuse buckets keyed to the archive.
    let path = if let (Some(live), SessionLink::Pi { session_dir }) = (moved_from, &mut link)
        && let Ok(relative) = session_dir.strip_prefix(live)
    {
        *session_dir = dir.join(relative);
        dir.join("pi-usage.json")
    } else {
        dir.join("usage.json")
    };
    if let Some(buckets) = store::read_optional_json(&path)? {
        return Ok(buckets);
    }
    // Closing moves the ACP journal. The recorded live path can belong to a replacement.
    let usage = if matches!(link, SessionLink::Acp { .. }) {
        match read_acp_usage(dir) {
            Ok(usage) => usage,
            Err(err) => {
                eprintln!("{dir} ACP usage unavailable: {err:#}");
                return Ok(Buckets::default()); // Allow a repaired journal to be read next time.
            }
        }
    } else {
        read_session(&link, workspace, needle, created_at)?.and_then(|record| record.usage)
    };
    let buckets = usage.map_or_else(Buckets::default, |usage| usage.buckets);
    store::write_json(&path, &buckets)?;
    Ok(buckets)
}
