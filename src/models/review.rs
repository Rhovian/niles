use super::Project;
use super::replacement::{Batch, ModelId};
use crate::agents::{AgentSpec, ModelCatalogue, picker};
use crate::projects::registry::{self, ProjectName};
use crate::selection::Selection;
use crate::theme::{StyleKey, Theme};
use crate::workspace_manifest::setup::{self, SetupSelection};
use anyhow::{Context, Result, ensure};
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::{Constraint, Layout};
use ratatui::widgets::{List, ListItem, ListState, Paragraph, Wrap};
use std::collections::BTreeMap;
use std::io::{self, IsTerminal};
use std::iter;

pub(super) fn run(
    source: Option<ModelId>,
    all: bool,
    names: &[String],
    setup: Option<&SetupSelection>,
) -> Result<()> {
    ensure!(
        io::stdin().is_terminal() && io::stdout().is_terminal(),
        "run models replace in a terminal to review the changes"
    );
    let projects = if all || !names.is_empty() {
        let mut registry: BTreeMap<_, _> = registry::entries()?
            .into_iter()
            .map(Project::from)
            .map(|project| (project.name.clone(), project))
            .collect();
        if all {
            registry.into_values().collect()
        } else {
            let mut names = names.to_vec();
            names.sort_unstable();
            names.dedup();
            names
                .iter()
                .map(|name| {
                    registry
                        .remove(name)
                        .with_context(|| format!("project {name:?} is not registered"))
                })
                .collect::<Result<_>>()?
        }
    } else {
        vec![Project::current()?]
    };
    let theme = Theme::load()?;
    let mut terminal = ratatui::init();
    let result = replace(&mut terminal, &theme, Batch::load(projects, setup), source);
    ratatui::restore();
    for line in result? {
        println!("{line}");
    }
    Ok(())
}

#[expect(clippy::wildcard_enum_match_arm, reason = "ignore unbound picker keys")]
pub(crate) fn configure(
    terminal: &mut DefaultTerminal,
    theme: &Theme,
    project: Option<&ProjectName>,
) -> Result<()> {
    let projects = registry::entries()?.into_iter().map(|entry| {
        let selected = project == Some(&entry.name);
        (Project::from(entry), selected)
    });
    let mut projects = Selection::new(projects).context("no registered projects")?;
    loop {
        draw(
            terminal,
            theme,
            "Choose projects for model replacement",
            "↑↓ move · space toggle · ↵ continue · esc cancel",
            &projects,
            |(project, selected)| {
                let mark = if *selected { "x" } else { " " };
                format!("[{mark}] {}", project.name)
            },
        )?;
        match picker::read_key()? {
            KeyCode::Up => projects.move_focus(false),
            KeyCode::Down => projects.move_focus(true),
            KeyCode::Char(' ') => projects.current_mut().1 = !projects.current().1,
            KeyCode::Enter if projects.iter().any(|(_, selected)| *selected) => break,
            KeyCode::Esc | KeyCode::Char('q') => return Ok(()),
            _ => continue,
        }
    }
    let projects = projects
        .iter()
        .filter(|(_, selected)| *selected)
        .map(|(project, _)| Project {
            name: project.name.clone(),
            root: project.root.clone(),
        })
        .collect::<Vec<_>>();
    let Some(setup) = choose_setup(terminal, theme, &projects)? else {
        return Ok(());
    };
    let results = replace(terminal, theme, Batch::load(projects, setup.as_ref()), None)?;
    select(
        terminal,
        theme,
        "Model replacement results",
        "↑↓ move · ↵/esc close",
        results,
        Clone::clone,
    )?;
    Ok(())
}

fn choose_setup(
    terminal: &mut DefaultTerminal,
    theme: &Theme,
    projects: &[Project],
) -> Result<Option<Option<SetupSelection>>> {
    let setups = setup::available(projects.iter().map(|project| project.root.as_path()))?;
    if setups.is_empty() {
        return Ok(Some(None));
    }
    select(
        terminal,
        theme,
        "Choose which manifests to update",
        "↑↓ move · ↵ choose · esc cancel",
        iter::once(("Project manifests".to_owned(), None)).chain(
            setups
                .into_iter()
                .map(|(label, setup)| (label, Some(setup))),
        ),
        |(label, _)| label.clone(),
    )
    .map(|choice| choice.map(|(_, setup)| setup))
}

