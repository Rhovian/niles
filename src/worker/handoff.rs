use super::{meta, validate_id};
use crate::store::{self, Lock, Scope};
use crate::telemetry::transcript::{self, History, Opening, TranscriptReader};
use crate::{agents, util};
use anyhow::{Context, Result, ensure};
use camino::Utf8Path;
use std::io;

pub(super) fn prepare(
    project: &Utf8Path,
    id: &str,
    target_family: &str,
) -> Result<(Lock, History)> {
    validate_id(id)?;
    let source = Scope::Worker(project, id).reserve()?;
    let dir = store::worker_location(project, id)?
        .with_context(|| format!("unknown worker id '{id}'"))?;
    let meta = meta::read_meta(&dir)?;
    ensure!(
        meta.brief == dir.join("brief.md"),
        "source metadata does not match this workspace and worker"
    );
    let (family, _) = agents::recorded_model(&meta.agent)?;
    ensure!(
        family != target_family,
        "handoff requires a different agent family"
    );
    let link = meta
        .session_link
        .as_ref()
        .context("worker has no transcript link")?;
    let brief = io::read_to_string(util::open_regular_file(&meta.brief)?)?;
    let brief = brief.trim_end_matches('\n');
    let header = brief
        .split_once("\n## Task\n\n")
        .context("invalid source brief")?
        .0;
    let report = format!(
        "report_file: {}",
        util::escape_controls(dir.join(meta.report_path()?).as_str())
    );
    ensure!(
        header.lines().any(|line| line == report)
            && meta
                .launch_id()
                .is_none_or(|id| transcript::matches_generation(header, id)),
        "source brief does not match this worker"
    );
    link.check_worker(&dir, header)?;
    let opening = Opening::Worker(meta.launch_id(), dir.clone());
    let reader = TranscriptReader::open(link, meta.agent_dir(), &opening, meta.created_at)?
        .context("source transcript is unavailable")?;
    Ok((source, reader.handoff(id, family, brief)?))
}
