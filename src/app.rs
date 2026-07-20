use std::collections::HashSet;

use anyhow::Result;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::audit::AuditReport;
use crate::config::Paths;
use crate::db::{Database, MemberSummary, Message, TeamSummary};
use crate::exec::CommandResult;

const HISTORY_PAGE_SIZE: usize = 200;
const FOLDED_BODY_BYTES: usize = 2_048;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    Teams,
    Members,
    Room,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    Main,
    Composer,
    Help,
    Audit,
}

/// S-1 audit dashboard の非同期取得状態。
/// report は前回成功分を保持したまま次のロードに入る (画面が空白に戻らないように)。
#[derive(Clone, Debug, Default)]
pub struct AuditState {
    pub report: Option<AuditReport>,
    pub loading: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct StatusLine {
    pub text: String,
    pub is_error: bool,
}

#[derive(Clone, Debug)]
pub struct ComposerState {
    pub roster: Vec<String>,
    pub from_index: usize,
    pub to_index: usize,
    pub body: String,
    pub cursor: usize,
}

impl ComposerState {
    pub fn from_agent(&self) -> Option<&str> {
        self.roster.get(self.from_index).map(String::as_str)
    }

    pub fn to_agent(&self) -> Option<&str> {
        self.roster.get(self.to_index).map(String::as_str)
    }

    fn insert_char(&mut self, character: char) {
        let mut characters: Vec<char> = self.body.chars().collect();
        characters.insert(self.cursor, character);
        self.cursor += 1;
        self.body = characters.into_iter().collect();
    }

    fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let mut characters: Vec<char> = self.body.chars().collect();
        self.cursor -= 1;
        characters.remove(self.cursor);
        self.body = characters.into_iter().collect();
    }

    fn delete(&mut self) {
        let mut characters: Vec<char> = self.body.chars().collect();
        if self.cursor < characters.len() {
            characters.remove(self.cursor);
            self.body = characters.into_iter().collect();
        }
    }

    fn delete_previous_word(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let mut characters: Vec<char> = self.body.chars().collect();
        let mut start = self.cursor;
        while start > 0 && characters[start - 1].is_whitespace() {
            start -= 1;
        }
        while start > 0 && !characters[start - 1].is_whitespace() {
            start -= 1;
        }
        characters.drain(start..self.cursor);
        self.cursor = start;
        self.body = characters.into_iter().collect();
    }
}

#[derive(Clone, Debug)]
pub struct SendRequest {
    pub team: String,
    pub from: String,
    pub to: String,
    pub body: String,
}

#[derive(Clone, Debug)]
pub enum AppAction {
    None,
    Quit,
    Send(SendRequest),
    MarkRecipient {
        team: String,
        recipient: String,
    },
    MarkTeam {
        team: String,
        recipients: Vec<String>,
    },
    /// `~/bin/agmsg-audit --json` の非同期実行を main.rs に依頼する。
    RefreshAudit,
}

pub struct App {
    pub paths: Paths,
    pub database: Database,
    pub teams: Vec<TeamSummary>,
    pub selected_team: usize,
    pub active_team: Option<String>,
    pub members: Vec<MemberSummary>,
    pub selected_member: usize,
    pub messages: Vec<Message>,
    pub selected_message: usize,
    pub focus: Focus,
    pub screen: Screen,
    pub composer: Option<ComposerState>,
    pub status: StatusLine,
    pub has_more_history: bool,
    pub expanded_messages: HashSet<i64>,
    pub audit: AuditState,
}

impl App {
    pub fn load(paths: Paths) -> Result<Self> {
        let database = Database::new(paths.db.clone());
        database.validate_schema()?;
        let teams = database.team_summaries(&paths.teams_dir)?;
        let active_team = teams.first().map(|team| team.name.clone());
        let mut app = Self {
            paths,
            database,
            teams,
            selected_team: 0,
            active_team,
            members: Vec::new(),
            selected_member: 0,
            messages: Vec::new(),
            selected_message: 0,
            focus: Focus::Teams,
            screen: Screen::Main,
            composer: None,
            status: StatusLine {
                text: "ready".to_owned(),
                is_error: false,
            },
            has_more_history: false,
            expanded_messages: HashSet::new(),
            audit: AuditState::default(),
        };
        app.reload_selected_team()?;
        Ok(app)
    }

    pub fn selected_team_name(&self) -> Option<&str> {
        self.active_team.as_deref()
    }

    pub fn team_names(&self) -> Vec<String> {
        self.teams.iter().map(|team| team.name.clone()).collect()
    }

    pub fn total_unread(&self) -> usize {
        self.teams.iter().map(|team| team.unread_count).sum()
    }

    pub fn selected_message(&self) -> Option<&Message> {
        self.messages.get(self.selected_message)
    }