fn replace(
    terminal: &mut DefaultTerminal,
    theme: &Theme,
    batch: Batch,
    source: Option<ModelId>,
) -> Result<Vec<String>> {
    let source = match source {
        Some(source) => source,
        None => {
            let sources = batch.sources();
            if sources.is_empty() {
                let mut results = batch.skipped();
                results.push("No saved models in the chosen manifests".to_owned());
                return Ok(results);
            }
            let Some(source) = select(
                terminal,
                theme,
                "Choose a saved model to replace",
                "↑↓ move · ↵ choose · esc cancel",
                sources,
                ModelId::to_string,
            )?
            else {
                return Ok(Vec::new());
            };
            source
        }
    };
    let original = batch.efforts(&source);
    if original.is_empty() {
        let mut results = batch.skipped();
        results.push(format!(
            "No selections for {source} in the chosen manifests"
        ));
        return Ok(results);
    }
    let catalogue = ModelCatalogue::default();
    let Some(target) = picker::model(terminal, theme, &catalogue, &source.spec(None)?.canonical())?
    else {
        return Ok(Vec::new());
    };
    let target = AgentSpec::parse(&target)?;
    let available = catalogue
        .inventory(target.family())?
        .and_then(|models| models.get(target.model()))
        .context("chosen model disappeared from the catalogue")?;
    let mut efforts = BTreeMap::new();
    for effort in original {
        let keep = match &effort {
            Some(value) => available.efforts.contains(value),
            None => available.efforts.is_empty(),
        };
        let replacement = if keep {
            effort.clone()
        } else {
            let choices = if available.efforts.is_empty() {
                vec![None]
            } else {
                available.efforts.iter().cloned().map(Some).collect()
            };
            let previous = effort.as_deref().map_or_else(
                || "no saved effort".to_owned(),
                |value| format!("saved effort {value:?}"),
            );
            let title = format!("Choose effort for {:?} ({previous})", target.model());
            let Some(choice) = select(
                terminal,
                theme,
                &title,
                "↑↓ move · ↵ choose · esc cancel",
                choices,
                |choice| match choice {
                    Some(value) => value.clone(),
                    None => "Use no effort".to_owned(),
                },
            )?
            else {
                return Ok(Vec::new());
            };
            choice
        };
        efforts.insert(effort, replacement);
    }
    let old = source.spec(None)?;
    let provider_changed = old.provider() != target.provider();
    let heading = if provider_changed {
        format!(
            "Review provider change · {} → {}",
            describe_provider(&old),
            describe_provider(&target)
        )
    } else {
        format!("Review model replacement · {}", describe_provider(&target))
    };
    let preview = batch.preview(&source, &ModelId::from(&target), &efforts);
    let mut rows = preview.rows().peekable();
    if rows.peek().is_none() {
        drop(rows);
        return Ok(preview.skipped);
    }
    let confirm = select(
        terminal,
        theme,
        &heading,
        "↑↓ review fields · ↵ apply reviewed changes · esc cancel",
        rows.chain(preview.skipped.iter().cloned()),
        Clone::clone,
    )?;
    if confirm.is_none() {
        return Ok(Vec::new());
    }
    Ok(preview.apply())
}

fn describe_provider(spec: &AgentSpec) -> &str {
    match spec.provider() {
        Some(provider) => provider,
        None => "unknown provider",
    }
}

#[expect(clippy::wildcard_enum_match_arm, reason = "ignore unbound picker keys")]
fn select<T>(
    terminal: &mut DefaultTerminal,
    theme: &Theme,
    title: &str,
    hints: &str,
    options: impl IntoIterator<Item = T>,
    label: impl Fn(&T) -> String,
) -> Result<Option<T>> {
    let Some(mut rows) = Selection::new(options) else {
        return Ok(None);
    };
    loop {
        draw(terminal, theme, title, hints, &rows, &label)?;
        match picker::read_key()? {
            KeyCode::Up => rows.move_focus(false),
            KeyCode::Down => rows.move_focus(true),
            KeyCode::Enter => return Ok(Some(rows.into_current())),
            KeyCode::Esc | KeyCode::Char('q') => return Ok(None),
            _ => continue,
        }
    }
}

fn draw<T>(
    terminal: &mut DefaultTerminal,
    theme: &Theme,
    title: &str,
    hints: &str,
    rows: &Selection<T>,
    label: impl Fn(&T) -> String,
) -> Result<()> {
    terminal.draw(|frame| {
        let [heading, body, detail, footer] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Fill(1),
            Constraint::Length(8),
            Constraint::Length(2),
        ])
        .areas(frame.area());
        frame.render_widget(
            Paragraph::new(title).style(theme.style(StyleKey::Heading)),
            heading,
        );
        let items = rows.iter().map(|row| {
            let label = label(row);
            let first = match label.split_once('\n') {
                Some((first, _)) => first,
                None => &label,
            };
            ListItem::new(first.to_owned())
        });
        frame.render_stateful_widget(
            List::new(items).highlight_style(theme.style(StyleKey::Selection)),
            body,
            &mut ListState::default().with_selected(Some(rows.position())),
        );
        frame.render_widget(
            Paragraph::new(label(rows.current())).wrap(Wrap { trim: false }),
            detail,
        );
        frame.render_widget(
            Paragraph::new(hints).style(theme.style(StyleKey::Muted)),
            footer,
        );
    })?;
    Ok(())
}
