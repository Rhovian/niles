use super::columns::{Column, Columns};
use super::form::{Form, Screen};
use crate::theme::{StyleKey, Theme};
use crate::workspace_manifest::clamp;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{
    Block, Borders, List, ListItem, ListState, Paragraph, Row, Table, TableState, Wrap,
};

const ABSENT_TIER: &str = "(absent — → add)";

pub(super) fn form(frame: &mut Frame, form: &Form, theme: &Theme, root: &str) {
    let title = match &form.screen {
        Screen::Editing { tier, .. } => format!("NILES / TIERS / {}", tier.as_str()),
        Screen::Entry { .. } => "NILES / TIERS / entry_agent".to_owned(),
        Screen::Tiers | Screen::Review => "NILES / TIERS".to_owned(),
    };
    let heading = if form.is_setup() {
        format!("Setting up Niles in {} — {title}", clamp(root, 120))
    } else {
        format!("{title} — {}", clamp(root, 120))
    };
    let (body, footer) = chrome(frame, theme, &heading);
    let mut warning = if !form.error.is_empty() {
        Some(form.error.as_str())
    } else if form
        .entry_agent
        .as_deref()
        .is_some_and(|entry| !form.entry_choices().contains(&entry))
    {
        Some("Entry agent is no longer listed; choose entry_agent before continuing.")
    } else {
        None
    };
    let hints = match &form.screen {
        Screen::Tiers => {
            tiers(frame, body, form, theme, false);
            if form.is_setup() {
                "↑↓ row · → edit · a add secondary · d remove · [/] reorder · ↵ continue · ←/Esc back"
            } else if form.can_save() {
                "↑↓ row · →/↵ edit · a add secondary · d remove · [/] reorder · s save"
            } else {
                "↑↓ row · →/↵ edit · a add secondary · d remove · [/] reorder"
            }
        }
        Screen::Review => {
            tiers(frame, body, form, theme, true);
            "↵ save · esc back"
        }
        Screen::Entry { choices } => {
            #[expect(
                clippy::disallowed_methods,
                reason = "None is the unchosen placeholder row"
            )]
            let items = choices
                .iter()
                .map(|choice| ListItem::new(choice.as_deref().unwrap_or("↓ choose entry agent")))
                .collect();
            list(
                frame,
                body,
                "ENTRY AGENT — choose from tier agents",
                items,
                choices.position(),
                true,
                theme,
            );
            "↑↓ move · ↵ choose · ←/Esc back"
        }
        Screen::Editing { columns, .. } => {
            columns.draw(frame, body, theme);
            if warning.is_none() {
                warning = Some("Editing agent: family, model, effort");
            }
            COLUMN_KEYS
        }
    };
    let muted = theme.style(StyleKey::Muted);
    let mut hints = Line::styled(hints, muted);
    if !form.is_setup() && !form.can_save() {
        hints.spans.extend([
            Span::styled(" · ", muted),
            Span::styled("c", theme.style(StyleKey::Running)),
            Span::styled(" continue", muted),
        ]);
    }
    hints.spans.extend([
        Span::styled(" · ", muted),
        Span::styled("q", theme.style(StyleKey::Lost)),
        Span::styled(" quit", muted),
    ]);
    footer_text(frame, footer, theme, warning, hints);
}

const COLUMN_KEYS: &str = "↑↓ move · →/↵ pick · ←/esc back";

fn chrome(frame: &mut Frame, theme: &Theme, title: &str) -> (Rect, Rect) {
    let [header, body, footer] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Fill(1),
        Constraint::Length(5),
    ])
    .areas(frame.area());
    frame.render_widget(
        Paragraph::new(title).style(theme.style(StyleKey::Heading)),
        header,
    );
    (body, footer)
}

fn footer_text(
    frame: &mut Frame,
    area: Rect,
    theme: &Theme,
    warning: Option<&str>,
    hints: Line<'_>,
) {
    let mut lines = Vec::new();
    lines.push(hints);
    if let Some(warning) = warning {
        lines.push(Line::styled(warning, theme.style(StyleKey::Accent)));
    }
    let rule = Block::new()
        .borders(Borders::TOP)
        .border_style(theme.style(StyleKey::Guide));
    frame.render_widget(
        Paragraph::new(Text::from(lines))
            .wrap(Wrap { trim: false })
            .block(rule),
        area,
    );
}

