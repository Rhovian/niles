use crate::mux::{self, PaneState, Target};
use crate::{session, store, util};
use anyhow::{Context, Result, bail, ensure};
use camino::Utf8Path;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs, io};

/// An observation is pruning evidence for one exact publication, never a session end.
#[derive(Deserialize, Serialize)]
struct Inactivity {
    observed_at: DateTime<Utc>,
    publication: String,
}

enum Decision {
    Keep,
    Remove,
    Observe(Inactivity),
    Reset,
}

pub(super) fn prune(
    workspace: &Utf8Path,
    now: DateTime<Utc>,
    cutoff: DateTime<Utc>,
    apply: bool,
) -> Result<()> {
    for dir in session::session_dirs(workspace)?.rev() {
        let dir = dir?;
        let Some(start) = dir.file_name().and_then(util::parse_timestamp_id) else {
            continue;
        };
        let _guard = match session::inactive_guard(&dir) {
            Ok(Some(guard)) => guard,
            Ok(None) => {
                eprintln!("keeping {dir}: lead runner holds the lock");
                continue;
            }
            Err(error) => {
                eprintln!("keeping {dir}: {error:#}");
                continue;
            }
        };
        let marker = dir.join("inactive.json");
        match inspect(workspace, &dir, &marker, start, now, cutoff) {
            Ok(Decision::Keep) => {}
            Ok(Decision::Remove) => super::remove_directory(&dir, apply)?,
            Ok(Decision::Observe(observation)) => {
                if apply {
                    store::write_json(&marker, &observation)?;
                }
                let action = if apply { "recorded" } else { "would record" };
                eprintln!("keeping {dir}: {action} inactivity");
            }
            Ok(Decision::Reset) => {
                if apply {
                    fs::remove_file(&marker)
                        .with_context(|| format!("failed to remove {marker}"))?;
                }
                let action = if apply { "reset" } else { "would reset" };
                eprintln!("keeping {dir}: live pane, {action} inactivity observation");
            }
            Err(error) => eprintln!("keeping {dir}: {error:#}"),
        }
    }
    Ok(())
}

fn inspect(
    workspace: &Utf8Path,
    dir: &Utf8Path,
    marker: &Utf8Path,
    start: DateTime<Utc>,
    now: DateTime<Utc>,
    cutoff: DateTime<Utc>,
) -> Result<Decision> {
    if !regular(&dir.join("session.json"))? {
        let brief = dir.join("lead.md");
        ensure!(
            regular(&brief)? && util::read_dir_utf8_paths(dir)? == [brief],
            "unconfirmed start"
        );
        return Ok(expiry(start, cutoff));
    }
    let (meta, source) =
        session::read_historical(workspace, dir)?.context("lead metadata vanished")?;
    ensure!(
        meta.workspace == workspace && meta.brief == dir.join("lead.md"),
        "inconsistent lead paths"
    );
    ensure!(start <= now && meta.created_at <= now, "future lead start");
    if let Some(end) = meta.ended_at {
        ensure!(
            end >= meta.created_at && end >= start && end <= now,
            "inconsistent end time"
        );
        return Ok(expiry(end, cutoff));
    }
    let pane = meta
        .lead_pane
        .as_deref()
        .context("unknown end and no recorded pane")?;
    let socket = meta.mux_socket.as_deref();
    ensure!(
        mux::has_recorded_connection(pane, socket),
        "unknown pane owner"
    );
    let server = mux::owner(pane, socket)?;
    let target = Target::pane_on(server, pane)?;
    let publication = hex::encode(Sha256::digest(source.as_bytes()));
    let prior = if regular(marker)? {
        let saved: Inactivity =
            store::read_optional_json(marker)?.context("inactivity observation vanished")?;
        ensure!(
            saved.publication == publication
                && saved.observed_at >= meta.created_at.max(start)
                && saved.observed_at <= now,
            "inconsistent inactivity observation"
        );
        Some(saved.observed_at)
    } else {
        None
    };
    match server.pane_state(&target)? {
        PaneState::Live if prior.is_some() => Ok(Decision::Reset),
        PaneState::Live => bail!("live pane"),
        PaneState::Missing | PaneState::Unknown => bail!("pane exit unconfirmed"),
        PaneState::Exited => match prior {
            None => Ok(Decision::Observe(Inactivity {
                observed_at: now,
                publication,
            })),
            Some(at) => {
                let floor = now
                    .checked_sub_signed(Duration::days(90))
                    .context("invalid inactivity cutoff")?;
                Ok(expiry(at, cutoff.min(floor)))
            }
        },
    }
}

fn expiry(at: DateTime<Utc>, cutoff: DateTime<Utc>) -> Decision {
    if at < cutoff {
        Decision::Remove
    } else {
        Decision::Keep
    }
}

fn regular(path: &Utf8Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(info) => {
            ensure!(info.is_file(), "not a regular file: {path}");
            Ok(true)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("failed to inspect {path}")),
    }
}
