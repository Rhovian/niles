use super::archive::{archive_worker_dir, save_final_pane};
use super::meta::{WorkerMeta, meta_path, read_meta_if_exists};
use super::resolve::{action_window, no_live_worker_message};
use super::validation::{validate_id, validate_task_label};
use super::worktree;
use crate::commands::Output;
use crate::mux::{self, TargetState, WindowTarget};
use crate::store::{self, Scope};
use crate::util;
use crate::wake::{self, WakeKind};
use anyhow::{Context, Result, bail, ensure};
use camino::{Utf8Path, Utf8PathBuf};
use chrono::Utc;
use std::{fs, io};

const FINAL_PANE_CAPTURE_LINES: usize = 2000;

struct WorkerCloseOutcome {
    id: String,
    archive_dir: Utf8PathBuf,
    pane: Result<Option<Utf8PathBuf>>,
    tree: Option<String>,
    window: WindowCloseOutcome,
}

struct KilledWindow {
    target: WindowTarget,
    error: Option<String>,
}

enum WindowCloseOutcome {
    Recorded(KilledWindow),
    Recovered {
        recorded: WindowTarget,
        actual: KilledWindow,
    },
    WindowDead,
    OrphanGone,
    Unknown {
        error: String,
    },
}

/// Tear down spawned workers. Keep the reporting path until the backend
/// permits archival, including its recovery rules for missing windows.
pub fn worker_close(
    id: Option<String>,
    task_label: Option<String>,
    all: bool,
    output: &mut Output<'_>,
) -> Result<()> {
    match (id, task_label, all) {
        (Some(id), None, false) => {
            let outcome = close_worker_once(&id)?;
            print_single_close_outcome(&outcome, output)?;
            Ok(())
        }
        (None, Some(label), false) => close_workers_by_task(&label, output),
        (None, None, true) => close_all_workers(output),
        _ => bail!("use a worker id, --task <label>, or --all"),
    }
}

fn close_workers_by_task(label: &str, output: &mut Output<'_>) -> Result<()> {
    validate_task_label(label)?;
    let selection = select_worker_ids_by_task(label)?;
    if selection.ids.is_empty() && selection.unreadable.is_empty() {
        bail!("no live workers with task label {label}");
    }
    close_worker_group(
        format!("--task {label}"),
        selection.ids,
        selection.unreadable,
        output,
    )
}

fn close_all_workers(output: &mut Output<'_>) -> Result<()> {
    let ids = close_all_worker_ids()?;
    if ids.is_empty() {
        writeln!(output.out, "no live workers")?;
        return Ok(());
    }
    close_worker_group("--all".to_owned(), ids, Vec::new(), output)
}

struct WorkerCloseSelection {
    ids: Vec<String>,
    /// Workers whose `meta.json` could not be read at all. They cannot be matched or skipped by
    /// label, and niles cannot reach them (the target lives only in `meta.json`), so they are
    /// surfaced for manual removal rather than treated as outside the requested task label.
    unreadable: Vec<(String, String)>,
}

#[expect(
    clippy::arithmetic_side_effects,
    reason = "both counts come from owned, nonzero-sized vectors"
)]
fn close_worker_group(
    selection: String,
    ids: Vec<String>,
    selection_failures: Vec<(String, String)>,
    output: &mut Output<'_>,
) -> Result<()> {
    writeln!(
        output.out,
        "workers[{}]{{id,status,archive}}:",
        ids.len() + selection_failures.len()
    )?;

    let mut failures = Vec::new();
    for (id, err) in selection_failures {
        writeln!(output.out, "  {id},failed,-")?;
        writeln!(output.err, "worker {id} close failed: {err}")?;
        failures.push(id);
    }
    for id in ids {
        match close_worker_once(&id) {
            Ok(outcome) => print_group_close_success(&outcome, output)?,
            Err(err) => {
                writeln!(output.out, "  {id},failed,-")?;
                writeln!(output.err, "worker {id} close failed: {err:#}")?;
                failures.push(id);
            }
        }
    }

    if failures.is_empty() {
        Ok(())
    } else {
        bail!(
            "close {selection} failed for {} worker(s): {}",
            failures.len(),
            failures.join(", ")
        )
    }
}

fn select_worker_ids_by_task(label: &str) -> Result<WorkerCloseSelection> {
    let mut ids = Vec::new();
    let mut unreadable = Vec::new();
    for entry in store::worker_locations(&util::current_dir_utf8()?)? {
        match read_meta_if_exists(&entry.worker_dir) {
            Ok(Some(meta)) if meta.task_label.as_deref() == Some(label) => ids.push(entry.id),
            Ok(_) => {}
            // An unreadable worker carries no label, so it can neither match nor be skipped by
            // `label`; it is kept apart and surfaced for manual removal.
            Err(err) => unreadable.push((entry.id, format!("{err:#}"))),
        }
    }
    Ok(WorkerCloseSelection { ids, unreadable })
}