    pub fn body_is_folded(&self, message: &Message) -> bool {
        message.body.len() > FOLDED_BODY_BYTES && !self.expanded_messages.contains(&message.id)
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Result<AppAction> {
        if key.kind != KeyEventKind::Press {
            return Ok(AppAction::None);
        }
        match self.screen {
            Screen::Composer => self.handle_composer_key(key),
            Screen::Help => {
                if matches!(
                    key.code,
                    KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q')
                ) {
                    self.screen = Screen::Main;
                }
                Ok(AppAction::None)
            }
            Screen::Main => self.handle_main_key(key),
            Screen::Audit => Ok(self.handle_audit_key(key)),
        }
    }

    /// `~/bin/agmsg-audit --json` の完了を main.rs から受け取り、画面状態へ反映する。
    /// 失敗時も直前の report は保持する (要件書 §4.2 S-1: 手動/自動再取得の失敗で画面が空にならない)。
    pub fn complete_audit(&mut self, result: Result<AuditReport, String>) {
        self.audit.loading = false;
        match result {
            Ok(report) => {
                self.status = StatusLine {
                    text: format!("audit updated: {}/100", report.score),
                    is_error: false,
                };
                self.audit.report = Some(report);
                self.audit.error = None;
            }
            Err(message) => {
                self.audit.error = Some(message.clone());
                self.status = StatusLine {
                    text: message,
                    is_error: true,
                };
            }
        }
    }

    pub fn receive_new_messages(&mut self, messages: Vec<Message>) -> Result<()> {
        if messages.is_empty() {
            return Ok(());
        }
        let was_following = self.messages.is_empty()
            || self.selected_message == self.messages.len().saturating_sub(1);
        let selected_team = self.selected_team_name().map(str::to_owned);
        for message in &messages {
            if selected_team.as_deref() == Some(message.team.as_str())
                && !self
                    .messages
                    .iter()
                    .any(|existing| existing.id == message.id)
            {
                self.messages.push(message.clone());
            }
        }
        self.messages.sort_by_key(|message| message.id);
        if was_following {
            self.selected_message = self.messages.len().saturating_sub(1);
        }
        self.refresh_team_summaries()?;
        self.refresh_members()?;
        self.status = StatusLine {
            text: format!("{} new message(s)", messages.len()),
            is_error: false,
        };
        Ok(())
    }

    pub fn complete_send(&mut self, result: &CommandResult) -> Result<()> {
        if result.success {
            self.screen = Screen::Main;
            self.composer = None;
            self.refresh_team_summaries()?;
            self.reload_selected_team()?;
            self.status = StatusLine {
                text: if result.stdout.is_empty() {
                    "sent".to_owned()
                } else {
                    result.stdout.clone()
                },
                is_error: false,
            };
        } else {
            let detail = if result.stderr.is_empty() {
                format!("send.sh failed (exit {:?})", result.exit_code)
            } else {
                result.stderr.clone()
            };
            self.status = StatusLine {
                text: detail,
                is_error: true,
            };
        }
        Ok(())
    }

    pub fn complete_mark_read(&mut self, result: &CommandResult, label: &str) -> Result<()> {
        self.refresh_team_summaries()?;
        self.reload_selected_team()?;
        if result.success {
            self.status = StatusLine {
                text: format!("marked read: {label}"),
                is_error: false,
            };
        } else {
            self.status = StatusLine {
                text: if result.stderr.is_empty() {
                    format!("inbox.sh failed (exit {:?})", result.exit_code)
                } else {
                    result.stderr.clone()
                },
                is_error: true,
            };
        }
        Ok(())
    }

    pub fn set_error(&mut self, error: &anyhow::Error) {
        self.status = StatusLine {
            text: error.to_string(),
            is_error: true,
        };
    }

    fn handle_main_key(&mut self, key: KeyEvent) -> Result<AppAction> {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('a') {
            return Ok(self.enter_audit_screen());
        }
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => return Ok(AppAction::Quit),
            KeyCode::Tab => self.focus = self.focus_next(),
            KeyCode::BackTab => self.focus = self.focus_previous(),
            KeyCode::Char('j') | KeyCode::Down => self.move_down(),
            KeyCode::Char('k') | KeyCode::Up => self.move_up()?,
            KeyCode::Char('g') => self.move_first(),
            KeyCode::Char('G') => self.move_last(),
            KeyCode::Enter => self.activate_selection()?,
            KeyCode::Char('c') => self.open_composer()?,
            KeyCode::Char('r') => return self.mark_selected_action(),
            KeyCode::Char('R') => return self.mark_team_action(),
            KeyCode::Char('?') => self.screen = Screen::Help,
            _ => {}
        }
        Ok(AppAction::None)
    }

