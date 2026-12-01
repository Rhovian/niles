use super::columns::{self, Columns, Family, Pick};
use crate::agents::AgentSpec;
use crate::agents::ModelCatalogue;
use crate::selection::Selection;
use crate::workspace_manifest::{AgentField, Tier, check, repair};
use crate::workspace_manifest::{TierBinding, Tiers, WorkspaceManifest};
use anyhow::{Context, Result};
use ratatui::crossterm::event::KeyCode;
use std::iter;

pub(super) const TIERS: [Tier; 4] = [
    Tier::Standard,
    Tier::Frontier,
    Tier::Economy,
    Tier::Mechanical,
];

fn agents(manifest: Option<&WorkspaceManifest>, tier: Tier) -> impl Iterator<Item = Option<&str>> {
    let binding = manifest.and_then(|manifest| manifest.tiers.get(tier));
    iter::once(binding.map(|binding| binding.primary.as_str())).chain(
        binding
            .into_iter()
            .flat_map(|binding| binding.secondaries.iter().map(|agent| Some(agent.as_str()))),
    )
}

pub(super) enum EditRow {
    Primary { tier: Tier, value: Option<String> },
    Secondary { tier: Tier, value: String },
    Entry,
}

impl EditRow {
    fn tier(&self) -> Option<Tier> {
        match self {
            Self::Primary { tier, .. } | Self::Secondary { tier, .. } => Some(*tier),
            Self::Entry => None,
        }
    }

    fn value(&self) -> Option<&str> {
        match self {
            Self::Primary { value, .. } => value.as_deref(),
            Self::Secondary { value, .. } => Some(value),
            Self::Entry => None,
        }
    }
}

pub(super) enum Screen {
    Tiers,
    Editing {
        tier: Tier,
        append: bool,
        columns: Box<Columns>,
    },
    Entry {
        choices: Selection<Option<String>>,
    },
    Review,
}

pub(super) enum Decision {
    Save,
    Keep,
    Quit,
}

pub(super) struct Form {
    pub original: Option<WorkspaceManifest>,
    pub entry_agent: Option<String>,
    pub screen: Screen,
    pub selection: Selection<EditRow>,
    pub error: String,
    families: Vec<Family>,
    repair: Option<ModelCatalogue>,
    pub review_position: usize,
}

impl Form {
    pub fn new(original: Option<WorkspaceManifest>, catalogue: &ModelCatalogue) -> Result<Self> {
        let rows = TIERS
            .into_iter()
            .flat_map(|tier| {
                let binding = original
                    .as_ref()
                    .and_then(|manifest| manifest.tiers.get(tier));
                iter::once(EditRow::Primary {
                    tier,
                    value: binding.map(|b| b.primary.clone()),
                })
                .chain(binding.into_iter().flat_map(move |b| {
                    b.secondaries
                        .iter()
                        .cloned()
                        .map(move |value| EditRow::Secondary { tier, value })
                }))
            })
            .chain(iter::once(EditRow::Entry));
        let selection = Selection::new(rows).context("picker has no tier rows")?;
        Ok(Self {
            entry_agent: original
                .as_ref()
                .map(|manifest| manifest.entry_agent.clone()),
            original,
            screen: Screen::Tiers,
            selection,
            error: String::new(),
            families: columns::families(catalogue),
            repair: None,
            review_position: 0,
        })
    }

    pub fn enable_repair(&mut self, catalogue: &ModelCatalogue) -> Result<()> {
        let Some((field, reason)) = self.original.as_ref().and_then(|manifest| {
            manifest
                .agent_fields()
                .filter_map(|(field, value)| {
                    repair::reason(value, catalogue).map(|reason| (field, reason))
                })
                .min_by_key(|(field, _)| *field == AgentField::Entry)
        }) else {
            return Ok(());
        };
        self.repair = Some(catalogue.clone());
        self.error = format!("Repair {field} ({reason})");
        match field {
            AgentField::Entry => {
                let position = self.selection.iter().count().saturating_sub(1);
                self.selection.focus(position)
            }
            AgentField::Primary(tier) => self.select_agent(tier, 0),
            AgentField::Secondary(tier, index) => self.select_agent(tier, index.saturating_add(1)),
        }
    }

