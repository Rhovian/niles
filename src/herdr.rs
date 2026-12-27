use crate::{
    agent_window,
    mux::{
        self, Backend, CursorPosition, Highlight, LeadPane, LeadStart, PaneLaunch, PaneState,
        SessionName, Target, TargetState, Window, WindowTarget, WorkerStart, send,
    },
    store::{self, Scope},
    theme::Theme,
    util,
};
use anyhow::{Context, Result, ensure};
use camino::{Utf8Path, Utf8PathBuf};
use layout::{Info, Layout};
use ratatui::style::Style;
use serde_json::json;
use std::{env, fs, os::unix::process::CommandExt, time::Duration};
use terminal::Terminal;
use uuid::Uuid;

mod config;
mod layout;
mod socket;
mod terminal;
mod view;

pub(crate) const TESTED_VERSION: &str = "0.9.5";
const MIN_PROTOCOL: u32 = 22;
const MANAGED_SOCKET: &str = ".niles/herdr.sock";

pub(crate) struct Herdr {
    pub(crate) socket: Utf8PathBuf,
    namespace: String,
    managed: bool,
    tags: layout::Tags,
}

fn explorer() -> Result<WindowTarget> {
    WindowTarget::new(SessionName::new("niles+home")?, "explorer")
}

fn launches(project: &Utf8Path, id: &str) -> Result<Utf8PathBuf> {
    Ok(store::workers_dir(project)?.join(id).join("launching"))
}

// A partial recursive deletion must never turn a claimed ticket back into
// an empty (pending) one. Retry cleanup outside the live generation.
fn retire_launch(root: &Utf8Path) -> Result<()> {
    let retired = root.with_file_name("retired-launch");
    if root.try_exists()? {
        fs::rename(root, &retired)?;
    }
    util::remove_dir_all_if_exists(&retired)
}

impl Herdr {
    fn terminal<'a>(&'a self, layout: &'a Layout, target: &Target) -> Result<Terminal<'a>> {
        Ok(Terminal {
            server: self,
            pane: &layout.resolve(target)?.pane,
        })
    }
}

