use chrono::{Duration as ChronoDuration, Utc};
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap};

use crate::app::{App, Focus, fold_preview};
use crate::color::agent_color;
use crate::highlight::highlight_body;
use crate::timefmt::{format_timestamp, is_within};

use super::{ScreenLayout, compute_layout};

/// MEMBER row is considered "active" for the ● indicator within this window.
const MEMBER_ACTIVITY_WINDOW: ChronoDuration = ChronoDuration::hours(1);

pub fn render(frame: &mut Frame<'_>, app: &App) {
    let layout = compute_layout(frame.area(), app.sidebar_pct);
    render_sidebar(frame, app, &layout);
    render_room(frame, app, layout.room);
    render_resize_handle(frame, &layout);

    let status_style = if app.status.is_error {
        Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)
    } else if app.status.text.starts_with('⚠') {
        Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)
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

    let now = Utc::now();
    let member_items: Vec<ListItem<'_>> = app
        .members
        .iter()
        .enumerate()
        .map(|(index, member)| {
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
            // Activity dot is only shown on the selected row (per spec: "選択中
            // member 名の右に") rather than every row, so it reads as detail on
            // demand instead of one more always-on badge competing with unread counts.
            let mut suffix = String::new();
            if index == app.selected_member {
                let active = member
                    .last_message_at
                    .as_deref()
                    .is_some_and(|created_at| is_within(created_at, now, MEMBER_ACTIVITY_WINDOW));
                suffix.push(' ');
                suffix.push(if active { '●' } else { '○' });
            }
            if app.member_filter.as_deref() == Some(member.name.as_str()) {
                suffix.push_str(" [F]");
            }
            ListItem::new(format!("{} {}{}{}", member.name, last, unread, suffix))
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
                    .bg(Color::Cyan)
                    .fg(Color::Black)
                    .add_modifier(Modifier::BOLD),
            ),
        rows[1],
        &mut member_state,
    );
}

fn render_room(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let filter_note = app
        .member_filter
        .as_deref()
        .map(|name| format!(" | filter:{name}"))
        .unwrap_or_default();
    let search_note = app
        .search_query
        .as_deref()
        .map(|query| format!(" | /:{query}"))
        .unwrap_or_default();
    let title = match app.selected_team_name() {
        Some(team) => format!(
            " agmsg-tui | # {team} | {} members | {} unread{filter_note}{search_note} ",
            app.members.len(),
            app.total_unread()
        ),
        None => " agmsg-tui | no teams ".to_owned(),
    };
    let block = focused_block(&title, app.focus == Focus::Room);

    // Member and search filters compose with AND; with neither set this is
    // simply `0..len`, so normal room rendering is unchanged.
    let visible: Vec<usize> = (0..app.messages.len())
        .filter(|&index| app.message_matches_filters(&app.messages[index]))
        .collect();

    let mut lines = Vec::new();
    if visible.is_empty() {
        lines.push(Line::from(
            if app.member_filter.is_some() || app.search_query.is_some() {
                "No messages match the active filter."
            } else {
                "No messages."
            },
        ));
    } else {
        let selected_pos = visible
            .iter()
            .position(|&index| index == app.selected_message)
            .unwrap_or(visible.len() - 1);
        // Each message now spans a header line, a blank separator, and N
        // body lines, so the old "2 lines per message" heuristic no longer
        // holds; ~3 lines/message keeps recent history in view without
        // needing exact wrap-aware math (Paragraph handles overflow anyway).
        let inner_height = area.height.saturating_sub(2) as usize;
        let visible_count = (inner_height / 3).max(1);
        let start_pos = selected_pos.saturating_sub(visible_count.saturating_sub(1));
        let now = Utc::now();
        let divider = "─".repeat(area.width.saturating_sub(2).max(1) as usize);

        for (rendered, &index) in visible.iter().enumerate().skip(start_pos) {
            if rendered != start_pos {
                lines.push(Line::from(Span::styled(
                    divider.clone(),
                    Style::default().fg(Color::DarkGray).add_modifier(Modifier::DIM),
                )));
            }
            let message = &app.messages[index];
            let selected = index == app.selected_message;
            push_message_header(&mut lines, app, message, selected, now);
            lines.push(Line::from(""));
            push_message_body(&mut lines, app, message);
        }
    }

    let footer = Line::from(vec![
        Span::raw("  [c][r][R][/][?:help]  "),
        Span::styled("details: ?", Style::default().fg(Color::DarkGray)),
    ]);
    lines.push(footer);
    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .wrap(Wrap { trim: false }),
        area,
    );
}

