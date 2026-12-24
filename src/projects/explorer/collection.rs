use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver},
    },
    thread,
    time::Instant,
};

use anyhow::Result;

use super::{Explorer, Mode, REFRESH, tree::Project};
use crate::diagnostics::{self, Context, Operation};
use crate::mux;
use crate::projects::{registry::Entry, rows::State, snapshot::collect};

pub(super) const REFRESH_FAILED: &str = "refresh failed, retrying";

pub(super) type Choice = Arc<Mutex<BTreeMap<Entry, String>>>;

fn collect_for(choices: &Choice) -> Result<Vec<Project>> {
    let lock = || {
        choices
            .lock()
            .map_err(|_| anyhow::anyhow!("explorer selection lock poisoned"))
    };
    let saved = lock()?.clone();
    let projects = collect(&saved)?;
    lock()?.retain(|entry, id| {
        saved.get(entry) != Some(id)
            || projects.iter().any(|project| {
                &project.row.entry == entry
                    && (project
                        .candidate
                        .as_ref()
                        .is_some_and(|candidate| candidate.id == *id)
                        || matches!(&project.row.state, State::Unavailable(cause)
                            if *cause != crate::diagnostics::Cause::AmbiguousOwnership))
            })
    });
    Ok(projects)
}

impl Explorer {
    /// Collects in place, for an action whose next step reads the result.
    pub(super) fn refresh(&mut self) {
        let started = Instant::now();
        self.accept_collection(started, collect_for(&self.choice));
    }

    pub(super) fn accept_collection(&mut self, started: Instant, projects: Result<Vec<Project>>) {
        if started <= self.collected {
            return;
        }
        self.collected = started;
        // ratatui 0.30.2 Terminal::draw renders application-owned state; it cannot retain refreshes:
        // https://docs.rs/ratatui/0.30.2/ratatui/struct.Terminal.html#method.draw
        // Keep the whole last successful snapshot rather than present partial data as current.
        // Candidate choices belong to a pane, even when explorers share the same project registry.
        let backend = mux::backend();
        let namespace = backend
            .recorded_socket_id()
            .unwrap_or_else(|| backend.namespace());
        let view = format!("{namespace}:{}", self.pane);
        diagnostics::observe_result(
            Operation::ExplorerRefresh,
            Context::session_only(&view),
            &projects,
        );
        self.refresh_failed = projects.is_err();
        if let Ok(projects) = projects {
            let context = |entry: &Entry| {
                Context::session(&entry.path, &format!("{view}:{}", entry.name.as_str()))
            };
            for previous in self.tree.projects() {
                if matches!(previous.row.state, State::Unavailable(_))
                    && !projects
                        .iter()
                        .any(|project| project.row.entry == previous.row.entry)
                {
                    diagnostics::observe(
                        Operation::ProjectStatus,
                        context(&previous.row.entry),
                        None,
                    );
                }
            }
            for project in &projects {
                let cause = if let State::Unavailable(cause) = project.row.state {
                    Some(cause)
                } else {
                    None
                };
                diagnostics::observe(Operation::ProjectStatus, context(&project.row.entry), cause);
            }
            let cursor = self.tree.cursor();
            self.tree.replace(projects);
            // A row shift can put a different item next to the menu.
            if let Mode::Menu(menu) = &self.mode
                && (cursor != self.tree.cursor()
                    || !self.tree.selected().is_some_and(|item| menu.matches(item)))
            {
                self.mode = Mode::Browse;
            }
        }
    }
}

/// Collects every `REFRESH` on its own thread, so a slow collect never stalls drawing. Each result
/// carries when its collect began.
pub(super) fn collector(choice: Choice) -> Receiver<(Instant, Result<Vec<Project>>)> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        loop {
            thread::sleep(REFRESH);
            let started = Instant::now();
            if sender.send((started, collect_for(&choice))).is_err() {
                break;
            }
        }
    });
    receiver
}
