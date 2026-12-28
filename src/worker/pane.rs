use super::meta::{Generation, read_meta};
use super::worker_dir;
use crate::agent_window::shell_quote;
use crate::commands::Output;
use crate::harness::operations::{InputDisposition, PermissionAnswer};
use crate::harness::{
    Harness, Prompt,
    acp::{self, Headless},
    native::NativeTui,
};
use crate::mux::{self, WindowTarget};
use crate::store::Scope;
use crate::telemetry::SessionLink;
use crate::wake::{self, FOLLOWUP_STARTED};
use crate::workspace_manifest::setup::SetupSelection;
use crate::{util, wait, watch, worker};
use anyhow::{Context, Result, ensure};
use camino::Utf8PathBuf;
use chrono::Utc;

/// How far back a bare `niles peek` reads.
///
/// A glance at the pane; `--lines 0` captures the whole history.
pub(crate) const DEFAULT_PEEK_LINES: usize = 200;
struct WorkerPane {
    id: String,
    generation: Generation,
    target: WindowTarget,
    /// The workspace the worker belongs to, where its check-in defaults are read.
    project: Utf8PathBuf,
    headless: bool,
    dir: Utf8PathBuf,
}
impl WorkerPane {
    fn harness(&self) -> Result<Harness<'_>> {
        if self.headless {
            Harness::negotiate(Headless::connect(&self.dir)?)
        } else {
            Harness::negotiate(NativeTui {
                target: mux::Target::window(&self.target),
            })
        }
    }
}
pub fn peek(id: String, lines: usize, quiet: bool, output: &mut Output<'_>) -> Result<()> {
    let _reservation = quiet.then(|| reserve(&id)).transpose()?;
    let target = if quiet {
        input_target(id)?
    } else {
        worker_target(id)?
    };
    if target.headless {
        acp::peek(&target.dir, lines, output.out)?;
    } else {
        write!(
            output.out,
            "{}",
            mux::backend().capture_pane(&mux::Target::window(&target.target), lines)?
        )?;
    }
    if quiet {
        if watch::quiet(&target.id)? {
            writeln!(output.err, "quiet: {}", target.id)?;
        } else {
            writeln!(output.err, "quiet: {} (no check-in armed)", target.id)?;
        }
    }
    Ok(())
}

/// Sends a message to a worker pane.
///
/// The wake cursor is advanced first, so the wait that follows this send cannot be satisfied by a
/// status line the worker wrote before the message arrived.
pub fn send(
    checkin: Option<String>,
    id: String,
    message: String,
    selection: Option<&SetupSelection>,
    output: &mut Output<'_>,
) -> Result<String> {
    let target = input_target(id)?;
    // Resolved before anything is delivered — the wake cursor, the paste — so a manifest typo
    // fails a dispatch that has not happened yet rather than one already typed into the pane.
    let cadence = watch::checkin_cadence(&target.project, checkin.as_deref(), selection)?;
    let dir = &target.dir;
    let id = target.id.as_str();
    // Native delivery resolves a reusable window name. Reserve it before
    // validating the generation, without serializing independent senders.
    let reservation = (!target.headless)
        .then(|| Scope::Worker(&util::current_dir_utf8()?, id).reserve_shared())
        .transpose()?;
    // Read before the message is typed: a report that lands while the send is in flight is the
    // worker answering this assignment, and a baseline taken afterwards would swallow it.
    let connect = || Ok((worker::status_log_len(dir)?, target.harness()?));
    let skipped = |line: &str| Ok(writeln!(output.err, "skipped unconsumed wake: {line}")?);
    let (assignment, (armed_len, mut harness)) =
        wait::prepare_send(id, dir, target.generation, skipped, connect)?;
    let dispatched_at = Utc::now();
    // An unreported follow-up stays visible to wait even when check-ins are disabled.
    util::append_line(&wake::status_log_path(dir), FOLLOWUP_STARTED)?;
    drop(assignment);
    let disposition = harness.prompt(Prompt(message))?;
    drop(harness);
    // A message to a worker is an assignment, so the lead arms a check-in with it — the same
    // contract `spawn` writes, and the one thing a worker cannot do for itself.
    let armed = watch::arm_checkin(dir, target.generation, cadence, armed_len, dispatched_at)?;
    drop(reservation);

    if disposition == InputDisposition::Queued {
        writeln!(output.err, "queued: {id}")?;
    }
    writeln!(output.out, "sent: {id}")?;
    match armed {
        Some(delay) => writeln!(output.out, "checkin: {}", watch::describe_delay(delay))?,
        None => writeln!(output.out, "checkin: off")?,
    }
    Ok(target.id)
}

fn reserve(id: &str) -> Result<crate::store::Lock> {
    worker::validate_id(id)?;
    Scope::Worker(&util::current_dir_utf8()?, id).reserve_shared()
}

fn input_target(id: String) -> Result<WorkerPane> {
    let target = worker_target(id)?;
    target.generation.require_launch()?;
    Ok(target)
}

fn worker_target(id: String) -> Result<WorkerPane> {
    let dir = worker_dir(&id)?;
    let meta = read_meta(&dir)?;
    let target = meta.local_window().with_context(|| {
        format!(
            "worker {id} metadata has invalid {} window target",
            mux::backend().binary()
        )
    })?;
    Ok(WorkerPane {
        id,
        generation: meta.generation(),
        target,
        project: meta.project,
        dir,
        headless: matches!(meta.session_link, Some(SessionLink::Acp { .. })),
    })
}

pub(crate) fn cancel(id: String, output: &mut Output<'_>) -> Result<()> {
    let _reservation = reserve(&id)?;
    let target = input_target(id)?;
    target.harness()?.cancel()?;
    writeln!(output.out, "cancel requested: {}", target.id)?;
    Ok(())
}

pub(crate) fn resume(id: String) -> Result<()> {
    worker::validate_id(&id)?;
    let project = util::current_dir_utf8()?;
    let _project = Scope::Project(&project).reserve_shared()?;
    let _worker = Scope::Worker(&project, &id).reserve()?;
    let target = input_target(id)?;
    let meta = read_meta(&target.dir)?;
    if let Some(route) = &meta.route {
        route.authorize(&meta.agent)?;
    }
    if target.headless && mux::backend().can_relaunch(&super::resolve::window_state(&meta)) {
        ensure!(
            acp::capabilities(&target.dir)?.resume,
            "harness does not support resume"
        );
        // Pause liveness checks during relaunch while wait can still deliver and acknowledge wakes.
        let _resume = wait::with_worker_change(&target.dir, || {
            wait::cursor::lock_exclusive(&wait::cursor::resume_lock_path(&target.dir))
        })?;
        mux::backend().launch_worker(
            &target.target,
            meta.agent_dir(),
            &format!("sh {}", shell_quote(meta.launch.as_str())),
            &target.project,
            &target.id,
            mux::WorkerStart::Resume,
        )?;
    } else {
        let mut harness = target.harness()?;
        harness.require_resume()?;
        let session = acp::session(&target.dir)?;
        harness.resume(&session)?;
    }
    println!("resumed: {}", target.id);
    Ok(())
}

pub(crate) fn approve(id: String, request: String, option: Option<String>) -> Result<()> {
    let _reservation = reserve(&id)?;
    let target = input_target(id)?;
    let answer = option.map_or(PermissionAnswer::Cancelled, PermissionAnswer::Selected);
    target.harness()?.answer_permission(&request, answer)
}