    pub fn repair_reason(&self, value: &str) -> Option<&'static str> {
        self.repair
            .as_ref()
            .and_then(|catalogue| repair::reason(value, catalogue))
    }

    pub fn is_repair(&self) -> bool {
        self.repair.is_some()
    }

    pub fn is_setup(&self) -> bool {
        self.original.is_none()
    }

    fn tier_rows(&self, tier: Tier) -> impl Iterator<Item = &EditRow> {
        self.selection
            .iter()
            .filter(move |row| row.tier() == Some(tier))
    }

    pub fn rows(&self) -> impl Iterator<Item = (String, Option<&str>, Option<&str>)> {
        TIERS
            .into_iter()
            .flat_map(|tier| {
                self.tier_rows(tier)
                    .map(EditRow::value)
                    .enumerate()
                    .zip(agents(self.original.as_ref(), tier).chain(iter::repeat(None)))
                    .map(move |((index, value), original)| {
                        let label = if index == 0 {
                            tier.as_str().to_owned()
                        } else {
                            format!("{} secondary {index}", tier.as_str())
                        };
                        (label, value, original)
                    })
            })
            .chain(iter::once((
                "entry_agent".to_owned(),
                self.entry_agent.as_deref(),
                self.original
                    .as_ref()
                    .map(|manifest| manifest.entry_agent.as_str()),
            )))
    }

    pub fn entry_choices(&self) -> Vec<&str> {
        let mut agents = Vec::new();
        for agent in self.selection.iter().filter_map(EditRow::value) {
            if !agents.contains(&agent) {
                agents.push(agent);
            }
        }
        agents
    }

    fn binding(&self, tier: Tier) -> Option<TierBinding> {
        let mut rows = self.tier_rows(tier);
        Some(TierBinding {
            primary: rows.next()?.value()?.to_owned(),
            secondaries: rows.filter_map(EditRow::value).map(str::to_owned).collect(),
        })
    }

    pub fn bindings(&self) -> Result<(Tiers, String)> {
        let tiers = Tiers {
            standard: self
                .binding(Tier::Standard)
                .context("Choose an agent for standard")?,
            frontier: self.binding(Tier::Frontier),
            economy: self.binding(Tier::Economy),
            mechanical: self.binding(Tier::Mechanical),
        };
        let entry_agent = self.entry_agent.clone().context("Choose an entry_agent")?;
        Ok((tiers, entry_agent))
    }

    pub fn draft(&self) -> Result<WorkspaceManifest> {
        let (tiers, entry_agent) = self.bindings()?;
        let original = self
            .original
            .as_ref()
            .context("no existing manifest to edit")?;
        Ok(WorkspaceManifest {
            tiers,
            entry_agent,
            ..original.clone()
        })
    }

    pub fn can_save(&self) -> bool {
        self.original.as_ref().is_some_and(|original| {
            self.entry_agent.as_ref() != Some(&original.entry_agent)
                || TIERS.into_iter().any(|tier| {
                    self.tier_rows(tier)
                        .map(EditRow::value)
                        .ne(agents(Some(original), tier))
                })
        })
    }

    fn accept(&mut self) -> bool {
        let valid = if let Some(catalogue) = &self.repair {
            self.draft().and_then(|draft| {
                repair::require_complete(&draft, catalogue)?;
                check(&draft)
            })
        } else {
            self.bindings()
                .and_then(|(tiers, entry)| tiers.admit(&entry).context("invalid entry_agent"))
        };
        match valid {
            Ok(()) => {
                self.error.clear();
                true
            }
            Err(error) => {
                self.error = format!("{error:#}");
                false
            }
        }
    }

    pub fn select_agent(&mut self, tier: Tier, index: usize) -> Result<()> {
        let position = self
            .selection
            .iter()
            .enumerate()
            .filter(|(_, row)| row.tier() == Some(tier))
            .nth(index)
            .map(|(position, _)| position)
            .context("tier row is missing")?;
        self.selection.focus(position)?;
        Ok(())
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "each screen ignores unbound terminal keys"
    )]
    pub fn key(&mut self, key: KeyCode) -> Result<Option<Decision>> {
        if key == KeyCode::Char('q') {
            return Ok(Some(Decision::Quit));
        }
        match &mut self.screen {
            Screen::Editing {
                tier,
                append,
                columns,
            } => match columns.key(key)? {
                Pick::Pending => {}
                Pick::Cancelled => self.screen = Screen::Tiers,
                Pick::Selected(value) => {
                    let tier = *tier;
                    let append = *append;
                    let selected = AgentSpec::parse(&value)?;
                    let mut duplicate = false;
                    for (position, row) in self.selection.iter().enumerate() {
                        if self.repair.is_none()
                            && row.tier() == Some(tier)
                            && (append || position != self.selection.position())
                            && let Some(agent) = row.value()
                            && AgentSpec::parse(agent)? == selected
                        {
                            duplicate = true;
                            break;
                        }
                    }
                    if duplicate {
                        self.error = format!("Duplicate agent: {value}");
                    } else {
                        if append {
                            let position = self.selection.position();
                            let end = self
                                .selection
                                .iter()
                                .enumerate()
                                .filter(|(_, row)| row.tier() == Some(tier))
                                .map(|(position, _)| position)
                                .last()
                                .context("tier has no rows")?;
                            self.selection.focus(end)?;
                            self.selection
                                .insert_after(EditRow::Secondary { tier, value });
                            self.selection.focus(position)?;
                        } else {
                            if let Some(previous) = self.selection.current().value()
                                && self.entry_agent.as_deref() == Some(previous)
                                && self.repair_reason(previous).is_some()
                            {
                                self.entry_agent = Some(value.clone());
                            }
                            match self.selection.current_mut() {
                                EditRow::Primary { value: target, .. } => *target = Some(value),
                                EditRow::Secondary { value: target, .. } => *target = value,
                                EditRow::Entry => anyhow::bail!("agent editor selected entry row"),
                            }
                        }
                        self.error.clear();
                    }
                    self.screen = Screen::Tiers;
                }
            },
            Screen::Entry { choices } => match key {
                KeyCode::Up | KeyCode::Down => choices.move_focus(key == KeyCode::Down),
                KeyCode::Enter if choices.current().is_some() => {
                    self.entry_agent = choices.current().clone();
                    self.screen = Screen::Tiers;
                    self.error.clear();
                }
                KeyCode::Esc | KeyCode::Left => self.screen = Screen::Tiers,
                _ => return Ok(None),
            },
            Screen::Review => match key {
                KeyCode::Enter if self.accept() => return Ok(Some(Decision::Save)),
                KeyCode::Up => self.review_position = self.review_position.saturating_sub(1),
                KeyCode::Down => {
                    let last = self
                        .rows()
                        .filter(|(_, value, original)| value != original)
                        .count()
                        .saturating_sub(1);
                    self.review_position = self.review_position.saturating_add(1).min(last);
                }
                KeyCode::Esc | KeyCode::Left => self.screen = Screen::Tiers,
                _ => return Ok(None),
            },
            Screen::Tiers => match key {
                KeyCode::Char('c')
                    if self.original.is_some() && !self.is_repair() && !self.can_save() =>
                {
                    return Ok(Some(Decision::Keep));
                }
                KeyCode::Up | KeyCode::Down => self.selection.move_focus(key == KeyCode::Down),
                KeyCode::Char('s') if self.can_save() && self.accept() => {
                    self.review_position = 0;
                    self.screen = Screen::Review
                }
                KeyCode::Enter if self.original.is_none() => {
                    if self.accept() {
                        return Ok(Some(Decision::Save));
                    }
                }
                KeyCode::Right | KeyCode::Enter | KeyCode::Char('a') => {
                    if let Some(tier) = self.selection.current().tier() {
                        let current = self.selection.current().value();
                        let append = key == KeyCode::Char('a') && current.is_some();
                        let current = if append { None } else { current };
                        self.screen = Screen::Editing {
                            tier,
                            append,
                            columns: Box::new(Columns::new(&self.families, current)?),
                        };
                    } else {
                        if let Some(choices) = columns::choices(
                            self.entry_choices().into_iter().map(str::to_owned),
                            |agent| Some(agent) == self.entry_agent.as_ref(),
                        ) {
                            self.screen = Screen::Entry { choices };
                        } else {
                            self.error = "Choose a tier agent first".to_owned();
                        }
                    }
                }
                KeyCode::Char('d' | '[' | ']') => {
                    if let EditRow::Secondary { tier, .. } = self.selection.current() {
                        let tier = *tier;
                        if key == KeyCode::Char('d') {
                            self.selection.remove()?;
                        } else {
                            self.selection.reorder(key == KeyCode::Char(']'), |row| {
                                matches!(row, EditRow::Secondary { tier: candidate, .. } if *candidate == tier)
                            });
                        }
                    }
                }
                _ => return Ok(None),
            },
        }
        Ok(None)
    }
}
