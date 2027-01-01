//! The original argv identifies a Niles pane. Herdr keeps the terminal ID and
//! PTY when a pane moves, even when its public pane ID changes.
//! https://github.com/herdrdev/herdr/blob/v0.9.5/src/app/api/layouts.rs
use super::worker_ticket;
use super::{Herdr, SessionName, Target, WindowTarget, config::HomeLayout, explorer};
use crate::{
    agent_window,
    mux::{TargetState, UnconfirmedLaunch, WorkerLookup, WorkerOwner, WorkerPane},
};
use anyhow::{Context, Result, ensure};
use camino::{Utf8Path, Utf8PathBuf};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{cell::LazyCell, collections::BTreeMap, sync::Mutex};

// Layout command panes disappear on exit. Keep the PTY and its scrollback with a
// recognizable, noninteractive process, including after a failed lead launch.
// https://github.com/herdrdev/herdr/blob/v0.9.5/src/workspace/tab.rs
const RUN: &str = r#"unset TMUX TMUX_PANE NILES_SETUP NILES_AGENT_DIR NILES_AGENT_GENERATION
export NILES_BACKEND=herdr
if [ "$2" != - ] && ! (set -C; : > "$2/claimed"); then
    [ -d "$2" ] || exit 0
    echo "Failed to claim worker launch: $2" >&2
    exec tail -f /dev/null
fi
shift 2
"$@"
code=$?
if [ "$0" = niles-start ] && [ "$code" = 0 ]; then exit 0; fi
exec tail -f /dev/null"#;

pub(super) type Tags = Mutex<BTreeMap<String, Option<Tag>>>;

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Tag {
    session: String,
    window: String,
    project: Utf8PathBuf,
    #[serde(skip)]
    ticket: Option<Utf8PathBuf>,
}

#[derive(Deserialize)]
pub(super) struct Pane {
    pub pane_id: String,
    pub terminal_id: String,
    pub tab_id: String,
    pub workspace_id: String,
    pub focused: bool,
    pub scroll: Option<Scroll>,
}

#[derive(Deserialize, PartialEq)]
pub(super) struct Scroll {
    pub offset_from_bottom: usize,
    pub max_offset_from_bottom: usize,
    pub viewport_rows: usize,
}

#[derive(Deserialize)]
pub(super) struct Info {
    pub pane: Pane,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Node {
    Split {
        first: Box<Self>,
        second: Box<Self>,
    },
    Pane {
        pane_id: String,
        command: Option<Vec<String>>,
    },
}

impl Node {
    fn collect(self, tags: &mut BTreeMap<String, Option<Tag>>) -> Result<()> {
        match self {
            Self::Split { first, second } => {
                first.collect(tags)?;
                second.collect(tags)?;
            }
            Self::Pane { pane_id, command } => {
                let tag = if let Some([shell, flag, script, role, tag, ticket, ..]) =
                    command.as_deref()
                    && shell == "sh"
                    && flag == "-c"
                    && script == RUN
                    && matches!(role.as_str(), "niles-start" | "niles-pane")
                {
                    let mut tag: Tag =
                        serde_json::from_str(tag).context("invalid Herdr pane tag")?;
                    if ticket != "-" {
                        tag.ticket = Some(ticket.into());
                    }
                    Some(tag)
                } else {
                    None
                };
                tags.insert(pane_id, tag);
            }
        }
        Ok(())
    }
}

pub(super) struct Managed {
    pub target: WindowTarget,
    pub project: Utf8PathBuf,
    pub ticket: Option<Utf8PathBuf>,
    pub pane: Pane,
}

pub(super) struct Layout(pub Vec<Managed>, Vec<Pane>);

impl Layout {
    pub fn find(&self, window: &WindowTarget) -> Option<&Managed> {
        self.0.iter().find(|m| m.target == *window)
    }