    fn handle_composer_key(&mut self, key: KeyEvent) -> Result<AppAction> {
        if key.code == KeyCode::Esc {
            self.screen = Screen::Main;
            self.composer = None;
            return Ok(AppAction::None);
        }

        let Some(composer) = self.composer.as_mut() else {
            self.screen = Screen::Main;
            return Ok(AppAction::None);
        };

        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('s') => {
                    let Some(team) = self.selected_team_name().map(str::to_owned) else {
                        return Ok(AppAction::None);
                    };
                    let Some(composer) = self.composer.as_ref() else {
                        return Ok(AppAction::None);
                    };
                    if composer.body.trim().is_empty() {
                        self.status = StatusLine {
                            text: "body is empty".to_owned(),
                            is_error: true,
                        };
                        return Ok(AppAction::None);
                    }
                    return Ok(AppAction::Send(SendRequest {
                        team,
                        from: composer.from_agent().unwrap_or_default().to_owned(),
                        to: composer.to_agent().unwrap_or_default().to_owned(),
                        body: composer.body.clone(),
                    }));
                }
                KeyCode::Char('a') => composer.cursor = 0,
                KeyCode::Char('e') => composer.cursor = composer.body.chars().count(),
                KeyCode::Char('w') => composer.delete_previous_word(),
                _ => {}
            }
            return Ok(AppAction::None);
        }

        match key.code {
            KeyCode::Tab => {
                composer.from_index = next_index(composer.from_index, composer.roster.len());
            }
            KeyCode::BackTab => {
                composer.to_index = next_index(composer.to_index, composer.roster.len());
            }
            KeyCode::Left => composer.cursor = composer.cursor.saturating_sub(1),
            KeyCode::Right => {
                composer.cursor = (composer.cursor + 1).min(composer.body.chars().count());
            }
            KeyCode::Home => composer.cursor = 0,
            KeyCode::End => composer.cursor = composer.body.chars().count(),
            KeyCode::Backspace => composer.backspace(),
            KeyCode::Delete => composer.delete(),
            KeyCode::Enter => composer.insert_char('\n'),
            KeyCode::Char(character) => composer.insert_char(character),
            _ => {}
        }
        Ok(AppAction::None)
    }

    /// Ctrl+A: Main → Audit へ切替。まだ一度もロードしていなければ即時取得を依頼する。
    fn enter_audit_screen(&mut self) -> AppAction {
        self.screen = Screen::Audit;
        if self.audit.report.is_none() {
            self.request_audit_refresh()
        } else {
            AppAction::None
        }
    }

    fn handle_audit_key(&mut self, key: KeyEvent) -> AppAction {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('a') {
            self.screen = Screen::Main;
            return AppAction::None;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.screen = Screen::Main;
                AppAction::None
            }
            KeyCode::Char('R') => self.request_audit_refresh(),
            _ => AppAction::None,
        }
    }

    fn request_audit_refresh(&mut self) -> AppAction {
        if self.audit.loading {
            return AppAction::None;
        }
        self.audit.loading = true;
        self.status = StatusLine {
            text: "loading audit...".to_owned(),
            is_error: false,
        };
        AppAction::RefreshAudit
    }

    fn focus_next(&self) -> Focus {
        match self.focus {
            Focus::Teams => Focus::Members,
            Focus::Members => Focus::Room,
            Focus::Room => Focus::Teams,
        }
    }

    fn focus_previous(&self) -> Focus {
        match self.focus {
            Focus::Teams => Focus::Room,
            Focus::Members => Focus::Teams,
            Focus::Room => Focus::Members,
        }
    }

    fn move_down(&mut self) {
        match self.focus {
            Focus::Teams => {
                self.selected_team =
                    (self.selected_team + 1).min(self.teams.len().saturating_sub(1));
            }
            Focus::Members => {
                self.selected_member =
                    (self.selected_member + 1).min(self.members.len().saturating_sub(1));
            }
            Focus::Room => {
                self.selected_message =
                    (self.selected_message + 1).min(self.messages.len().saturating_sub(1));
            }
        }
    }

    fn move_up(&mut self) -> Result<()> {
        match self.focus {
            Focus::Teams => self.selected_team = self.selected_team.saturating_sub(1),
            Focus::Members => self.selected_member = self.selected_member.saturating_sub(1),
            Focus::Room if self.selected_message == 0 && self.has_more_history => {
                self.load_older_history()?;
            }
            Focus::Room => self.selected_message = self.selected_message.saturating_sub(1),
        }
        Ok(())
    }

    fn move_first(&mut self) {
        match self.focus {
            Focus::Teams => self.selected_team = 0,
            Focus::Members => self.selected_member = 0,
            Focus::Room => self.selected_message = 0,
        }
    }

    fn move_last(&mut self) {
        match self.focus {
            Focus::Teams => self.selected_team = self.teams.len().saturating_sub(1),
            Focus::Members => self.selected_member = self.members.len().saturating_sub(1),
            Focus::Room => self.selected_message = self.messages.len().saturating_sub(1),
        }
    }

    fn activate_selection(&mut self) -> Result<()> {
        match self.focus {
            Focus::Teams => self.reload_selected_team()?,
            Focus::Room => {
                if let Some(message) = self.selected_message()
                    && message.body.len() > FOLDED_BODY_BYTES
                {
                    let id = message.id;
                    if !self.expanded_messages.remove(&id) {
                        self.expanded_messages.insert(id);
                    }
                }
            }
            Focus::Members => {}
        }
        Ok(())
    }

    fn open_composer(&mut self) -> Result<()> {
        let Some(team) = self.selected_team_name().map(str::to_owned) else {
            return Ok(());
        };
        let roster = Database::load_roster(&self.paths.teams_dir, &team)?;
        if roster.is_empty() {
            self.status = StatusLine {
                text: "selected team has no roster".to_owned(),
                is_error: true,
            };
            return Ok(());
        }
        let to_index = self
            .members
            .get(self.selected_member)
            .and_then(|member| roster.iter().position(|name| name == &member.name))
            .unwrap_or_else(|| usize::from(roster.len() > 1));
        self.composer = Some(ComposerState {
            roster,
            from_index: 0,
            to_index,
            body: String::new(),
            cursor: 0,
        });
        self.screen = Screen::Composer;
        Ok(())
    }

    fn mark_selected_action(&mut self) -> Result<AppAction> {
        let Some(message) = self.selected_message() else {
            return Ok(AppAction::None);
        };
        if message.read_at.is_some() {
            self.status = StatusLine {
                text: "message is already read".to_owned(),
                is_error: false,
            };
            return Ok(AppAction::None);
        }
        Ok(AppAction::MarkRecipient {
            team: message.team.clone(),
            recipient: message.to_agent.clone(),
        })
    }

    fn mark_team_action(&self) -> Result<AppAction> {
        let Some(team) = self.selected_team_name() else {
            return Ok(AppAction::None);
        };
        Ok(AppAction::MarkTeam {
            team: team.to_owned(),
            recipients: self.database.unread_recipients(team)?,
        })
    }

    fn load_older_history(&mut self) -> Result<()> {
        let Some(team) = self.selected_team_name().map(str::to_owned) else {
            return Ok(());
        };
        let before_id = self.messages.first().map(|message| message.id);
        let page = self.database.history(&team, before_id, HISTORY_PAGE_SIZE)?;
        let inserted = page.messages.len();
        if inserted > 0 {
            let mut messages = page.messages;
            messages.append(&mut self.messages);
            self.messages = messages;
            self.selected_message = inserted.saturating_sub(1);
        }
        self.has_more_history = page.has_more;
        Ok(())
    }

    fn refresh_team_summaries(&mut self) -> Result<()> {
        let selected = self
            .teams
            .get(self.selected_team)
            .map(|team| team.name.clone());
        self.teams = self.database.team_summaries(&self.paths.teams_dir)?;
        if let Some(selected) = selected
            && let Some(index) = self.teams.iter().position(|team| team.name == selected)
        {
            self.selected_team = index;
        }
        self.selected_team = self.selected_team.min(self.teams.len().saturating_sub(1));
        Ok(())
    }

    fn refresh_members(&mut self) -> Result<()> {
        let Some(team) = self.selected_team_name().map(str::to_owned) else {
            self.members.clear();
            self.selected_member = 0;
            return Ok(());
        };
        self.members = self
            .database
            .member_summaries(&self.paths.teams_dir, &team)?;
        self.selected_member = self
            .selected_member
            .min(self.members.len().saturating_sub(1));
        Ok(())
    }

    fn reload_selected_team(&mut self) -> Result<()> {
        self.active_team = self
            .teams
            .get(self.selected_team)
            .map(|team| team.name.clone());
        self.refresh_members()?;
        let Some(team) = self.selected_team_name().map(str::to_owned) else {
            self.messages.clear();
            self.selected_message = 0;
            self.has_more_history = false;
            return Ok(());
        };
        let page = self.database.history(&team, None, HISTORY_PAGE_SIZE)?;
        self.messages = page.messages;
        self.has_more_history = page.has_more;
        self.selected_message = self.messages.len().saturating_sub(1);
        self.expanded_messages.clear();
        Ok(())
    }
}

fn next_index(current: usize, length: usize) -> usize {
    if length == 0 {
        0
    } else {
        (current + 1) % length
    }
}