impl Backend for Herdr {
    fn help(&self, _first_run: bool) -> &'static str {
        "Click the explorer or the agent to move focus.\nDetach Herdr with its prefix and q (Ctrl-b q by default)."
    }

    fn status_field(&self, label: &str, _style: Style, _highlight: Highlight<'_>) -> String {
        label.to_owned()
    }

    fn binary(&self) -> &'static str {
        "herdr"
    }

    fn namespace(&self) -> &str {
        &self.namespace
    }

    fn socket_environment(&self) -> Option<(&'static str, &str)> {
        Some(("HERDR_SOCKET_PATH", self.socket.as_str()))
    }

    fn current_pane(&self) -> Result<Option<String>> {
        let id = match env::var("HERDR_PANE_ID") {
            Ok(id) => id,
            Err(env::VarError::NotPresent) => return Ok(None),
            Err(err) => return Err(err.into()),
        };
        // Herdr resolves inherited public pane IDs through its move aliases.
        // https://github.com/herdrdev/herdr/blob/v0.9.5/src/app/ids.rs#L107-L144
        let info: Info = self.call("pane.get", json!({"pane_id":id}))?;
        Ok(Some(format!("{}{}", self.namespace, info.pane.terminal_id)))
    }

    fn current_session(&self) -> Result<SessionName> {
        let id = self
            .current_pane()?
            .context("run bare `niles` and start a project in Herdr first")?;
        let layout = self.layout()?;
        Ok(layout
            .resolve(&Target::pane(&id)?)
            .context("run bare `niles` and start a project in Herdr first")?
            .target
            .session()
            .clone())
    }

    fn project_session(&self, session: &SessionName) -> Result<Option<String>> {
        if !self.socket.try_exists()? || !self.listening()? {
            return Ok(None);
        }
        let layout = self.layout()?;
        let mut panes = layout.session(session);
        let Some(first) = panes.next() else {
            return Ok(None);
        };
        ensure!(
            panes.all(|m| m.project == first.project),
            "conflicting Herdr project tags for {session}"
        );
        Ok(Some(first.project.to_string()))
    }

    fn lead_running(&self, session: &SessionName) -> Result<bool> {
        let target = WindowTarget::new(session.clone(), "niles")?;
        Ok(self.lead_pane(&target)?.is_some())
    }

    fn lead_pane(&self, target: &WindowTarget) -> Result<Option<LeadPane>> {
        let layout = self.layout()?;
        let Some(m) = layout.find(target) else {
            return Ok(None);
        };
        Ok((!m.pane.process(self)?.exited()).then(|| LeadPane {
            id: format!("{}{}", self.namespace, m.pane.terminal_id),
            launch: PaneLaunch::Stable,
            instance: m.pane.terminal_id.clone(),
        }))
    }

    fn open_session(
        &self,
        session: &SessionName,
        path: &Utf8Path,
        start: LeadStart,
        _theme: &Theme,
    ) -> Result<()> {
        let _lock = Scope::Pane(&self.namespace).reserve()?;
        self.ensure_server()?;
        let lead = WindowTarget::new(session.clone(), "niles")?;
        let layout = self.layout()?;
        ensure!(
            layout.session(session).all(|m| m.project == path),
            "Herdr session {session} belongs to another project"
        );
        if let Some(m) = layout.find(&lead) {
            if !m.pane.process(self)?.exited() {
                return Ok(());
            }
            m.pane.close(self)?;
        }
        let exe = util::executable()?;
        let mut argv = vec![exe.as_str(), "start"];
        if start == LeadStart::Unattended {
            argv.push("--keep-skills");
        }
        self.launch(&self.layout()?, &lead, path, path, &argv, None)
    }

    fn kill_session(
        &self,
        session: &SessionName,
        project: &Utf8Path,
        lead: Option<&LeadPane>,
    ) -> Result<()> {
        let target = WindowTarget::new(session.clone(), "niles")?;
        self.close_matching(
            |layout| {
                let current = if let Some(m) = layout.find(&target) {
                    (!m.pane.process(self)?.exited())
                        .then(|| format!("{}{}", self.namespace, m.pane.terminal_id))
                } else {
                    None
                };
                ensure!(
                    layout.session(session).all(|m| m.project == project)
                        && current.as_deref() == lead.map(|pane| pane.id.as_str()),
                    mux::OwnershipError::Unavailable
                );
                Ok(())
            },
            |target| target.session() == session,
        )
    }

    fn windows(&self, session: &SessionName) -> Result<Option<Vec<Window>>> {
        let layout = self.layout()?;
        let windows = layout
            .session(session)
            .enumerate()
            .map(|(index, m)| {
                Ok(Window {
                    index: u32::try_from(index)?,
                    name: m.target.window().to_owned(),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok((!windows.is_empty()).then_some(windows))
    }

    fn can_relaunch(&self, state: &TargetState) -> bool {
        state.is_gone()
    }

    fn launch_worker(
        &self,
        target: &WindowTarget,
        cwd: &Utf8Path,
        command: &str,
        project: &Utf8Path,
        id: &str,
        start: WorkerStart,
    ) -> Result<()> {
        let _lock = Scope::Pane(&self.namespace).reserve()?;
        let mut layout = self.layout()?;
        ensure!(
            layout
                .session(target.session())
                .all(|m| m.project == project),
            "Herdr session does not belong to {project}"
        );
        let root = launches(project, id)?;
        let mut restore = None;
        if start == WorkerStart::Resume
            && let Some(m) = layout.find(target)
        {
            ensure!(
                m.pane.process(self)?.exited(),
                "Herdr worker {target} is still live"
            );
            let tree = explorer()?;
            if layout
                .find(&tree)
                .is_some_and(|e| e.pane.tab_id == m.pane.tab_id)
            {
                restore = Some((Target::Window(tree), m.pane.focused));
            }
            m.pane.close(self)?;
            layout = self.layout()?;
        }
        ensure!(
            layout.find(target).is_none(),
            "Herdr window {target} already exists"
        );
        if start == WorkerStart::Resume {
            retire_launch(&root)?;
        }
        // Separate connections can overtake a queued apply. Either the shell
        // or the apply reply makes this generation nonempty, excluding rmdir.
        // https://github.com/herdrdev/herdr/blob/v0.9.5/src/api/server.rs#L110-L138
        let ticket = root.join(Uuid::new_v4().to_string());
        fs::create_dir_all(&ticket)?;
        if let Err(error) = self.launch(
            &layout,
            target,
            project,
            cwd,
            &["sh", "-c", command],
            Some(&ticket),
        ) {
            if !error.is::<mux::UnconfirmedLaunch>() {
                retire_launch(&root)?;
            }
            return Err(error);
        }
        fs::File::create_new(ticket.join("confirmed"))
            .with_context(|| mux::UnconfirmedLaunch(target.clone()))?;
        if let Some((tree, focus)) = restore {
            self.view(&tree, &Target::window(target), focus)?;
        }
        Ok(())
    }

    fn close_worker_window(&self, target: &WindowTarget) -> Result<Option<String>> {
        self.close_matching(|_| Ok(()), |window| window == target)?;
        Ok(None)
    }

    fn target_state(
        &self,
        target: &WindowTarget,
        project: &Utf8Path,
        id: &str,
    ) -> Result<TargetState> {
        ensure!(
            target.window() == agent_window::worker_window_name(id),
            "Herdr worker tag mismatch for {target}"
        );
        // A claim during discovery must never look like a confirmed absence.
        let mut tickets = util::read_dir_utf8_paths(&launches(project, id)?)?;
        ensure!(tickets.len() <= 1, "multiple launches for {target}");
        if let Some(ticket) = tickets.last()
            && (ticket.join("claimed").try_exists()? || ticket.join("confirmed").try_exists()?)
        {
            tickets.clear();
        }
        let layout = self.layout()?;
        if let Some(m) = layout.find(target) {
            ensure!(
                m.project == project,
                "Herdr worker tag mismatch for {target}"
            );
            return Ok(if m.pane.process(self)?.exited() {
                TargetState::PaneExited
            } else {
                TargetState::Live
            });
        }
        if let Some(ticket) = tickets.pop() {
            return Ok(TargetState::LaunchPending { ticket });
        }
        Ok(if layout.session(target.session()).next().is_some() {
            TargetState::WindowDead
        } else {
            TargetState::OrphanGone
        })
    }

    fn pane_state(&self, target: &Target) -> Result<PaneState> {
        Ok(match self.layout()?.lookup(target) {
            Some(m) if m.pane.process(self)?.exited() => PaneState::Exited,
            Some(_) => PaneState::Live,
            None => PaneState::Missing,
        })
    }

    fn pane_process_root(
        &self,
        target: &Target,
        worker_launcher: Option<&Utf8Path>,
    ) -> Result<u32> {
        let process = self.layout()?.resolve(target)?.pane.process(self)?;
        Ok(process.activity_root(worker_launcher))
    }

    fn capture_pane(&self, target: &Target, lines: usize) -> Result<String> {
        self.terminal(&self.layout()?, target)?
            .rows((lines != 0).then_some(lines))
    }

    fn capture_visible_pane(&self, target: &Target) -> Result<String> {
        self.terminal(&self.layout()?, target)?.rows(Some(0))
    }

    fn composer(&self, target: &Target) -> Result<(String, CursorPosition)> {
        self.terminal(&self.layout()?, target)?.composer()
    }

    fn send_line(&self, target: &Target, text: &str) -> Result<()> {
        let layout = self.layout()?;
        let t = self.terminal(&layout, target)?;
        ensure!(
            !t.pane.process(self)?.exited(),
            "Herdr agent {target} has exited"
        );
        send::send_line(
            &t,
            &format!("{}{}", self.namespace, t.pane.terminal_id),
            text,
        )
    }

    fn home(
        &self,
        cwd: &Utf8Path,
        initial: Option<&WindowTarget>,
        _theme: &Theme,
        _refresh: Duration,
        _bindings: bool,
    ) -> Result<()> {
        let lock = Scope::Pane(&self.namespace).reserve()?;
        self.ensure_server()?;
        self.refresh_config()?;
        let tree = explorer()?;
        let layout = self.layout()?;
        let existing = layout.find(&tree);
        let running = match existing {
            Some(m) if m.pane.process(self)?.exited() => {
                m.pane.close(self)?;
                None
            }
            pane => pane,
        };
        if running.is_none() {
            self.launch(
                &self.layout()?,
                &tree,
                cwd,
                cwd,
                &[util::executable()?.as_str(), "explorer"],
                None,
            )?;
        }
        self.arrange_home(&tree)?;
        drop(lock);
        let target = Target::Window(tree);
        if let Some(first) = initial {
            self.show_in_view(&target, &Target::window(first))?;
        } else {
            if running.is_none_or(|m| layout.beside(m).is_none()) {
                self.close_view(&target)?;
            }
            self.focus_explorer()?;
        }
        if env::var_os("HERDR_PANE_ID").is_some() {
            return Ok(());
        }
        Err(self.command().exec()).context("attaching Herdr")
    }

    fn show_in_view(&self, explorer: &Target, target: &Target) -> Result<()> {
        let _lock = Scope::Pane(&self.namespace).reserve()?;
        self.view(explorer, target, true)
    }

    fn focus_existing(&self, pane: &Target) -> Result<String> {
        let layout = self.layout()?;
        layout.resolve(pane)?.pane.focus(self)?;
        Ok(format!("selected in Herdr on {}", self.socket))
    }

    fn close_view(&self, explorer: &Target) -> Result<()> {
        let help = self.open_panel("help", &[])?;
        let _lock = Scope::Pane(&self.namespace).reserve()?;
        self.view(explorer, &Target::Window(help), false)
    }

    fn focus_explorer(&self) -> Result<()> {
        self.layout()?.window(&explorer()?)?.pane.focus(self)
    }

    fn open_panel(&self, name: &str, flags: &[&str]) -> Result<WindowTarget> {
        let _lock = Scope::Pane(&self.namespace).reserve()?;
        let panel = WindowTarget::new(SessionName::new("niles+panels")?, name)?;
        let exe = util::executable()?;
        let mut argv = vec![exe.as_str(), "panel", name];
        argv.extend(flags);
        if let Some(m) = self.layout()?.find(&panel) {
            m.pane.close(self)?;
        }
        let cwd = util::current_dir_utf8()?;
        self.launch(&self.layout()?, &panel, &cwd, &cwd, &argv, None)?;
        Ok(panel)
    }
}