    pub fn window(&self, window: &WindowTarget) -> Result<&Managed> {
        self.find(window)
            .with_context(|| format!("missing Herdr window {window}"))
    }

    pub fn session(&self, session: &SessionName) -> impl Iterator<Item = &Managed> {
        self.0.iter().filter(move |m| m.target.session() == session)
    }

    pub fn beside(&self, tree: &Managed) -> Option<&Managed> {
        self.0.iter().find(|m| {
            m.pane.tab_id == tree.pane.tab_id && m.pane.terminal_id != tree.pane.terminal_id
        })
    }

    pub(super) fn contains_other_panes(&self, workspace: &str) -> bool {
        self.1.iter().any(|pane| pane.workspace_id == workspace)
    }

    pub(super) fn background(&self, foreground: Option<&str>) -> Option<&str> {
        self.0
            .iter()
            .map(|m| m.pane.workspace_id.as_str())
            .find(|workspace| {
                Some(*workspace) != foreground && !self.contains_other_panes(workspace)
            })
    }

    pub fn lookup(&self, target: &Target) -> Option<&Managed> {
        match target {
            Target::Pane(id) => self.0.iter().find(|m| m.pane.terminal_id == *id),
            Target::Window(window) => self.find(window),
        }
    }

    pub fn resolve(&self, target: &Target) -> Result<&Managed> {
        self.lookup(target)
            .with_context(|| format!("missing Herdr pane {target}"))
    }
}

impl Herdr {
    pub(super) fn worker_inventory(&self) -> Box<WorkerLookup<'_>> {
        let snapshot = LazyCell::new(|| self.layout());
        Box::new(move |target, owner| {
            let WorkerOwner { project, id, .. } = owner;
            ensure!(
                target.window() == agent_window::worker_window_name(id),
                "Herdr worker tag mismatch for {target}"
            );
            // A claim during discovery must never look like a confirmed absence.
            let ticket = worker_ticket(owner)?;
            let pending = match &ticket {
                Some(path) => {
                    !path.join("claimed").try_exists()? && !path.join("confirmed").try_exists()?
                }
                None => false,
            };
            let layout = snapshot
                .as_ref()
                .map_err(|err| anyhow::anyhow!("{err:#}"))?;
            if let Some(m) = layout.find(target) {
                ensure!(
                    m.project == project && ticket.is_some() && m.ticket == ticket,
                    "Herdr worker tag mismatch for {target}"
                );
                let process = m.pane.process(self)?;
                let pane = WorkerPane {
                    id: m.pane.terminal_id.clone(),
                    window_id: m.pane.terminal_id.clone(),
                    activity_root: Some(process.activity_root(Some(owner.launcher))),
                };
                return Ok(if process.exited() {
                    TargetState::PaneExited {
                        pane,
                        actual: target.clone(),
                    }
                } else {
                    TargetState::Live { pane }
                });
            }
            if let Some(ticket) = ticket.filter(|_| pending) {
                return Ok(TargetState::LaunchPending { ticket });
            }
            Ok(if layout.session(target.session()).next().is_some() {
                TargetState::WindowDead
            } else {
                TargetState::OrphanGone
            })
        })
    }

    pub(super) fn layout(&self) -> Result<Layout> {
        // The explorer can park the old pane and move the new one while a lead
        // starts. Each move can invalidate one pane.list before layout.export.
        for _ in 0..3 {
            if let Some(layout) = self.layout_snapshot()? {
                return Ok(layout);
            }
        }
        anyhow::bail!("Herdr layout changed during lookup")
    }