/// `[time] from → to [●unread]`, left-margined with `>` when this is the
/// selected message or `▏` when it's the current identity's own message —
/// the two markers never compete for the same row since a message can't be
/// both the cursor position's neighbor and "not selected" at once.
fn push_message_header(
    lines: &mut Vec<Line<'static>>,
    app: &App,
    message: &crate::db::Message,
    selected: bool,
    now: chrono::DateTime<Utc>,
) {
    let lead = if selected {
        "> "
    } else if app.is_own_message(message) {
        "▏ "
    } else {
        "  "
    };
    let lead_style = if selected {
        Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::DarkGray)
    };
    let mut spans = vec![
        Span::styled(lead, lead_style),
        Span::styled(
            format!("[{}]", format_timestamp(&message.created_at, now)),
            Style::default().fg(Color::DarkGray),
        ),
        Span::raw(" "),
        Span::styled(
            message.from_agent.clone(),
            Style::default()
                .fg(agent_color(&message.from_agent))
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" → ", Style::default().fg(Color::DarkGray)),
        Span::styled(message.to_agent.clone(), Style::default().fg(Color::DarkGray)),
    ];
    if message.read_at.is_none() {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(
            "●",
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        ));
    }
    lines.push(Line::from(spans));
}

/// Full body when short or already expanded; otherwise the first
/// `FOLD_PREVIEW_LINES` lines plus a trim note (`X` toggles between the two,
/// tracked per message id in `App::expanded_messages`).
fn push_message_body(lines: &mut Vec<Line<'static>>, app: &App, message: &crate::db::Message) {
    if app.body_is_folded(message) {
        let (preview, trimmed_chars) = fold_preview(&message.body);
        for line in highlight_body(&preview) {
            lines.push(indent_line(line));
        }
        lines.push(Line::from(Span::styled(
            format!("  [... {trimmed_chars} chars trimmed, press X to expand]"),
            Style::default().fg(Color::DarkGray).add_modifier(Modifier::ITALIC),
        )));
    } else {
        for line in highlight_body(&message.body) {
            lines.push(indent_line(line));
        }
    }
}

pub fn render_help(frame: &mut Frame<'_>) {
    let area = centered_rect(80, 80, frame.area());
    frame.render_widget(Clear, area);
    let block = Block::default()
        .title(" help — Main Esc=clear only | q=quit ")
        .borders(Borders::ALL);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(inner);
    let main = vec![
        Line::from("MAIN / ROOM"),
        Line::from("j/k       move / scroll"),
        Line::from("g/G       first / latest"),
        Line::from("Tab/S-Tab focus next / previous"),
        Line::from("Enter     open / fold"),
        Line::from("c         compose"),
        Line::from("r/R       read / read all"),
        Line::from("/         search"),
        Line::from("n/N       next / prev match"),
        Line::from("y         yank full body"),
        Line::from("X         fold / unfold"),
        Line::from("a/Ctrl-A  audit"),
        Line::from("A         agents"),
        Line::from("?         help"),
        Line::from("q         quit immediately"),
        Line::from("Esc       clear / close only"),
    ];
    let contexts = vec![
        Line::from("MEMBERS"),
        Line::from("Enter compose | I info"),
        Line::from("F filter | M mark unread"),
        Line::from("Esc close info popup"),
        Line::from("COMPOSER"),
        Line::from("Tab/S-Tab from / to"),
        Line::from("arrows Home/End edit"),
        Line::from("Ctrl-A/E/W edit"),
        Line::from("Ctrl-K clear draft"),
        Line::from("Ctrl-S send"),
        Line::from("Esc save draft"),
        Line::from("AUDIT"),
        Line::from("R refresh | h/l team"),
        Line::from("j/k select | Enter detail"),
        Line::from("D reset cmd | M mark unread"),
        Line::from("E export | Tab/Ctrl-A main"),
        Line::from("POPUP Esc/Enter/q close"),
    ];
    frame.render_widget(
        Paragraph::new(main)
            .alignment(Alignment::Left)
            .wrap(Wrap { trim: false }),
        columns[0],
    );
    frame.render_widget(
        Paragraph::new(contexts)
            .alignment(Alignment::Left)
            .wrap(Wrap { trim: false }),
        columns[1],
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

/// `I` on the MEMBER column: agent/registration/traffic card, centered over
/// whatever screen is behind it. No-ops when `app.member_info` is `None` so
/// callers can invoke it unconditionally every frame.
pub fn render_member_info(frame: &mut Frame<'_>, app: &App) {
    let Some(info) = app.member_info.as_deref() else {
        return;
    };
    let area = centered_rect(56, 46, frame.area());
    frame.render_widget(Clear, area);
    let lines: Vec<Line<'_>> = info.split('\n').map(Line::from).collect();
    frame.render_widget(
        Paragraph::new(lines)
            .block(
                Block::default()
                    .title(" member info (Esc/I to close) ")
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(Color::Cyan)),
            )
            .wrap(Wrap { trim: false }),
        area,
    );
}

/// Prepends a 2-space indent span without collapsing the syntax-highlighted
/// spans that follow it into one flat string.
fn indent_line(line: Line<'static>) -> Line<'static> {
    // Preserve alignment/style: the code-block language badge (highlight.rs)
    // relies on `Line::right_aligned()` surviving this wrap, otherwise it'd
    // silently fall back to left-aligned once indented.
    let Line { spans, style, alignment } = line;
    let mut new_spans = vec![Span::raw("  ")];
    new_spans.extend(spans);
    let mut out = Line::from(new_spans).style(style);
    if let Some(alignment) = alignment {
        out = out.alignment(alignment);
    }
    out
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
