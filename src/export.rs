mod coverage;
mod record;
mod source;
mod verify;
pub(crate) use verify::Verify;

use crate::store::{self, Publication, paths};
use crate::{build_info, session, util, worker};
use anyhow::{Context, Result, ensure};
use camino::{Utf8Path, Utf8PathBuf};
use chrono::{DateTime, Utc};
use coverage::{Exclusion, Mode};
use record::{Capture, Kind, Record};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use source::Source;
use std::collections::BTreeMap;
use std::fs::DirBuilder;
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use uuid::Uuid;

const MANIFEST: &str = "manifest.json";
const INVENTORY: &str = "inventory.json";
// Generated indexes can cover many 16 MiB records. Bound verification before
// trusting the transferred manifest or allocating either JSON document.
const MAX_INDEX: u64 = 256 * 1024 * 1024;

fn index_bytes(index: &impl Serialize) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec_pretty(index)?;
    ensure!(
        u64::try_from(bytes.len())? <= MAX_INDEX,
        "export index exceeds 256 MiB"
    );
    Ok(bytes)
}

#[derive(Debug, clap::Args)]
pub(crate) struct Options {
    /// Initial per-machine capture, preserving legacy usage and classifying evidence.
    #[arg(long)]
    baseline: bool,
    /// Registered project name. Repeat to select several.
    #[arg(long, required_unless_present = "all", conflicts_with = "all")]
    project: Vec<String>,
    /// Include all registered projects.
    #[arg(long)]
    all: bool,
    /// Operator-supplied source machine label.
    #[arg(long)]
    machine: String,
    /// New directory outside Git and ~/.niles.
    #[arg(long)]
    output: Utf8PathBuf,
}

impl Options {
    pub(crate) fn run(self) -> Result<()> {
        ensure!(
            !self.machine.trim().is_empty() && !self.machine.chars().any(char::is_control),
            "invalid machine label"
        );
        eprintln!("Private export may contain secrets. Keep it outside Git.");
        let mut source = Source::new()?;
        let projects = source.projects(&self.project)?;
        let mode = if self.baseline {
            Mode::Baseline {
                legacy_usage: Vec::new(),
            }
        } else {
            Mode::Regular
        };
        let mut bundle = Bundle::new(&self.output, source, mode)?;
        for project in projects {
            bundle.project(project.name.as_str(), &project.path)?;
        }
        bundle.publish(self)
    }
}

#[derive(Serialize)]
struct Manifest {
    format_version: u8,
    export_id: Uuid,
    started_at: DateTime<Utc>,
    exported_at: DateTime<Utc>,
    exporter: Exporter,
    machine: String,
    requested: Requested,
    projects: Vec<Project>,
    coverage: &'static str,
    #[serde(flatten)]
    mode: Mode,
    excluded: BTreeMap<Exclusion, usize>,
    inventory: &'static str,
    files: Vec<Included>,
}

#[derive(Serialize)]
struct Exporter {
    version: &'static str,
    git_hash: &'static str,
    built_at: &'static str,
    head_time: &'static str,
    features: &'static str,
}

#[derive(Serialize)]
struct Requested {
    all: bool,
    projects: Vec<String>,
}

#[derive(Serialize)]
struct Project {
    alias: String,
    workspace: Utf8PathBuf,
    project_key: String,
    directories: BTreeMap<Utf8PathBuf, Option<Counts>>,
}

#[derive(Default, Serialize)]
struct Counts {
    records: usize,
    excluded: usize,
}

// Git 2.50.1 gitrepository-layout allows a .git file, directory or bare
// repository. Rust 1.89 Path::try_exists follows links, including dangling markers.
fn repository_marker(path: &Utf8Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("checking {path}")),
    }
}

fn create_bundle(output: &Utf8Path) -> Result<Utf8PathBuf> {
    let path = util::current_dir_utf8()?.join(output);
    let parent = path
        .parent()
        .context("missing output parent")?
        .canonicalize_utf8()?;
    let state = util::home_dir()?.join(".niles").metadata()?;
    for ancestor in parent.ancestors() {
        let git = repository_marker(&ancestor.join(".git"))?
            || (repository_marker(&ancestor.join("HEAD"))?
                && repository_marker(&ancestor.join("objects"))?
                && repository_marker(&ancestor.join("refs"))?);
        ensure!(!git, "cannot export inside Git repository {ancestor}");
        let meta = ancestor.metadata()?;
        ensure!(
            (meta.dev(), meta.ino()) != (state.dev(), state.ino()),
            "output must be outside ~/.niles"
        );
    }
    let root = parent.join(path.file_name().context("missing output name")?);
    DirBuilder::new()
        .mode(0o700)
        .create(&root)
        .with_context(|| format!("cannot create {root}"))?;
    Ok(root)
}

#[derive(Serialize, Deserialize)]
struct Included {
    path: String,
    bytes: usize,
    sha256: String,
}

