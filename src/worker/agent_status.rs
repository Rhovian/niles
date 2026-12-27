use super::meta::Generation;
use crate::commands::Output;
use crate::skills::SkillName;
use crate::util::append_line;
use crate::wake::{self, WakeKind};
use crate::watch::Checkin;
use anyhow::{Context, Result, ensure};
use camino::Utf8PathBuf;
use clap::{Subcommand, ValueEnum};
use std::{env, fs};

const ORCHESTRATION_CONTRACT: &str = "Niles orchestration contract (binding for every spawned worker, independent of skills):
Submit each dispatch's outcome with niles agent status <kind> <detail>; never write status.log directly.
Only a status line wakes the lead. done, failed, blocked and needs-decision wake the lead; working wakes nobody. stage wakes nobody.
For a skill with staging configured, write report.md and run niles agent status stage <detail> first, apply its post-work skills, then report done. Stage rounds are limited per worker task.
Write deliverables to report.md before done; it must exist and be non-empty.
done means hand back, not exit: stay open until the lead closes you. Follow-up arrives through niles send.
Report uncertainty with blocked or needs-decision; report inability to complete with failed.
Details must be non-empty and contain no control characters. Invalid submissions fail before appending a status line; correct the error and resubmit.
NILES_AGENT_DIR must name an absolute worker directory with an existing status.log. done and stage also require valid meta.json.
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
    expected: Option<Generation>,
}

impl StatusTarget {
    // Hold only across writes to reusable paths. Stage can wait on another gate run.
    pub(super) fn lock(&self) -> Result<Option<fs::File>> {
        self.expected
            .map(|generation| {
                Checkin::lock_current(&self.dir, Some(generation))?
                    .context("worker generation changed before status")
            })
            .transpose()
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
            let dir = super::meta::worker_dir_from_env()?;
            let log = wake::status_log_path(&dir);
            fs::metadata(&log).with_context(|| format!("missing status log: {log}"))?;
            let expected = match env::var("NILES_AGENT_GENERATION") {
                Ok(id) => Some(Generation::Launch(id.parse()?)),
                Err(env::VarError::NotPresent) => None,
                Err(error) => return Err(error.into()),
            };
            let target = StatusTarget { dir, expected };
            match kind {
                WorkerWake::Stage => super::stage::stage(&target, detail, output),
                WorkerWake::Done => super::stage::done(&target, detail),
                WorkerWake::Working
                | WorkerWake::Blocked
                | WorkerWake::Failed
                | WorkerWake::NeedsDecision => {
                    let _launch = target.lock()?;
                    append_line(&log, &wake::line(kind.into(), detail))
                }
            }
        }
    }
}
