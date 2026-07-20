use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};

use crate::app::App;

use super::main_screen::centered_rect;

pub fn render(frame: &mut Frame<'_>, app: &App) {
    let Some(composer) = app.composer.as_ref() else {
        return;
    };
    let area = centered_rect(74, 72, frame.area());
    frame.render_widget(Clear, area);
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(1),
        ])
        .margin(1)
        .split(area);
    frame.render_widget(
        Block::default()
            .title(" compose ")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Cyan)),
        area,
    );
    frame.render_widget(
        Paragraph::new(format!(
            "team : {}",
            app.selected_team_name().unwrap_or("-")
        )),
        rows[0],
    );
    frame.render_widget(
        Paragraph::new(format!(
            "from : {}  (Tab)",
            composer.from_agent().unwrap_or("-")
        )),
        rows[1],
    );
    frame.render_widget(
        Paragraph::new(format!(
            "to   : {}  (Shift-Tab)",
            composer.to_agent().unwrap_or("-")
        )),
        rows[2],
    );
    let mut body = composer.body.clone();
    let byte_index = body
        .char_indices()
        .nth(composer.cursor)
        .map(|(index, _)| index)
        .unwrap_or(body.len());
    body.insert(byte_index, '█');
    frame.render_widget(
        Paragraph::new(body)
            .block(Block::default().title(" body ").borders(Borders::ALL))
            .wrap(Wrap { trim: false }),
        rows[3],
    );
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                "Ctrl-S: send",
                Style::default()
                    .fg(Color::Green)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw("  Esc: cancel"),
        ])),
        rows[4],
    );
}
