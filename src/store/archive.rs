use anyhow::Result;
use camino::{Utf8Path, Utf8PathBuf};
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::paths::archive_dir;
use crate::util::{dated_directories, parse_timestamp_id};

// Reserve "-<16 hex digits>.<25-byte stamp>.<32-byte UUID>" within NAME_MAX.
// The hash prefix is outside the worker ID alphabet.
pub(crate) fn archive_key(id: &str) -> String {
    if id.len() <= 179 {
        id.to_owned()
    } else {
        format!("@{}", hex::encode(Sha256::digest(id)))
    }
}

pub(crate) struct ArchiveName<'a> {
    pub(crate) key: &'a str,
    pub(crate) time: DateTime<Utc>,
    sequence: u64,
}

impl<'a> ArchiveName<'a> {
    pub(crate) fn hashed_key(&self) -> bool {
        self.key.strip_prefix('@').is_some_and(|hash| {
            hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
    }

    // chrono 0.4.45 NaiveDateTime::parse_from_str parses the timestamp only.
    // Pre-sequence archives sort by time within sequence zero.
    pub(crate) fn parse(name: &'a str) -> Option<Self> {
        let (key, suffix) = name.rsplit_once('-')?;
        let (sequence, stamp) = match suffix.split_once('.') {
            None => (0, suffix),
            Some((order, rest)) => {
                let (stamp, generation) = rest.split_once('.')?;
                if order.len() != 16 || Uuid::try_parse(generation).is_err() {
                    return None;
                }
                let Ok(order) = u64::from_str_radix(order, 16) else {
                    return None;
                };
                (order, stamp)
            }
        };
        Some(Self {
            key,
            sequence,
            time: parse_timestamp_id(stamp)?,
        })
    }
}

pub(crate) fn latest_worker_archive(
    workspace: &Utf8Path,
    worker: &str,
) -> Result<Option<(u64, Utf8PathBuf)>> {
    let key = archive_key(worker);
    let archives = dated_directories(&archive_dir(workspace)?, |name| {
        let archive = ArchiveName::parse(name)?;
        (archive.key == worker || archive.key == key).then_some((archive.sequence, archive.time))
    })?;
    Ok(archives
        .into_iter()
        .max()
        .map(|((order, _), path)| (order, path)))
}

/// Every archived worker directory, with the time it was archived.
pub(crate) fn worker_archives(workspace: &Utf8Path) -> Result<Vec<(DateTime<Utc>, Utf8PathBuf)>> {
    dated_directories(&archive_dir(workspace)?, |name| {
        Some(ArchiveName::parse(name)?.time)
    })
}
