use super::archive::Archive;
use super::meta::{LaunchIdentity, LaunchPhase, WorkerMeta, report_path, write_meta};
use super::resolve::live_record;
use super::snapshot::status_log_len;
use super::validation::{validate_id, validate_task_label};
use super::worktree::{self, SpawnTree};
use crate::commands::Output;
use crate::harness::{Launch, LaunchArgs};
use crate::mux;
use crate::provenance::{Provenance, Selection};
use crate::skills::{self, SkillName};
use crate::store::{self, Scope, atomic_write};
use crate::telemetry::transcript::History;
use crate::util::{current_dir_utf8, escape_controls, find_on_path, remove_dir_all_if_exists};
use crate::wait::cursor;
use crate::workspace_manifest::{Tier, setup::SetupSelection};
use crate::{agent_window, agents, telemetry, wake, watch, workspace_manifest};
use anyhow::{Context, Result, bail};
use camino::Utf8Path;
use chrono::Utc;
use std::fs;
use std::os::unix::fs::OpenOptionsExt;
use uuid::Uuid;

const UNLABELED_TASK_LABEL: &str = "-";

pub struct Assignment {
    pub launch: LaunchArgs,
    pub skill: SkillName,
    pub with: Vec<SkillName>,
    pub tier: Option<Tier>,
}

pub struct SpawnTask {
    pub label: Option<String>,
    pub text: String,
    pub handoff_from: Option<String>,
    pub checkin: Option<String>,
}

pub(crate) struct Spawned {
    pub(crate) id: String,
    pub(crate) task_label: Option<String>,
    pub(crate) checkin_armed: bool,
}

