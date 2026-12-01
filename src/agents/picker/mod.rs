use crate::agents::ModelCatalogue;
use crate::skills::SkillName;
use crate::theme::Theme;
use crate::workspace_manifest::Tier;
use crate::workspace_manifest::WorkspaceManifest;
use anyhow::Result;
use camino::Utf8Path;
use form::{Decision, Form, Screen};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::{DefaultTerminal, Frame};

mod columns;
mod draw;
mod form;
#[cfg(test)]
mod tests;

pub(crate) enum Choice {
    Save(Box<WorkspaceManifest>),
    /// Launch with the manifest as it is.
    Keep,
    /// Stop the launch.
    Quit,
}

pub(crate) fn tiers(
    root: &Utf8Path,
    manifest: WorkspaceManifest,
    catalogue: &ModelCatalogue,
) -> Result<Choice> {
    let mut form = Form::new(Some(manifest), catalogue)?;
    form.enable_repair(catalogue)?;
    let decision = screen(root, &mut form, |form, key| form.key(key))?;
    choice(&form, decision)
}

fn choice(form: &Form, decision: Decision) -> Result<Choice> {
    Ok(match decision {
        Decision::Save => Choice::Save(Box::new(form.draft()?)),
        Decision::Keep => Choice::Keep,
        Decision::Quit => Choice::Quit,
    })
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SetupAction {
    Next,
    Back,
    Quit,
}

pub(crate) struct SetupTiers(Form);
impl SetupTiers {
    pub(crate) fn new(catalogue: &ModelCatalogue) -> Result<Self> {
        Ok(Self(Form::new(None, catalogue)?))
    }
    pub(crate) fn draft(&self, entry: SkillName) -> Result<WorkspaceManifest> {
        let (tiers, entry_agent) = self.0.bindings()?;
        Ok(WorkspaceManifest {
            entry,
            entry_agent,
            tiers,
            bindings: Default::default(),
            source: None,
            checkin: None,
            recheck: None,
            worktree: None,
            workers: None,
        })
    }

    fn key(form: &mut Form, key: KeyCode) -> Result<Option<SetupAction>> {
        if matches!(key, KeyCode::Esc | KeyCode::Left) && matches!(form.screen, Screen::Tiers) {
            return Ok(Some(SetupAction::Back));
        }
        Ok(form.key(key)?.map(|decision| match decision {
            Decision::Save | Decision::Keep => SetupAction::Next,
            Decision::Quit => SetupAction::Quit,
        }))
    }

    pub(crate) fn pick(&mut self, root: &Utf8Path) -> Result<SetupAction> {
        screen(root, &mut self.0, Self::key)
    }
}

fn screen<T>(
    root: &Utf8Path,
    form: &mut Form,
    on_key: impl FnMut(&mut Form, KeyCode) -> Result<Option<T>>,
) -> Result<T> {
    let theme = Theme::load()?;
    let mut terminal = ratatui::init();
    let result = run_form(&mut terminal, root, form, &theme, on_key);
    ratatui::restore();
    result
}

fn run_form<T>(
    terminal: &mut DefaultTerminal,
    root: &Utf8Path,
    form: &mut Form,
    theme: &Theme,
    mut on_key: impl FnMut(&mut Form, KeyCode) -> Result<Option<T>>,
) -> Result<T> {
    loop {
        terminal.draw(|frame| draw::form(frame, form, theme, root.as_str()))?;
        if let Some(choice) = on_key(form, read_key()?)? {
            return Ok(choice);
        }
    }
}

pub(crate) fn read_key() -> Result<KeyCode> {
    loop {
        if let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
        {
            return Ok(key.code);
        }
    }
}

pub(crate) fn model(
    terminal: &mut DefaultTerminal,
    theme: &Theme,
    catalogue: &ModelCatalogue,
    source: &str,
) -> Result<Option<String>> {
    let mut columns =
        columns::Columns::new(&columns::families(catalogue), Some(source))?.model_only();
    loop {
        terminal.draw(|frame: &mut Frame| draw::model(frame, theme, &columns, source))?;
        let key = read_key()?;
        if key == KeyCode::Char('q') {
            return Ok(None);
        }
        match columns.key(key)? {
            columns::Pick::Selected(value) => return Ok(Some(value)),
            columns::Pick::Cancelled => return Ok(None),
            columns::Pick::Pending => continue,
        }
    }
}

/// Reuses CONFIG's terminal and the same editable form as setup and startup.
pub(crate) fn configure(
    terminal: &mut DefaultTerminal,
    root: &Utf8Path,
    manifest: WorkspaceManifest,
    catalogue: &ModelCatalogue,
    theme: &Theme,
    tier: Tier,
) -> Result<Choice> {
    let mut form = Form::new(Some(manifest), catalogue)?;
    form.select_agent(tier, 0)?;
    let decision = run_form(terminal, root, &mut form, theme, |form, key| form.key(key))?;
    choice(&form, decision)
}
