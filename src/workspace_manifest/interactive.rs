use super::io::check_skills;
use super::setup::{SetupFile, SetupSelection};
use super::tiers_table::print_manifest_tiers;
use super::{Snapshot, WorkspaceManifest, check, edit, manifest_path, repair};
#[cfg(test)]
use super::{load, save};
use crate::agents::ModelCatalogue;
use crate::agents::picker::{self, Choice};
use crate::projects::onboard;
use crate::tmux::LeadStart;
use anyhow::{Context, Result, ensure as require};
use camino::Utf8Path;
use std::io::{self, IsTerminal, Write};

/// The manifest to launch with, or `None` when the operator declines setup or quits the picker.
pub(crate) fn ensure_interactive(
    root: &Utf8Path,
    start: LeadStart,
    selection: Option<&SetupSelection>,
) -> Result<Option<WorkspaceManifest>> {
    ensure(
        root,
        selection,
        start == LeadStart::Attended && io::stdin().is_terminal(),
        &mut io::stdout(),
        onboard::setup,
        picker::tiers,
        &ModelCatalogue::default(),
    )
}

fn ensure(
    root: &Utf8Path,
    selection: Option<&SetupSelection>,
    interactive: bool,
    output: &mut impl Write,
    set_up: impl FnOnce(&Utf8Path) -> Result<Option<WorkspaceManifest>>,
    pick: impl FnOnce(&Utf8Path, WorkspaceManifest, &ModelCatalogue) -> Result<Choice>,
    catalogue: &ModelCatalogue,
) -> Result<Option<WorkspaceManifest>> {
    let path = manifest_path(root, selection)?;
    let snapshot = match Snapshot::load(root, selection)? {
        Some(manifest) => manifest,
        None if interactive => return set_up(root),
        None => anyhow::bail!(
            "workspace manifest {path} does not exist; select the project in `niles` in a terminal to set it up"
        ),
    };
    let mut existing = snapshot.manifest.clone();
    let repair_needed = match repair::require_complete(&existing, catalogue) {
        Ok(()) => {
            check(&existing)
                .and_then(|()| existing.tiers.dedup())
                .with_context(|| format!("invalid manifest {path}"))?;
            false
        }
        Err(error) if !interactive => {
            return Err(error).with_context(|| repair_hint(&path, existing.source.as_ref()));
        }
        Err(_) => true,
    };
    check_skills(&existing, root, &path)?;
    if !interactive {
        print_manifest_tiers(output, &existing)?;
        return Ok(Some(existing));
    }
    match pick(root, existing.clone(), catalogue)? {
        Choice::Save(draft) if repair_needed => {
            repair::require_complete(&draft, catalogue)?;
            require!(
                snapshot.save(&draft)?,
                "{path} changed during review. Reopen the project to repair it."
            );
            let mut launch = *draft;
            launch.tiers.dedup()?;
            Ok(Some(launch))
        }
        Choice::Save(draft) => save_changes(root, selection, &existing, &draft).map(Some),
        Choice::Keep if !repair_needed => Ok(Some(existing)),
        Choice::Keep | Choice::Quit => Ok(None),
    }
}

fn repair_hint(path: &Utf8Path, source: Option<&SetupFile>) -> String {
    match source {
        Some(file) => format!(
            "invalid manifest {path}. To repair its model selections, run `niles start --setup {}:{}` from the project in a tmux terminal.",
            file.setup.origin, file.setup.name
        ),
        None => format!(
            "invalid manifest {path}. To repair its model selections, open the project in `niles` in a terminal."
        ),
    }
}

#[cfg(feature = "remote")]
pub(crate) fn unattended(root: &Utf8Path) -> Result<bool> {
    let Some(snapshot) = Snapshot::load(root, None)? else {
        return Ok(false);
    };
    repair::require_complete(&snapshot.manifest, &ModelCatalogue::default())
        .with_context(|| repair_hint(snapshot.path(), None))?;
    check(&snapshot.manifest).with_context(|| format!("invalid manifest {}", snapshot.path()))?;
    check_skills(&snapshot.manifest, root, snapshot.path())?;
    Ok(true)
}

/// Merge edited tiers and entry agent into the latest manifest under the writer lock.
pub(crate) fn save_changes(
    root: &Utf8Path,
    selection: Option<&SetupSelection>,
    before: &WorkspaceManifest,
    draft: &WorkspaceManifest,
) -> Result<WorkspaceManifest> {
    edit(root, selection, |latest| {
        let mut changed = false;
        for (tier, binding) in draft.tiers.iter() {
            if before.tiers.get(tier) != Some(binding) {
                latest.tiers.set(tier, binding.clone());
                changed = true;
            }
        }
        if draft.entry_agent != before.entry_agent {
            latest.entry_agent = draft.entry_agent.clone();
            changed = true;
        }
        changed
    })
}

#[cfg(test)]
mod tests;
