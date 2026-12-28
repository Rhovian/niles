use self::collection::collector;
use self::menu::{Menu, MenuInput};
use self::tree::{Item, Member, Project, Tree};
use super::lifecycle;
use super::panels::{self, Panel};
use super::register;
use super::registry::{self, View};
use super::rows::State;
use super::windows::LEAD_WINDOW;
use crate::config::user::{self, UserConfig};
use crate::mux::{self, Target, WindowTarget};
use crate::store::Scope;
use crate::theme::{StyleKey, Theme};
use crate::util::current_dir_utf8;
use crate::worker;
use anyhow::{Context, Result, bail};
use camino::Utf8PathBuf;
use chrono::Utc;
use ratatui::crossterm::event::{self, DisableMouseCapture, EnableMouseCapture, KeyCode};
use ratatui::crossterm::execute;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Text};
use ratatui::widgets::{Block, Borders, List, ListState, Paragraph, Wrap};
use ratatui::{DefaultTerminal, Frame};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, mpsc::TryRecvError};
use std::time::{Duration, Instant, SystemTime};
use std::{env, fs, io};

mod collection;
mod menu;
mod scroll;
mod tree;

const REFRESH: Duration = Duration::from_secs(2);

/// Bare `niles`: takes the operator to the home session, creating it on first use.
pub fn home() -> Result<()> {
    let config = UserConfig::load()?;
    let cwd = current_dir_utf8()?;
    let theme = Theme::load()?;
    let target = super::onboard::first_run()?
        .map(|entry| start_project(&entry, &theme))
        .transpose()?;
    mux::backend().home(&cwd, target.as_ref(), &theme, REFRESH, config.tmux.bindings)
}

fn start_project(entry: &registry::Entry, theme: &Theme) -> Result<WindowTarget> {
    let server = super::lifecycle::start_entry(entry, mux::LeadStart::Attended, theme)?;
    entry.window_on_local(server, LEAD_WINDOW)
}

/// `niles explorer`: the tree in the home session's left pane.
pub fn run() -> Result<()> {
    let pane = mux::backend()
        .current_pane()?
        .context("niles explorer requires a pane; run `niles`")?;
    // Taken now: once the binary is replaced, Linux reports this process's path as "(deleted)".
    let binary = env::current_exe().context("failed to find niles executable")?;
    let mut explorer = Explorer {
        pane: Target::pane(&pane)?,
        tree: Tree::default(),
        list_state: ListState::default(),
        list_area: Rect::default(),
        collected: Instant::now(),
        theme: Theme::load()?,
        mode: Mode::Browse,
        footer: None,
        refresh_failed: false,
        choice: Arc::default(),
        installed: modified(&binary)?,
        binary,
    };
    explorer.refresh();
    let mut terminal = ratatui::init();
    let result = execute!(io::stdout(), EnableMouseCapture)
        .map_err(anyhow::Error::from)
        .and_then(|()| explorer.run(&mut terminal));
    let mouse_restored = execute!(io::stdout(), DisableMouseCapture);
    ratatui::restore();
    result?;
    mouse_restored?;
    // Replacing the process keeps its pane, so the operator's layout survives an upgrade.
    Err(Command::new(&explorer.binary)
        .arg("explorer")
        .envs(mux::environment())
        .exec())
    .context("failed to restart the explorer")
}

fn modified(binary: &Path) -> Result<SystemTime> {
    fs::metadata(binary)
        .and_then(|metadata| metadata.modified())
        .with_context(|| format!("failed to read {}", binary.display()))
}

enum Mode {
    Browse,
    Register(register::prompt::Prompt, Utf8PathBuf),
    Menu(Menu),
    Close(Closing),
}

#[derive(Clone, PartialEq, Eq)]
struct Closing {
    entry: registry::Entry,
    workers: Vec<worker::PublishedWorker>,
    selection: Option<String>,
    next_worker: usize,
}

impl Closing {
    fn project(project: &Project) -> Option<Self> {
        let agents = project.agents.as_ref()?;
        let workers = agents
            .windows
            .iter()
            .filter_map(|window| window.kind.worker())
            .chain(agents.unplaced.iter().map(|(worker, _, _)| worker))
            .cloned()
            .collect();
        Some(Self {
            entry: project.row.entry.clone(),
            workers,
            selection: project
                .candidate
                .as_ref()
                .map(|candidate| candidate.id.clone()),
            next_worker: 0,
        })
    }
}

struct Explorer {
    pane: Target,
    tree: Tree,
    list_state: ListState,
    list_area: Rect,
    /// When the latest refresh began; older results must not undo its data or error.
    collected: Instant,
    theme: Theme,
    mode: Mode,
    /// The outcome of the last action; the key help shows while there is none.
    footer: Option<String>,
    refresh_failed: bool,
    choice: collection::Choice,
    binary: PathBuf,
    /// When `binary` was written; a later write is an upgrade this process doesn't run yet.
    installed: SystemTime,
}

