use crate::harness::{Launch, LaunchArgs};
use crate::mux::{self, LeadStart};
use crate::util::current_dir_utf8;
use crate::workspace_manifest::setup::SetupSelection;
use crate::{store, workspace_manifest};
use anyhow::Result;
use camino::{Utf8Path, Utf8PathBuf};
use foreground::launch_foreground_agent;

mod brief;
mod foreground;
mod history;
pub(crate) mod log;
mod startup;

pub(crate) use brief::SessionMeta;
pub(crate) use foreground::entry_prompt;
#[cfg(feature = "remote")]
pub(crate) use history::History;
pub(crate) use history::{
    history, inactive_guard, latest_lead, lead_matching, live_lead, read_historical, running,
    session_dirs,
};

/// Turns the current project's lead pane into the manager agent.
///
/// Niles creates one session per project, named after its registry entry and tagged with its path.
/// Its lead and workers run in that session.
pub(crate) async fn run(
    start: LeadStart,
    agent: Option<&str>,
    launch: LaunchArgs,
    selection: Option<SetupSelection>,
) -> Result<()> {
    let launch = launch.resolve(Launch::NativeTui {})?;
    let workspace = current_dir_utf8()?;
    // Require a project session before prompting for a manifest.
    mux::backend().current_session()?;
    let selection = selection
        .map(|selection| selection.pin(&workspace))
        .transpose()?;
    let Some(manifest) =
        workspace_manifest::ensure_interactive(&workspace, start, selection.as_ref())?
    else {
        return Ok(());
    };
    launch_foreground_agent(&workspace, &manifest, agent, launch).await
}

pub(crate) fn sessions_dir(workspace: &Utf8Path) -> Result<Utf8PathBuf> {
    Ok(store::paths::project_dir(workspace)?.join("sessions"))
}
