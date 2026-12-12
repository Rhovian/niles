use crate::mux;
use crate::theme::{State, StyleKey, Theme};
use anyhow::Result;
use ratatui::Frame;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::layout::{Constraint, Layout};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Paragraph, Wrap};
use splash::Splash;

mod splash;

const FIRST_RUN: &str = "niles

Coordinates coding agents from different model families.

Get started
  r    register a project directory, in the explorer on the left
  ↵    show the selected project’s actions

{navigation}

Key bindings for the home view: https://github.com/Rhovian/niles/blob/main/docs/setup.md
";

const KEYS: &str = "Click a project or worker for its actions. In the menu,
  ↑ ↓  choose an action       ↵      run it       esc    dismiss

  ↵      actions / open       → ←    expand / collapse
  [ ]    previous / next project
  ; '    previous / next window
  r      register
  ?      this help            esc    back

  {running} running   {waiting} waiting

{navigation}
";

pub(super) fn run(first_run: bool, theme: &Theme) -> Result<()> {
    let text = help_text(first_run, theme);
    let splash = Splash::load()?;
    let mut terminal = ratatui::init();
    let result = (|| -> Result<()> {
        loop {
            terminal.draw(|frame| draw(frame, &text, &splash, theme))?;
            if let Event::Key(key) = event::read()?
                && key.kind == KeyEventKind::Press
                && key.code == KeyCode::Esc
            {
                mux::backend().focus_explorer()?;
            }
        }
    })();
    ratatui::restore();
    result
}

fn help_text(first_run: bool, theme: &Theme) -> Text<'static> {
    let source = if first_run { FIRST_RUN } else { KEYS };
    Text::from(
        source
            .lines()
            .flat_map(|line| {
                let text = if line == "{navigation}" {
                    mux::backend().help(first_run)
                } else {
                    line
                };
                text.split('\n')
            })
            .map(|line| match line {
                "niles" | "Get started" => Line::styled(line, theme.style(StyleKey::Heading)),
                "  {running} running   {waiting} waiting" => {
                    let (waiting, style) = theme.state(State::Waiting);
                    Line::from(vec![
                        Span::raw("  "),
                        Span::styled(theme.spinner(0), theme.state(State::Running).1),
                        Span::raw(" running   "),
                        Span::styled(waiting, style),
                        Span::raw(" waiting"),
                    ])
                }
                _ => Line::raw(line),
            })
            .collect::<Vec<_>>(),
    )
}

// ratatui-widgets 0.3.2 measures wrapped help but does not reserve space for another widget:
// https://docs.rs/ratatui-widgets/0.3.2/ratatui_widgets/paragraph/struct.Paragraph.html#method.line_count
#[expect(
    clippy::cast_possible_truncation,
    reason = "help and splash heights are bounded by the u16 frame height"
)]
fn draw(frame: &mut Frame, text: &Text<'_>, splash: &Splash, theme: &Theme) {
    let area = frame.area();
    let help = Paragraph::new(text.clone()).wrap(Wrap { trim: false });
    let available =
        usize::from(area.height).saturating_sub(help.line_count(area.width).saturating_add(1));
    // Available rows are bounded by the frame's u16 height.
    let art = splash.text(area.width, available as u16);
    let height = if art.height() == 0 {
        0
    } else {
        art.height().saturating_add(1)
    };
    debug_assert!(height <= usize::from(area.height));
    let [banner, body] =
        Layout::vertical([Constraint::Length(height as u16), Constraint::Fill(1)]).areas(area);
    frame.render_widget(
        Paragraph::new(art).style(theme.style(StyleKey::Heading)),
        banner,
    );
    frame.render_widget(help, body);
}

#[cfg(test)]
mod tests;
