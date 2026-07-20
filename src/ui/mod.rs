mod audit;
mod composer;
mod main_screen;

use ratatui::Frame;

use crate::app::{App, Screen};

pub fn render(frame: &mut Frame<'_>, app: &App) {
    match app.screen {
        Screen::Audit => audit::render(frame, app),
        Screen::Composer => {
            main_screen::render(frame, app);
            composer::render(frame, app);
        }
        Screen::Help => {
            main_screen::render(frame, app);
            main_screen::render_help(frame);
        }
        Screen::Main => main_screen::render(frame, app),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use ratatui::{
        Terminal,
        backend::{Backend, TestBackend},
    };
    use rusqlite::Connection;
    use tempfile::tempdir;

    use super::render;
    use crate::app::{App, Screen};
    use crate::config::Paths;
    use crate::exec::CommandResult;

    #[test]
    fn renders_at_80_by_24() {
        let temp = tempdir().expect("tempdir");
        let db_path = temp.path().join("messages.db");
        let connection = Connection::open(&db_path).expect("fixture db");
        connection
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
        let app = App::load(Paths {
            db: db_path,
            teams_dir,
            scripts_dir: temp.path().join("scripts"),
            audit_script: temp.path().join("agmsg-audit"),
            report_dir: temp.path().join("reports"),
        })
        .expect("app");
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal.draw(|frame| render(frame, &app)).expect("draw");
        assert_eq!(terminal.backend().size().expect("size").width, 80);
        assert_eq!(terminal.backend().size().expect("size").height, 24);
    }

    #[test]
    fn audit_renders_at_80_by_24() {
        let temp = tempdir().expect("tempdir");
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
                );
                INSERT INTO messages (team, from_agent, to_agent, body, created_at)
                VALUES ('ops-hub', 'claude-main', 'codex-worker', 'hello', '2999-01-01T00:00:00Z');",
            )
            .expect("schema");
        let teams_dir = temp.path().join("teams");
        fs::create_dir_all(teams_dir.join("ops-hub")).expect("team dir");
        fs::write(
            teams_dir.join("ops-hub/config.json"),
            r#"{"agents":{"codex-worker":{},"claude-main":{}}}"#,
        )
        .expect("config");
        let mut app = App::load(Paths {
            db: db_path,
            teams_dir,
            scripts_dir: temp.path().join("scripts"),
            audit_script: temp.path().join("agmsg-audit"),
            report_dir: temp.path().join("reports"),
        })
        .expect("app");
        app.screen = Screen::Audit;
        app.complete_audit(&CommandResult {
            success: true,
            exit_code: Some(0),
            stdout: r#"{"ts":"2026-07-20T11:29:58Z","window_days":30,"score":83,"total_msg":1,"total_teams":1,"total_agents":2,"unread":1,"unread_stale":0,"body_p95":5,"burst_days":0,"asymmetric_pairs":1,"zombie_identities":0,"stale_run_files":0,"max_team_pct":100,"axes":{"team_naming":{"score":10,"note":"OK"},"agent_naming":{"score":10,"note":"OK"},"body_size":{"score":10,"note":"OK"},"burst_control":{"score":10,"note":"OK"},"loop_prevention":{"score":5,"note":"asym"},"unread_hygiene":{"score":10,"note":"OK"},"zombie_cleanup":{"score":10,"note":"OK"},"state_hygiene":{"score":10,"note":"OK"},"traffic_spread":{"score":3,"note":"100%"},"activity":{"score":5,"note":"1 msg"}}}"#.to_owned(),
            stderr: String::new(),
        })
        .expect("audit");
        app.export_audit_report().expect("export");
        assert!(
            temp.path()
                .join("reports/agmsg-report-20260720-1129.md")
                .is_file()
        );
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal.draw(|frame| render(frame, &app)).expect("draw");
        assert_eq!(terminal.backend().size().expect("size").width, 80);
        assert_eq!(terminal.backend().size().expect("size").height, 24);
        let snapshot = terminal.backend().to_string();
        assert!(snapshot.contains("/100"));
        assert!(snapshot.contains("10 AXES"));
        assert!(snapshot.contains("PAIR MATRIX 30d"));
        assert!(snapshot.contains("ACTIONS Z:"));
    }
}