pub fn spawn(
    id: String,
    assignment: Assignment,
    agent: Option<String>,
    task: SpawnTask,
    target_tree: Option<SpawnTree>,
    selection: Option<&SetupSelection>,
    output: &mut Output<'_>,
) -> Result<Spawned> {
    let skill = assignment.skill.clone();
    let tier = assignment.tier;
    validate_id(&id)?;
    if let Some(label) = &task.label {
        validate_task_label(label)?;
    }
    let project = current_dir_utf8()?;
    let _project_lock = Scope::Project(&project).reserve_shared()?;
    let _worker_lock = Scope::Worker(&project, &id).reserve()?;
    super::quarantine::ensure_available(&project, &id)?;

    let manifest_path = workspace_manifest::manifest_path(&project, selection)?;
    let manifest = workspace_manifest::load(&project, selection).with_context(|| {
        format!(
            "cannot resolve agent for skill '{}' from {manifest_path}",
            skill.as_str()
        )
    })?;
    let manifest = manifest.with_context(|| format!("cannot resolve skill '{skill}': manifest {manifest_path} does not exist. Run spawn from the lead's workspace and pass --tree <path> or --worktree <branch> to place the worker elsewhere"))?;
    #[expect(
        clippy::disallowed_methods,
        reason = "native is the built-in worker launch default"
    )]
    let launch = assignment
        .launch
        .resolve(manifest.workers.unwrap_or(Launch::NativeTui {}))?;
    let (agent, selection) = resolve_agent(&manifest_path, &manifest, &skill, tier, agent)?;
    // Resolved with the agent, before any worker state is written: a typo in `--checkin` or in the
    // manifest's check-in keys is the lead's, and it must not leave a launched worker behind it.
    let cadence = watch::resolve_cadence(task.checkin.as_deref(), Some(&manifest), &manifest_path)?;
    let mut invocation = agents::invocation(&agent, agents::InvocationDefaults::Worker)?;
    let primary_skill = skills::resolve(&skill, &project, &skills::global_dir()?)?;
    let empty_composition = workspace_manifest::Binding::default();
    let binding = match manifest.bindings.get(&skill) {
        Some(binding) => binding,
        None => &empty_composition,
    };
    let resolved = super::skills::prepare(&primary_skill, binding, &assignment.with, &project)?;
    invocation.pass_primary(&resolved.prompt)?;
    let execution = launch.qualify(&invocation)?;
    if !launch.is_headless() && find_on_path(invocation.binary).is_none() {
        bail!("agent binary {} not found on PATH", invocation.binary);
    }
    let dir = store::workers_dir(&project)?.join(&id);
    let route = invocation.route.clone();
    let session_link = execution.session_link(&invocation.spec, &dir);
    if let Some(link) = &session_link {
        invocation.args.extend(link.args());
    }
    if live_record(&project, &id)?.is_some() {
        bail!("worker id '{id}' already exists");
    }
    // Hold the source against close and ID reuse through window and metadata publication.
    let (_source_lock, history) = task
        .handoff_from
        .as_deref()
        .map(|source| {
            super::handoff::prepare(&project, source, invocation.spec.family())
                .with_context(|| format!("cannot hand off from worker {source:?}"))
        })
        .transpose()?
        .unzip();
    // Resolved before any worker state is written: a spawn that cannot place a window should
    // leave no half-built worker directory behind.
    let session = mux::backend().current_session()?;

    let tree = target_tree
        .as_ref()
        .map(|tree| tree.resolve(&project))
        .transpose()?;
    let agent_dir = tree.as_ref().map_or(project.as_path(), |tree| tree.path());
    let brief_path = dir.join("brief.md");
    let generation = Uuid::new_v4();
    let launch_dir = super::meta::launch_dir(&dir, generation);
    let brief = worker_brief(
        &launch_dir,
        &id,
        generation,
        &skill,
        agent_dir,
        history,
        &task,
    )?;
    let _tree_lock = tree
        .as_ref()
        .map(|tree| Scope::Tree(tree.path()).reserve())
        .transpose()?;
    if let Some(SpawnTree::Worktree { branch, base }) = target_tree {
        let config = manifest.worktree.as_ref();
        worktree::create_or_join(&project, agent_dir, &branch, base.as_deref(), config)?;
        if let Some(config) = config {
            invocation.env.extend(
                config
                    .env
                    .iter()
                    .map(|(key, value)| (key.clone(), value.clone())),
            );
        }
    } else if !agent_dir.is_dir() {
        bail!("tree is not a directory: {agent_dir}");
    }
    invocation.env.extend([
        ("NILES_AGENT_DIR".to_owned(), dir.to_string()),
        ("NILES_AGENT_GENERATION".to_owned(), generation.to_string()),
    ]);
    invocation
        .env
        .extend(mux::environment().map(|(key, value)| (key.to_owned(), value.to_owned())));
    let setup = manifest.source.as_ref();
    if let Some(setup) = setup {
        writeln!(output.out, "setup: {setup}")?;
    }
    writeln!(output.out, "skill: {primary_skill}")?;
    write!(output.out, "{}", resolved.listing)?;
    if dir.try_exists()? {
        // An interrupted allocation never supersedes a published report.
        Archive::prepare(&project, None)?.publish(&dir)?;
    }
    fs::create_dir_all(store::workers_dir(&project)?)?;
    fs::create_dir(&dir).with_context(|| format!("failed to create {dir}"))?;

    atomic_write(&brief_path, brief)?;

    launch
        .configure(&mut invocation, &dir, &resolved.prompt, true)
        .map_err(|err| abandon_spawn(err, &dir, &format!("configure worker {id}")))?;
    let failed = |err| abandon_spawn(err, &dir, &format!("launch worker {id}"));
    fs::create_dir(&launch_dir)
        .with_context(|| format!("failed to create {launch_dir}"))
        .map_err(failed)?;
    let launch_path = launch_dir.join("launch.sh");
    // An unbound legacy writer must never see a new log without its UUID.
    let publication = watch::Checkin::lock(&dir).map_err(failed)?;
    let status_path = wake::status_log_path(&dir);
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&status_path)
        .with_context(|| format!("failed to create {status_path}"))
        .map_err(failed)?;

    // The status log exists and is empty; read it as the check-in baseline *before* the window is
    // launched, so a line the worker writes on its way up can still answer this dispatch.
    let armed_len = status_log_len(&dir)?;
    let created_at = Utc::now();
    let (target, command) =
        agent_window::prepare_worker(session, &id, &invocation, &dir, &launch_path)
            .map_err(failed)?;

    let agent_spec = &invocation.spec;
    let identity = |phase| Some(LaunchIdentity { generation, phase });
    let mut meta = WorkerMeta {
        identity: identity(LaunchPhase::Published),
        provenance: Some(Provenance::new(
            selection,
            resolved.supplied,
            &resolved.prompt,
        )),
        setup: setup.map(|file| file.setup.clone()),
        id: id.clone(),
        on_stage: binding.on_stage.clone(),
        gates: binding.gates.as_ref().map(|config| config.0.clone()),
        skill,
        agent,
        agent_family: Some(agent_spec.family().to_owned()),
        model: Some(agent_spec.model().to_owned()),
        effort: agent_spec.effort().map(str::to_owned),
        task_label: task.label,
        created_at,
        starting_until: Some(telemetry::initial_deadline(created_at, cadence.delay)?),
        project: project.clone(),
        tree,
        window: target.render(),
        mux_socket: mux::backend().recorded_socket_id().map(str::to_owned),
        brief: brief_path,
        launch: launch_path,
        execution: Some(execution),
        session_link,
        route,
    };
    // A fast agent needs metadata to report before launch returns. Keep wait
    // from declaring it gone between publishing the target and creating it.
    let cursor = store::open_lock_file(&cursor::cursor_path(&dir)).map_err(failed)?;
    cursor
        .lock()
        .context("locking worker cursor")
        .map_err(failed)?;
    write_meta(&dir, &meta).map_err(failed)?;
    drop(publication);
    if let Err(error) = mux::backend().launch_worker(
        &target,
        meta.agent_dir(),
        &command,
        meta.owner()?,
        mux::WorkerStart::Spawn,
    ) {
        if error.is::<mux::UnconfirmedLaunch>() {
            return Err(error.context(format!(
                "kept worker {id} at {dir} for inspection and close"
            )));
        }
        return Err(failed(error));
    }
    meta.identity = identity(LaunchPhase::Active);
    write_meta(&dir, &meta)?;
    // Send takes the check-in lock before the cursor.
    drop(cursor);

    // The lead arms the check-in and is the only one who does: a worker can disarm it by
    // reporting, never by staying quiet about it. The cadence was resolved before the launch —
    // this only writes it.
    let armed = watch::arm_checkin(&dir, meta.generation(), cadence, armed_len, created_at)?;

    writeln!(output.out, "spawned: {id}")?;
    writeln!(output.out, "window: {}", target.window())?;
    writeln!(output.out, "agent: {}", meta.agent)?;
    print_worker_tier(&meta, output)?;
    if let Some(label) = &meta.task_label {
        writeln!(output.out, "task: {label}")?;
    }
    writeln!(output.out, "brief: {}", meta.brief)?;
    match armed {
        Some(delay) => {
            writeln!(output.out, "checkin: {}", watch::describe_delay(delay))?;
        }
        None => writeln!(output.out, "checkin: off")?,
    }

    Ok(Spawned {
        id,
        task_label: meta.task_label,
        checkin_armed: armed.is_some(),
    })
}

