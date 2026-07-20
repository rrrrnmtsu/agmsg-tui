use std::collections::BTreeMap;
use std::fs;

use agmsg_tui::app::{App, AppAction, Screen};
use agmsg_tui::audit::{AuditReport, AxisScore};
use agmsg_tui::config::Paths;
use agmsg_tui::ui;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use rusqlite::Connection;

const AXIS_KEYS: [&str; 10] = [
    "team_naming",
    "agent_naming",
    "body_size",
    "burst_control",
    "loop_prevention",
    "unread_hygiene",
    "zombie_cleanup",
    "state_hygiene",
    "traffic_spread",
    "activity",
];

#[test]
fn audit_keys_and_all_ten_axes_render_at_80_by_24() {
    let temp = tempfile::tempdir().expect("tempdir");
    let db_path = temp.path().join("messages.db");
    Connection::open(&db_path)
        .expect("fixture db")
        .execute_batch(
            "CREATE TABLE messages (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                team TEXT NOT NULL,
                from_agent TEXT NOT NULL,
                to_agent TEXT NOT NULL,
                body TEXT NOT NULL,
                created_at TEXT NOT NULL,
                read_at TEXT
            );",
        )
        .expect("schema");
    let teams_dir = temp.path().join("teams");
    fs::create_dir_all(teams_dir.join("ops-hub")).expect("team dir");
    fs::write(
        teams_dir.join("ops-hub/config.json"),
        r#"{"agents":{"codex":{},"claude":{}}}"#,
    )
    .expect("config");

    let mut app = App::load(Paths {
        db: db_path,
        teams_dir,
        scripts_dir: temp.path().join("scripts"),
    })
    .expect("app");
    app.audit.report = Some(fixture_report());
    let action = app
        .handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL))
        .expect("Ctrl-A");
    assert!(matches!(action, AppAction::None));
    assert_eq!(app.screen, Screen::Audit);

    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).expect("terminal");
    terminal
        .draw(|frame| ui::render(frame, &app))
        .expect("draw");
    let rendered = rendered_text(&terminal);
    for axis in AXIS_KEYS {
        assert!(rendered.contains(axis), "axis not rendered: {axis}");
    }

    let action = app
        .handle_key(KeyEvent::new(KeyCode::Char('R'), KeyModifiers::NONE))
        .expect("R");
    assert!(matches!(action, AppAction::RefreshAudit));
    terminal
        .draw(|frame| ui::render(frame, &app))
        .expect("draw");
    assert!(rendered_text(&terminal).contains("Loading audit..."));

    app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL))
        .expect("Ctrl-A");
    assert_eq!(app.screen, Screen::Main);
}

fn fixture_report() -> AuditReport {
    let axes = AXIS_KEYS
        .into_iter()
        .map(|name| {
            (
                name.to_owned(),
                AxisScore {
                    score: 10,
                    note: "OK".to_owned(),
                },
            )
        })
        .collect::<BTreeMap<_, _>>();
    AuditReport {
        ts: "2026-07-20T11:37:00Z".to_owned(),
        window_days: 30,
        score: 100,
        total_msg: 739,
        total_teams: 5,
        total_agents: 26,
        unread: 0,
        unread_stale: 0,
        body_p95: 100,
        burst_days: 0,
        asymmetric_pairs: 0,
        zombie_identities: 0,
        stale_run_files: 0,
        max_team_pct: 25,
        axes,
    }
}

fn rendered_text(terminal: &Terminal<TestBackend>) -> String {
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}
