use crate::agents::gateway::Route;
use crate::harness::Execution;
use crate::mux::{self, WindowTarget};
use crate::provenance::Provenance;
use crate::skills::SkillName;
use crate::store;
use crate::telemetry::SessionLink;
use crate::util::{open_regular_file, utf8_path};
use crate::watch::Checkin;
use crate::workspace_manifest::Gates;
use crate::workspace_manifest::setup::Setup;
use anyhow::{Context, Result, ensure};
use camino::{Utf8Path, Utf8PathBuf};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use std::{env, fs::File, io};
use uuid::Uuid;

/// Only pre-UUID state and outstanding receipts use the weaker timestamp identity.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(untagged)]
pub(crate) enum Generation {
    Launch(Uuid),
    Legacy(DateTime<Utc>),
}

impl Generation {
    pub(crate) fn require_launch(self) -> Result<Uuid> {
        match self {
            Self::Launch(id) => Ok(id),
            Self::Legacy(_) => anyhow::bail!(
                "worker operation requires a launch UUID. See docs/setup.md#worker-cutover"
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum LaunchPhase {
    Published,
    Active,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub(super) struct LaunchIdentity {
    pub(super) generation: Uuid,
    pub(super) phase: LaunchPhase,
}

// serde 1.0.229 private/de.rs FlatMapDeserializer probes flattened Options
// by discarding deserialization errors. Only two absent fields mean legacy.
fn launch_identity<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<LaunchIdentity>, D::Error> {
    use serde::de::Error as _;
    #[derive(Deserialize)]
    struct Fields {
        generation: Option<Uuid>,
        phase: Option<LaunchPhase>,
    }
    let fields = Fields::deserialize(deserializer)?;
    match (fields.generation, fields.phase) {
        (Some(generation), Some(phase)) => Ok(Some(LaunchIdentity { generation, phase })),
        (None, None) => Ok(None),
        _ => Err(D::Error::custom("incomplete worker launch identity")),
    }
}

const REPORT_FILE: &str = "report.md";

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum WorkerTree {
    Managed(Utf8PathBuf),
    // Legacy workers stored only a path and cannot authorize retirement.
    #[serde(untagged)]
    External(Utf8PathBuf),
}

impl WorkerTree {
    pub(super) fn path(&self) -> &Utf8Path {
        match self {
            Self::Managed(path) | Self::External(path) => path,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct WorkerMeta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) provenance: Option<Provenance>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) setup: Option<Setup>,
    pub(crate) id: String,
    pub(crate) skill: SkillName,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) gates: Option<Gates>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) on_stage: Vec<SkillName>,
    pub(crate) agent: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) route: Option<Route>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) execution: Option<Execution>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) agent_family: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) task_label: Option<String>,
    #[serde(flatten, deserialize_with = "launch_identity")]
    pub(super) identity: Option<LaunchIdentity>,
    pub(crate) created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) starting_until: Option<DateTime<Utc>>,
    pub(crate) project: Utf8PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) tree: Option<WorkerTree>,
    pub(crate) window: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) mux_socket: Option<String>,
    pub(super) brief: Utf8PathBuf,
    pub(super) launch: Utf8PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) session_link: Option<SessionLink>,
}

impl WorkerMeta {
    pub(crate) fn require_execution(&self) -> Result<(Uuid, Execution)> {
        Ok((
            self.generation().require_launch()?,
            self.execution.context(
                "worker lacks resolved execution mode. See docs/setup.md#worker-cutover",
            )?,
        ))
    }

    pub(crate) fn generation(&self) -> Generation {
        self.launch_id()
            .map_or(Generation::Legacy(self.created_at), Generation::Launch)
    }

    pub(crate) fn launch_phase(&self) -> Option<LaunchPhase> {
        self.identity.map(|identity| identity.phase)
    }

    pub(crate) fn launch_id(&self) -> Option<Uuid> {
        self.identity.map(|identity| identity.generation)
    }

    /// Relative to the selected live or archived record, including for capture.
    pub(crate) fn report_path(&self) -> Result<Utf8PathBuf> {
        let id = self.launch_id().context(
            "report has no launch UUID. Consult the source machine's historical baseline",
        )?;
        Ok(Utf8PathBuf::from(id.to_string()).join(REPORT_FILE))
    }

    pub(crate) fn recorded_root(&self) -> Result<&Utf8Path> {
        super::validate_id(&self.id)?;
        ensure!(
            self.brief.is_absolute()
                && self.brief.ends_with(format!("worker/{}/brief.md", self.id)),
            "invalid recorded worker brief"
        );
        self.brief
            .parent()
            .context("missing recorded worker directory")
    }

    /// A UUID alone does not prove that an archived launch used UUID reports.
    pub(crate) fn captured_report_path(&self) -> Result<Utf8PathBuf> {
        let report = self.report_path()?;
        ensure!(
            self.launch
                == self
                    .recorded_root()?
                    .join(&report)
                    .with_file_name("launch.sh"),
            "unknown or historical worker layout. See docs/setup.md#worker-cutover"
        );
        Ok(report)
    }