fn tiers(frame: &mut Frame, area: Rect, form: &Form, theme: &Theme, review: bool) {
    let mut rows = Vec::new();
    for (label, value, original) in form.rows() {
        let changed = value != original;
        let value = match value {
            Some(value) => value,
            None => ABSENT_TIER,
        };
        let status = if changed { "changed" } else { "kept" };
        let row = Row::new([label, value.to_owned(), status.to_owned()]);
        rows.push(if changed {
            row.style(theme.style(StyleKey::Accent))
        } else {
            row
        });
    }
    let table = Table::new(
        rows,
        [
            Constraint::Length(16),
            Constraint::Fill(1),
            Constraint::Length(10),
        ],
    )
    .header(
        Row::new([if review { "REVIEW" } else { "TIER" }, "AGENT", ""])
            .style(theme.style(StyleKey::Heading)),
    )
    .row_highlight_style(theme.style(StyleKey::Selection));
    let mut state =
        TableState::default().with_selected((!review).then_some(form.selection.position()));
    frame.render_stateful_widget(table, area, &mut state);
}

impl Columns {
    pub(super) fn draw(&self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let [families, models, efforts] = Layout::horizontal([
            Constraint::Percentage(25),
            Constraint::Percentage(50),
            Constraint::Percentage(25),
        ])
        .areas(area);
        let mut render_list = |area, title, items, selected, column| {
            list(
                frame,
                area,
                title,
                items,
                selected,
                self.column == column,
                theme,
            );
        };
        let items = self
            .families
            .iter()
            .map(|family| {
                let Some(family) = family else {
                    return ListItem::new("↓ choose family");
                };
                if let Some(issue) = family.catalogue_issue() {
                    ListItem::new(format!("{} ({issue})", family.name))
                        .style(theme.style(StyleKey::Waiting))
                } else if family.installed {
                    ListItem::new(clamp(&family.name, 60))
                } else {
                    ListItem::new(format!("{} (not installed)", clamp(&family.name, 60)))
                        .style(theme.style(StyleKey::Muted))
                }
            })
            .collect();
        render_list(
            families,
            "FAMILY",
            items,
            self.families.position(),
            Column::Family,
        );
        if let Some(family) = self.families.current()
            && let Err(error) = &family.models
        {
            frame.render_widget(
                Paragraph::new(clamp(error, 500))
                    .wrap(Wrap { trim: false })
                    .style(theme.style(StyleKey::Waiting))
                    .block(Block::new().title("MODEL")),
                models,
            );
            return;
        }
        let Some(model_choices) = &self.models else {
            return;
        };
        let items = model_choices
            .iter()
            .map(|model| {
                let Some(model) = model else {
                    return ListItem::new("↓ choose model");
                };
                ListItem::new(Line::from(vec![
                    Span::raw(model.name.as_str()),
                    Span::styled(
                        format!("  {}", model.efforts.join(" ")),
                        theme.style(StyleKey::Muted),
                    ),
                ]))
            })
            .collect();
        render_list(
            models,
            "MODEL",
            items,
            model_choices.position(),
            Column::Model,
        );
        let Some(effort_choices) = &self.efforts else {
            return;
        };
        #[expect(
            clippy::disallowed_methods,
            reason = "None is the unchosen placeholder row"
        )]
        let items = effort_choices
            .iter()
            .map(|effort| ListItem::new(effort.as_deref().unwrap_or("↓ choose effort")))
            .collect();
        render_list(
            efforts,
            "EFFORT",
            items,
            effort_choices.position(),
            Column::Effort,
        );
    }
}

fn list(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    items: Vec<ListItem<'_>>,
    selected: usize,
    active: bool,
    theme: &Theme,
) {
    let heading = if active {
        StyleKey::Accent
    } else {
        StyleKey::Heading
    };
    let block = Block::new().title(Line::styled(title, theme.style(heading)));
    let list = List::new(items)
        .block(block)
        .highlight_style(theme.style(if active {
            StyleKey::Selection
        } else {
            StyleKey::Heading
        }));
    frame.render_stateful_widget(
        list,
        area,
        &mut ListState::default().with_selected(Some(selected)),
    );
}
