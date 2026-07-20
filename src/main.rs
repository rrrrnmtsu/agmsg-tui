use std::io::{self, Stdout};
use std::panic;
use std::time::Duration;

use anyhow::Result;
use clap::Parser;
use crossterm::cursor::Show;
use crossterm::event::{self, Event};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::{CrosstermBackend, TestBackend};

use agmsg_tui::app::{App, AppAction};
use agmsg_tui::config::{Cli, Paths};
use agmsg_tui::exec::ScriptRunner;
use agmsg_tui::poll::LivePoller;
use agmsg_tui::ui;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let paths = Paths::from_cli(&cli)?;
    let mut app = App::load(paths.clone())?;

    if cli.diagnose {
        println!(
            "team_count={} message_count={}",
            app.teams.len(),
            app.database.message_count()?
        );
        return Ok(());
    }
    if cli.startup_probe {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend)?;
        terminal.draw(|frame| ui::render(frame, &app))?;
        return Ok(());
    }

    install_panic_hook();
    let mut terminal = setup_terminal()?;
    let guard = TerminalGuard;
    let result = run_tui(
        &mut terminal,
        &mut app,
        ScriptRunner::new(paths.scripts_dir),
    )
    .await;
    drop(terminal);
    drop(guard);
    result
}

async fn run_tui(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    app: &mut App,
    scripts: ScriptRunner,
) -> Result<()> {
    let last_seen_id = app.database.last_seen_id()?;
    let mut poller = LivePoller::new(last_seen_id);
    let mut needs_draw = true;

    loop {
        if needs_draw {
            terminal.draw(|frame| ui::render(frame, app))?;
            needs_draw = false;
        }

        if event::poll(Duration::from_millis(50))? {
            match event::read()? {
                Event::Key(key) => {
                    let action = app.handle_key(key)?;
                    if matches!(action, AppAction::Quit) {
                        return Ok(());
                    }
                    execute_action(app, &scripts, action).await;
                    needs_draw = true;
                }
                Event::Resize(_, _) => needs_draw = true,
                _ => {}
            }
        }

        match poller
            .poll_if_due(&app.database, &app.paths.teams_dir)
            .await
        {
            Ok(Some(messages)) if !messages.is_empty() => {
                if let Err(error) = app.receive_new_messages(messages) {
                    app.set_error(&error);
                }
                needs_draw = true;
            }
            Ok(_) => {}
            Err(error) => {
                app.set_error(&error);
                needs_draw = true;
            }
        }
    }
}

async fn execute_action(app: &mut App, scripts: &ScriptRunner, action: AppAction) {
    match action {
        AppAction::None | AppAction::Quit => {}
        AppAction::Send(request) => match scripts
            .send(&request.team, &request.from, &request.to, &request.body)
            .await
        {
            Ok(result) => {
                if let Err(error) = app.complete_send(&result) {
                    app.set_error(&error);
                }
            }
            Err(error) => app.set_error(&error),
        },
        AppAction::MarkRecipient { team, recipient } => {
            match scripts.mark_recipient_read(&team, &recipient).await {
                Ok(result) => {
                    if let Err(error) = app.complete_mark_read(&result, &recipient) {
                        app.set_error(&error);
                    }
                }
                Err(error) => app.set_error(&error),
            }
        }
        AppAction::MarkTeam { team, recipients } => {
            match scripts.mark_team_read(&team, &recipients).await {
                Ok(result) => {
                    if let Err(error) = app.complete_mark_read(&result, &team) {
                        app.set_error(&error);
                    }
                }
                Err(error) => app.set_error(&error),
            }
        }
    }
}

fn setup_terminal() -> Result<Terminal<CrosstermBackend<Stdout>>> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    if let Err(error) = execute!(stdout, EnterAlternateScreen) {
        let _ = disable_raw_mode();
        return Err(error.into());
    }
    Ok(Terminal::new(CrosstermBackend::new(stdout))?)
}

fn install_panic_hook() {
    let previous = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        restore_terminal();
        previous(info);
    }));
}

fn restore_terminal() {
    let _ = disable_raw_mode();
    let _ = execute!(io::stdout(), LeaveAlternateScreen, Show);
}

struct TerminalGuard;

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        restore_terminal();
    }
}
