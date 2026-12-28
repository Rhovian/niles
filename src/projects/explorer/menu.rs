use super::tree::{Item, Member};
use super::{
    Closing, Explorer, Mode, State, StyleKey, Target, Theme, View, lifecycle, mux, registry, shown,
    start_project,
};
use crate::projects::ownership::Candidate;
use crate::projects::windows::WindowIssue;
use crate::store::Scope;
use crate::worker::PublishedWorker;
use anyhow::Context;
use ratatui::Frame;
use ratatui::layout::Constraint::{Fill, Length};
use ratatui::layout::{Direction, Layout, Position, Rect};
use ratatui::widgets::{Block, Clear, List, ListState, Padding};
use std::{cmp::max_by_key, mem::replace};

const DEREGISTER: &str = "deregister";

#[derive(PartialEq, Eq)]
pub(super) enum Action {
    View(registry::Entry, View, Option<String>),
    Select(registry::Entry, Candidate),
    Open(registry::Entry),
    Close(Closing),
    CloseWorker(PublishedWorker, registry::Entry, Option<String>),
    Deregister(registry::Entry, Option<String>),
}

impl Action {
    fn options(item: Item<'_>) -> Option<Vec<Self>> {
        let project = item.project()?;
        let entry = &project.row.entry;
        let selection = || {
            project
                .candidate
                .as_ref()
                .map(|candidate| candidate.id.clone())
        };
        let view = |worker| Self::View(entry.clone(), worker, selection());
        let deregister = || Self::Deregister(entry.clone(), selection());
        if let Item::Member(_, _, member) = item {
            let close = |worker: &PublishedWorker| {
                Self::CloseWorker(worker.clone(), entry.clone(), selection())
            };
            return Some(match member {
                Member::Unplaced(_, WindowIssue::Unavailable) => return None,
                Member::Unplaced(worker, WindowIssue::Lost | WindowIssue::Pending) => {
                    vec![close(worker)]
                }
                Member::Window(worker, _) => {
                    vec![view(View::Worker(worker.clone())), close(worker)]
                }
            });
        }
        if !matches!(item, Item::Project(_)) {
            return None;
        }
        Some(match project.row.state {
            State::Missing => vec![deregister()],
            State::Unavailable(_) if project.candidates.is_empty() => return None,
            State::Unavailable(_) => project
                .candidates
                .iter()
                .cloned()
                .map(|candidate| Self::Select(entry.clone(), candidate))
                .collect(),
            State::NotRunning => vec![Self::Open(entry.clone()), deregister()],
            State::Running | State::Starting | State::Waiting(_) => {
                let close = Self::Close(Closing::project(project)?);
                vec![view(View::Lead), close, deregister()]
            }
        })
    }

    pub(super) fn label(&self) -> &str {
        match self {
            Self::View(..) => "view",
            Self::Select(_, candidate) => &candidate.label,
            Self::Open(_) => "open",
            Self::Close(_) | Self::CloseWorker(..) => "close",
            Self::Deregister(..) => DEREGISTER,
        }
    }
}

pub(super) enum MenuInput {
    Enter,
    Click(Position),
}

pub(super) struct Menu {
    actions: Vec<Action>,
    origin: Option<Position>,
    area: Rect,
    state: ListState,
}

impl Menu {
    pub(super) fn matches(&self, item: Item<'_>) -> bool {
        Action::options(item).is_some_and(|actions| self.actions == actions)
    }

    pub(super) fn move_highlight(&mut self, forward: bool) {
        let last = self.actions.len().saturating_sub(1);
        let current = self.state.selected();
        self.state.select(Some(if forward {
            current.map_or(0, |index| index.saturating_add(1).min(last))
        } else {
            current.map_or(last, |index| index.saturating_sub(1))
        }));
    }

    pub(super) fn highlighted(&self) -> Option<&Action> {
        self.actions.get(self.state.selected()?)
    }

    pub(super) fn action_at(&self, at: Position) -> Option<&Action> {
        if !self.area.contains(at) {
            return None;
        }
        let row = usize::from(at.y.saturating_sub(self.area.y));
        self.actions.get(self.state.offset().saturating_add(row))
    }

