use crate::agents::{self, ModelCatalogue, ModelId};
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

pub(crate) fn models() -> Result<()> {
    let catalogue = ModelCatalogue::default();
    let mut rows = Vec::new();
    let mut routes = Vec::new();
    let mut errors = Vec::new();
    for profile in agents::profiles() {
        let family = profile.id;
        let (models, diagnostics) = catalogue.models(profile);
        errors.extend(diagnostics);
        for (name, model) in models {
            let context = known(model.context_window);
            let efforts = model
                .efforts
                .iter()
                .map(String::as_str)
                .chain(model.efforts.is_empty().then_some(""));
            for effort in efforts {
                rows.push([
                    family.to_owned(),
                    name.clone(),
                    effort.to_owned(),
                    context.clone(),
                ]);
            }
            if let Some(route) = model.route {
                routes.push([
                    family.to_owned(),
                    name,
                    context,
                    known(route.input),
                    known(route.output),
                    known(route.reasoning),
                    known(route.rates.input),
                    known(route.rates.output),
                    known(route.rates.read),
                    known(route.rates.write),
                ]);
            }
        }
    }
    print_structured_rows(
        "models",
        ["family", "model", "effort", "context_window"],
        &rows,
    );
    if !routes.is_empty() {
        print_structured_rows(
            "routes",
            [
                "family",
                "model",
                "context_window",
                "max_input_tokens",
                "max_output_tokens",
                "reasoning",
                "input_usd_per_token",
                "output_usd_per_token",
                "cache_read_usd_per_token",
                "cache_write_usd_per_token",
            ],
            &routes,
        );
    }
    errors.sort();
    errors.dedup();
    ensure!(errors.is_empty(), "{}", errors.join("\n"));
    Ok(())
}

fn known(value: Option<impl ToString>) -> String {
    value.map_or_else(|| "unknown".to_owned(), |value| value.to_string())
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
    /// Audit saved model selections against the configured catalogues.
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
