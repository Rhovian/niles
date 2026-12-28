use super::{meta, quarantine, worktree};
use crate::{store, util};
use anyhow::{Context, Result, ensure};
use camino::{Utf8Path, Utf8PathBuf};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::ffi::{CStr, CString};
use std::fs;
use std::os::unix::fs::MetadataExt;
use uuid::Uuid;

mod retirement;
mod tree;

pub(super) use retirement::detach;

#[derive(Debug, clap::Subcommand)]
pub(crate) enum Command {
    /// List retained checkouts, their origins, ages and logical sizes.
    List,
    /// Preview disposal of one checkout. Apply only the reviewed preview.
    Dispose {
        id: Uuid,
        /// Permanently remove the checkout matching this preview token.
        #[arg(long, value_name = "TOKEN")]
        apply: Option<String>,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Origin {
    id: Uuid,
    workspace: Utf8PathBuf,
    retained_at: DateTime<Utc>,
    commit: String,
    branch: String,
    device: u64,
    directory: u64,
    files: u64,
}

pub(super) fn blocked_by(project: &Utf8Path, path: &Utf8Path) -> Result<Option<String>> {
    for worker in store::worker_locations(project)? {
        let Some(record) = meta::read_meta_if_exists(&worker.worker_dir)? else {
            return Ok(Some(format!("missing metadata for {}", worker.id)));
        };
        if record.agent_dir().starts_with(path) {
            return Ok(Some(format!("in use by {}", worker.id)));
        }
    }
    Ok(quarantine::has_evidence(project)?
        .then(|| "a quarantined worker may use this checkout".into()))
}

impl Command {
    pub(crate) fn run(self) -> Result<()> {
        let project = util::current_dir_utf8()?;
        let Some(parent) = tree::retired(&store::paths::project_key(&project)?)? else {
            ensure!(matches!(self, Self::List), "no retained checkouts");
            return Ok(());
        };
        match self {
            Self::List => {
                for name in tree::names(&parent)? {
                    match Checkout::inspect(&project, &parent, &name) {
                        Ok(checkout) => checkout.print("retained"),
                        Err(error) => println!(
                            "{}",
                            serde_json::json!({
                                "action": "ineligible",
                                "entry": name.to_string_lossy(),
                                "reason": format!("{error:#}"),
                            })
                        ),
                    }
                }
            }
            Self::Dispose { id, apply } => {
                let _lock = if apply.is_some() {
                    ensure!(!meta::in_worker(), "disposal requires an operator shell");
                    Some(store::Scope::Project(&project).reserve()?)
                } else {
                    None
                };
                // A noncanonical name can alias this ID on case-insensitive filesystems.
                let name = CString::new(format!("retained-{id}"))?;
                ensure!(
                    tree::names(&parent)?.contains(&name),
                    "no exact retained entry for {id}"
                );
                let checkout = Checkout::inspect(&project, &parent, &name)?;
                if let Some(reason) = blocked_by(&project, &checkout.path)? {
                    anyhow::bail!("checkout protected: {reason}");
                }
                if let Some(token) = apply {
                    ensure!(
                        token == checkout.token,
                        "checkout or preview changed; preview again"
                    );
                    checkout.entry.remove(&parent).with_context(|| {
                        format!("disposal of {id} stopped; inspect {}", checkout.path)
                    })?;
                    println!("disposed {id}");
                } else {
                    checkout.print("would remove");
                    println!("--apply {}", checkout.token);
                }
            }
        }
        Ok(())
    }
}

struct Checkout {
    origin: Origin,
    path: Utf8PathBuf,
    entry: tree::Entry,
    token: String,
}

impl Checkout {
    fn inspect(project: &Utf8Path, parent: &fs::File, name: &CStr) -> Result<Self> {
        let entry = name.to_str()?;
        let suffix = entry
            .strip_prefix("retained-")
            .context("unrecognized checkout entry")?;
        let id = Uuid::parse_str(suffix)?;
        ensure!(entry == format!("retained-{id}"), "invalid retained name");
        let path = worktree::root(project)?.join("retired").join(entry);
        let dir = tree::directory(parent, name)
            .with_context(|| format!("open retained checkout {id}"))?;
        ensure!(
            tree::names(&dir)? == [c"files".to_owned(), c"origin".to_owned()],
            "incomplete retained checkout {id}"
        );
        let files = tree::directory(&dir, c"files")?;
        let record = tree::origin(&dir)?;
        let origin: Origin =
            serde_json::from_reader(&record).with_context(|| format!("invalid origin for {id}"))?;
        let container = dir.metadata()?;
        let payload = files.metadata()?;
        ensure!(
            !origin.branch.is_empty()
                && matches!(origin.commit.len(), 40 | 64)
                && origin.commit.bytes().all(|b| b.is_ascii_hexdigit())
                && origin.id == id
                && origin.workspace == project
                && origin.device == container.dev()
                && origin.directory == container.ino()
                && payload.dev() == origin.device
                && payload.ino() == origin.files,
            "retained checkout identity changed"
        );
        let mut digest = Sha256::new().chain_update(serde_json::to_vec(&origin)?);
        let entry = tree::Entry::scan(parent, name.to_owned(), &mut digest)?;
        entry.verify_checkout(&dir, &files, &record)?;
        tree::require_detached(&files)?;
        Ok(Self {
            origin,
            path,
            entry,
            token: hex::encode(digest.finalize()),
        })
    }

    fn print(&self, action: &str) {
        let age = Utc::now().signed_duration_since(self.origin.retained_at);
        println!(
            "{}",
            serde_json::json!({
                "action": action, "path": self.path, "id": self.origin.id,
                "branch": self.origin.branch, "commit": self.origin.commit,
                "age_seconds": age.num_seconds(), "bytes": self.entry.bytes,
                "retained_at": self.origin.retained_at,
            })
        );
    }
}
