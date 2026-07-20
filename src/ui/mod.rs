mod audit_screen;
mod composer;
mod main_screen;

use ratatui::Frame;

use crate::app::{App, Screen};

pub fn render(frame: &mut Frame<'_>, app: &App) {
    if app.screen == Screen::Audit {
        audit_screen::render(frame, app);
        return;
    }
    main_screen::render(frame, app);
    match app.screen {
        Screen::Composer => composer::render(frame, app),
        Screen::Help => main_screen::render_help(frame),
        Screen::Main | Screen::Audit => {}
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
    use crate::app::App;
    use crate::config::Paths;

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
        })
        .expect("app");
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal.draw(|frame| render(frame, &app)).expect("draw");
        assert_eq!(terminal.backend().size().expect("size").width, 80);
        assert_eq!(terminal.backend().size().expect("size").height, 24);
    }
}