impl Explorer {
    /// Returns once the binary on disk has been replaced and no prompt is open.
    fn run(&mut self, terminal: &mut DefaultTerminal) -> Result<()> {
        let collections = collector(Arc::clone(&self.choice));
        loop {
            terminal.draw(|frame| self.draw(frame))?;
            if !self.advance_close() && event::poll(tree::SPINNER_FRAME)? {
                self.event(event::read()?);
            }
            match collections.try_recv() {
                Ok((started, projects)) => {
                    if matches!(self.mode, Mode::Browse)
                        && modified(&self.binary)? != self.installed
                    {
                        return Ok(());
                    }
                    self.accept_collection(started, projects);
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => bail!("the explorer's collector stopped"),
            }
        }
    }

    /// Every key clears the footer; a key that does something reports its outcome there.
    fn key(&mut self, code: KeyCode) {
        self.footer = None;
        if code == KeyCode::Enter && self.pick_menu(MenuInput::Enter) {
            return;
        }
        let view = |target| mux::backend().show_in_view(&self.pane, &Target::Window(target));
        match (&mut self.mode, code) {
            (Mode::Browse, KeyCode::Up) => self.tree.up(),
            (Mode::Browse, KeyCode::Down) => self.tree.down(),
            (Mode::Browse, KeyCode::Right) => self.tree.expand(),
            (Mode::Browse, KeyCode::Left) => self.tree.collapse(),
            (Mode::Browse, KeyCode::Enter) => self.activate(None),
            // Help leaves the selection alone, so Esc reopens what the view showed before it.
            (Mode::Browse, KeyCode::Esc) => self.footer = shown(self.open()),
            (Mode::Browse, KeyCode::Char('?')) => {
                self.footer = shown(panels::open(Panel::Help).and_then(view).map(|()| None));
            }
            (Mode::Browse, KeyCode::Char(key @ ('[' | ']' | ';' | '\''))) => {
                let steps = if matches!(key, ']' | '\'') { 1 } else { -1 };
                let landed = if matches!(key, '[' | ']') {
                    self.tree.cycle_projects(steps)
                } else {
                    self.tree.cycle_windows(steps)
                };
                if landed {
                    self.footer = shown(self.open());
                }
            }
            (Mode::Browse, KeyCode::Char('r')) => match user::registration_home() {
                Ok(root) => self.mode = Mode::Register(register::prompt::Prompt::new(), root),
                Err(error) => self.footer = Some(format!("{error:#}")),
            },
            (Mode::Menu(menu), KeyCode::Up | KeyCode::Down) => {
                menu.move_highlight(code == KeyCode::Down);
            }
            (Mode::Menu(_), KeyCode::Esc) => self.mode = Mode::Browse,
            (Mode::Register(prompt, root), code) => {
                use register::prompt::Action;
                match prompt.key(code, root) {
                    Ok(Action::Pending) => {}
                    Ok(Action::Cancel) => self.mode = Mode::Browse,
                    Ok(Action::Register { path, name }) => match register::register(&name, &path) {
                        Ok(entry) => {
                            self.mode = Mode::Browse;
                            let started = start_project(&entry, &self.theme).and_then(view);
                            self.footer =
                                shown(started.map(|()| Some(format!("registered {name}"))));
                            self.refresh();
                        }
                        Err(error) => self.footer = Some(format!("{error:#}")),
                    },
                    Err(error) => self.footer = Some(format!("{error:#}")),
                }
            }
            (Mode::Browse | Mode::Menu(_) | Mode::Close(_), _) => {}
        }
    }

    fn advance_close(&mut self) -> bool {
        let Mode::Close(closing) = &mut self.mode else {
            return false;
        };
        let entry = &closing.entry;
        let selection = closing.selection.as_deref();
        let outcome = match closing.workers.get(closing.next_worker) {
            Some(worker) => lifecycle::close_entry_worker(entry, worker, selection).map(|_| None),
            None => finish_project_close(entry, &self.pane, selection).map(Some),
        };
        if matches!(outcome, Ok(None)) {
            closing.next_worker = closing.next_worker.saturating_add(1);
            return true;
        }
        self.footer = shown(outcome);
        self.mode = Mode::Browse;
        self.refresh();
        if matches!(self.tree.selected(), Some(Item::Project(project)) if project.agents.is_some())
            && let Some(error) = shown(self.open())
        {
            self.footer = Some(error);
        }
        true
    }

    fn open(&self) -> Result<Option<String>> {
        let Some(item) = self.tree.selected() else {
            return Ok(None);
        };
        let target = match item {
            Item::Header | Item::Folder(..) | Item::ProjectScopes => return Ok(None),
            Item::Panel(heading) => Target::Window(panels::open(heading.panel())?),
            Item::Scope(project) => Target::Window(panels::open(Panel::Config {
                project: project.map(|project| project.row.entry.name.clone()),
            })?),
            Item::Range(range) => Target::Window(panels::open(Panel::Telemetry { range })?),
            Item::Project(project) => match project.row.state {
                State::Missing => return Ok(Some("project directory missing".to_owned())),
                State::Unavailable(cause) => return Ok(Some(cause.status_label().to_owned())),
                State::NotRunning => {
                    Target::Window(start_project(&project.row.entry, &self.theme)?)
                }
                State::Running | State::Starting | State::Waiting(_) => {
                    project.row.entry.local_target(
                        &View::Lead,
                        project
                            .candidate
                            .as_ref()
                            .map(|candidate| candidate.id.as_str()),
                    )?
                }
            },
            Item::Member(project, _, Member::Window(worker, _)) => project.row.entry.local_target(
                &View::Worker(worker.clone()),
                project
                    .candidate
                    .as_ref()
                    .map(|candidate| candidate.id.as_str()),
            )?,
            Item::Member(_, _, Member::Unplaced(worker, issue)) => {
                return Ok(Some(format!("{}: {}", worker.id, issue.label())));
            }
        };
        mux::backend()
            .show_in_view(&self.pane, &target)
            .map(|()| None)
    }

    fn draw(&mut self, frame: &mut Frame) {
        let hints = |keys| Text::styled(keys, self.theme.style(StyleKey::Muted));
        let mut text = match (&self.mode, &self.footer) {
            (Mode::Browse, None) => hints("↵ actions/open · r register"),
            (Mode::Browse, Some(message)) => Text::raw(message.as_str()),
            (Mode::Menu(_), _) => hints("↑↓ choose · ↵ run · esc dismiss"),
            (Mode::Close(closing), _) => {
                Text::raw(match closing.workers.get(closing.next_worker) {
                    Some(worker) => format!(
                        "closing {} {}/{} {}",
                        closing.entry.name.as_str(),
                        closing.next_worker.saturating_add(1),
                        closing.workers.len(),
                        worker.id
                    ),
                    None => format!("closing {}", closing.entry.name.as_str()),
                })
            }
            (Mode::Register(prompt, root), message) => {
                let mut text = Text::raw(prompt.text(root));
                if let Some(message) = message {
                    text.lines.insert(0, Line::raw(message.as_str()));
                }
                text
            }
        };
        if self.refresh_failed {
            text.lines.insert(0, Line::raw(collection::REFRESH_FAILED));
        }
        let rule = Block::new()
            .borders(Borders::TOP)
            .border_style(self.theme.style(StyleKey::Guide));
        let footer_widget = Paragraph::new(text).wrap(Wrap { trim: false }).block(rule);
        #[expect(
            clippy::disallowed_methods,
            reason = "a footer past u16::MAX lines is clipped to the frame either way"
        )]
        let footer_lines =
            u16::try_from(footer_widget.line_count(frame.area().width)).unwrap_or(u16::MAX);
        let [list, footer] =
            Layout::vertical([Constraint::Fill(1), Constraint::Length(footer_lines)])
                .areas(frame.area());
        frame.render_widget(footer_widget, footer);
        let now = Utc::now();
        let labels = self
            .tree
            .items()
            .into_iter()
            .map(|item| self.tree.label(item, now, &self.theme, list.width));
        self.list_area = list;
        // ratatui-widgets 0.3.2 list/state.rs: retain state so rendering preserves its offset.
        self.list_state.select(Some(self.tree.cursor()));
        let list_widget = List::new(labels).highlight_style(self.theme.style(StyleKey::Selection));
        frame.render_stateful_widget(list_widget, list, &mut self.list_state);
        if let Mode::Menu(menu) = &mut self.mode {
            let row = self.tree.cursor().saturating_sub(self.list_state.offset());
            menu.draw(frame, list, row, &self.theme);
        }
    }
}

/// An action's outcome as the footer shows it.
fn shown(outcome: Result<Option<String>>) -> Option<String> {
    match outcome {
        Ok(message) => message,
        Err(error) => Some(format!("{error:#}")),
    }
}

fn finish_project_close(
    entry: &registry::Entry,
    explorer: &Target,
    selection: Option<&str>,
) -> Result<String> {
    let _session = Scope::ProjectSession(&entry.path).reserve()?;
    if let Some(owner) = entry.resolve(selection)? {
        let _project =
            worker::reserve_empty_session(&entry.path, (owner.server, &entry.name.session()?))?;
        // Before the session goes, so its client never moves to another session.
        if mux::same_server(owner.server, mux::backend()) {
            mux::backend().close_view(explorer)?;
        }
        lifecycle::kill(entry, &owner)?;
    }
    Ok(format!("closed {}", entry.name.as_str()))
}

#[cfg(test)]
mod tests;
