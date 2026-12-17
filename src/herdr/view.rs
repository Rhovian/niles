use super::{
    Herdr, Target, WindowTarget,
    config::HomeLayout,
    explorer,
    layout::{Managed, Pane},
};
use crate::{mux::Backend, store::Scope};
use anyhow::{Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};

impl Herdr {
    pub(super) fn close_matching(&self, matches: impl Fn(&WindowTarget) -> bool) -> Result<()> {
        let lock = Scope::Pane(&self.namespace).reserve()?;
        let layout = self.layout()?;
        let tree = explorer()?;
        let restore_help = layout
            .find(&tree)
            .and_then(|e| layout.beside(e))
            .is_some_and(|m| matches(&m.target));
        for m in layout.0.iter().filter(|m| matches(&m.target)) {
            m.pane.close(self)?;
        }
        drop(lock);
        if restore_help {
            self.close_view(&Target::Window(tree))?;
        }
        Ok(())
    }

    fn move_pane(&self, pane: &Managed, destination: Value, focus: bool) -> Result<Pane> {
        #[derive(Deserialize)]
        struct Move {
            move_result: Outcome,
        }
        #[derive(Deserialize)]
        struct Outcome {
            changed: bool,
            reason: Option<String>,
            pane: Pane,
        }
        let Move { move_result } = self.call(
            "pane.move",
            json!({
                "pane_id":pane.pane.pane_id,"destination":destination,"focus":focus
            }),
        )?;
        ensure!(
            move_result.changed,
            "Herdr refused to move {}: {:?}",
            pane.target,
            move_result.reason
        );
        ensure!(
            move_result.pane.terminal_id == pane.pane.terminal_id,
            "Herdr moved the wrong terminal for {}",
            pane.target
        );
        Ok(move_result.pane)
    }

    fn park(&self, pane: &Managed, workspace: Option<&str>) -> Result<Pane> {
        let label = format!("{}:{}", pane.target.session(), pane.target.window());
        let destination = match workspace {
            Some(id) => json!({"type":"new_tab","workspace_id":id,"label":label}),
            None => json!({"type":"new_workspace","label":"Niles agents","tab_label":label}),
        };
        self.move_pane(pane, destination, false)
    }

    fn beside(&self, pane: &Managed, tree: &Pane, focus: bool) -> Result<Pane> {
        self.move_pane(pane, json!({
            "type":"tab","tab_id":tree.tab_id,"target_pane_id":tree.pane_id,"split":"right","ratio":0.25
        }), focus)
    }

    // Reattach may encounter the old one-workspace layout or a workspace with user panes.
    // Move only terminals recognized by their Niles launch tags.
    pub(super) fn arrange_home(&self, target: &WindowTarget) -> Result<()> {
        let tabbed = match self.home_layout()? {
            HomeLayout::External => return Ok(()),
            HomeLayout::Tabbed => true,
            HomeLayout::SingleTab => false,
        };
        let layout = self.layout()?;
        let tree = layout.window(target)?;
        let displayed = layout.beside(tree);
        let mut parking = if tabbed {
            Some(tree.pane.workspace_id.clone())
        } else {
            if layout.contains_other_panes(&tree.pane.workspace_id) {
                let moved =
                    self.move_pane(tree, json!({"type":"new_workspace","label":"Niles"}), false)?;
                if let Some(view) = displayed {
                    self.beside(view, &moved, false)?;
                }
            }
            layout
                .background(Some(&tree.pane.workspace_id))
                .map(str::to_owned)
        };
        for pane in &layout.0 {
            if pane.target != tree.target
                && displayed.is_none_or(|view| view.target != pane.target)
                && parking.as_deref() != Some(pane.pane.workspace_id.as_str())
            {
                parking = Some(self.park(pane, parking.as_deref())?.workspace_id);
            }
        }
        Ok(())
    }

    // Park the old view before bringing the new PTY alongside the explorer.
    // https://github.com/herdrdev/herdr/blob/v0.9.5/src/app/api/panes.rs
    pub(super) fn view(&self, explorer: &Target, target: &WindowTarget, focus: bool) -> Result<()> {
        let layout = self.layout()?;
        let explorer = layout.resolve(explorer)?;
        let tree = &explorer.pane;
        let next = layout.window(target)?;
        let focused = focus || !tree.focused;
        if next.pane.tab_id == tree.tab_id {
            return next.pane.focus(self);
        }
        let workspace = match self.home_layout()? {
            HomeLayout::External => {
                ensure!(
                    next.pane.workspace_id == tree.workspace_id,
                    "cannot move a pane across external Herdr workspaces"
                );
                Some(tree.workspace_id.as_str())
            }
            HomeLayout::Tabbed => Some(tree.workspace_id.as_str()),
            HomeLayout::SingleTab => layout.background(Some(&tree.workspace_id)),
        };
        if let Some(current) = layout.beside(explorer) {
            self.park(current, workspace)?;
        }
        self.beside(next, tree, focused)?;
        if !focused {
            tree.focus(self)?;
        }
        Ok(())
    }
}
