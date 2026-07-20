use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap};

use crate::app::{App, Focus};
use crate::highlight::highlight_body;

use super::{ScreenLayout, compute_layout};

pub fn render(frame: &mut Frame<'_>, app: &App) {
    let layout = compute_layout(frame.area(), app.sidebar_pct);
    render_sidebar(frame, app, &layout);
    render_room(frame, app, layout.room);
    render_resize_handle(frame, &layout);

    let status_style = if app.status.is_error {
        Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::DarkGray)
    };
    frame.render_widget(
        Paragraph::new(app.status.text.as_str()).style(status_style),
        layout.status,
    );
}

/// Dims the seam between sidebar and room so it reads as a draggable handle
/// rather than just another border line. Drawn last so it wins over both
/// panes' own border cells at that column.
fn render_resize_handle(frame: &mut Frame<'_>, layout: &ScreenLayout) {
    let column = layout.sidebar.x + layout.sidebar.width.saturating_sub(1);
    let style = Style::default().fg(Color::DarkGray).add_modifier(Modifier::DIM);
    for row in layout.sidebar.y..layout.sidebar.y + layout.sidebar.height {
        if let Some(cell) = frame.buffer_mut().cell_mut((column, row)) {
            cell.set_symbol("│").set_style(style);
        }
    }
}

fn render_sidebar(frame: &mut Frame<'_>, app: &App, layout: &ScreenLayout) {
    let area = layout.sidebar;
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(48), Constraint::Percentage(52)])
        .split(area);

    let team_items: Vec<ListItem<'_>> = app
        .teams
        .iter()
        .map(|team| {
            let badge = if team.unread_count > 0 {
                format!(" ●{}", team.unread_count)
            } else {
                String::new()
            };
            ListItem::new(format!("{}{}", team.name, badge))
        })
        .collect();
    let mut team_state = ListState::default().with_selected(Some(app.selected_team));
    let team_block = focused_block("TEAMS", app.focus == Focus::Teams);
    frame.render_stateful_widget(
        List::new(team_items)
            .block(team_block)
            .highlight_symbol("> ")
            .highlight_style(
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
        rows[0],
        &mut team_state,
    );

    let member_items: Vec<ListItem<'_>> = app
        .members
        .iter()
        .map(|member| {
            let unread = if member.unread_count > 0 {
                format!(" ●{}", member.unread_count)
            } else {
                String::new()
            };
            let last = member
                .last_message_at
                .as_deref()
                .and_then(|value| value.get(11..16))
                .unwrap_or("--:--");
            ListItem::new(format!("{} {}{}", member.name, last, unread))
        })
        .collect();
    let selected_member = (!app.members.is_empty()).then_some(app.selected_member);
    let mut member_state = ListState::default().with_selected(selected_member);
    frame.render_stateful_widget(
        List::new(member_items)
            .block(focused_block("MEMBERS", app.focus == Focus::Members))
            .highlight_symbol("> ")
            .highlight_style(
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
        rows[1],
        &mut member_state,
    );
}

fn render_room(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let title = match app.selected_team_name() {
        Some(team) => format!(
            " agmsg-tui | # {team} | {} members | {} unread ",
            app.members.len(),
            app.total_unread()
        ),
        None => " agmsg-tui | no teams ".to_owned(),
    };
    let block = focused_block(&title, app.focus == Focus::Room);
    let inner_height = area.height.saturating_sub(2) as usize;
    let visible_messages = (inner_height / 2).max(1);
    let start = app
        .selected_message
        .saturating_sub(visible_messages.saturating_sub(1));
    let mut lines = Vec::new();

    for (index, message) in app.messages.iter().enumerate().skip(start) {
        let selected = index == app.selected_message;
        let marker = if selected { ">" } else { " " };
        let read = if message.read_at.is_some() {
            "✓read"
        } else {
            "unread"
        };
        let timestamp = compact_timestamp(&message.created_at);
        let header_style = if selected {
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::DarkGray)
        };
        lines.push(Line::from(Span::styled(
            format!(
                "{marker} {timestamp} {} → {} {read}",
                message.from_agent, message.to_agent
            ),
            header_style,
        )));
        if app.body_is_folded(message) {
            lines.push(Line::from(format!(
                "  [{}B body — Enterで展開]",
                message.body.len()
            )));
        } else {
            for line in highlight_body(&message.body) {
                lines.push(indent_line(line));
            }
        }
    }

    if lines.is_empty() {
        lines.push(Line::from("No messages."));
    }
    let footer = Line::from(vec![
        Span::raw("  [c:compose] [r:read] [R:read-all] [Ctrl-A:audit] "),
        Span::styled("[?:help]", Style::default().fg(Color::DarkGray)),
    ]);
    lines.push(footer);
    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .wrap(Wrap { trim: false }),
        area,
    );
}

pub fn render_help(frame: &mut Frame<'_>) {
    let area = centered_rect(68, 70, frame.area());
    frame.render_widget(Clear, area);
    let text = vec![
        Line::from("j/k: move or scroll    g/G: first/latest"),
        Line::from("Tab/Shift-Tab: focus   Enter: open/expand"),
        Line::from("c: compose             r/R: read/read-all"),
        Line::from("Ctrl-A/a: audit        Audit Tab: main"),
        Line::from("q/Esc: quit             ?: close help"),
        Line::from(""),
        Line::from("Audit: R=refresh, h/l=team, D/M=action, E=export"),
        Line::from("Composer: Tab=from, Shift-Tab=to, Ctrl-S=send"),
        Line::from("Ctrl-A/E/W and arrows edit the body."),
    ];
    frame.render_widget(
        Paragraph::new(text)
            .block(Block::default().title(" help ").borders(Borders::ALL))
            .alignment(Alignment::Left)
            .wrap(Wrap { trim: false }),
        area,
    );
}

fn focused_block<'a>(title: &'a str, focused: bool) -> Block<'a> {
    let style = if focused {
        Style::default().fg(Color::Cyan)
    } else {
        Style::default().fg(Color::DarkGray)
    };
    Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(style)
}

fn compact_timestamp(value: &str) -> &str {
    value.get(5..16).unwrap_or(value)
}

/// Prepends a 2-space indent span without collapsing the syntax-highlighted
/// spans that follow it into one flat string.
fn indent_line(line: Line<'static>) -> Line<'static> {
    let mut spans = vec![Span::raw("  ")];
    spans.extend(line.spans);
    Line::from(spans)
}

pub(super) fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vertical[1])[1]
}
