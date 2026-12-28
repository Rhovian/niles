use super::archive::{Archive, save_final_pane};
use super::meta::{Generation, WorkerMeta, WorkerTree};
use super::resolve::{action_window, no_live_worker_message};
use super::validation::{validate_id, validate_task_label};
use super::worktree;
use crate::commands::Output;
use crate::mux::{self, TargetState, WindowTarget};
use crate::store::{Lock, Scope};
use crate::util;
use crate::wake::{self, WakeKind};
use anyhow::{Context, Result, bail, ensure};
use camino::{Utf8Path, Utf8PathBuf};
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
            validate_id(&id)?;
            let (_, meta) = super::resolve::live_record(&util::current_dir_utf8()?, &id)?
                .with_context(|| no_live_worker_message(&id))?;
            let outcome = close_worker_once(&id, meta.generation())?;
            print_single_close_outcome(&outcome, output)?;
            Ok(())
        }
        (None, Some(label), false) => close_worker_group(Some(&label), output),
        (None, None, true) => close_worker_group(None, output),
        _ => bail!("use a worker id, --task <label>, or --all"),
    }
}

fn close_worker_group(label: Option<&str>, output: &mut Output<'_>) -> Result<()> {
    if let Some(label) = label {
        validate_task_label(label)?;
    }
    let mut selected = Vec::new();
    for worker in super::snapshot::metadata_snapshot(&util::current_dir_utf8()?)? {
        // An unreadable record cannot be ruled out by label. Report it in either selection.
        if let (Some(label), Some(meta)) = (label, &worker.meta)
            && meta.task_label.as_deref() != Some(label)
        {
            continue;
        }
        let generation = worker.metadata().map(WorkerMeta::generation);
        selected.push((worker.id, generation));
    }
    if selected.is_empty() {
        if let Some(label) = label {
            bail!("no live workers with task label {label}");
        }
        writeln!(output.out, "no live workers")?;
        return Ok(());
    }
    writeln!(
        output.out,
        "workers[{}]{{id,status,archive}}:",
        selected.len()
    )?;
    let mut failures = Vec::new();
    for (id, generation) in selected {
        match generation.and_then(|generation| close_worker_once(&id, generation)) {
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
        let selection = label.map_or_else(|| "--all".to_owned(), |label| format!("--task {label}"));
        bail!(
            "close {selection} failed for {} worker(s): {}",
            failures.len(),
            failures.join(", ")
        )
    }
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

fn close_worker_once(id: &str, expected: Generation) -> Result<WorkerCloseOutcome> {
    close_at(&util::current_dir_utf8()?, id, expected, Lookup::Local)?
        .with_context(|| no_live_worker_message(id))
}

// Keep spawn excluded between the final inventory and the session kill.
pub(crate) fn reserve_empty_session(
    project: &Utf8Path,
    scope: (&dyn mux::Backend, &mux::SessionName),
) -> Result<Lock> {
    let lock = Scope::Project(project).reserve()?;
    for worker in super::snapshot::metadata_snapshot(project)? {
        let unavailable = mux::OwnershipError::WorkerUnavailable;
        let meta = worker.metadata().context(unavailable)?;
        let (server, state, target) =
            action_window(meta, project, &worker.id).context(unavailable)?;
        if super::resolve::in_session(scope, server, &state, &target) {
            ensure!(
                meta.launch_id().is_some() && !matches!(state, TargetState::Unknown { .. }),
                unavailable
            );
            bail!(mux::OwnershipError::StaleWorker);
        }
    }
    Ok(lock)
}

pub(crate) fn close_owned_worker(
    project: &Utf8Path,
    worker: &super::PublishedWorker,
    scope: Option<(&'static dyn mux::Backend, &mux::SessionName)>,
) -> Result<Option<String>> {
    let Some(outcome) = close_at(project, &worker.id, worker.generation, Lookup::Owned(scope))?
    else {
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
    expected: Generation,
    lookup: Lookup<'_>,
) -> Result<Option<WorkerCloseOutcome>> {
    validate_id(id)?;
    let _project_lock = Scope::Project(project).reserve_shared()?;
    let _worker_lock = Scope::Worker(project, id).reserve()?;
    let Some((worker_dir, meta)) = super::resolve::live_record(project, id)? else {
        return Ok(None);
    };
    ensure!(
        expected == meta.generation(),
        anyhow::Error::new(mux::OwnershipError::StaleWorker)
            .context(format!("worker {id} changed before close"))
    );
    let target = match lookup {
        Lookup::Owned(scope) => {
            meta.require_execution()
                .context(mux::OwnershipError::WorkerUnavailable)?;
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
            meta.require_execution()?;
            let server = mux::backend();
            meta.check_socket(server)?;
            mux::local_name(&meta.window)?;
            match WindowTarget::parse(&meta.window) {
                Ok(target) => Ok((server, server.target_state(&target, meta.owner()?)?, target)),
                Err(error) => Err(error.context(format!(
                    "worker {id} metadata has invalid {} window target",
                    server.binary()
                ))),
            }
        }
    };
    let tree = meta
        .tree
        .as_ref()
        .map(|tree| Scope::Tree(tree.path()).reserve().map(|lock| (tree, lock)))
        .transpose()?;
    let archive = Archive::prepare(project, Some(&meta))?;
    let (window, capture) = close_window(target, &meta, &worker_dir, lookup)?;
    let archive_dir = archive.publish(&worker_dir)?;
    let pane = capture.and_then(|text| save_final_pane(&archive_dir, text));
    let tree = match tree {
        Some((WorkerTree::External(_), _)) | None => None,
        Some(_)
            if window.kill_failure().is_some()
                || matches!(window, WindowCloseOutcome::Unknown { .. }) =>
        {
            Some("kept: worker window may still be running".to_owned())
        }
        Some((WorkerTree::Managed(tree), lock)) => Some(
            worktree::retire(project, tree, lock)
                .with_context(|| format!("worker {id} closed but the tree was not retired"))?,
        ),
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
            wake::Writer::open(&status)?.append_on_success(&line, || Ok(()))?;
            return Ok((
                WindowCloseOutcome::Unknown {
                    error: format!("{error:#}"),
                },
                Ok(String::new()),
            ));
        }
    };
    let mut pending = None;
    let window = match state {
        TargetState::Live { pane }
        | TargetState::PaneExited { pane, .. }
        | TargetState::OrphanRecovered { pane, .. } => {
            // Include reports that arrive during capture in the locked capacity check.
            let capture = server.capture_pane(&pane.target(), FINAL_PANE_CAPTURE_LINES);
            let actual = wake::Writer::open(&status)?.append_on_success(&line, || {
                let current = server.target_state(&recorded, meta.owner()?)?;
                ensure!(
                    current.pane().is_some_and(|p| p.id == pane.id),
                    "worker {id} changed during capture, retry close"
                );
                let error = server.close_worker_pane(&pane)?;
                if let (Lookup::Owned(_), Some(error)) = (lookup, &error) {
                    bail!("worker {id} window was not closed: {error}");
                }
                Ok(KilledWindow {
                    target: current.location(&recorded).clone(),
                    error,
                })
            })?;
            let window = if actual.target != recorded {
                WindowCloseOutcome::Recovered { recorded, actual }
            } else {
                WindowCloseOutcome::Recorded(actual)
            };
            return Ok((window, capture));
        }
        TargetState::WindowDead => WindowCloseOutcome::WindowDead,
        TargetState::LaunchPending { ticket } => {
            ensure!(ticket.starts_with(worker_dir), "foreign launch for {id}");
            pending = Some(ticket);
            WindowCloseOutcome::WindowDead
        }
        TargetState::OrphanGone => WindowCloseOutcome::OrphanGone,
        TargetState::Unknown { error } => WindowCloseOutcome::Unknown { error },
    };

    wake::Writer::open(&status)?.append_on_success(&line, || {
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
