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
    let heading = if form.is_repair() {
        format!("REPAIR MODEL SELECTIONS — {}", clamp(root, 120))
    } else if form.is_setup() {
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
            "↑↓ review · ↵ save · esc back"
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
    if !form.is_setup() && !form.is_repair() && !form.can_save() {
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

pub(super) fn model(frame: &mut Frame, theme: &Theme, columns: &Columns, source: &str) {
    let (body, footer) = chrome(
        frame,
        theme,
        &format!("Choose a replacement for {source:?}"),
    );
    columns.draw(frame, body, theme);
    footer_text(frame, footer, theme, None, Line::from(COLUMN_KEYS));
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
    let rows = form.rows().filter_map(|(label, value, original)| {
        let changed = value != original;
        if review && !changed {
            return None;
        }
        let status = match value.and_then(|value| form.repair_reason(value)) {
            Some(reason) => reason,
            None if changed => "changed",
            None => "",
        };
        let value = match value {
            Some(value) => clamp(value, 200),
            None => ABSENT_TIER.to_owned(),
        };
        let row = if review {
            Row::new([
                label,
                original.map_or_else(|| "—".to_owned(), |spec| clamp(spec, 200)),
                value,
            ])
        } else {
            Row::new([label, value, status.to_owned()])
        };
        Some(if changed || !status.is_empty() {
            row.style(theme.style(StyleKey::Accent))
        } else {
            row
        })
    });
    let columns = if review {
        [
            Constraint::Length(23),
            Constraint::Fill(1),
            Constraint::Fill(1),
        ]
    } else {
        [
            Constraint::Length(23),
            Constraint::Fill(1),
            Constraint::Length(15),
        ]
    };
    let labels = if review {
        ["FIELD", "BEFORE", "AFTER"]
    } else {
        ["TIER", "AGENT", ""]
    };
    let table = Table::new(rows, columns)
        .header(Row::new(labels).style(theme.style(StyleKey::Heading)))
        .row_highlight_style(theme.style(StyleKey::Selection));
    let selected = if review {
        form.review_position
    } else {
        form.selection.position()
    };
    frame.render_stateful_widget(
        table,
        area,
        &mut TableState::default().with_selected(Some(selected)),
    );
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
            && self.models.is_none()
            && let Some(error) = &family.error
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
