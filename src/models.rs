use crate::agents::{self, ModelCatalogue};
use crate::projects::registry;
use crate::util::{current_dir_utf8, print_structured_rows};
use anyhow::{Result, ensure};

mod audit;
mod replacement;
mod review;

pub(crate) use review::configure;

use crate::workspace_manifest::setup::SetupSelection;
use camino::Utf8PathBuf;
use clap::Subcommand;
use replacement::ModelId;

pub(crate) fn models() -> Result<()> {
    let catalogue = ModelCatalogue::default();
    let mut rows = Vec::new();
    let mut errors = Vec::new();
    for profile in agents::profiles() {
        match catalogue.model_rows(profile.id) {
            Ok(listed) => rows.extend(listed),
            Err(error) => errors.push(error.to_string()),
        }
    }
    print_structured_rows(
        "models",
        ["family", "model", "effort", "context_window"],
        &rows,
    );
    ensure!(errors.is_empty(), "{}", errors.join("\n"));
    Ok(())
}

pub(crate) struct Project {
    pub name: String,
    pub root: Utf8PathBuf,
}

impl From<registry::Entry> for Project {
    fn from(entry: registry::Entry) -> Self {
        Self {
            name: entry.name.as_str().to_owned(),
            root: entry.path,
        }
    }
}

impl Project {
    fn current() -> Result<Self> {
        let root = current_dir_utf8()?;
        Ok(Self {
            name: root.to_string(),
            root,
        })
    }
}

#[derive(Debug, Subcommand)]
pub(crate) enum ModelsCommand {
    /// Audit saved model selections against the installed catalogues.
    Check {
        /// Check all registered projects.
        #[arg(long)]
        all: bool,
    },
    /// Preview and confirm a model replacement across selected manifests.
    Replace {
        /// Stored FAMILY:MODEL to replace. Omit to choose from saved models.
        source: Option<ModelId>,
        /// Select every registered project.
        #[arg(long, conflicts_with = "project")]
        all: bool,
        /// Registered project name. Repeat to select several projects.
        #[arg(long)]
        project: Vec<String>,
    },
}

impl ModelsCommand {
    pub(crate) fn run(self, setup: Option<&SetupSelection>) -> Result<()> {
        match self {
            Self::Check { all } => audit::check(all, setup),
            Self::Replace {
                source,
                all,
                project,
            } => review::run(source, all, &project, setup),
        }
    }
}