struct Bundle {
    mode: Mode,
    excluded: BTreeMap<Exclusion, usize>,
    root: Utf8PathBuf,
    started_at: DateTime<Utc>,
    projects: Vec<Project>,
    source: Source,
    files: Vec<Included>,
    inventory: Vec<Record>,
}

impl Bundle {
    fn new(output: &Utf8Path, source: Source, mode: Mode) -> Result<Self> {
        Ok(Self {
            mode,
            excluded: BTreeMap::new(),
            started_at: Utc::now(),
            root: create_bundle(output)?,
            source,
            projects: Vec::new(),
            files: Vec::new(),
            inventory: Vec::new(),
        })
    }

    fn publish(mut self, options: Options) -> Result<()> {
        if matches!(self.mode, Mode::Baseline { .. }) {
            self.exclude_duplicate_usage();
        }
        self.write(INVENTORY, &index_bytes(&self.inventory)?)?;
        let manifest = Manifest {
            format_version: 1,
            export_id: Uuid::new_v4(),
            started_at: self.started_at,
            exported_at: Utc::now(),
            exporter: Exporter {
                version: build_info::VERSION,
                git_hash: build_info::GIT_HASH,
                built_at: build_info::BUILD_TIMESTAMP,
                head_time: build_info::BUILD_HEAD_TIMESTAMP,
                features: build_info::FEATURES,
            },
            machine: options.machine,
            requested: Requested {
                all: options.all,
                projects: options.project,
            },
            projects: self.projects,
            coverage: "Retained records only. See inventory for evidence gaps.",
            mode: self.mode,
            excluded: self.excluded,
            inventory: INVENTORY,
            files: self.files,
        };
        let bytes = index_bytes(&manifest)?;
        self.source.verify()?;
        store::publish(self.root.join(MANIFEST), Publication::Create, |file| {
            file.write_all(&bytes)
        })?;
        println!("manifest_sha256 {}", hex::encode(Sha256::digest(&bytes)));
        println!("Exported {} records to {}", self.inventory.len(), self.root);
        Ok(())
    }

    fn project(&mut self, alias: &str, workspace: &Utf8Path) -> Result<()> {
        let state = paths::project_dir(workspace)?;
        let workers = paths::workers_dir(workspace)?;
        let archive = workers.join(store::ARCHIVE_DIR);
        let mut directories = BTreeMap::new();
        for (kind, base) in [
            (Kind::Lead, session::sessions_dir(workspace)?),
            (Kind::Worker, workers),
            (Kind::Archive, archive),
        ] {
            let folder = base.strip_prefix(&state)?.to_owned();
            let Some(names) = self.source.names(&base)? else {
                directories.insert(folder, None);
                continue;
            };
            let mut counts = Counts::default();
            for name in names {
                if kind == Kind::Worker && name == store::ARCHIVE_DIR {
                    continue;
                }
                let Some(capture) = Capture::new(alias, kind, &name) else {
                    self.exclude(
                        if kind == Kind::Archive
                            && name
                                .split_once('-')
                                .is_some_and(|(key, _)| key == worker::UNPUBLISHED)
                        {
                            Exclusion::UnpublishedArchive
                        } else {
                            Exclusion::UnrecognizedEntry
                        },
                    );
                    counts.excluded = counts.excluded.saturating_add(1);
                    continue;
                };
                counts.records = counts.records.saturating_add(1);
                let dir = base.join(&name);
                self.capture(workspace, capture, &dir)
                    .with_context(|| format!("capturing {dir}"))?;
            }
            directories.insert(folder, Some(counts));
        }
        self.projects.push(Project {
            alias: alias.to_owned(),
            workspace: workspace.to_owned(),
            project_key: paths::project_key(workspace)?,
            directories,
        });
        Ok(())
    }

    fn write(&mut self, path: &str, bytes: &[u8]) -> Result<()> {
        store::publish(self.root.join(path), Publication::Create, |file| {
            file.write_all(bytes)
        })?;
        self.files.push(Included {
            path: path.to_owned(),
            bytes: bytes.len(),
            sha256: hex::encode(Sha256::digest(bytes)),
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support;
    use std::fs;

    #[test]
    fn replacement_after_capture_prevents_manifest_publication() {
        let workspace = test_support::temp_dir("export-change");
        let worker = paths::workers_dir(&workspace).unwrap().join("a");
        fs::create_dir_all(&worker).unwrap();
        let log = worker.join("status.log");
        store::atomic_write(&log, b"working: one\n").unwrap();
        let output = workspace.join("bundle");
        let mut bundle = Bundle::new(&output, Source::new().unwrap(), Mode::Regular).unwrap();
        bundle.project("demo", &workspace).unwrap();
        store::atomic_write(&log, b"working: two\n").unwrap();
        let options = Options {
            baseline: false,
            machine: "test".into(),
            project: vec!["demo".into()],
            all: false,
            output: output.clone(),
        };
        test_support::assert_err_contains(bundle.publish(options), "source changed during export");
        assert!(!output.join("manifest.json").exists());
        test_support::remove_workspace(&workspace).unwrap();
    }
}
