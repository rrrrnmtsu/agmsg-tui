use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Gauge, Paragraph, Wrap};

use crate::app::App;
use crate::audit::AuditReport;

pub fn render(frame: &mut Frame<'_>, app: &App) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(10),
            Constraint::Length(4),
            Constraint::Length(1),
        ])
        .split(frame.area());

    render_header(frame, app, chunks[0]);

    if app.audit.loading {
        render_placeholder(frame, app, chunks[1]);
        if let Some(report) = app.audit.report.as_ref() {
            render_meta(frame, report, chunks[2]);
        }
    } else {
        match app.audit.report.as_ref() {
            Some(report) => {
                render_axes(frame, report, chunks[1]);
                render_meta(frame, report, chunks[2]);
            }
            None => render_placeholder(frame, app, chunks[1]),
        }
    }

    render_status(frame, app, chunks[3]);
}

fn render_header(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let title = match app.audit.report.as_ref() {
        Some(report) => {
            let color = score_color(report.score);
            let flag = if report.score < 90 { " \u{26a0}" } else { "" };
            Line::from(vec![
                Span::raw(" total: "),
                Span::styled(
                    format!("{}/100{flag}", report.score),
                    Style::default().fg(color).add_modifier(Modifier::BOLD),
                ),
                Span::raw(format!("  (last: {}) ", compact_timestamp(&report.ts))),
            ])
        }
        None => Line::from(" agmsg audit — no data yet "),
    };
    frame.render_widget(
        Paragraph::new(title)
            .block(
                Block::default()
                    .title(" agmsg audit ")
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(Color::Cyan)),
            )
            .alignment(Alignment::Center),
        area,
    );
}

fn render_placeholder(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let text = if app.audit.loading {
        "Loading audit..."
    } else {
        app.audit
            .error
            .as_deref()
            .unwrap_or("Press R to run agmsg-audit")
    };
    let style = if app.audit.error.is_some() && !app.audit.loading {
        Style::default().fg(Color::Red)
    } else {
        Style::default().fg(Color::DarkGray)
    };
    frame.render_widget(
        Paragraph::new(text)
            .style(style)
            .alignment(Alignment::Center)
            .block(Block::default().borders(Borders::ALL)),
        area,
    );
}

fn render_axes(frame: &mut Frame<'_>, report: &AuditReport, area: Rect) {
    let block = Block::default().borders(Borders::ALL).title(" 10 axes ");
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let axis_count = report.axes.len().max(1);
    let row_constraints: Vec<Constraint> = (0..axis_count).map(|_| Constraint::Length(1)).collect();
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints(row_constraints)
        .split(inner);

    for (row, (name, axis)) in rows.iter().zip(report.axes.iter()) {
        let columns = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Length(20),
                Constraint::Length(30),
                Constraint::Length(7),
                Constraint::Min(10),
            ])
            .split(*row);

        frame.render_widget(Paragraph::new(name.as_str()), columns[0]);

        let color = score_axis_color(axis.score);
        frame.render_widget(
            Gauge::default()
                .gauge_style(Style::default().fg(color))
                .percent(u16::try_from(axis.score.min(10) * 10).unwrap_or(0))
                .label(""),
            columns[1],
        );

        frame.render_widget(
            Paragraph::new(format!("{}/10", axis.score)).style(Style::default().fg(color)),
            columns[2],
        );

        frame.render_widget(
            Paragraph::new(axis.note.as_str())
                .style(Style::default().fg(Color::DarkGray))
                .wrap(Wrap { trim: true }),
            columns[3],
        );
    }
}

fn render_meta(frame: &mut Frame<'_>, report: &AuditReport, area: Rect) {
    let lines = vec![
        Line::from(format!(
            "window: {}d   msg: {}   teams: {}   agents: {}",
            report.window_days, report.total_msg, report.total_teams, report.total_agents
        )),
        Line::from(format!(
            "unread: {} (stale: {})   body_p95: {}B   max_team_pct: {}%",
            report.unread, report.unread_stale, report.body_p95, report.max_team_pct
        )),
        Line::from(format!(
            "burst_days: {}   asymmetric_pairs: {}   zombies: {}   stale_run_files: {}",
            report.burst_days,
            report.asymmetric_pairs,
            report.zombie_identities,
            report.stale_run_files
        )),
    ];
    frame.render_widget(
        Paragraph::new(lines).block(Block::default().borders(Borders::ALL).title(" meta ")),
        area,
    );
}

fn render_status(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let loading_hint = if app.audit.loading {
        " loading... "
    } else {
        ""
    };
    let status_style = if app.status.is_error {
        Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::DarkGray)
    };
    let line = Line::from(vec![
        Span::styled(app.status.text.as_str(), status_style),
        Span::styled(loading_hint, Style::default().fg(Color::Yellow)),
        Span::styled(
            "   R:refresh  Ctrl-A/Esc/q:back",
            Style::default().fg(Color::DarkGray),
        ),
    ]);
    frame.render_widget(Paragraph::new(line), area);
}

fn score_color(score: u32) -> Color {
    if score >= 90 {
        Color::Green
    } else if score >= 70 {
        Color::Yellow
    } else {
        Color::Red
    }
}

fn score_axis_color(score: u32) -> Color {
    if score >= 8 {
        Color::Green
    } else if score >= 5 {
        Color::Yellow
    } else {
        Color::Red
    }
}

fn compact_timestamp(value: &str) -> &str {
    value.get(5..16).unwrap_or(value)
}