fn print_single_close_outcome(outcome: &WorkerCloseOutcome, output: &mut Output<'_>) -> Result<()> {
    match &outcome.pane {
        Ok(Some(path)) => writeln!(output.out, "pane: {path}")?,
        Ok(None) => {}
        Err(err) => writeln!(
            output.out,
            "pane not captured for worker {}: {err}",
            outcome.id
        )?,
    }
    print_window_close_detail(outcome, output)?;
    if let Some(tree) = &outcome.tree {
        writeln!(output.out, "tree: {tree}")?;
    }
    writeln!(output.out, "archive: {}", outcome.archive_dir)?;
    writeln!(output.out, "closed: {}", outcome.id)?;
    Ok(())
}

fn print_group_close_success(outcome: &WorkerCloseOutcome, output: &mut Output<'_>) -> Result<()> {
    writeln!(
        output.out,
        "  {},closed,{}",
        outcome.id, outcome.archive_dir
    )?;
    if let Err(err) = &outcome.pane {
        writeln!(output.out, "  {},pane-not-captured,{err}", outcome.id)?;
    }
    if let Some((_, err)) = outcome.window.kill_failure() {
        writeln!(output.out, "  {},window-not-closed,{err}", outcome.id)?;
    }
    if let Some(state) = outcome.window.state() {
        writeln!(output.out, "  {},window-state,{state}", outcome.id)?;
    }
    if let Some(tree) = &outcome.tree {
        writeln!(output.out, "  {},tree,{tree}", outcome.id)?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Lookup<'a> {
    Local,
    Owned(Option<(&'static dyn mux::Backend, &'a mux::SessionName)>),
}

fn close_worker_once(id: &str) -> Result<WorkerCloseOutcome> {
    close_at(&util::current_dir_utf8()?, id, Lookup::Local)?
        .with_context(|| no_live_worker_message(id))
}

pub(crate) fn close_owned_worker(
    project: &Utf8Path,
    id: &str,
    scope: Option<(&'static dyn mux::Backend, &mux::SessionName)>,
) -> Result<Option<String>> {
    if validate_id(id).is_err() {
        return Ok(None);
    }
    let Some(outcome) = close_at(project, id, Lookup::Owned(scope))? else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    print_single_close_outcome(
        &outcome,
        &mut Output {
            out: &mut bytes,
            err: &mut io::stderr(),
        },
    )?;
    Ok(Some(
        String::from_utf8(bytes)?
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
    ))
}

fn close_at(
    project: &Utf8Path,
    id: &str,
    lookup: Lookup<'_>,
) -> Result<Option<WorkerCloseOutcome>> {
    validate_id(id)?;
    let _project_lock = Scope::Project(project).reserve()?;
    let _worker_lock = Scope::Worker(project, id).reserve()?;
    let Some(worker_dir) = store::worker_location(project, id)? else {
        return Ok(None);
    };
    let Some(meta) = read_meta_if_exists(&worker_dir)? else {
        return Ok(None);
    };
    let target = match lookup {
        Lookup::Owned(scope) => {
            let (server, state, target) =
                action_window(&meta, project, id).context(mux::OwnershipError::Unavailable)?;
            if let Some(scope) = scope
                && !super::resolve::in_session(scope, server, &state, &target)
            {
                return Ok(None);
            }
            if let TargetState::Unknown { error } = &state {
                return Err(anyhow::anyhow!("worker {id}: {error}")
                    .context(mux::OwnershipError::Unavailable));
            }
            Ok((server, state, target))
        }
        Lookup::Local => {
            let server = mux::backend();
            meta.check_local_socket()?;
            mux::local_name(&meta.window)?;
            match WindowTarget::parse(&meta.window) {
                Ok(target) => Ok((
                    server,
                    server.target_state(&target, &meta.project, id)?,
                    target,
                )),
                Err(error) => Err(error.context(format!(
                    "worker {id} metadata has invalid {} window target",
                    server.binary()
                ))),
            }
        }
    };
    let tree = meta
        .tree
        .as_deref()
        .map(|tree| Scope::Tree(tree).reserve().map(|lock| (tree, lock)))
        .transpose()?;
    let (window, capture) = close_window(target, &meta, &worker_dir, lookup)?;
    let finished_at = Utc::now();
    let archive_dir = archive_worker_dir(project, id, &worker_dir, finished_at)?;
    let pane = capture.and_then(|text| save_final_pane(&archive_dir, text));
    let tree = match tree {
        Some(_)
            if window.kill_failure().is_some()
                || matches!(window, WindowCloseOutcome::Unknown { .. }) =>
        {
            Some("kept: worker window may still be running".to_owned())
        }
        Some((tree, lock)) => worktree::retire(&meta.project, tree, lock)
            .with_context(|| format!("worker {id} closed but the tree was not retired"))?,
        None => None,
    };
    Ok(Some(WorkerCloseOutcome {
        id: id.to_owned(),
        archive_dir,
        pane,
        tree,
        window,
    }))
}

fn close_window(
    resolved: Result<(&dyn mux::Backend, TargetState, WindowTarget)>,
    meta: &WorkerMeta,
    worker_dir: &Utf8Path,
    lookup: Lookup<'_>,
) -> Result<(WindowCloseOutcome, Result<String>)> {
    let id = &meta.id;
    let status = wake::status_log_path(worker_dir);
    let line = wake::line(WakeKind::Closed, id);
    let (server, state, recorded) = match resolved {
        Ok(target) => target,
        Err(error) => {
            util::append_on_success(&status, &line, || Ok(()))?;
            return Ok((
                WindowCloseOutcome::Unknown {
                    error: format!("{error:#}"),
                },
                Ok(String::new()),
            ));
        }
    };
    let kill = |target, recovered_from| {
        // Include reports that arrive during capture in the locked capacity check.
        let capture = server.capture_pane(&mux::Target::window(&target), FINAL_PANE_CAPTURE_LINES);
        let error = util::append_on_success(&status, &line, || {
            let error = server.close_worker_window(&target)?;
            if let (Lookup::Owned(_), Some(error)) = (lookup, &error) {
                bail!("worker {id} window was not closed: {error}");
            }
            Ok(error)
        })?;
        let actual = KilledWindow { target, error };
        let window = match recovered_from {
            Some(recorded) => WindowCloseOutcome::Recovered { recorded, actual },
            None => WindowCloseOutcome::Recorded(actual),
        };
        Ok((window, capture))
    };
    let mut pending = None;
    let window = match state {
        TargetState::Live | TargetState::PaneExited => return kill(recorded, None),
        TargetState::OrphanRecovered { actual } => return kill(actual, Some(recorded)),
        TargetState::WindowDead => WindowCloseOutcome::WindowDead,
        TargetState::LaunchPending { ticket } => {
            ensure!(ticket.starts_with(worker_dir), "foreign launch for {id}");
            pending = Some(ticket);
            WindowCloseOutcome::WindowDead
        }
        TargetState::OrphanGone => WindowCloseOutcome::OrphanGone,
        TargetState::Unknown { error } => WindowCloseOutcome::Unknown { error },
    };

    util::append_on_success(&status, &line, || {
        if let Some(ticket) = pending {
            fs::remove_dir(ticket).with_context(|| {
                format!("could not cancel pending launch for {id}, retry close")
            })?;
        }
        Ok(())
    })?;
    Ok((window, Ok(String::new())))
}

fn print_window_close_detail(outcome: &WorkerCloseOutcome, output: &mut Output<'_>) -> Result<()> {
    if let Some((target, err)) = outcome.window.kill_failure() {
        writeln!(output.out, "window {} not closed: {err}", target.render())?;
        return Ok(());
    }

    match &outcome.window {
        WindowCloseOutcome::Recorded(killed) => {
            writeln!(output.out, "closed window: {}", killed.target.window())?;
        }
        WindowCloseOutcome::Recovered { recorded, actual } => {
            writeln!(output.out, "closed window: {}", actual.target)?;
            writeln!(
                output.out,
                "window state: orphan-recovered:{recorded}->{}",
                actual.target
            )?;
        }
        WindowCloseOutcome::WindowDead => writeln!(output.out, "window state: window-dead")?,
        WindowCloseOutcome::OrphanGone => writeln!(output.out, "window state: orphan-gone")?,
        WindowCloseOutcome::Unknown { error } => {
            writeln!(output.out, "window state: unknown:{error}")?;
        }
    }
    Ok(())
}

impl WindowCloseOutcome {
    fn kill_failure(&self) -> Option<(&WindowTarget, &str)> {
        match self {
            Self::Recorded(actual) | Self::Recovered { actual, .. } => {
                actual.error.as_deref().map(|err| (&actual.target, err))
            }
            Self::WindowDead | Self::OrphanGone | Self::Unknown { .. } => None,
        }
    }

    fn state(&self) -> Option<String> {
        match self {
            Self::Recorded(_) => None,
            Self::Recovered { actual, .. } => Some(format!("orphan-recovered:{}", actual.target)),
            Self::WindowDead => Some("window-dead".to_owned()),
            Self::OrphanGone => Some("orphan-gone".to_owned()),
            Self::Unknown { error } => Some(format!("unknown:{error}")),
        }
    }
}

fn close_all_worker_ids() -> Result<Vec<String>> {
    Ok(store::worker_locations(&util::current_dir_utf8()?)?
        .into_iter()
        .filter(|entry| meta_path(&entry.worker_dir).exists())
        .map(|entry| entry.id)
        .collect())
}
