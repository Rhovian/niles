use crate::agents::ModelCatalogue;
use crate::agents::{self, AgentSpec};
use crate::selection::Selection;
use crate::util::find_on_path;
use anyhow::{Context, Result};
use ratatui::crossterm::event::KeyCode;
use std::iter;

#[derive(Clone)]
pub(super) struct Family {
    pub name: String,
    pub installed: bool,
    pub models: Result<Vec<Model>, String>,
}

impl Family {
    pub(super) fn catalogue_issue(&self) -> Option<&'static str> {
        match &self.models {
            Err(_) => Some("catalogue error"),
            Ok(models) if self.installed && models.is_empty() => Some("no models"),
            Ok(_) => None,
        }
    }
}

#[derive(Clone)]
pub(super) struct Model {
    pub name: String,
    pub efforts: Vec<String>,
}

pub(super) fn families(catalogue: &ModelCatalogue) -> Vec<Family> {
    agents::profiles()
        .map(|profile| {
            let name = profile.id;
            let models = catalogue
                .models(name)
                .map(|models| {
                    models
                        .map(|(name, efforts)| Model {
                            name: name.to_owned(),
                            efforts: efforts.to_vec(),
                        })
                        .collect()
                })
                .map_err(|error| error.to_string());
            Family {
                name: name.to_owned(),
                installed: find_on_path(profile.binary).is_some(),
                models,
            }
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Column {
    Family,
    Model,
    Effort,
}

pub(super) enum Pick {
    Pending,
    Cancelled,
    Selected(String),
}

pub(super) fn choices<T>(
    values: impl IntoIterator<Item = T>,
    preferred: impl Fn(&T) -> bool,
) -> Option<Selection<Option<T>>> {
    let mut values = values.into_iter().peekable();
    values.peek()?;
    let mut selection = Selection::new(iter::once(None).chain(values.map(Some)))?;
    selection.prefer(|value| value.as_ref().is_some_and(&preferred));
    Some(selection)
}

/// Selections are tentative until the last column completes. Back navigation never edits a binding.
pub(crate) struct Columns {
    pub(super) families: Selection<Option<Family>>,
    pub(super) models: Option<Selection<Option<Model>>>,
    pub(super) efforts: Option<Selection<Option<String>>>,
    pub(super) column: Column,
    current: Option<String>,
    choose_effort: bool,
}

impl Columns {
    pub(super) fn new(families: &[Family], current: Option<&str>) -> Result<Self> {
        let families = choices(families.iter().cloned(), |family| {
            current.is_some_and(|value| family.name == agents::parts(value).0)
        })
        .context("picker has no agent families")?;
        let mut picker = Self {
            families,
            models: None,
            efforts: None,
            column: Column::Family,
            current: current.map(str::to_owned),
            choose_effort: true,
        };
        picker.select_model();
        Ok(picker)
    }

    pub(super) fn model_only(mut self) -> Self {
        self.choose_effort = false;
        self.efforts = None;
        self
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "unbound terminal keys leave the selection unchanged"
    )]
    pub(super) fn key(&mut self, key: KeyCode) -> Result<Pick> {
        match key {
            KeyCode::Up | KeyCode::Down => {
                let forward = key == KeyCode::Down;
                match self.column {
                    Column::Family => {
                        self.families.move_focus(forward);
                        self.select_model();
                    }
                    Column::Model => {
                        if let Some(models) = &mut self.models {
                            models.move_focus(forward);
                        }
                        self.select_effort();
                    }
                    Column::Effort => {
                        if let Some(efforts) = &mut self.efforts {
                            efforts.move_focus(forward);
                        }
                    }
                }
            }
            KeyCode::Left | KeyCode::Esc => {
                self.column = match self.column {
                    Column::Family => return Ok(Pick::Cancelled),
                    Column::Model => Column::Family,
                    Column::Effort => Column::Model,
                };
            }
            KeyCode::Right | KeyCode::Enter => {
                let Some(family) = self.families.current() else {
                    return Ok(Pick::Pending);
                };
                let model = self
                    .models
                    .as_ref()
                    .and_then(|models| models.current().as_ref());
                match (self.column, model, &self.efforts) {
                    (Column::Family, _, _) if self.models.is_some() => self.column = Column::Model,
                    (Column::Model, Some(_), Some(_)) => {
                        self.column = Column::Effort;
                    }
                    (Column::Model, Some(model), None) => {
                        return Self::selected(family, model, None);
                    }
                    (Column::Effort, Some(model), Some(efforts)) => {
                        if let Some(effort) = efforts.current() {
                            return Self::selected(family, model, Some(effort));
                        }
                    }
                    (Column::Family | Column::Model | Column::Effort, _, _) => {}
                }
            }
            _ => return Ok(Pick::Pending),
        }
        Ok(Pick::Pending)
    }

    fn selected(family: &Family, model: &Model, effort: Option<&str>) -> Result<Pick> {
        Ok(Pick::Selected(
            AgentSpec::from_parts(&family.name, &model.name, effort)?.canonical(),
        ))
    }

    fn select_model(&mut self) {
        self.models = self.families.current().as_ref().and_then(|family| {
            let current = self
                .current
                .as_deref()
                .map(agents::parts)
                .filter(|(name, _, _)| *name == family.name);
            match &family.models {
                Ok(models) => choices(models.iter().cloned(), |model| {
                    current.is_some_and(|(_, name, _)| name == model.name)
                }),
                Err(_) => None,
            }
        });
        self.select_effort();
    }

    fn select_effort(&mut self) {
        if !self.choose_effort {
            self.efforts = None;
            return;
        }
        self.efforts = self.models.as_ref().and_then(|models| {
            let model = models.current().as_ref()?;
            let family = self.families.current().as_ref()?;
            let effort = self
                .current
                .as_deref()
                .map(agents::parts)
                .filter(|(name, id, _)| *name == family.name && *id == model.name)
                .and_then(|(_, _, effort)| effort);
            choices(model.efforts.iter().cloned(), |candidate| {
                Some(candidate.as_str()) == effort
            })
        });
    }
}