    fn layout_snapshot(&self) -> Result<Option<Layout>> {
        #[derive(Deserialize)]
        struct Panes {
            panes: Vec<Pane>,
        }
        #[derive(Deserialize)]
        struct Export {
            layout: Tree,
        }
        #[derive(Deserialize)]
        struct Tree {
            root: Node,
        }
        let Panes { panes } = self.call("pane.list", json!({}))?;
        // pane.list omits launch_argv. Cache only that immutable identity for
        // the lifetime of each terminal, never its position or process state.
        // https://github.com/herdrdev/herdr/blob/v0.9.5/src/terminal/id.rs
        // https://github.com/herdrdev/herdr/blob/v0.9.5/src/app/api/layouts.rs#L338
        let mut cache = self
            .tags
            .lock()
            .map_err(|_| anyhow::anyhow!("Herdr tag lock poisoned"))?;
        let mut current = BTreeMap::new();
        let mut exported = BTreeMap::new();
        let mut managed = Vec::new();
        let mut other = Vec::new();
        for pane in panes {
            let tag = if let Some(tag) = cache.remove(&pane.terminal_id) {
                tag
            } else {
                if !exported.contains_key(&pane.pane_id) {
                    let export: Export =
                        self.call("layout.export", json!({"pane_id":pane.pane_id}))?;
                    export.layout.root.collect(&mut exported)?;
                }
                // Herdr follows the old ID as an alias but exports the new ID.
                let Some(tag) = exported.remove(&pane.pane_id) else {
                    return Ok(None);
                };
                tag
            };
            ensure!(
                !pane.terminal_id.is_empty()
                    && current
                        .insert(pane.terminal_id.clone(), tag.clone())
                        .is_none(),
                "missing or duplicate Herdr terminal identity"
            );
            if let Some(tag) = tag {
                // A cancelled command can briefly have a pane. Its generation
                // must still exist before it can satisfy any lookup.
                if let Some(ticket) = &tag.ticket
                    && !ticket.try_exists()?
                {
                    other.push(pane);
                    continue;
                }
                let target = WindowTarget::new(SessionName::new(tag.session)?, tag.window)?;
                ensure!(
                    !managed.iter().any(|m: &Managed| m.target == target),
                    "duplicate Herdr target {target}"
                );
                managed.push(Managed {
                    target,
                    project: tag.project,
                    ticket: tag.ticket,
                    pane,
                });
            } else {
                other.push(pane);
            }
        }
        *cache = current;
        // Moving the displayed PTY changes tab order. Cycling must keep the
        // same lead and worker order across explorer refreshes.
        managed.sort_by(|a, b| a.target.window().cmp(b.target.window()));
        Ok(Some(Layout(managed, other)))
    }

