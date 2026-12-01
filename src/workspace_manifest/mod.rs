mod agent_fields;
mod interactive;
mod io;
pub(crate) mod repair;
pub(crate) mod setup;
mod snapshot;
mod tiers_table;
mod types;
mod worktree;

pub(crate) use agent_fields::AgentField;
#[cfg(feature = "remote")]
pub(crate) use interactive::unattended;
pub(crate) use interactive::{ensure_interactive, save_changes};
#[cfg(test)]
pub use io::save;
pub(crate) use io::{check, load_for_skill_listing, read};
pub use io::{load, manifest_path};
pub(crate) use snapshot::{Snapshot, edit};
pub(crate) use tiers_table::{MISSING, clamp, manifest_tiers};
pub use types::{Binding, Gates, Rounds, WorkspaceManifest};
pub(crate) use types::{RunGate, TierBinding, Tiers};
pub use worktree::WorktreeConfig;

mod tier;
pub use tier::Tier;
