pub(super) use crate::projects::snapshot::Project;
use crate::projects::{
    panels::{Panel, Range},
    status::Segment,
    windows::{WindowIssue, WindowKind},
};

use crate::selection::cycle;
use crate::skills::SkillName;
use crate::theme::Theme;
use crate::worker::PublishedWorker;
use chrono::{DateTime, Utc};
use std::collections::{BTreeSet, HashSet};
use std::mem;
use std::time::Duration;

impl Project {
    fn members<'a>(&'a self, skill: &'a SkillName) -> impl Iterator<Item = Item<'a>> {
        self.agents.iter().flat_map(move |agents| {
            let windows = agents.windows.iter().filter_map(move |w| match &w.kind {
                WindowKind::Worker(worker, r) if r == skill => Some(Item::Member(
                    self,
                    skill,
                    Member::Window(worker, &w.segment),
                )),
                WindowKind::Lead | WindowKind::Worker(..) => None,
            });
            let unplaced = agents
                .unplaced
                .iter()
                .filter(move |(_, r, _)| r == skill)
                .map(|(id, r, issue)| Item::Member(self, r, Member::Unplaced(id, *issue)));
            windows.chain(unplaced)
        })
    }

    fn skills(&self) -> impl DoubleEndedIterator<Item = &SkillName> {
        let mut skills = BTreeSet::new();
        if let Some(agents) = &self.agents {
            skills.extend(agents.windows.iter().filter_map(|w| match &w.kind {
                WindowKind::Worker(_, skill) => Some(skill),
                WindowKind::Lead => None,
            }));
            skills.extend(agents.unplaced.iter().map(|(_, skill, _)| skill));
        }
        skills.into_iter()
    }
}

pub(super) const SPINNER_FRAME: Duration = Duration::from_millis(120);

fn spinner(now: DateTime<Utc>, theme: &Theme) -> &str {
    theme.spinner(
        now.timestamp_millis()
            .div_euclid(i64::from(SPINNER_FRAME.subsec_millis())),
    )
}

/// A panel's row; CONFIG and TELEMETRY open their first child.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Heading {
    Config,
    Telemetry,
    Help,
}

