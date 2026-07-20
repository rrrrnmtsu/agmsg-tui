use std::io::{self, Stdout};
use std::panic;
use std::time::Duration;

use anyhow::Result;
use clap::Parser;
use crossterm::cursor::Show;
use crossterm::event::{self, DisableMouseCapture, EnableMouseCapture, Event};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::{CrosstermBackend, TestBackend};
use ratatui::layout::Rect;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::time::{Instant, MissedTickBehavior, interval_at, timeout};

use agmsg_tui::agents::AgentOperation;
use agmsg_tui::app::{App, AppAction, Screen};
use agmsg_tui::clipboard;
use agmsg_tui::config::{Cli, Paths};
use agmsg_tui::exec::CommandResult;
use agmsg_tui::exec::ScriptRunner;
use agmsg_tui::notify::{NotificationSink, PendingNotification, emit_bell};
use agmsg_tui::poll::LivePoller;
use agmsg_tui::ui;

const AUDIT_REFRESH_PERIOD: Duration = Duration::from_secs(60);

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
        ScriptRunner::new(paths.scripts_dir, paths.audit_script),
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
    let (audit_tx, mut audit_rx) = unbounded_channel::<Result<CommandResult, String>>();
    let mut audit_refresh =
        interval_at(Instant::now() + AUDIT_REFRESH_PERIOD, AUDIT_REFRESH_PERIOD);
    audit_refresh.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut needs_draw = true;
    let mut notify_sink = NotificationSink::new();

    loop {
        if needs_draw {
            terminal.draw(|frame| ui::render(frame, app))?;
            needs_draw = false;
            if app.notify_settings.title {
                let _ = notify_sink.set_title_if_changed(app.total_unread());
            }
        }

        while let Ok(result) = audit_rx.try_recv() {
            match result {
                Ok(result) => {
                    if let Err(error) = app.complete_audit(&result) {
                        app.complete_audit_error(error.to_string());
                    }
                }
                Err(error) => app.complete_audit_error(error),
            }
            needs_draw = true;
        }

        if event::poll(Duration::from_millis(50))? {
            match event::read()? {
                Event::Key(key) => {
                    let action = app.handle_key(key)?;
                    if matches!(action, AppAction::Quit) {
                        return Ok(());
                    }
                    if matches!(action, AppAction::RefreshAudit) {
                        audit_refresh.reset();
                    }
                    execute_action(app, &scripts, &audit_tx, action).await;
                    needs_draw = true;
                }
                Event::Mouse(mouse) => {
                    let size = terminal.size()?;
                    app.handle_mouse(mouse, Rect::new(0, 0, size.width, size.height));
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
                for note in app.drain_pending_notifications() {
                    match note {
                        PendingNotification::Bell => {
                            let _ = emit_bell();
                        }
                        PendingNotification::Desktop { from, body } => {
                            let _ = notify_sink.emit_osc9(&from, &body);
                        }
                    }
                }
                needs_draw = true;
            }
            Ok(_) => {}
            Err(error) => {
                app.set_error(&error);
                needs_draw = true;
            }
        }

        // The burst banner has no user-driven close key, so it needs its own
        // expiry check here — otherwise it'd sit on screen past its 3s
        // window until some unrelated key/message happened to force a redraw.
        if app
            .burst_alert
            .as_ref()
            .is_some_and(|(_, until)| std::time::Instant::now() >= *until)
        {
            app.burst_alert = None;
            needs_draw = true;
        }

        if timeout(Duration::from_millis(1), audit_refresh.tick())
            .await
            .is_ok()
            && app.screen == Screen::Audit
        {
            let action = app.request_audit_refresh();
            execute_action(app, &scripts, &audit_tx, action).await;
            needs_draw = true;
        }
    }
}

async fn execute_action(
    app: &mut App,
    scripts: &ScriptRunner,
    audit_tx: &UnboundedSender<Result<CommandResult, String>>,
    action: AppAction,
) {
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
        AppAction::RefreshAudit => {
            let scripts = scripts.clone();
            let audit_tx = audit_tx.clone();
            tokio::spawn(async move {
                let result = scripts.audit().await.map_err(|error| error.to_string());
                let _ = audit_tx.send(result);
            });
        }
        AppAction::ExportReport => {
            if let Err(error) = app.export_audit_report() {
                app.set_error(&error);
            }
        }
        AppAction::Yank(body) => match clipboard::yank(&body) {
            Ok(()) => {
                app.status = agmsg_tui::app::StatusLine {
                    text: format!("yanked {} chars", body.chars().count()),
                    is_error: false,
                }
            }
            Err(error) => app.set_error(&error),
        },
        AppAction::ManageAgent(operation) => {
            let result = match &operation {
                AgentOperation::Spawn {
                    team,
                    agent_type,
                    name,
                } => scripts.spawn(team, agent_type, name, &[]).await,
                AgentOperation::Join {
                    team,
                    agent,
                    agent_type,
                    project,
                } => scripts.join(team, agent, agent_type, project).await,
                AgentOperation::JoinForce {
                    team,
                    agent,
                    agent_type,
                    project,
                } => scripts.join_force(team, agent, agent_type, project).await,
                AgentOperation::Rename {
                    team, old, new, ..
                } => scripts.rename(team, old, new).await,
                AgentOperation::RenameTeam { old, new } => scripts.rename_team(old, new).await,
                AgentOperation::Reset {
                    project,
                    agent_type,
                    agent,
                } => scripts.reset(project, agent_type, agent).await,
                AgentOperation::Leave { team, agent } => scripts.leave(team, agent).await,
            };
            match result {
                Ok(result) => {
                    if let Err(error) = app.complete_agent_operation(&operation, &result) {
                        app.complete_agent_error(&error);
                    }
                }
                Err(error) => app.complete_agent_error(&error),
            }
        }
    }
}

fn setup_terminal() -> Result<Terminal<CrosstermBackend<Stdout>>> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    if let Err(error) = execute!(stdout, EnterAlternateScreen, EnableMouseCapture) {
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
    let _ = execute!(io::stdout(), LeaveAlternateScreen, DisableMouseCapture, Show);
}

struct TerminalGuard;

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        restore_terminal();
    }
}
