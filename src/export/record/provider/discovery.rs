use super::{
    Catalog, Opening, Pending, Record, Selection, Source,
    baseline::{self, Pin},
    source,
};
use crate::{diagnostics::Cause, telemetry::SessionLink};
use anyhow::Result;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

impl Source {
    pub(super) fn discover(&mut self, rows: &mut [Record]) -> Result<BTreeSet<usize>> {
        let mut owners = BTreeMap::new();
        let mut duplicates = BTreeSet::new();
        let mut claim = |index, key| {
            if let Some(first) = owners.insert(key, index)
                && first != index
            {
                duplicates.extend([first, index]);
            }
        };
        let mut scans = Vec::new();
        let home = self.home().to_owned();
        for (index, row) in rows.iter_mut().enumerate() {
            if let Some(id) = &row.launch_id {
                claim(index, format!("launch:{id}"));
            }
            let Some(request) = &mut row.pending else {
                continue;
            };
            if let Opening::Lead(dir) = &request.opening {
                claim(index, format!("lead:{dir}"));
            }
            match &request.link {
                SessionLink::Claude { session_id } => claim(index, format!("claude:{session_id}")),
                SessionLink::Pi { .. } => {
                    if let (Opening::Worker(None, dir), Some(brief)) =
                        (&request.opening, &request.legacy)
                    {
                        claim(
                            index,
                            format!("pi:{dir}:{}", hex::encode(Sha256::digest(brief))),
                        );
                    }
                }
                SessionLink::Codex => {
                    request.selection = match self.pinned(request) {
                        Ok(pin) => pin,
                        Err(error) => Selection::Gap(source::optional(error)?),
                    };
                    if let Selection::Rollout(_, Some(id)) = request.selection {
                        claim(index, format!("thread:{id}"));
                    } else if matches!(request.selection, Selection::Missing) {
                        let cutoff = baseline::earliest(&home, request.created_at)?;
                        scans.push((index, cutoff, request));
                    }
                }
                SessionLink::Acp { .. } => (),
            }
        }
        // Scan each opening once. A failed probe prevents every eligible
        // unpinned launch from proving uniqueness, even after an earlier match.
        let Some((_, _, first)) = scans.iter().min_by_key(|(_, _, r)| r.created_at) else {
            return Ok(duplicates);
        };
        let paths = match first
            .link
            .candidates(&home, &first.opening, first.created_at, self)
        {
            Ok(paths) => paths,
            Err(error) => {
                let cause = source::optional(error)?;
                for (_, _, r) in scans {
                    r.selection = Selection::Gap(cause);
                }
                return Ok(duplicates);
            }
        };
        for path in paths {
            let header = match self.prefix(&path, |reader| {
                Ok(baseline::codex_opening(
                    reader,
                    baseline::Lookup::Captured { brief: None },
                ))
            }) {
                Ok(Some(Ok(Some(header)))) => Ok(header),
                Ok(Some(Ok(None))) => continue,
                Ok(Some(Err(error))) => Err(Cause::from_error(&error)),
                Ok(None) => Err(Cause::ReadLimit),
                Err(error) => Err(source::optional(error)?),
            };
            for (index, cutoff, request) in &mut scans {
                if path < *cutoff {
                    continue;
                }
                let header = match &header {
                    Ok(header) => header,
                    Err(cause) => {
                        request.selection = Selection::Gap(*cause);
                        continue;
                    }
                };
                if header.matches(&request.workspace, &request.opening) {
                    if let Some(thread) = header.thread {
                        claim(*index, format!("thread:{thread}"));
                    }
                    request.selection = match request.selection {
                        Selection::Missing => Selection::Rollout(path.clone(), header.thread),
                        Selection::Gap(reason) => Selection::Gap(reason),
                        Selection::Rollout(..) => Selection::Gap(Cause::AmbiguousTranscript),
                    };
                }
            }
        }
        Ok(duplicates)
    }

    fn pinned(&mut self, request: &Pending) -> Result<Selection> {
        let Some(location) = Pin::location(&request.opening, &request.dir) else {
            return Ok(Selection::Missing);
        };
        if !self.present(&location)? {
            return Ok(Selection::Missing);
        }
        let Some(bytes) = self.usage_input(&location)? else {
            return Ok(Selection::Gap(Cause::ReadLimit));
        };
        let pin: Pin = serde_json::from_slice(&bytes)?;
        let Ok(plain) = pin.plain(self.home()) else {
            return Ok(Selection::Gap(Cause::InvalidJson));
        };
        let path = if self.present(&plain)? {
            plain
        } else {
            plain.with_extension("jsonl.zst")
        };
        Ok(Selection::Rollout(path, Some(pin.id)))
    }
}
