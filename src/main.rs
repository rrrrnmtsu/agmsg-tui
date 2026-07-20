use std::env;
use std::fs;
use std::io::{self, Stdout};
use std::panic;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use clap::Parser;
use crossterm::cursor::Show;
use crossterm::event::{self, Event};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::{CrosstermBackend, TestBackend};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::time::{Instant, MissedTickBehavior, interval_at, timeout};

use agmsg_tui::app::{App, AppAction};
use agmsg_tui::audit::{AuditReport, AuditRunner, parse_report};
use agmsg_tui::config::{Cli, Paths};
use agmsg_tui::exec::ScriptRunner;
use agmsg_tui::poll::LivePoller;
use agmsg_tui::ui;

/// S-1 audit dashboard の自動リフレッシュ間隔 (要件書 §4.2 S-1)。
const AUDIT_AUTO_REFRESH: Duration = Duration::from_secs(60);
const AUDIT_AXIS_KEYS: [&str; 10] = [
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
type AuditResult = std::result::Result<AuditReport, String>;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let paths = Paths::from_cli(&cli)?;
    let mut app = App::load(paths.clone())?;
    let (audit_binary, audit_cache) = audit_paths()?;
    if let Some(report) = load_cached_audit(&audit_cache) {
        app.audit.report = Some(report);
    }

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
        audit_binary,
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
    audit_binary: PathBuf,
) -> Result<()> {
    let last_seen_id = app.database.last_seen_id()?;
    let mut poller = LivePoller::new(last_seen_id);
    let mut needs_draw = true;

    let mut audit_interval = interval_at(Instant::now() + AUDIT_AUTO_REFRESH, AUDIT_AUTO_REFRESH);
    audit_interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let (audit_tx, mut audit_rx) = unbounded_channel::<AuditResult>();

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
                    execute_action(app, &scripts, &audit_tx, &audit_binary, action).await;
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

        // 60s自動リフレッシュ。手動リフレッシュ中(loading=true)は二重起動しない。
        if timeout(Duration::from_millis(1), audit_interval.tick())
            .await
            .is_ok()
            && !app.audit.loading
        {
            spawn_audit_refresh(app, audit_tx.clone(), &audit_binary);
            needs_draw = true;
        }

        if let Ok(result) = audit_rx.try_recv() {
            app.complete_audit(result);
            needs_draw = true;
        }
    }
}

/// Phase 1 の Send/MarkRecipient/MarkTeam は従来どおり呼び出し側でawaitする
/// (send.sh/inbox.sh は数百ms以内に返る想定で、Phase1の設計を変更しない)。
/// RefreshAudit だけは agmsg-audit が最大5秒かかり得るため tokio::spawn + channel に逃がし、
/// メインループ (キー入力/live tail) をブロックしない。
async fn execute_action(
    app: &mut App,
    scripts: &ScriptRunner,
    audit_tx: &UnboundedSender<AuditResult>,
    audit_binary: &Path,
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
            spawn_audit_refresh(app, audit_tx.clone(), audit_binary);
        }
    }
}

fn spawn_audit_refresh(app: &mut App, tx: UnboundedSender<AuditResult>, binary: &Path) {
    app.audit.loading = true;
    let runner = AuditRunner::with_binary(binary.to_string_lossy().into_owned());
    tokio::spawn(async move {
        let result = runner.run().await.and_then(|report| {
            validate_audit_report(&report)?;
            Ok(report)
        });
        let result = result.map_err(|error| error.to_string());
        let _ = tx.send(result);
    });
}

fn audit_paths() -> Result<(PathBuf, PathBuf)> {
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .context("HOME が設定されていません")?;
    Ok((
        home.join("bin/agmsg-audit"),
        home.join(".claude/metrics/agmsg-audit.jsonl"),
    ))
}

fn load_cached_audit(path: &Path) -> Option<AuditReport> {
    let contents = fs::read_to_string(path).ok()?;
    contents.lines().rev().find_map(|line| {
        let report = parse_report(line).ok()?;
        validate_audit_report(&report).ok()?;
        Some(report)
    })
}

fn validate_audit_report(report: &AuditReport) -> Result<()> {
    anyhow::ensure!(report.score <= 100, "audit total score is out of range");
    anyhow::ensure!(
        report.axes.len() == AUDIT_AXIS_KEYS.len()
            && AUDIT_AXIS_KEYS
                .iter()
                .all(|axis| report.axes.contains_key(*axis)),
        "audit JSON does not contain all 10 axes"
    );
    anyhow::ensure!(
        report.axes.values().all(|axis| axis.score <= 10),
        "audit axis score is out of range"
    );
    Ok(())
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
