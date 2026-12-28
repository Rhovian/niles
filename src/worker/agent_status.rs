use super::meta::{self, WorkerMeta};
use crate::commands::Output;
use crate::skills::SkillName;
use crate::util::{append_line, open_regular_file};
use crate::wake::{self, WakeKind};
use crate::watch::Checkin;
use anyhow::{Context, Result, ensure};
use camino::Utf8PathBuf;
use clap::{Subcommand, ValueEnum};
use std::{env, fs};

const ORCHESTRATION_CONTRACT: &str = "Niles orchestration contract (binding for every spawned worker, independent of skills):
Submit each dispatch's outcome with niles agent status <kind> <detail>; never write status.log directly.
Only a status line wakes the lead. done, failed, blocked and needs-decision wake the lead; working wakes nobody. stage wakes nobody.
Before stage or done, write a non-empty report at the report_file path in the brief.
For a skill with staging configured, run niles agent status stage <detail> first, apply its post-work skills, then report done. Stage rounds are limited per worker task.
done means hand back, not exit: stay open until the lead closes you. Follow-up arrives through niles send.
Report uncertainty with blocked or needs-decision; report inability to complete with failed.
Details must be non-empty and contain no control characters. Invalid submissions fail before appending a status line; correct the error and resubmit.
NILES_AGENT_DIR must name an absolute worker directory with an existing status.log. Preserve the worker launch UUID in NILES_AGENT_GENERATION. done and stage also require valid meta.json.
closed, gone and attention are reserved for Niles. A gone wake means a worker exited or stayed idle without reporting.
Finding tags, roles and routing are skill conventions, not requirements of this contract.";

#[derive(Debug, Subcommand)]
pub enum AgentCommand {
    /// Print any installed skill, resolving workspace before global.
    Skill { name: SkillName },
    /// Report to the lead through the worker's status log.
    #[command(after_help = ORCHESTRATION_CONTRACT)]
    Status {
        kind: WorkerWake,
        #[arg(required = true, num_args = 1.., allow_hyphen_values = true)]
        detail: Vec<String>,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum WorkerWake {
    Done,
    Failed,
    Blocked,
    NeedsDecision,
    Working,
    Stage,
}

impl From<WorkerWake> for WakeKind {
    fn from(kind: WorkerWake) -> Self {
        match kind {
            WorkerWake::Done => Self::Done,
            WorkerWake::Failed => Self::Failed,
            WorkerWake::Blocked => Self::Blocked,
            WorkerWake::NeedsDecision => Self::NeedsDecision,
            WorkerWake::Working => Self::Working,
            WorkerWake::Stage => Self::Stage,
        }
    }
}

pub(super) struct StatusTarget {
    pub(super) dir: Utf8PathBuf,
    pub(super) meta: WorkerMeta,
}

impl StatusTarget {
    // Hold only across writes to reusable paths. Stage can wait on another gate run.
    pub(super) fn lock(&self) -> Result<fs::File> {
        Checkin::lock_current(&self.dir, Some(self.meta.generation()))?
            .context("worker generation changed before status")
    }
}

pub(crate) fn generation_from_env() -> Result<Option<uuid::Uuid>> {
    match env::var("NILES_AGENT_GENERATION") {
        Ok(id) => Ok(Some(id.parse()?)),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn run(command: AgentCommand, output: &mut Output<'_>) -> Result<()> {
    match command {
        AgentCommand::Skill { name } => super::skills::load(&name),
        AgentCommand::Status { kind, detail } => {
            let detail = detail.join(" ");
            ensure!(
                !detail.chars().any(char::is_control),
                "detail contains control characters"
            );
            let detail = detail.trim();
            ensure!(!detail.is_empty(), "detail must not be empty");
            let dir = meta::worker_dir_from_env()?;
            let log = wake::status_log_path(&dir);
            let status =
                open_regular_file(&log).with_context(|| format!("missing status log: {log}"))?;
            let launch = Checkin::lock_for_status(&dir, &status)?;
            let expected = generation_from_env()?;
            let meta = meta::read_meta_if_exists(&dir)?;
            ensure!(
                meta.as_ref()
                    .map(|record| record.generation().require_launch())
                    .transpose()?
                    == expected,
                "worker generation changed or missing NILES_AGENT_GENERATION"
            );
            if !matches!(kind, WorkerWake::Stage | WorkerWake::Done) {
                return append_line(&log, &wake::line(kind.into(), detail));
            }
            drop(launch);
            let target = StatusTarget {
                meta: meta.with_context(|| format!("worker metadata missing at {dir}"))?,
                dir,
            };
            if matches!(kind, WorkerWake::Stage) {
                super::stage::stage(&target, detail, output)
            } else {
                super::stage::done(&target, detail)
            }
        }
    }
}