    /// Only the initial baseline recognizes the shared report beside the brief.
    pub(crate) fn baseline_report_path(&self) -> Result<Utf8PathBuf> {
        if self.launch == self.recorded_root()?.join("launch.sh") {
            return Ok(REPORT_FILE.into());
        }
        self.captured_report_path()
    }

    pub(super) fn window_on(&self, server: &dyn mux::Backend) -> Result<WindowTarget> {
        self.check_socket(server)?;
        WindowTarget::parse_on(server, &self.window)
    }

    pub(super) fn check_socket(&self, server: &dyn mux::Backend) -> Result<()> {
        ensure!(
            mux::has_recorded_connection(&self.window, self.mux_socket.as_deref()),
            "worker socket ownership unavailable"
        );
        ensure!(
            server.recorded_socket_id() == self.mux_socket.as_deref(),
            "worker target belongs to another multiplexer socket"
        );
        Ok(())
    }

    pub(super) fn agent_dir(&self) -> &Utf8Path {
        match &self.tree {
            Some(tree) => tree.path(),
            None => &self.project,
        }
    }
}

pub(super) fn write_meta(worker_dir: &Utf8Path, meta: &WorkerMeta) -> Result<()> {
    let path = meta_path(worker_dir);
    store::write_json(&path, meta)
}

pub(super) fn read_meta(worker_dir: &Utf8Path) -> Result<WorkerMeta> {
    let path = meta_path(worker_dir);
    let meta = read_meta_if_exists(worker_dir)?
        .with_context(|| format!("worker metadata missing at {path}"))?;
    Ok(meta)
}

pub(crate) fn read_meta_if_exists(worker_dir: &Utf8Path) -> Result<Option<WorkerMeta>> {
    read_slot(worker_dir).with_context(|| {
        if !in_worker()
            && let Some(id) = worker_dir.file_name()
            && super::validate_id(id).is_ok()
        {
            let separator = if id.starts_with('-') { "-- " } else { "" };
            format!("to isolate unreadable metadata without stopping the worker, run `niles quarantine {separator}{id}`")
        } else {
            format!("unreadable worker metadata at {worker_dir}")
        }
    })
}

pub(super) fn read_slot(worker_dir: &Utf8Path) -> Result<Option<WorkerMeta>> {
    let Some(meta) = read_record(worker_dir)? else {
        return Ok(None);
    };
    super::validate_id(&meta.id)?;
    ensure!(
        store::workers_dir(&meta.project)?.join(&meta.id) == worker_dir,
        "worker metadata ownership mismatch at {worker_dir}"
    );
    Ok(Some(meta))
}

pub(super) fn read_record(worker_dir: &Utf8Path) -> Result<Option<WorkerMeta>> {
    let path = meta_path(worker_dir);
    let file = match open_regular_file(&path) {
        Ok(file) => file,
        Err(err)
            if err
                .downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
        {
            return Ok(None);
        }
        Err(err) => return Err(err),
    };
    let meta: WorkerMeta = serde_json::from_reader(io::BufReader::new(file))
        .with_context(|| format!("failed to parse {path}"))?;
    Ok(Some(meta))
}

/// Archive holds the same lock across relocation. Archived records retain
/// their launch identity even though their original slot may have been reused.
pub(crate) fn try_lock_transcript(dir: &Utf8Path, launch: Uuid) -> Result<Option<File>> {
    let lock = Checkin::try_lock_for_pin(dir)?;
    ensure!(
        read_record(dir)?.is_some_and(|meta| meta.launch_id() == Some(launch)),
        "worker changed during transcript discovery"
    );
    Ok(lock)
}

pub(crate) fn is_current(dir: &Utf8Path, generation: Option<Generation>) -> Result<bool> {
    Ok(read_meta_if_exists(dir)?.is_some_and(|meta| Some(meta.generation()) == generation))
}

pub(super) fn meta_path(worker_dir: &Utf8Path) -> Utf8PathBuf {
    worker_dir.join("meta.json")
}

pub(super) fn launch_dir(dir: &Utf8Path, generation: Uuid) -> Utf8PathBuf {
    dir.join(generation.to_string())
}

pub(super) fn report_path(worker_dir: &Utf8Path) -> Utf8PathBuf {
    worker_dir.join(REPORT_FILE)
}

// Even a damaged or missing slot must leave its caller in the worker role.
pub(super) fn in_worker() -> bool {
    env::var_os("NILES_AGENT_DIR").is_some()
}

pub(super) fn worker_dir_from_env() -> Result<Utf8PathBuf> {
    worker_dir_from_env_if_set()?.context("NILES_AGENT_DIR is missing or invalid")
}

pub(super) fn worker_dir_from_env_if_set() -> Result<Option<Utf8PathBuf>> {
    env::var_os("NILES_AGENT_DIR")
        .map(|dir| {
            let dir = utf8_path(dir.into(), "NILES_AGENT_DIR")?;
            ensure!(
                dir.is_absolute(),
                "NILES_AGENT_DIR must be an absolute worker directory: {dir}"
            );
            Ok(dir)
        })
        .transpose()
}