    #[expect(
        clippy::cast_possible_truncation,
        reason = "the row and width are bounded by the viewport; menu height is clipped to it"
    )]
    pub(super) fn draw(&mut self, frame: &mut Frame, list: Rect, row: usize, theme: &Theme) {
        let row = row.min(usize::from(list.height)) as u16;
        let x = self.origin.map_or(list.right(), |at| at.x);
        let y = self.origin.map_or(list.y.saturating_add(row), |at| at.y);
        let label_width = self
            .actions
            .iter()
            .fold(0, |width, action| width.max(action.label().chars().count()));
        let width = label_width.saturating_add(2).min(usize::from(list.width)) as u16;
        let popup = Rect::new(
            x,
            y,
            width,
            self.actions.len().min(usize::from(list.height)) as u16,
        );
        // In a one-row list, place the menu beside the opening cell to keep the footer visible.
        let (axis, offset) = if list.height == 1 {
            (Direction::Horizontal, x.saturating_sub(list.x))
        } else {
            (Direction::Vertical, y.saturating_sub(list.y))
        };
        let [before, _, after] =
            Layout::new(axis, [Length(offset), Length(1), Fill(1)]).areas(list);
        self.area = max_by_key(popup.clamp(before), popup.clamp(after), |r| r.area());
        let widget = List::new(self.actions.iter().map(Action::label))
            .block(Block::new().padding(Padding::horizontal(1)))
            .style(theme.style(StyleKey::Bar))
            .highlight_style(theme.style(StyleKey::Selection));
        frame.render_widget(Clear, self.area);
        frame.render_stateful_widget(widget, self.area, &mut self.state);
    }
}

impl Explorer {
    pub(super) fn activate(&mut self, origin: Option<Position>) {
        if let Some(actions) = self.tree.selected().and_then(Action::options) {
            self.mode = Mode::Menu(Menu {
                actions,
                origin,
                area: Rect::default(),
                state: ListState::default(),
            });
        } else {
            self.footer = shown(self.open());
        }
    }

    pub(super) fn pick_menu(&mut self, input: MenuInput) -> bool {
        let mode = replace(&mut self.mode, Mode::Browse);
        if let Mode::Menu(menu) = mode {
            let action = match input {
                MenuInput::Enter => menu.highlighted(),
                MenuInput::Click(at) => menu.action_at(at),
            };
            match action {
                Some(action) => self.perform_menu_action(action),
                None if matches!(input, MenuInput::Enter) => self.mode = Mode::Menu(menu),
                None => {}
            }
            return true;
        }
        self.mode = mode;
        false
    }

    fn select_candidate(
        &self,
        entry: &registry::Entry,
        candidate: &Candidate,
    ) -> anyhow::Result<Option<String>> {
        let _session = Scope::ProjectSession(&entry.path).reserve()?;
        let owner = entry
            .resolve(Some(&candidate.id))?
            .context(mux::OwnershipError::Unavailable)?;
        let live = owner.live.context(mux::OwnershipError::Unavailable)?;
        let target = Target::pane_on(owner.server, &live.pane.id)?;
        let note = if mux::same_server(owner.server, mux::backend()) {
            owner.server.show_in_view(&self.pane, &target)?;
            None
        } else {
            Some(owner.server.focus_existing(&target)?)
        };
        drop(
            self.choice
                .lock()
                .map_err(|_| anyhow::anyhow!("explorer selection lock poisoned"))?
                .insert(entry.clone(), candidate.id.clone()),
        );
        Ok(note)
    }

    fn perform_menu_action(&mut self, action: &Action) {
        let view = |target| {
            mux::backend()
                .show_in_view(&self.pane, &target)
                .map(|()| None)
        };
        let outcome = match action {
            Action::Close(closing) => {
                self.tree.cycle_projects(1);
                self.mode = Mode::Close(closing.clone());
                return;
            }
            Action::CloseWorker(worker, entry, selection) => {
                lifecycle::close_entry_worker(entry, worker, selection.as_deref())
            }
            Action::View(entry, worker, selection) => entry
                .local_target(&worker, selection.as_deref())
                .and_then(view),
            Action::Select(entry, candidate) => self.select_candidate(entry, candidate),
            Action::Open(entry) => start_project(entry, &self.theme)
                .map(Target::Window)
                .and_then(view),
            Action::Deregister(entry, selection) => {
                registry::deregister(entry, selection.as_deref()).and_then(|message| {
                    mux::backend().close_view(&self.pane)?;
                    Ok(Some(message))
                })
            }
        };
        self.footer = shown(outcome);
        if !matches!(action, Action::View(..)) {
            self.refresh();
        }
    }
}

#[cfg(test)]
impl Menu {
    pub(super) fn labels(&self) -> impl Iterator<Item = &str> + '_ {
        self.actions.iter().map(Action::label)
    }
}