fn resolve_agent(
    path: &Utf8Path,
    manifest: &workspace_manifest::WorkspaceManifest,
    skill: &SkillName,
    tier: Option<Tier>,
    agent: Option<String>,
) -> Result<(String, Selection)> {
    if *skill == manifest.entry {
        bail!("entry skill {skill} cannot be spawned");
    }
    if let Some(agent) = agent {
        manifest
            .tiers
            .admit(&agent)
            .with_context(|| format!("invalid --agent for manifest {path}"))?;
        return Ok((agent, Selection::ExplicitAgent));
    }
    let (tier, selection) = match tier {
        Some(tier) => (tier, Selection::Tier(tier)),
        None => (Tier::Standard, Selection::DefaultStandard),
    };
    Ok((manifest.tiers.tier(tier)?.primary.clone(), selection))
}

#[cfg(test)]
#[path = "spawn_tests.rs"]
mod tests;

fn print_worker_tier(meta: &WorkerMeta, output: &mut Output<'_>) -> Result<()> {
    if let Some(family) = &meta.agent_family {
        writeln!(output.out, "agent_family: {family}")?;
    }
    if let Some(model) = &meta.model {
        writeln!(output.out, "model: {model}")?;
    }
    if let Some(effort) = &meta.effort {
        writeln!(output.out, "effort: {effort}")?;
    }
    Ok(())
}

impl WorkerMeta {
    pub(crate) fn baseline_header(&self, root: &Utf8Path, generation: Uuid) -> String {
        brief_header(
            root,
            &self.id,
            generation,
            &self.skill,
            self.agent_dir(),
            self.task_label.as_deref(),
        )
    }
}

fn brief_header(
    dir: &Utf8Path,
    id: &str,
    generation: Uuid,
    skill: &SkillName,
    project: &Utf8Path,
    task_label: Option<&str>,
) -> String {
    let report = report_path(dir);
    let label = match task_label {
        Some(label) => label,
        None => UNLABELED_TASK_LABEL,
    };
    format!(
        "# Niles {skill} brief\nYou are niles worker `{id}`. Read the reporting contract in `niles agent status --help`.\n{}\n\n\
         id: {id}\ngeneration: {generation}\ntask_label: {label}\nproject: {}\nreport_file: {}\n\n",
        skills::COMMANDS,
        escape_controls(project.as_str()),
        escape_controls(report.as_str())
    )
}

fn worker_brief(
    dir: &Utf8Path,
    id: &str,
    generation: Uuid,
    skill: &SkillName,
    project: &Utf8Path,
    history: Option<History>,
    task: &SpawnTask,
) -> Result<String> {
    let mut brief = brief_header(dir, id, generation, skill, project, task.label.as_deref());
    // launch.sh supplies one argument via command substitution, stripping final newlines.
    const TASK: &str = "## Task\n\n";
    let room = agents::MAX_EXEC_BYTES
        .checked_sub(1)
        .and_then(|n| n.checked_sub(brief.len()))
        .and_then(|n| n.checked_sub(TASK.len()))
        .and_then(|n| n.checked_sub(task.text.trim_end_matches('\n').len()))
        .context("worker brief exceeds maximum argument of 131071 bytes")?;
    if let Some(history) = history {
        brief.push_str(&history.render(room)?);
    }
    brief.push_str(TASK);
    brief.push_str(&task.text);
    brief.push('\n');
    Ok(brief)
}

fn abandon_spawn(err: anyhow::Error, dir: &Utf8Path, failure: &str) -> anyhow::Error {
    match remove_dir_all_if_exists(dir) {
        Ok(()) => err.context(format!(
            "failed to {failure}; cleaned up partial worker at {dir}"
        )),
        Err(cleanup) => err.context(format!(
            "failed to {failure}; additionally failed to remove partial worker dir {dir}: {cleanup}"
        )),
    }
}
