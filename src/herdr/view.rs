use super::{Herdr, Target, WindowTarget, explorer, layout::Managed};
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

    fn move_pane(&self, pane: &Managed, destination: Value, focus: bool) -> Result<()> {
        #[derive(Deserialize)]
        struct Move {
            move_result: Outcome,
        }
        #[derive(Deserialize)]
        struct Outcome {
            changed: bool,
            reason: Option<String>,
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
        Ok(())
    }

    // Leave the explorer and its selection in place. Park the old view in
    // its own tab before bringing the new PTY alongside the explorer.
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
        ensure!(
            next.pane.workspace_id == tree.workspace_id,
            "cannot move a Herdr pane across workspaces without changing its ID"
        );
        if let Some(current) = layout.beside(explorer) {
            self.move_pane(
                current,
                json!({
                    "type":"new_tab","workspace_id":tree.workspace_id,
                    "label":format!("{}:{}",current.target.session(),current.target.window())
                }),
                false,
            )?;
        }
        self.move_pane(next, json!({
            "type":"tab","tab_id":tree.tab_id,"target_pane_id":tree.pane_id,"split":"right","ratio":0.25
        }), focused)?;
        if !focused {
            tree.focus(self)?;
        }
        Ok(())
    }
}