    pub(super) fn launch(
        &self,
        layout: &Layout,
        target: &WindowTarget,
        project: &Utf8Path,
        cwd: &Utf8Path,
        argv: &[&str],
        ticket: Option<&Utf8Path>,
    ) -> Result<()> {
        #[derive(Deserialize)]
        struct Created {
            root_pane: Pane,
        }
        #[derive(Deserialize)]
        struct Applied {
            layout: AppliedLayout,
        }
        #[derive(Deserialize)]
        struct AppliedLayout {
            focused_pane_id: String,
        }

        let tree = explorer()?;
        let foreground = layout.find(&tree).map(|m| m.pane.workspace_id.as_str());
        let first = layout.0.first().map(|m| m.pane.workspace_id.as_str());
        let (workspace, title) = match self.home_layout()? {
            HomeLayout::External => (first, "Niles"),
            HomeLayout::Tabbed => (foreground.or(first), "Niles"),
            HomeLayout::SingleTab if target == &tree => (None, "Niles"),
            HomeLayout::SingleTab => (layout.background(foreground), "Niles agents"),
        };
        let (workspace, replace) = match workspace {
            Some(workspace) => (Some(workspace), None),
            None => {
                let created: Created =
                    self.call("workspace.create", json!({"label":title,"focus":false}))?;
                (None, Some(created.root_pane.tab_id))
            }
        };
        let tag = serde_json::to_string(&Tag {
            session: target.session().to_string(),
            window: target.window().to_owned(),
            project: project.to_owned(),
            ticket: None,
        })?;
        let role = if target.window() == "niles" {
            "niles-start"
        } else {
            "niles-pane"
        };
        let claim = ticket.map_or("-", Utf8Path::as_str);
        let socket = format!("HERDR_SOCKET_PATH={}", self.socket);
        let mut command = vec!["sh", "-c", RUN, role, &tag, claim, "env", &socket];
        command.extend(argv);
        let label = format!("{}:{}", target.session(), target.window());
        let reply = Self::request::<Applied>(
            self.connect("layout.apply")?,
            "layout.apply",
            json!({
                "workspace_id":workspace,"tab_id":replace,"tab_label":label,"focus":false,
                "root":{"type":"pane","cwd":cwd,"label":label,"command":command}
            }),
        );
        // Even layout_apply_failed can follow creation. Only a reply and
        // confirmed absence rule out a pending launch after a failed apply.
        // https://github.com/herdrdev/herdr/blob/v0.9.5/src/app/api/layouts.rs#L135-L227
        let answered = reply.is_ok();
        let error = match reply.and_then(|r| r.result("layout.apply")) {
            Ok(result) if !result.layout.focused_pane_id.is_empty() => return Ok(()),
            Ok(_) => anyhow::anyhow!("Herdr returned no pane for {target}"),
            Err(error) => error,
        };
        let reason = match self.layout() {
            Ok(snapshot)
                if snapshot
                    .find(target)
                    .is_some_and(|m| m.project == project && m.ticket.as_deref() == ticket) =>
            {
                return Ok(());
            }
            Ok(snapshot) if answered && snapshot.find(target).is_none() => return Err(error),
            Ok(_) => error,
            Err(probe) => error.context(format!("could not reconcile launch: {probe:#}")),
        };
        Err(reason.context(UnconfirmedLaunch(target.clone())))
    }
}

#[derive(Deserialize)]
pub(super) struct Process {
    pub shell_pid: u32,
    foreground_processes: Vec<Foreground>,
}
#[derive(Deserialize)]
struct Foreground {
    pid: u32,
    name: String,
    argv: Option<Vec<String>>,
}

impl Process {
    pub fn activity_root(&self, worker_launcher: Option<&Utf8Path>) -> u32 {
        // Start inside Niles's worker-launch wrappers. The launcher waits for the agent,
        // so its shell is not evidence of work. Herdr provides argv without shell parsing.
        // https://github.com/herdrdev/herdr/blob/v0.9.5/src/api/schema/panes.rs#L494-L520
        worker_launcher
            .and_then(|launcher| {
                self.foreground_processes.iter().find(|process| {
                    matches!(process.argv.as_deref(), Some([_, script]) if script == launcher.as_str())
                })
            })
            .map_or(self.shell_pid, |process| process.pid)
    }

    // Linux leaves argv0 empty. Both platforms supply the process name.
    // https://github.com/herdrdev/herdr/blob/v0.9.5/src/platform/linux.rs#L385
    pub fn exited(&self) -> bool {
        self.foreground_processes
            .iter()
            .any(|p| p.pid == self.shell_pid && p.name == "tail")
    }
}

impl Pane {
    pub fn process(&self, server: &Herdr) -> Result<Process> {
        #[derive(Deserialize)]
        struct Processes {
            process_info: Process,
        }
        let result: Processes =
            server.call("pane.process_info", json!({"pane_id":self.pane_id}))?;
        Ok(result.process_info)
    }
    pub fn close(&self, server: &Herdr) -> Result<()> {
        server.action("pane.close", json!({"pane_id":self.pane_id}))
    }
    pub fn focus(&self, server: &Herdr) -> Result<()> {
        let info: Info = server.call("pane.focus", json!({"pane_id":self.pane_id}))?;
        ensure!(
            info.pane.terminal_id == self.terminal_id,
            "Herdr focused the wrong pane"
        );
        Ok(())
    }
}