impl Heading {
    pub fn panel(self) -> Panel {
        match self {
            Self::Config => Panel::Config { project: None },
            Self::Telemetry => Panel::Telemetry {
                range: Range::Today,
            },
            Self::Help => Panel::Help,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Item<'a> {
    Header,
    Panel(Heading),
    /// A config scope: the global one under CONFIG, or a project's under
    /// [`Item::ProjectScopes`].
    Scope(Option<&'a Project>),
    /// The folder of project scopes under CONFIG, closed by default.
    ProjectScopes,
    /// A child of TELEMETRY, which is never collapsed.
    Range(Range),
    Project(&'a Project),
    Folder(&'a Project, &'a SkillName),
    Member(&'a Project, &'a SkillName, Member<'a>),
}

#[derive(Clone, Copy)]
pub(super) enum Member<'a> {
    Window(&'a PublishedWorker, &'a Segment),
    Unplaced(&'a PublishedWorker, WindowIssue),
}

/// What the cursor is on, by name, so a refresh that reorders rows keeps the selection.
#[derive(PartialEq, Eq)]
enum Key<'a> {
    Header,
    Panel(Heading),
    Scope(Option<&'a str>),
    ProjectScopes,
    Range(Range),
    Project(&'a str),
    Folder(&'a str, &'a SkillName),
    Window(&'a str, &'a str),
    Unplaced(&'a str, &'a str),
}

impl<'a> Item<'a> {
    pub fn project(self) -> Option<&'a Project> {
        match self {
            Item::Project(project) | Item::Folder(project, _) | Item::Member(project, _, _) => {
                Some(project)
            }
            Item::Header
            | Item::Panel(_)
            | Item::Scope(_)
            | Item::ProjectScopes
            | Item::Range(_) => None,
        }
    }

    fn key(self) -> Key<'a> {
        match self {
            Item::Header => Key::Header,
            Item::Panel(heading) => Key::Panel(heading),
            Item::Scope(project) => {
                Key::Scope(project.map(|project| project.row.entry.name.as_str()))
            }
            Item::ProjectScopes => Key::ProjectScopes,
            Item::Range(range) => Key::Range(range),
            Item::Project(project) => Key::Project(project.row.entry.name.as_str()),
            Item::Folder(project, skill) => Key::Folder(project.row.entry.name.as_str(), skill),
            Item::Member(project, _, Member::Window(worker, _)) => {
                Key::Window(project.row.entry.name.as_str(), &worker.id)
            }
            Item::Member(project, _, Member::Unplaced(worker, _)) => {
                Key::Unplaced(project.row.entry.name.as_str(), &worker.id)
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Tree {
    projects: Vec<Project>,
    collapsed: HashSet<String>,
    collapsed_folders: HashSet<(String, SkillName)>,
    project_scopes_expanded: bool,
    cursor: usize,
}

impl Tree {
    pub fn projects(&self) -> &[Project] {
        &self.projects
    }

    pub fn replace(&mut self, projects: Vec<Project>) {
        let old = mem::replace(&mut self.projects, projects);
        let selected = self.items_of(&old).get(self.cursor).map(|item| item.key());
        let items = self.items();
        self.cursor = match selected.and_then(|key| items.iter().position(|item| item.key() == key))
        {
            Some(index) => index,
            // The selected row is gone; stay at the same height rather than jump to the top.
            None => self.cursor.min(items.len().saturating_sub(1)),
        };
    }

    pub fn items(&self) -> Vec<Item<'_>> {
        self.items_of(&self.projects)
    }

    fn items_of<'a>(&self, projects: &'a [Project]) -> Vec<Item<'a>> {
        let mut items = vec![Item::Header];
        for project in projects {
            items.push(Item::Project(project));
            if project.agents.is_some() && !self.collapsed.contains(project.row.entry.name.as_str())
            {
                for skill in project.skills() {
                    items.push(Item::Folder(project, skill));
                    if !self
                        .collapsed_folders
                        .contains(&(project.row.entry.name.as_str().to_owned(), skill.clone()))
                    {
                        items.extend(project.members(skill));
                    }
                }
            }
        }
        items.extend([
            Item::Panel(Heading::Config),
            Item::Scope(None),
            Item::ProjectScopes,
        ]);
        if self.project_scopes_expanded {
            items.extend(projects.iter().map(|project| Item::Scope(Some(project))));
        }
        items.push(Item::Panel(Heading::Telemetry));
        items.extend(Range::ALL.map(Item::Range));
        items.push(Item::Panel(Heading::Help));
        items
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn select_row(&mut self, row: usize) -> bool {
        if row >= self.items().len() {
            return false;
        }
        self.cursor = row;
        true
    }

    pub fn selected(&self) -> Option<Item<'_>> {
        self.items().get(self.cursor).copied()
    }

    pub fn up(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub fn down(&mut self) {
        if let Some(next) = self
            .items()
            .iter()
            .enumerate()
            .find_map(|(index, _)| (index > self.cursor).then_some(index))
        {
            self.cursor = next;
        }
    }

    pub fn expand(&mut self) {
        match self.selected() {
            Some(Item::Project(project)) if project.agents.is_some() => {
                let name = project.row.entry.name.as_str().to_owned();
                self.collapsed.remove(&name);
            }
            Some(Item::Folder(project, skill)) => {
                let key = (project.row.entry.name.as_str().to_owned(), skill.clone());
                self.collapsed_folders.remove(&key);
            }
            Some(Item::ProjectScopes) => self.project_scopes_expanded = true,
            Some(
                Item::Project(_)
                | Item::Header
                | Item::Panel(_)
                | Item::Scope(_)
                | Item::Range(_)
                | Item::Member(..),
            )
            | None => {}
        }
    }

    pub fn toggle_branch(&mut self) {
        match self.selected() {
            Some(Item::Project(project)) if project.skills().next().is_some() => {
                let name = project.row.entry.name.as_str().to_owned();
                if !self.collapsed.remove(&name) {
                    self.collapsed.insert(name);
                }
            }
            Some(Item::Folder(project, skill)) => {
                let key = (project.row.entry.name.as_str().to_owned(), skill.clone());
                if !self.collapsed_folders.remove(&key) {
                    self.collapsed_folders.insert(key);
                }
            }
            Some(Item::ProjectScopes) => {
                self.project_scopes_expanded = !self.project_scopes_expanded;
            }
            Some(
                Item::Project(_)
                | Item::Header
                | Item::Panel(_)
                | Item::Scope(_)
                | Item::Range(_)
                | Item::Member(..),
            )
            | None => {}
        }
    }

    /// Cycles running projects, landing on their project rows.
    pub fn cycle_projects(&mut self, steps: isize) -> bool {
        let current = self
            .selected()
            .and_then(Item::project)
            .map(|p| p.row.entry.name.as_str());
        let projects: Vec<&str> = self
            .projects
            .iter()
            .filter(|p| p.agents.is_some())
            .map(|p| p.row.entry.name.as_str())
            .collect();
        let index = projects.iter().position(|&p| Some(p) == current);
        let Some(project) = cycle(&projects, index, steps).map(|p| (*p).to_owned()) else {
            return false;
        };
        self.select(Key::Project(&project));
        true
    }

    /// Cycles the lead and worker windows; off either, lands on the lead.
    pub fn cycle_windows(&mut self, steps: isize) -> bool {
        let Some(project) = self.selected().and_then(Item::project) else {
            return false;
        };
        let name = project.row.entry.name.as_str();
        let Some(agents) = &project.agents else {
            return false;
        };
        let mut windows = vec![None];
        windows.extend(
            agents
                .windows
                .iter()
                .filter_map(|window| match &window.kind {
                    WindowKind::Worker(worker, skill) => Some(Some((worker.id.as_str(), skill))),
                    WindowKind::Lead => None,
                }),
        );
        let current = self.selected().map(Item::key);
        let index = windows.iter().position(|&window| {
            current == Some(window.map_or(Key::Project(name), |(w, _)| Key::Window(name, w)))
        });
        let Some(window) = cycle(&windows, index, steps) else {
            return false;
        };
        let project = name.to_owned();
        let window = window.map(|(w, skill)| (w.to_owned(), skill.clone()));
        match window {
            Some((window, skill)) => {
                self.collapsed.remove(&project);
                self.collapsed_folders
                    .remove(&(project.clone(), skill.clone()));
                self.select(Key::Window(&project, &window));
            }
            None => self.select(Key::Project(&project)),
        }
        true
    }

    fn select(&mut self, key: Key<'_>) {
        #[expect(clippy::expect_used, reason = "the navigation target is visible")]
        let cursor = self
            .items()
            .iter()
            .position(|item| item.key() == key)
            .expect("the target row is listed");
        self.cursor = cursor;
    }

    pub fn collapse(&mut self) {
        let Some(item) = self.selected() else {
            return;
        };
        if let Item::ProjectScopes | Item::Scope(Some(_)) = item {
            self.project_scopes_expanded = false;
            self.select(Key::ProjectScopes);
            return;
        }
        let Some(project) = item.project() else {
            return;
        };
        let name = project.row.entry.name.as_str().to_owned();
        match item {
            Item::Member(_, skill, _) => {
                let skill = skill.clone();
                self.collapsed_folders.insert((name.clone(), skill.clone()));
                self.select(Key::Folder(&name, &skill));
            }
            Item::Project(_) | Item::Folder(..) => {
                self.collapsed.insert(name.clone());
                self.select(Key::Project(&name));
            }
            Item::Header
            | Item::Panel(_)
            | Item::Scope(_)
            | Item::ProjectScopes
            | Item::Range(_) => {}
        }
    }
}

mod render;

#[cfg(test)]
pub(super) mod tests;
