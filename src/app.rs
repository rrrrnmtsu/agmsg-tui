use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::agents::{
    AgentFocus, AgentModal, AgentOperation, CLI_TYPES, SpawnModalState, SpawnStep,
    validate_agent_name, validate_team_name,
};
use crate::audit::{AuditReport, build_markdown_for_window, parse_audit_stdout, report_stamp};
use crate::audit_history::{AuditHistorySample, read_audit_history};
use crate::bulk::{
    BulkFilterFocus, BulkFilterState, BulkKind, BulkModal, BulkOperation, BulkRunState, BulkTarget,
    DespawnTarget, ExportFormat, LockStatus, RenameTarget, ResetTarget, actas_lock_status,
    export_bulk_messages, mark_read_targets, naming_violations,
};
use crate::config::Paths;
use crate::db::{
    ANALYTICS_WINDOW_DAYS, AgentIdentitySummary, AgentTeamSummary, BodySizeDistribution, Database,
    LOCAL_HOST, MemberSummary, Message, PairMatrix, STALE_UNREAD_DAYS, StaleUnread, TeamSummary,
    ZombieIdentity,
};
use crate::exec::{CommandResult, reset_command_display};
use crate::health::{HealthSnapshot, TeamHealth};
use crate::keys::{Action, KeyMap};
use crate::launchagent;
use crate::notify::{
    BURST_ALERT_DURATION, BurstTracker, NOTIFY_SETTING_COUNT, NotifySettings, PendingNotification,
};
use crate::pane::{PaneIdx, PaneState, PaneView, SplitMode};
use crate::remote;
use crate::state::{PersistentState, ReplayState};
use crate::ui::{
    MouseTarget, SIDEBAR_MAX_PCT, SIDEBAR_MIN_PCT, compute_layout, hit_test, resize_pct_from_column,
};

mod actions;
mod completions;
mod keys;
mod reload;
const HISTORY_PAGE_SIZE: usize = 200;
const HALF_PAGE_MESSAGES: usize = 10;
const STATE_DEBOUNCE: Duration = Duration::from_secs(3);
/// Body length (in chars, not bytes — folding is about visual line count,
/// not wire size) past which the room pane shows a bounded preview instead
/// of the full message. Separate from `BODY_WARN_BYTES`/`BODY_BLOCK_BYTES`,
/// which gate what the *composer* is willing to send.
pub const FOLD_CHAR_THRESHOLD: usize = 500;
pub const FOLD_PREVIEW_LINES: usize = 20;
pub const BODY_WARN_BYTES: usize = 2_048;
pub const BODY_BLOCK_BYTES: usize = 4_096;
/// Phase 14A: below this terminal height, entering split view is refused
/// (status-line message instead) — two stacked panes plus their own borders
/// and status row would otherwise render unusably short.
pub const MIN_SPLIT_HEIGHT: u16 = 24;
/// Phase 14A: side-by-side layout requires this many columns; narrower
/// (including the 80-col reference terminal) stacks the two panes instead.
pub const SPLIT_WIDE_THRESHOLD: u16 = 100;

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
    Audit,
    Agents,
    Health,
    BulkFilter,
    Help,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuditTab {
    Dashboard,
    History,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputMode {
    Normal,
    Search,
}

#[derive(Clone, Debug, Default)]
pub struct StatusLine {
    pub text: String,
    pub is_error: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposerState {
    pub roster: Vec<String>,
    pub from_index: usize,
    pub to_index: usize,
    pub body: String,
    pub cursor: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BodySizeLevel {
    Normal,
    Warning,
    Blocked,
}

impl ComposerState {
    pub fn from_agent(&self) -> Option<&str> {
        self.roster.get(self.from_index).map(String::as_str)
    }

    pub fn to_agent(&self) -> Option<&str> {
        self.roster.get(self.to_index).map(String::as_str)
    }

    pub fn body_bytes(&self) -> usize {
        self.body.len()
    }

    pub fn body_size_level(&self) -> BodySizeLevel {
        if self.body_bytes() <= BODY_WARN_BYTES {
            BodySizeLevel::Normal
        } else if self.body_bytes() <= BODY_BLOCK_BYTES {
            BodySizeLevel::Warning
        } else {
            BodySizeLevel::Blocked
        }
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
        unread_count: usize,
    },
    MarkTeam {
        team: String,
        recipients: Vec<String>,
        unread_count: usize,
    },
    RefreshAudit,
    RefreshHealth,
    ExportReport,
    ExportBulk(ExportFormat),
    RunBulk {
        target: BulkTarget,
        force_despawn: bool,
    },
    Yank(String),
    ManageAgent(AgentOperation),
}

/// `AgentModal` のキー処理1回分の結果。
///
/// Why not `(bool, AppAction)` のタプル: バリアントごとに分割したハンドラが
/// 6+4本あり、tuple の第1要素が「開いたまま」か「閉じる」かを呼び出し側で
/// 覚えておかんとあかんくなる。命名した型にして `close_with` のような
/// コンストラクタを生やすと、各アームの意図が1行で読める。
struct ModalOutcome {
    keep_open: bool,
    action: AppAction,
}

impl ModalOutcome {
    /// modal を開いたまま次のキーを待つ。
    fn open() -> Self {
        Self {
            keep_open: true,
            action: AppAction::None,
        }
    }

    /// modal を閉じる。副作用なし (Esc / キャンセル)。
    fn close() -> Self {
        Self {
            keep_open: false,
            action: AppAction::None,
        }
    }

    /// modal を閉じて `action` を呼び出し側へ返す (確定操作)。
    fn close_with(action: AppAction) -> Self {
        Self {
            keep_open: false,
            action,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InFlightOperation {
    Send,
    MarkRead,
    Agent,
    Bulk,
}

impl InFlightOperation {
    fn status_label(self) -> &'static str {
        match self {
            Self::Send => "sending",
            Self::MarkRead => "marking read",
            Self::Agent => "running agent op",
            Self::Bulk => "running bulk op",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum AuditSelection<'a> {
    Zombie(&'a ZombieIdentity),
    Stale(&'a StaleUnread),
}

pub struct App {
    pub paths: Paths,
    pub database: Database,
    pub teams: Vec<TeamSummary>,
    pub selected_team: usize,
    pub active_team: Option<String>,
    /// Host of `active_team` (`LOCAL_HOST` or a `hosts.toml` host name),
    /// memoized alongside it in `reload_selected_team` — routes
    /// member/message queries to the right `Database` (Phase 14B) without
    /// re-deriving it from `self.teams` by name, which would be ambiguous
    /// if a remote host happens to reuse a local team name.
    pub active_team_host: String,
    pub members: Vec<MemberSummary>,
    pub selected_member: usize,
    pub messages: Vec<Message>,
    pub selected_message: usize,
    pub focus: Focus,
    pub screen: Screen,
    pub help_return_screen: Screen,
    /// Vertical scroll offset (lines) into the help popup; render-time
    /// clamps it against actual content length, so no upper bound needs
    /// tracking here.
    pub help_scroll: u16,
    pub input_mode: InputMode,
    pub composer: Option<ComposerState>,
    pub drafts: HashMap<String, ComposerState>,
    pub status: StatusLine,
    pub has_more_history: bool,
    pub expanded_messages: HashMap<String, HashSet<i64>>,
    pub audit_report: Option<AuditReport>,
    pub audit_loading: bool,
    pub audit_tab: AuditTab,
    pub audit_pair_window_days: u32,
    pub audit_history: Vec<AuditHistorySample>,
    pub body_size_distribution: BodySizeDistribution,
    pub pair_matrices: Vec<PairMatrix>,
    pub zombies: Vec<ZombieIdentity>,
    pub stale_unreads: Vec<StaleUnread>,
    pub audit_team_index: usize,
    pub audit_selected: usize,
    pub audit_detail: Option<String>,
    /// Phase 14E: which row of `audit_history` is highlighted in the
    /// HISTORY tab — `r` replays that sample's timestamp. Clamped in
    /// `refresh_audit_insights` whenever `audit_history` is reloaded, same
    /// pattern as `audit_selected`/`audit_item_count`.
    pub audit_history_selected: usize,
    pub health_snapshot: Option<HealthSnapshot>,
    pub health_loading: bool,
    pub health_window_days: u32,
    pub health_team_index: usize,
    pub bulk_filter: Option<BulkFilterState>,
    pub bulk_modal: Option<BulkModal>,
    pub bulk_operation: Option<BulkOperation>,
    bulk_cancel: Option<watch::Sender<bool>>,
    /// Sidebar width as a percentage, drag-resizable (`ui::SIDEBAR_MIN_PCT`..=`ui::SIDEBAR_MAX_PCT`).
    pub sidebar_pct: u16,
    /// True while a left-button drag started on the resize handle is still held.
    pub resize_dragging: bool,
    /// This session's own agent name, sourced from `AGMSG_IDENTITY` — used
    /// only for the self-message `▏` marker and as the composer's default
    /// `from` when opened via the MEMBER column's Enter action. `None` just
    /// means neither of those get a default; nothing else depends on it.
    pub current_identity: Option<String>,
    /// When set, the room pane shows only messages where this agent is
    /// sender or recipient. Toggled by `F` on the selected MEMBER row.
    pub member_filter: Option<String>,
    /// Case-insensitive in-memory search over the loaded message fields.
    /// `Some("")` is used only while the search prompt is initially empty.
    pub search_query: Option<String>,
    /// Rendered text for the MEMBER info popup (`I` key); `None` = closed.
    pub member_info: Option<String>,
    /// Rendered text for the Agents-screen identity info popup (`Enter` on
    /// an Identities-focus row); `None` = closed. Same shape as
    /// `member_info`, scoped to the Agents screen instead of Main.
    pub agent_identity_info: Option<String>,
    /// A押下時だけ読み込むagent registry。起動パスには載せない。
    pub agent_teams: Vec<AgentTeamSummary>,
    pub agent_team_index: usize,
    pub agent_identity_index: usize,
    pub agent_focus: AgentFocus,
    pub agent_modal: Option<AgentModal>,
    /// self rename後にbridge再起動が必要なことを画面ヘッダへ残す。
    pub agent_restart_needed: Option<String>,
    /// Bell/desktop/title/burst toggles. `bell` is also the `Ctrl+B` mute
    /// target — see `notify::NotifySettings` doc comment.
    pub notify_settings: NotifySettings,
    /// Rolling 60s arrival counter feeding the burst banner; lives on `App`
    /// (not `NotificationSink`) because burst state gates whether BEL/OSC 9
    /// fire at all, which `receive_new_messages` needs to decide.
    pub burst_tracker: BurstTracker,
    /// `(banner text, hide-after)`; render-time compares `hide-after` against
    /// `Instant::now()` so nothing has to explicitly clear this on expiry.
    pub burst_alert: Option<(String, Instant)>,
    /// BEL/OSC 9 events `receive_new_messages` decided to fire, drained by
    /// `main.rs` each loop tick — keeps `App` itself IO-free (see
    /// `notify::PendingNotification` doc comment).
    pub pending_notifications: Vec<PendingNotification>,
    /// `Ctrl+N` settings popup; `Some(index)` is the highlighted row, `None`
    /// closed.
    pub notify_popup: Option<usize>,
    pub in_flight: Option<InFlightOperation>,
    spinner_frame: usize,
    pub poll_offline: bool,
    state_dirty_since: Option<Instant>,
    /// L-4: OSC 9 / bell / title notification writes are best-effort IO —
    /// `main.rs` used to swallow their errors outright. This gates a
    /// one-shot status warning so a broken terminal doesn't spam the status
    /// line on every subsequent message arrival.
    notify_delivery_warned: bool,
    /// Phase 14C: remappable global/screen-entry keymap, loaded from
    /// `~/.config/agmsg-tui/keys.toml` by `main.rs` and assigned onto this
    /// field after `App::load` returns (so `App::load` itself — used
    /// pervasively by tests — always starts from `KeyMap::default()` and
    /// stays independent of any keys.toml on the test-runner's machine).
    pub keymap: KeyMap,
    /// Phase 14D: `com.remma.agmsg-audit-daily` LaunchAgent status shown on
    /// the HEALTH screen's Automation row. `None` until the Health screen is
    /// first opened (probed lazily there, same lazy-on-first-visit shape as
    /// `health_snapshot`) or after a probe/toggle explicitly sets it.
    pub launchagent: Option<launchagent::LaunchAgentStatus>,
    /// Injectable subprocess runner for `launchctl`/`plutil` calls — always
    /// `launchagent::RealCommandRunner` in production; tests substitute a
    /// fake so `handle_key`-driven toggle tests never spawn a real process.
    pub launchagent_runner: std::sync::Arc<dyn launchagent::CommandRunner>,
    /// Phase 14B: configured remote hosts (from `hosts.toml`) plus their
    /// live connectivity status and, once fetched, an opened read-only
    /// snapshot `Database`. Empty by default (`App::load` never populates
    /// this — `main.rs` assigns it after loading `hosts.toml`, same
    /// post-load-assignment shape as `keymap`), so every existing test
    /// using `App::load` directly stays in local-only mode with zero
    /// behavior change.
    pub hosts: Vec<remote::HostRuntime>,
    /// Phase 14A: `Off` unless the user has toggled split view on with
    /// `Ctrl+S` (or a second `Ctrl+S`/`Esc` to turn it back off). While
    /// `Split`, the *active* pane's data lives in this struct's own
    /// selected_team/members/messages/focus/etc. fields (same fields used
    /// pre-14A) — the inactive pane's frozen copy lives in `second`. See
    /// `swap_active_pane`'s doc comment for why.
    pub split: SplitMode,
    /// Last known terminal size, refreshed by `main.rs` on every key event
    /// (mouse events already get one via `handle_mouse`'s `terminal_area`
    /// param). Used only to gate the `MIN_SPLIT_HEIGHT` split-entry guard —
    /// defaults generously large so `App::load`-based tests (which never
    /// call the setter) can toggle split freely unless a test narrows it.
    pub term_area: Rect,
    /// Phase 14E: `Some` while a HISTORY-tab replay snapshot is active — see
    /// `ReplayState`'s doc comment. Mutually exclusive with `split` (entering
    /// one while the other is active is refused with a status message rather
    /// than composing the two, per the phase scope guard).
    pub replay: Option<ReplayState>,
}

impl App {
    pub fn load(paths: Paths) -> Result<Self> {
        let database = Database::new(paths.db.clone());
        database.validate_schema()?;
        let teams = database.team_summaries(&paths.teams_dir)?;
        let persisted = PersistentState::load(&paths.state_file);
        let selected_team = persisted
            .last_team
            .as_ref()
            .and_then(|last| teams.iter().position(|team| &team.name == last))
            .unwrap_or_default();
        let active_team = teams.get(selected_team).map(|team| team.name.clone());
        let mut app = Self {
            paths,
            database,
            teams,
            selected_team,
            active_team,
            active_team_host: LOCAL_HOST.to_owned(),
            members: Vec::new(),
            selected_member: 0,
            messages: Vec::new(),
            selected_message: 0,
            focus: Focus::Teams,
            screen: Screen::Main,
            help_return_screen: Screen::Main,
            help_scroll: 0,
            input_mode: InputMode::Normal,
            composer: None,
            drafts: persisted.drafts,
            status: StatusLine {
                text: "ready".to_owned(),
                is_error: false,
            },
            has_more_history: false,
            expanded_messages: HashMap::new(),
            audit_report: None,
            audit_loading: false,
            audit_tab: AuditTab::Dashboard,
            audit_pair_window_days: ANALYTICS_WINDOW_DAYS,
            audit_history: Vec::new(),
            body_size_distribution: BodySizeDistribution::default(),
            pair_matrices: Vec::new(),
            zombies: Vec::new(),
            stale_unreads: Vec::new(),
            audit_team_index: 0,
            audit_selected: 0,
            audit_detail: None,
            audit_history_selected: 0,
            health_snapshot: None,
            health_loading: false,
            health_window_days: 7,
            health_team_index: 0,
            bulk_filter: None,
            bulk_modal: None,
            bulk_operation: None,
            bulk_cancel: None,
            sidebar_pct: persisted
                .sidebar_pct
                .clamp(SIDEBAR_MIN_PCT, SIDEBAR_MAX_PCT),
            resize_dragging: false,
            current_identity: env::var("AGMSG_IDENTITY").ok(),
            member_filter: None,
            search_query: None,
            member_info: None,
            agent_identity_info: None,
            agent_teams: Vec::new(),
            agent_team_index: 0,
            agent_identity_index: 0,
            agent_focus: AgentFocus::Identities,
            agent_modal: None,
            agent_restart_needed: None,
            notify_settings: persisted.notify_settings,
            burst_tracker: BurstTracker::new(),
            burst_alert: None,
            pending_notifications: Vec::new(),
            notify_popup: None,
            in_flight: None,
            spinner_frame: 0,
            poll_offline: false,
            state_dirty_since: None,
            notify_delivery_warned: false,
            keymap: KeyMap::default(),
            launchagent: None,
            launchagent_runner: std::sync::Arc::new(launchagent::RealCommandRunner),
            hosts: Vec::new(),
            split: SplitMode::Off,
            term_area: Rect::new(0, 0, 120, 40),
            replay: None,
        };
        app.reload_selected_team()?;
        app.state_dirty_since = None;
        // S10-4: AGMSG_TUI_THEME naming a syntect theme that doesn't exist
        // would otherwise fail silently (highlight.rs falls back to the
        // default theme either way) — surface it once at startup instead of
        // leaving the user to notice the code blocks look unexpectedly
        // unchanged.
        if let Some(requested) = crate::highlight::requested_theme_missing() {
            app.status = StatusLine {
                text: format!(
                    "⚠ AGMSG_TUI_THEME={requested} not found in syntect themes, using default"
                ),
                is_error: false,
            };
        } else if app.current_identity.is_none() {
            // H-3: without AGMSG_IDENTITY the self-reset guard, the own-message
            // `▏` marker, and the composer `from` default all quietly fall back
            // to "no protection" / "roster[0]" instead of erroring — surface it
            // once at startup rather than let each of those degrade silently.
            app.status = StatusLine {
                text: "⚠ AGMSG_IDENTITY unset: self-guard / own-marker / from-default disabled"
                    .to_owned(),
                is_error: false,
            };
        }
        Ok(app)
    }

    fn persistence_snapshot(&self) -> PersistentState {
        let mut drafts = self.drafts.clone();
        if let (Some(team), Some(composer)) = (self.selected_team_name(), self.composer.as_ref()) {
            drafts.insert(team.to_owned(), composer.clone());
        }
        PersistentState {
            sidebar_pct: self.sidebar_pct,
            last_team: self.active_team.clone(),
            drafts,
            notify_settings: self.notify_settings,
            ..PersistentState::default()
        }
    }

    pub fn persist_state_if_due(&mut self, now: Instant) -> Result<bool> {
        if !self
            .state_dirty_since
            .is_some_and(|changed| now.saturating_duration_since(changed) >= STATE_DEBOUNCE)
        {
            return Ok(false);
        }
        match self.save_state() {
            Ok(()) => Ok(true),
            Err(error) => {
                self.state_dirty_since = Some(now);
                Err(error)
            }
        }
    }

    pub fn save_state(&mut self) -> Result<()> {
        self.persistence_snapshot().save(&self.paths.state_file)?;
        self.state_dirty_since = None;
        Ok(())
    }

    pub fn finish_operation(&mut self) {
        self.in_flight = None;
        self.spinner_frame = 0;
    }

    pub fn advance_spinner(&mut self) -> bool {
        if self.in_flight.is_none() {
            return false;
        }
        self.spinner_frame = (self.spinner_frame + 1) % 4;
        self.update_spinner_status();
        true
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

    pub fn selected_agent_team(&self) -> Option<&AgentTeamSummary> {
        self.agent_teams.get(self.agent_team_index)
    }

    pub fn selected_agent_identity(&self) -> Option<&AgentIdentitySummary> {
        self.selected_agent_team()
            .and_then(|team| team.identities.get(self.agent_identity_index))
    }

    /// The yank source is the model's full body, never the folded rendering.
    pub fn selected_message_body(&self) -> Option<&str> {
        self.selected_message().map(|message| message.body.as_str())
    }

    pub fn body_is_folded(&self, message: &Message) -> bool {
        // Display columns, not char count (S10-5): a CJK-heavy body can pack
        // twice the rendered width into the same char count as an ASCII one,
        // so gating the fold on chars alone let long Japanese messages
        // render fully unfolded well past where an equivalent ASCII message
        // would already have folded.
        crate::width::display_width(&message.body) > FOLD_CHAR_THRESHOLD
            && !self
                .expanded_messages
                .get(&message.team)
                .is_some_and(|ids| ids.contains(&message.id))
    }

    /// `true` when `message` should count as "mine" for the self-message
    /// `▏` marker — only meaningful once `current_identity` is set.
    pub fn is_own_message(&self, message: &Message) -> bool {
        self.current_identity.as_deref() == Some(message.from_agent.as_str())
    }

    /// `true` when `message` should be visible under the active MEMBER
    /// filter (`F` key); always `true` when no filter is set.
    pub fn message_matches_filter(&self, message: &Message) -> bool {
        match &self.member_filter {
            None => true,
            Some(name) => message.from_agent == *name || message.to_agent == *name,
        }
    }

    pub fn message_matches_search(&self, message: &Message) -> bool {
        let Some(query) = self.search_query.as_deref() else {
            return true;
        };
        if query.is_empty() {
            return true;
        }
        let query = query.to_lowercase();
        message.body.to_lowercase().contains(&query)
            || message.from_agent.to_lowercase().contains(&query)
            || message.to_agent.to_lowercase().contains(&query)
    }

    pub fn message_matches_filters(&self, message: &Message) -> bool {
        self.message_matches_filter(message) && self.message_matches_search(message)
    }

    /// Splits burst-detection and BEL/OSC 9 dispatch out of
    /// `receive_new_messages` so the notification decision (pure, testable
    /// via `pending_notifications`/`burst_alert` assertions) isn't tangled
    /// with the DB refresh calls above it.
    fn notify_for_arrivals(
        &mut self,
        relevant_count: usize,
        latest_relevant: Option<Message>,
        now: Instant,
    ) {
        if relevant_count == 0 {
            return;
        }
        if self.notify_settings.burst_alert
            && let Some(total) = self.burst_tracker.record(relevant_count, now)
        {
            self.burst_alert = Some((
                format!("⚠ burst: {total} msgs/1min"),
                now + BURST_ALERT_DURATION,
            ));
        }
        // Spam suppression: while the burst banner is showing, individual
        // BEL/OSC 9 pops would just pile on top of the alert that already
        // told the user "a lot just happened".
        if self.is_burst_active(now) {
            return;
        }
        if self.notify_settings.bell {
            self.pending_notifications.push(PendingNotification::Bell);
        }
        if self.notify_settings.desktop
            && let Some(message) = latest_relevant
        {
            self.pending_notifications
                .push(PendingNotification::Desktop {
                    from: message.from_agent,
                    body: message.body,
                });
        }
    }

    /// `true` while the burst banner set by `notify_for_arrivals` is still
    /// within its display window.
    pub fn is_burst_active(&self, now: Instant) -> bool {
        self.burst_alert
            .as_ref()
            .is_some_and(|(_, until)| now < *until)
    }

    /// Drains BEL/OSC 9 events queued by `receive_new_messages` for `main.rs`
    /// to actually write to stdout.
    pub fn drain_pending_notifications(&mut self) -> Vec<PendingNotification> {
        std::mem::take(&mut self.pending_notifications)
    }

    pub fn request_audit_refresh(&mut self) -> AppAction {
        if self.audit_loading {
            return AppAction::None;
        }
        self.audit_loading = true;
        self.status = StatusLine {
            text: "loading audit...".to_owned(),
            is_error: false,
        };
        AppAction::RefreshAudit
    }

    pub fn request_health_refresh(&mut self) -> AppAction {
        if self.health_loading {
            return AppAction::None;
        }
        self.health_loading = true;
        self.status = StatusLine {
            text: "loading health...".to_owned(),
            is_error: false,
        };
        AppAction::RefreshHealth
    }

    pub fn current_health_team(&self) -> Option<&TeamHealth> {
        self.health_snapshot
            .as_ref()?
            .teams
            .get(self.health_team_index)
    }

    pub fn current_pair_matrix(&self) -> Option<&PairMatrix> {
        self.pair_matrices.get(self.audit_team_index)
    }

    pub fn audit_item_count(&self) -> usize {
        self.zombies.len() + self.stale_unreads.len()
    }

    pub fn selected_audit_item(&self) -> Option<AuditSelection<'_>> {
        if self.audit_selected < self.zombies.len() {
            return self
                .zombies
                .get(self.audit_selected)
                .map(AuditSelection::Zombie);
        }
        self.stale_unreads
            .get(self.audit_selected.saturating_sub(self.zombies.len()))
            .map(AuditSelection::Stale)
    }

    pub fn set_error(&mut self, error: &anyhow::Error) {
        self.status = StatusLine {
            text: error.to_string(),
            is_error: true,
        };
    }

    pub fn set_poll_error(&mut self, error: &anyhow::Error) {
        self.poll_offline = true;
        self.status = StatusLine {
            text: format!("poll offline: {error}"),
            is_error: true,
        };
    }

    pub fn set_poll_recovered(&mut self) {
        self.poll_offline = false;
        self.status = StatusLine {
            text: "poll recovered".to_owned(),
            is_error: false,
        };
    }

    /// L-4: bell/OSC 9/title notification IO used to be dropped with
    /// `let _ = ...` in `main.rs`, so a broken terminal (e.g. no tmux
    /// passthrough) never told the user why notifications stopped. Surface
    /// it once — repeating it on every message arrival would just replace
    /// one silent failure mode with a noisy one.
    pub fn warn_notify_failure_once(&mut self) {
        if self.notify_delivery_warned {
            return;
        }
        self.notify_delivery_warned = true;
        self.status = StatusLine {
            text: "⚠ notification unavailable".to_owned(),
            is_error: false,
        };
    }

    /// Spawn / Join のどちらを発行するかを決める。
    fn confirm_spawn_name(&mut self, state: &mut SpawnModalState) -> Result<ModalOutcome> {
        let agent_type = state.agent_type();
        if let Err(error) = validate_agent_name(&state.name, agent_type) {
            self.status = validation_status(error);
            return Ok(ModalOutcome::open());
        }
        let team = if state.new_team {
            state.team_input.clone()
        } else {
            self.agent_teams
                .get(state.team_index)
                .map(|team| team.name.clone())
                .unwrap_or_default()
        };
        let exists = self
            .agent_teams
            .iter()
            .any(|team| team.identities.iter().any(|row| row.name == state.name));
        if exists && !state.new_team {
            self.status = validation_status("existing agent can only join a new team".to_owned());
            return Ok(ModalOutcome::open());
        }
        if exists {
            let project = env::current_dir()
                .context("cwdを取得できません")?
                .to_string_lossy()
                .into_owned();
            return Ok(ModalOutcome::close_with(AppAction::ManageAgent(
                AgentOperation::Join {
                    team,
                    agent: state.name.clone(),
                    agent_type: agent_type.to_owned(),
                    project,
                },
            )));
        }
        Ok(ModalOutcome::close_with(AppAction::ManageAgent(
            AgentOperation::Spawn {
                team,
                agent_type: agent_type.to_owned(),
                name: state.name.clone(),
            },
        )))
    }

    fn begin_bulk_operation(
        &mut self,
        kind: BulkKind,
        targets: Vec<BulkTarget>,
    ) -> Result<AppAction> {
        anyhow::ensure!(!targets.is_empty(), "bulk target is empty");
        if self.in_flight.is_some() {
            self.update_spinner_status();
            return Ok(AppAction::None);
        }
        let (cancel, _) = watch::channel(false);
        self.bulk_cancel = Some(cancel);
        self.bulk_operation = Some(BulkOperation::new(kind, targets));
        Ok(self.current_bulk_action().unwrap_or(AppAction::None))
    }

    fn current_bulk_action(&self) -> Option<AppAction> {
        let operation = self.bulk_operation.as_ref()?;
        Some(AppAction::RunBulk {
            target: operation.current_target()?.clone(),
            force_despawn: operation.force_despawn,
        })
    }

    pub fn bulk_cancel_receiver(&self) -> Option<watch::Receiver<bool>> {
        self.bulk_cancel.as_ref().map(watch::Sender::subscribe)
    }

    fn next_bulk_action_or_finish(&mut self, aborted: bool) -> Result<AppAction> {
        let has_next = self
            .bulk_operation
            .as_ref()
            .is_some_and(|operation| operation.current_target().is_some());
        if has_next && !aborted {
            return Ok(self.current_bulk_action().unwrap_or(AppAction::None));
        }
        self.finish_bulk_operation(aborted)?;
        Ok(AppAction::None)
    }

    fn finish_bulk_operation(&mut self, aborted: bool) -> Result<()> {
        let Some(operation) = self.bulk_operation.as_mut() else {
            return Ok(());
        };
        operation.finish(aborted);
        let kind = operation.kind;
        let completed = operation.completed_units;
        let failed = operation.failed_units;
        self.status = StatusLine {
            text: match kind {
                BulkKind::MarkRead => {
                    format!("marked {completed} msgs as read ({failed} failed)")
                }
                BulkKind::Reset => format!("reset {completed} identities ({failed} failed)"),
                BulkKind::Rename => format!("renamed {completed} identities ({failed} failed)"),
                BulkKind::Despawn => format!("despawned {completed} agents ({failed} failed)"),
            },
            is_error: failed > 0,
        };
        self.refresh_team_summaries()?;
        self.reload_selected_team()?;
        if matches!(kind, BulkKind::Reset | BulkKind::Rename | BulkKind::Despawn) {
            self.reload_agents()?;
            self.refresh_audit_analytics()?;
        }
        if kind == BulkKind::MarkRead {
            let messages = self.database.all_messages()?;
            if let Some(filter) = self.bulk_filter.as_mut() {
                filter.all_messages = messages;
                filter.recompute(chrono::Utc::now());
            }
            if self.audit_report.is_some() {
                self.refresh_audit_analytics()?;
            }
        }
        Ok(())
    }

    fn validate_bulk_renames(&self, targets: &[RenameTarget]) -> Result<(), String> {
        let mut proposed = HashSet::new();
        let replaced = targets
            .iter()
            .map(|target| (target.team.clone(), target.old.clone()))
            .collect::<HashSet<_>>();
        for target in targets {
            validate_agent_name(&target.new, &target.agent_type)?;
            if target.new == target.old {
                return Err(format!("{}: proposed name is unchanged", target.old));
            }
            if !proposed.insert((target.team.clone(), target.new.clone())) {
                return Err(format!(
                    "duplicate proposed name: {}/{}",
                    target.team, target.new
                ));
            }
            let collides = self.agent_teams.iter().any(|team| {
                team.name == target.team
                    && team.identities.iter().any(|identity| {
                        identity.name == target.new
                            && !replaced.contains(&(target.team.clone(), identity.name.clone()))
                    })
            });
            if collides {
                return Err(format!(
                    "name already exists: {}/{}",
                    target.team, target.new
                ));
            }
        }
        Ok(())
    }

    /// Phase 14E: the `created_at <= ?` cutoff every Main-view message/member
    /// query threads through while replaying — `None` outside replay, which
    /// every `*_as_of` db.rs wrapper treats as "no filter" (identical to the
    /// pre-14E query).
    pub fn data_as_of(&self) -> Option<&str> {
        self.replay.as_ref().map(|state| state.snapshot_ts.as_str())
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

    /// Walks `self.messages` from `from` in `step` direction (+1/-1) to the
    /// next index that passes the active MEMBER and search filters.
    fn next_matching_message(&self, from: usize, step: isize) -> Option<usize> {
        let len = self.messages.len();
        if len == 0 {
            return None;
        }
        let mut index = from as isize;
        loop {
            index += step;
            if index < 0 || index as usize >= len {
                return None;
            }
            let candidate = index as usize;
            if self.message_matches_filters(&self.messages[candidate]) {
                return Some(candidate);
            }
        }
    }

    fn activate_selection(&mut self) -> Result<()> {
        match self.focus {
            Focus::Teams => self.reload_selected_team()?,
            Focus::Room => self.toggle_message_fold(),
            Focus::Members => self.open_composer_for_member()?,
        }
        Ok(())
    }

    /// `s`: jump to the nearest other message (by index distance, forward
    /// preferred on ties) sent by the same `from_agent` as the currently
    /// selected message — a quick way to skim one sender's messages without
    /// scrolling past everyone else's.
    fn jump_to_sender(&mut self) {
        let Some(current) = self.selected_message() else {
            self.status = validation_status("no message selected".to_owned());
            return;
        };
        let sender = current.from_agent.clone();
        let current_index = self.selected_message;
        let nearest = self
            .messages
            .iter()
            .enumerate()
            .filter(|(index, message)| *index != current_index && message.from_agent == sender)
            .min_by_key(|(index, _)| {
                let distance = index.abs_diff(current_index);
                // Ties (equally near before/after) prefer forward, matching
                // n/N's forward-biased tie-break.
                (distance, *index < current_index)
            })
            .map(|(index, _)| index);
        match nearest {
            Some(index) => {
                self.selected_message = index;
                self.status = StatusLine {
                    text: format!("jumped to {sender}"),
                    is_error: false,
                };
            }
            None => {
                self.status = StatusLine {
                    text: format!("no other message from {sender}"),
                    is_error: false,
                };
            }
        }
    }

    /// Phase 14B write guard: remote-host teams are read-only snapshots —
    /// the send/reset/mark-read scripts only exist on the local machine.
    /// Disables at the compose *entry point* rather than failing at send
    /// time (plan doc rationale: failing late would waste a typed
    /// message). Returns `true` and leaves `self.composer` untouched when
    /// the active team isn't local, after setting an explanatory status.
    fn active_team_is_remote(&mut self) -> bool {
        if self.active_team_host == LOCAL_HOST {
            return false;
        }
        self.status = StatusLine {
            text: format!("read-only: team lives on host '{}'", self.active_team_host),
            is_error: true,
        };
        true
    }

    /// Phase 14E: same guard shape as `active_team_is_remote` — composing
    /// into a frozen historical snapshot doesn't have a sensible target (the
    /// message would land "in the past" relative to what's on screen), so
    /// it's refused the same way a remote read-only team is.
    fn replay_blocks_write(&mut self) -> bool {
        if self.replay.is_none() {
            return false;
        }
        self.status = StatusLine {
            text: "compose disabled in replay mode".to_owned(),
            is_error: true,
        };
        true
    }

    fn restore_draft(&mut self, team: &str) -> bool {
        let Some(mut draft) = self.drafts.remove(team) else {
            return false;
        };
        let from = draft.from_agent().map(str::to_owned);
        let to = draft.to_agent().map(str::to_owned);
        if let Ok(roster) = Database::load_roster(&self.paths.teams_dir, team)
            && !roster.is_empty()
        {
            draft.from_index = from
                .as_ref()
                .and_then(|name| roster.iter().position(|entry| entry == name))
                .unwrap_or_default();
            draft.to_index = to
                .as_ref()
                .and_then(|name| roster.iter().position(|entry| entry == name))
                .unwrap_or_else(|| usize::from(roster.len() > 1));
            draft.roster = roster;
        }
        self.composer = Some(draft);
        self.screen = Screen::Composer;
        self.status = StatusLine {
            text: "draft restored (Ctrl-K to clear)".to_owned(),
            is_error: false,
        };
        true
    }

    /// Read-only `Database` for `host`: the local connection for
    /// `LOCAL_HOST`, or a configured remote host's opened snapshot once one
    /// has been fetched successfully — `None` if that host hasn't produced
    /// a good snapshot yet (team list still shows it, dimmed, per the plan
    /// doc's "offline rows retained from last good snapshot" rule; message
    /// loads just no-op until the next successful fetch).
    fn database_for_host(&self, host: &str) -> Option<&Database> {
        if host == LOCAL_HOST {
            Some(&self.database)
        } else {
            self.hosts
                .iter()
                .find(|runtime| runtime.config.name == host)
                .and_then(|runtime| runtime.db.as_ref())
        }
    }

    /// Rust-level union of the local team list with every remote host's
    /// (Phase 14B) — no cross-database SQL, each `Database` is queried
    /// independently and results are tagged with `host` (see
    /// `db::Database::team_summaries_for_host`). A remote host with no
    /// snapshot yet, or whose snapshot query errors (e.g. mid-fetch tear
    /// despite `quick_check`), simply contributes no rows this refresh
    /// rather than failing the whole call — its status in `self.hosts`
    /// already reflects the problem.
    fn merged_team_summaries(&self) -> Result<Vec<TeamSummary>> {
        let mut teams = self.database.team_summaries(&self.paths.teams_dir)?;
        for host in &self.hosts {
            if let Some(database) = &host.db
                && let Ok(remote_teams) =
                    database.team_summaries_for_host(&remote::empty_teams_dir(), &host.config.name)
            {
                teams.extend(remote_teams);
            }
        }
        Ok(teams)
    }

    /// Sets the configured remote hosts (called once from `main.rs` after
    /// loading `hosts.toml`, same post-load-assignment shape as `keymap`)
    /// and immediately folds any already-fetched snapshots into the team
    /// list.
    pub fn set_hosts(&mut self, hosts: Vec<remote::HostRuntime>) -> Result<()> {
        self.hosts = hosts;
        self.refresh_team_summaries()
    }

    /// Phase 14A: builds a standalone snapshot of `team_index`'s member/
    /// message state, independent of `self`'s own selected_team/messages/
    /// etc. — used to seed the second pane on split-entry without disturbing
    /// the pane that's about to become "first". Read-only reuse of the same
    /// `database_for_host`/`member_summaries`/`history` calls
    /// `reload_selected_team`/`refresh_members` make for the active pane.
    fn build_pane_state(&self, team_index: usize) -> Result<PaneState> {
        let selected = self.teams.get(team_index);
        let active_team = selected.map(|team| team.name.clone());
        let active_team_host = selected
            .map(|team| team.host.clone())
            .unwrap_or_else(|| LOCAL_HOST.to_owned());
        let members = match &active_team {
            Some(team) if active_team_host == LOCAL_HOST => self
                .database
                .member_summaries(&self.paths.teams_dir, team)
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        let (messages, has_more_history) =
            match (&active_team, self.database_for_host(&active_team_host)) {
                (Some(team), Some(database)) => {
                    match database.history(team, None, HISTORY_PAGE_SIZE) {
                        Ok(page) => (page.messages, page.has_more),
                        Err(_) => (Vec::new(), false),
                    }
                }
                _ => (Vec::new(), false),
            };
        let selected_message = messages.len().saturating_sub(1);
        Ok(PaneState {
            selected_team: team_index,
            active_team,
            active_team_host,
            members,
            selected_member: 0,
            messages,
            selected_message,
            focus: Focus::Teams,
            has_more_history,
        })
    }

    /// Phase 14A: `self`'s own selected_team/active_team/members/messages/
    /// focus/etc. fields always hold whichever pane is currently *active* —
    /// there is no separate "pane 0 struct". Entering split freezes a
    /// second team's state into `SplitMode::Split.second`; `Tab` then swaps
    /// the two so the active pane's data is always reachable through the
    /// exact same `self.*` fields every pre-14A method already uses,
    /// instead of every nav/query method (`move_up`, `move_down`,
    /// `cycle_team`, `activate_selection`, `toggle_message_fold`,
    /// `open_composer`, …) needing a pane-parameterized twin. This is the
    /// "do NOT do a full pane-0 field extraction" call from the 14A plan
    /// doc, implemented as a swap instead of a mutable-reference facade —
    /// the latter would need `self` split into ~9 disjoint `&mut` borrows
    /// every time a nav key fires, for no behavioral difference.
    fn swap_active_pane(&mut self) {
        if let SplitMode::Split { second, active } = &mut self.split {
            std::mem::swap(&mut self.selected_team, &mut second.selected_team);
            std::mem::swap(&mut self.active_team, &mut second.active_team);
            std::mem::swap(&mut self.active_team_host, &mut second.active_team_host);
            std::mem::swap(&mut self.members, &mut second.members);
            std::mem::swap(&mut self.selected_member, &mut second.selected_member);
            std::mem::swap(&mut self.messages, &mut second.messages);
            std::mem::swap(&mut self.selected_message, &mut second.selected_message);
            std::mem::swap(&mut self.focus, &mut second.focus);
            std::mem::swap(&mut self.has_more_history, &mut second.has_more_history);
            *active = active.other();
        }
    }

    /// Read-only facade over the *active* pane (always `self`'s own
    /// fields — see `swap_active_pane`). `member_filter`/`search_query` are
    /// included here because those two stay global `App` state that only
    /// ever applies to the active pane (non-goal: independent search/filter
    /// per pane).
    pub fn pane_view_active(&self) -> PaneView<'_> {
        PaneView {
            teams: &self.teams,
            selected_team: self.selected_team,
            active_team: self.active_team.as_deref(),
            members: &self.members,
            selected_member: self.selected_member,
            messages: &self.messages,
            selected_message: self.selected_message,
            focus: self.focus,
            has_more_history: self.has_more_history,
            member_filter: self.member_filter.as_deref(),
            search_query: self.search_query.as_deref(),
            expanded_messages: &self.expanded_messages,
            current_identity: self.current_identity.as_deref(),
        }
    }

    /// Read-only facade over the *inactive* pane's frozen `PaneState`, or
    /// `None` outside split mode. Never carries `member_filter`/
    /// `search_query` — those are active-pane-only per the 14A non-goals.
    pub fn pane_view_inactive(&self) -> Option<PaneView<'_>> {
        let SplitMode::Split { second, .. } = &self.split else {
            return None;
        };
        Some(PaneView {
            teams: &self.teams,
            selected_team: second.selected_team,
            active_team: second.active_team.as_deref(),
            members: &second.members,
            selected_member: second.selected_member,
            messages: &second.messages,
            selected_message: second.selected_message,
            focus: second.focus,
            has_more_history: second.has_more_history,
            member_filter: None,
            search_query: None,
            expanded_messages: &self.expanded_messages,
            current_identity: self.current_identity.as_deref(),
        })
    }

    fn begin_search(&mut self) {
        self.input_mode = InputMode::Search;
        self.search_query.get_or_insert_with(String::new);
        self.update_search_status();
    }

    fn clear_search(&mut self) {
        self.input_mode = InputMode::Normal;
        self.search_query = None;
        self.status = StatusLine {
            text: "search cleared".to_owned(),
            is_error: false,
        };
    }
}

fn next_index(current: usize, length: usize) -> usize {
    if length == 0 {
        0
    } else {
        (current + 1) % length
    }
}

fn move_bounded(current: usize, length: usize, step: isize) -> usize {
    if length == 0 {
        return 0;
    }
    if step < 0 {
        current.saturating_sub(step.unsigned_abs()).min(length - 1)
    } else {
        current.saturating_add(step as usize).min(length - 1)
    }
}

fn plain_text_key(key: KeyEvent) -> bool {
    !key.modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
}

fn validation_status(message: String) -> StatusLine {
    StatusLine {
        text: message,
        is_error: true,
    }
}

fn command_failure_detail(result: &CommandResult) -> String {
    if !result.stderr.is_empty() {
        result.stderr.clone()
    } else if !result.stdout.is_empty() {
        result.stdout.clone()
    } else {
        format!("agent script failed (exit {:?})", result.exit_code)
    }
}

/// First `FOLD_PREVIEW_LINES` lines of a folded body, plus how many
/// characters were left out. Splits on raw `\n` (not `highlight_body`'s
/// output) so the char count in the trim note matches what `X` actually
/// reveals, independent of how syntect/ratatui end up wrapping it.
pub fn fold_preview(body: &str) -> (String, usize) {
    let preview: String = body
        .split('\n')
        .take(FOLD_PREVIEW_LINES)
        .collect::<Vec<_>>()
        .join("\n");
    let trimmed_chars = body.chars().count().saturating_sub(preview.chars().count());
    (preview, trimmed_chars)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use rusqlite::Connection;
    use tempfile::TempDir;

    use super::{
        App, AppAction, BodySizeLevel, ComposerState, FOLD_CHAR_THRESHOLD, Focus,
        InFlightOperation, InputMode, Screen, StatusLine,
    };
    use crate::agents::{AgentFocus, AgentModal, AgentOperation};
    use crate::bulk::{
        BulkKind, BulkRunState, BulkTarget, DespawnTarget, FilterPeriod, MarkReadTarget,
    };
    use crate::config::Paths;
    use crate::db::Message;
    use crate::exec::CommandResult;
    use crate::notify::PendingNotification;

    fn fixture_app_with_messages(rows: &[(&str, &str, &str)]) -> (TempDir, App) {
        let temp = tempfile::tempdir().expect("tempdir");
        let db = temp.path().join("messages.db");
        let connection = Connection::open(&db).expect("db");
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
        for (index, (from, to, body)) in rows.iter().enumerate() {
            connection
                .execute(
                    "INSERT INTO messages (team, from_agent, to_agent, body, created_at)
                     VALUES ('ops', ?1, ?2, ?3, ?4)",
                    rusqlite::params![from, to, body, format!("2026-01-01T00:{index:02}:00Z")],
                )
                .expect("insert message");
        }
        drop(connection);
        let teams_dir = temp.path().join("teams");
        fs::create_dir_all(teams_dir.join("ops")).expect("team dir");
        fs::write(
            teams_dir.join("ops/config.json"),
            r#"{"agents":{"claude-main":{"registrations":[{"type":"claude-code","project":"/tmp/ops"}]},"codex-worker":{"registrations":[{"type":"codex","project":"/tmp/ops"}]},"cursor-1":{"registrations":[{"type":"cursor","project":"/tmp/ops"}]}}}"#,
        )
        .expect("config");
        let app = App::load(Paths {
            db,
            teams_dir,
            scripts_dir: temp.path().join("scripts"),
            audit_script: temp.path().join("agmsg-audit"),
            audit_history: temp.path().join("audit.jsonl"),
            report_dir: temp.path().join("reports"),
            state_file: temp.path().join("state.json"),
            keys_file: temp.path().join("keys.toml"),
            hosts_file: temp.path().join("hosts.toml"),
            remote_dir: temp.path().join("agmsg-remote"),
        })
        .expect("app");
        (temp, app)
    }

    fn fixture_app() -> (TempDir, App) {
        let temp = tempfile::tempdir().expect("tempdir");
        let db = temp.path().join("messages.db");
        Connection::open(&db)
            .expect("db")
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
        fs::create_dir_all(teams_dir.join("ops")).expect("team dir");
        fs::write(
            teams_dir.join("ops/config.json"),
            r#"{"agents":{"claude-main":{"registrations":[{"type":"claude-code","project":"/tmp/ops"}]},"codex-worker":{"registrations":[{"type":"codex","project":"/tmp/ops"}]}}}"#,
        )
        .expect("config");
        let app = App::load(Paths {
            db,
            teams_dir,
            scripts_dir: temp.path().join("scripts"),
            audit_script: temp.path().join("agmsg-audit"),
            audit_history: temp.path().join("audit.jsonl"),
            report_dir: temp.path().join("reports"),
            state_file: temp.path().join("state.json"),
            keys_file: temp.path().join("keys.toml"),
            hosts_file: temp.path().join("hosts.toml"),
            remote_dir: temp.path().join("agmsg-remote"),
        })
        .expect("app");
        (temp, app)
    }

    #[test]
    fn composer_preflight_uses_utf8_bytes_and_boundary_levels() {
        let mut composer = ComposerState {
            roster: Vec::new(),
            from_index: 0,
            to_index: 0,
            body: "a".repeat(2_048),
            cursor: 0,
        };
        assert_eq!(composer.body_size_level(), BodySizeLevel::Normal);
        composer.body.push('あ');
        assert_eq!(composer.body_bytes(), 2_051);
        assert_eq!(composer.body_size_level(), BodySizeLevel::Warning);
        composer.body = "a".repeat(4_097);
        assert_eq!(composer.body_size_level(), BodySizeLevel::Blocked);
    }

    #[test]
    fn composer_blocks_send_above_hard_limit() {
        let (_temp, mut app) = fixture_app();
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE))
            .expect("compose");
        app.composer.as_mut().expect("composer").body = "a".repeat(4_097);
        let action = app
            .handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL))
            .expect("send");
        assert!(matches!(action, AppAction::None));
        assert_eq!(app.screen, Screen::Composer);
        assert!(app.status.is_error);
    }

    #[test]
    fn audit_navigation_requests_once_and_tab_returns_main() {
        let (_temp, mut app) = fixture_app();
        let action = app
            .handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL))
            .expect("audit");
        assert!(matches!(action, AppAction::RefreshAudit));
        assert_eq!(app.screen, Screen::Audit);
        assert!(app.audit_loading);
        let duplicate = app
            .handle_key(KeyEvent::new(KeyCode::Char('R'), KeyModifiers::NONE))
            .expect("duplicate refresh");
        assert!(matches!(duplicate, AppAction::None));
        app.complete_audit_error("failed".to_owned());
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE))
            .expect("back");
        assert_eq!(app.screen, Screen::Main);
    }

    #[test]
    fn member_filter_toggle_restricts_room_navigation_to_matching_messages() {
        let (_temp, mut app) = fixture_app_with_messages(&[
            ("claude-main", "codex-worker", "hello"),
            ("cursor-1", "codex-worker", "unrelated"),
            ("codex-worker", "claude-main", "reply"),
        ]);
        app.focus = Focus::Members;
        app.selected_member = app
            .members
            .iter()
            .position(|member| member.name == "cursor-1")
            .expect("cursor-1 present in roster");
        app.handle_key(KeyEvent::new(KeyCode::Char('F'), KeyModifiers::NONE))
            .expect("toggle filter on");
        assert_eq!(app.member_filter.as_deref(), Some("cursor-1"));

        app.focus = Focus::Room;
        app.selected_message = 0;
        app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE))
            .expect("move down under filter");
        let selected = app.selected_message().expect("a message stays selected");
        assert!(
            selected.from_agent == "cursor-1" || selected.to_agent == "cursor-1",
            "j should skip messages that don't involve the filtered member"
        );

        app.focus = Focus::Members;
        app.handle_key(KeyEvent::new(KeyCode::Char('F'), KeyModifiers::NONE))
            .expect("toggle filter off");
        assert!(
            app.member_filter.is_none(),
            "re-pressing F clears the filter"
        );
    }

    #[test]
    fn body_fold_state_toggles_via_x_key_and_tracks_by_message_id() {
        let long_body = format!("{}{}", "line\n".repeat(30), "x".repeat(600));
        let (_temp, mut app) =
            fixture_app_with_messages(&[("claude-main", "codex-worker", &long_body)]);
        let message_id = app.selected_message().expect("seed message").id;
        assert!(app.body_is_folded(app.selected_message().expect("seed message")));

        let (preview, trimmed) = super::fold_preview(&long_body);
        assert!(trimmed > 0, "a >500-char body must report trimmed chars");
        assert!(preview.split('\n').count() <= super::FOLD_PREVIEW_LINES);

        app.focus = Focus::Room;
        app.handle_key(KeyEvent::new(KeyCode::Char('X'), KeyModifiers::NONE))
            .expect("expand via X");
        assert!(
            app.expanded_messages
                .get("ops")
                .is_some_and(|ids| ids.contains(&message_id))
        );
        assert!(!app.body_is_folded(app.selected_message().expect("seed message")));

        app.handle_key(KeyEvent::new(KeyCode::Char('X'), KeyModifiers::NONE))
            .expect("collapse via X");
        assert!(
            !app.expanded_messages
                .get("ops")
                .is_some_and(|ids| ids.contains(&message_id))
        );
    }

    #[test]
    fn incremental_search_is_case_insensitive_and_n_cycles_across_fields() {
        let (_temp, mut app) = fixture_app_with_messages(&[
            ("claude-main", "codex-worker", "ordinary"),
            ("REViewer", "codex-worker", "from hit"),
            ("cursor-1", "review-bot", "to hit"),
            ("cursor-1", "codex-worker", "body has RevISION"),
        ]);
        app.focus = Focus::Room;
        for key in [
            KeyCode::Char('/'),
            KeyCode::Char('r'),
            KeyCode::Char('e'),
            KeyCode::Char('v'),
            KeyCode::Enter,
        ] {
            app.handle_key(KeyEvent::new(key, KeyModifiers::NONE))
                .expect("search input");
        }

        assert_eq!(app.input_mode, InputMode::Normal);
        assert_eq!(app.search_query.as_deref(), Some("rev"));
        assert_eq!(app.selected_message, 1, "Enter jumps to the first hit");
        app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE))
            .expect("next match");
        assert_eq!(app.selected_message, 2, "n advances to the to-agent hit");
        app.handle_key(KeyEvent::new(KeyCode::Char('N'), KeyModifiers::NONE))
            .expect("previous match");
        assert_eq!(app.selected_message, 1, "N returns to the previous hit");

        app.member_filter = Some("codex-worker".to_owned());
        app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE))
            .expect("next match with member filter");
        assert_eq!(
            app.selected_message, 3,
            "search and member filters must compose with AND"
        );
    }

    #[test]
    fn escape_clears_search_and_restores_unfiltered_navigation() {
        let (_temp, mut app) = fixture_app_with_messages(&[
            ("claude-main", "codex-worker", "first"),
            ("cursor-1", "codex-worker", "ordinary"),
            ("claude-main", "codex-worker", "needle"),
        ]);
        app.focus = Focus::Room;
        for key in [
            KeyCode::Char('/'),
            KeyCode::Char('n'),
            KeyCode::Char('e'),
            KeyCode::Char('e'),
            KeyCode::Enter,
        ] {
            app.handle_key(KeyEvent::new(key, KeyModifiers::NONE))
                .expect("search input");
        }
        assert_eq!(app.selected_message, 2);

        let action = app
            .handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
            .expect("clear search");
        assert!(matches!(action, AppAction::None));
        assert!(app.search_query.is_none());
        assert_eq!(app.screen, Screen::Main);
        app.selected_message = 0;
        app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE))
            .expect("unfiltered move");
        assert_eq!(app.selected_message, 1);
    }

    #[test]
    fn main_escape_does_not_quit_and_composer_draft_is_restored() {
        let (_temp, mut app) = fixture_app();
        let action = app
            .handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
            .expect("guarded escape");
        assert!(matches!(action, AppAction::None));
        assert_eq!(app.screen, Screen::Main);

        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE))
            .expect("open composer");
        for character in "draft body".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE))
                .expect("type draft");
        }
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
            .expect("save draft");
        assert_eq!(app.screen, Screen::Main);
        assert!(app.composer.is_none());

        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE))
            .expect("restore draft");
        assert_eq!(app.screen, Screen::Composer);
        assert_eq!(app.composer.as_ref().expect("composer").body, "draft body");
        assert_eq!(app.status.text, "draft restored (Ctrl-K to clear)");
    }

    #[test]
    fn yank_source_is_full_body_even_when_message_is_folded() {
        let long_body = format!("{}{}", "line\n".repeat(30), "tail".repeat(150));
        let (_temp, mut app) =
            fixture_app_with_messages(&[("claude-main", "codex-worker", &long_body)]);
        app.focus = Focus::Room;
        assert!(app.body_is_folded(app.selected_message().expect("seed message")));
        assert_eq!(app.selected_message_body(), Some(long_body.as_str()));

        let action = app
            .handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE))
            .expect("yank action");
        match action {
            AppAction::Yank(body) => assert_eq!(body, long_body),
            _ => panic!("Room y must request a full-body yank"),
        }
    }

    #[test]
    fn agents_toggle_is_lazy_and_preserves_main_selection_state() {
        let (_temp, mut app) = fixture_app();
        app.focus = Focus::Members;
        app.selected_member = 1;
        assert!(app.agent_teams.is_empty(), "inventory must be lazy");

        app.handle_key(KeyEvent::new(KeyCode::Char('A'), KeyModifiers::NONE))
            .expect("open agents");
        assert_eq!(app.screen, Screen::Agents);
        assert_eq!(app.agent_teams.len(), 1);
        assert_eq!(app.agent_teams[0].identities.len(), 2);

        app.handle_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE))
            .expect("agents help");
        assert_eq!(app.screen, Screen::Help);
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
            .expect("close agents help");
        assert_eq!(app.screen, Screen::Agents);

        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
            .expect("close agents");
        assert_eq!(app.screen, Screen::Main);
        assert_eq!(app.focus, Focus::Members);
        assert_eq!(app.selected_member, 1);
    }

    #[test]
    fn members_pane_n_opens_spawn_wizard_with_team_default() {
        let (_temp, mut app) = fixture_app();
        app.focus = Focus::Members;
        assert!(app.agent_teams.is_empty(), "inventory must be lazy");

        app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE))
            .expect("open spawn wizard from members pane");

        assert_eq!(app.screen, Screen::Agents);
        match &app.agent_modal {
            Some(AgentModal::Spawn(state)) => {
                assert_eq!(state.team_index, app.agent_team_index);
                assert_eq!(app.agent_teams[state.team_index].name, "ops");
            }
            other => panic!("expected spawn modal, got {other:?}"),
        }
    }

    #[test]
    fn members_pane_r_opens_rename_modal_for_selected_member() {
        let (_temp, mut app) = fixture_app();
        app.focus = Focus::Members;
        app.selected_member = 0;
        let expected_name = app.members[0].name.clone();

        app.handle_key(KeyEvent::new(KeyCode::Char('R'), KeyModifiers::NONE))
            .expect("open rename modal from members pane");

        assert_eq!(app.screen, Screen::Agents);
        match &app.agent_modal {
            Some(AgentModal::Rename {
                target,
                input,
                confirming,
                ..
            }) => {
                assert_eq!(target.name, expected_name);
                assert!(input.is_empty());
                assert!(!confirming);
            }
            other => panic!("expected rename modal, got {other:?}"),
        }
    }

    #[test]
    fn rename_requires_enter_then_y_and_marks_self_for_bridge_restart() {
        let (_temp, mut app) = fixture_app();
        app.current_identity = Some("claude-main".to_owned());
        app.handle_key(KeyEvent::new(KeyCode::Char('A'), KeyModifiers::NONE))
            .expect("open agents");
        app.handle_key(KeyEvent::new(KeyCode::Char('R'), KeyModifiers::NONE))
            .expect("open rename");
        assert!(matches!(
            app.agent_modal,
            Some(AgentModal::Rename {
                self_rename: true,
                ..
            })
        ));

        let premature = app
            .handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE))
            .expect("premature y");
        assert!(matches!(premature, AppAction::None));
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
            .expect("cancel rename");
        app.handle_key(KeyEvent::new(KeyCode::Char('R'), KeyModifiers::NONE))
            .expect("reopen rename");
        for character in "claude-code-lead".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE))
                .expect("type rename");
        }
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .expect("confirm stage");
        let action = app
            .handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE))
            .expect("confirm rename");
        assert!(matches!(
            action,
            AppAction::ManageAgent(AgentOperation::Rename {
                self_rename: true,
                ..
            })
        ));
    }

    #[test]
    fn reset_refuses_self_and_requires_exact_uppercase_yes() {
        let (_temp, mut app) = fixture_app();
        app.current_identity = Some("claude-main".to_owned());
        app.handle_key(KeyEvent::new(KeyCode::Char('A'), KeyModifiers::NONE))
            .expect("open agents");
        app.handle_key(KeyEvent::new(KeyCode::Char('X'), KeyModifiers::NONE))
            .expect("self reset");
        assert!(matches!(
            app.agent_modal,
            Some(AgentModal::Reset { blocked: true, .. })
        ));
        let blocked = app
            .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .expect("blocked enter");
        assert!(matches!(blocked, AppAction::None));

        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
            .expect("close blocked modal");
        app.current_identity = Some("other-agent".to_owned());
        app.handle_key(KeyEvent::new(KeyCode::Char('X'), KeyModifiers::NONE))
            .expect("open reset");
        for character in "yes".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE))
                .expect("type lowercase");
        }
        let rejected = app
            .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .expect("reject lowercase");
        assert!(matches!(rejected, AppAction::None));
        for _ in 0..3 {
            app.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE))
                .expect("clear confirm");
        }
        for character in "YES".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE))
                .expect("type uppercase");
        }
        let accepted = app
            .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .expect("accept reset");
        assert!(matches!(
            accepted,
            AppAction::ManageAgent(AgentOperation::Reset { .. })
        ));
    }

    /// `L` on an identity row used to be silently swallowed (the handler
    /// only matched `AgentFocus::Teams`); it now opens the leave modal
    /// pre-filled with whichever identity is under the cursor.
    #[test]
    fn identity_focus_leave_opens_modal_with_selected_agent() {
        let (_temp, mut app) = fixture_app();
        app.handle_key(KeyEvent::new(KeyCode::Char('A'), KeyModifiers::NONE))
            .expect("open agents");
        assert_eq!(app.agent_focus, AgentFocus::Identities);
        // fixture_app registers claude-main / codex-worker; identities are
        // sorted alphabetically, so index 0 is claude-main.
        app.handle_key(KeyEvent::new(KeyCode::Char('L'), KeyModifiers::NONE))
            .expect("identity focus leave");
        assert!(matches!(
            &app.agent_modal,
            Some(AgentModal::Leave { team, agent, .. })
                if team == "ops" && agent == "claude-main"
        ));
        for character in "YES".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE))
                .expect("type YES");
        }
        let action = app
            .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .expect("leave");
        assert!(matches!(
            action,
            AppAction::ManageAgent(AgentOperation::Leave { .. })
        ));
    }

    /// Teams focus with no `AGMSG_IDENTITY` set previously rejected the leave
    /// outright ("leave requires AGMSG_IDENTITY"). It now defaults to the
    /// team's first identity, since `leave.sh` never needed the env var.
    #[test]
    fn team_focus_leave_defaults_to_first_identity_when_env_unset() {
        let (_temp, mut app) = fixture_app();
        assert!(app.current_identity.is_none());
        app.handle_key(KeyEvent::new(KeyCode::Char('A'), KeyModifiers::NONE))
            .expect("open agents");
        app.handle_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE))
            .expect("team focus");
        app.handle_key(KeyEvent::new(KeyCode::Char('L'), KeyModifiers::NONE))
            .expect("open leave");
        assert!(matches!(
            &app.agent_modal,
            Some(AgentModal::Leave { team, agent, .. })
                if team == "ops" && agent == "claude-main"
        ));
    }

    /// When `AGMSG_IDENTITY` is set and registered in the selected team, it
    /// still wins over the first-identity default (matches session intent).
    #[test]
    fn team_focus_leave_uses_env_identity_when_set() {
        let (_temp, mut app) = fixture_app();
        app.current_identity = Some("codex-worker".to_owned());
        app.handle_key(KeyEvent::new(KeyCode::Char('A'), KeyModifiers::NONE))
            .expect("open agents");
        app.handle_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE))
            .expect("team focus");
        assert_eq!(app.agent_focus, AgentFocus::Teams);
        app.handle_key(KeyEvent::new(KeyCode::Char('L'), KeyModifiers::NONE))
            .expect("open leave");
        assert!(matches!(
            &app.agent_modal,
            Some(AgentModal::Leave { team, agent, .. })
                if team == "ops" && agent == "codex-worker"
        ));
    }

    /// A team with zero registered identities has nothing to default to;
    /// the leave attempt must surface an error status instead of panicking
    /// or opening an empty modal.
    #[test]
    fn team_focus_leave_errors_when_team_has_no_identities() {
        let temp = tempfile::tempdir().expect("tempdir");
        let db = temp.path().join("messages.db");
        Connection::open(&db)
            .expect("db")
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
        fs::create_dir_all(teams_dir.join("empty-team")).expect("team dir");
        fs::write(teams_dir.join("empty-team/config.json"), r#"{"agents":{}}"#).expect("config");
        let mut app = App::load(Paths {
            db,
            teams_dir,
            scripts_dir: temp.path().join("scripts"),
            audit_script: temp.path().join("agmsg-audit"),
            audit_history: temp.path().join("audit.jsonl"),
            report_dir: temp.path().join("reports"),
            state_file: temp.path().join("state.json"),
            keys_file: temp.path().join("keys.toml"),
            hosts_file: temp.path().join("hosts.toml"),
            remote_dir: temp.path().join("agmsg-remote"),
        })
        .expect("app");

        app.handle_key(KeyEvent::new(KeyCode::Char('A'), KeyModifiers::NONE))
            .expect("open agents");
        app.handle_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE))
            .expect("team focus");
        app.handle_key(KeyEvent::new(KeyCode::Char('L'), KeyModifiers::NONE))
            .expect("open leave on empty team");
        assert!(app.agent_modal.is_none());
        assert!(app.status.is_error);
        assert_eq!(app.status.text, "empty-team has no identities to leave");
    }

    /// Phase 10.6 H-1: `R` used to only fire from Identities focus (the same
    /// silent-guard shape `L` had before Phase 10.5). Renaming isn't
    /// destructive, so Teams focus now resolves a target too instead of
    /// requiring a Tab first.
    #[test]
    fn rename_identity_from_teams_focus_opens_modal() {
        let (_temp, mut app) = fixture_app();
        app.handle_key(KeyEvent::new(KeyCode::Char('A'), KeyModifiers::NONE))
            .expect("open agents");
        app.handle_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE))
            .expect("team focus");
        assert_eq!(app.agent_focus, AgentFocus::Teams);
        app.handle_key(KeyEvent::new(KeyCode::Char('R'), KeyModifiers::NONE))
            .expect("rename from teams focus");
        assert!(matches!(
            &app.agent_modal,
            Some(AgentModal::Rename { target, .. }) if target.name == "claude-main"
        ));
    }

    /// Phase 10.6 H-1: `T` used to only fire from Teams focus; Identities
    /// focus now resolves the currently selected team instead of no-op'ing.
    #[test]
    fn rename_team_from_identity_focus_opens_modal() {
        let (_temp, mut app) = fixture_app();
        app.handle_key(KeyEvent::new(KeyCode::Char('A'), KeyModifiers::NONE))
            .expect("open agents");
        assert_eq!(app.agent_focus, AgentFocus::Identities);
        app.handle_key(KeyEvent::new(KeyCode::Char('T'), KeyModifiers::NONE))
            .expect("rename team from identity focus");
        assert!(matches!(
            &app.agent_modal,
            Some(AgentModal::RenameTeam { old, .. }) if old == "ops"
        ));
    }

    /// Phase 10.6 H-1: reset is destructive, so unlike R/T it deliberately
    /// keeps *not* acting from Teams focus — but it must say why instead of
    /// silently doing nothing.
    #[test]
    fn reset_from_teams_focus_sets_guidance_status() {
        let (_temp, mut app) = fixture_app();
        app.handle_key(KeyEvent::new(KeyCode::Char('A'), KeyModifiers::NONE))
            .expect("open agents");
        app.handle_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE))
            .expect("team focus");
        app.handle_key(KeyEvent::new(KeyCode::Char('X'), KeyModifiers::NONE))
            .expect("reset from teams focus");
        assert!(app.agent_modal.is_none());
        assert!(app.status.is_error);
        assert_eq!(
            app.status.text,
            "X: switch to identity focus (Tab) and select a target"
        );
    }

    /// Phase 10.6 H-2: `y` used to only yank from `Focus::Room`, silently
    /// doing nothing from Teams/Members even though a message was already
    /// selected in the room behind them.
    #[test]
    fn yank_from_teams_focus_returns_yank_action() {
        let (_temp, mut app) = fixture_app_with_messages(&[("claude-main", "codex-worker", "hi")]);
        assert_eq!(app.focus, Focus::Teams);
        let action = app
            .handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE))
            .expect("yank from teams focus");
        assert!(matches!(action, AppAction::Yank(body) if body == "hi"));
    }

    /// Phase 10.6 H-2: with no message selected (empty room), `y` must set a
    /// status hint rather than silently doing nothing.
    #[test]
    fn yank_without_message_sets_status() {
        let (_temp, mut app) = fixture_app_with_messages(&[]);
        let action = app
            .handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE))
            .expect("yank with no message");
        assert!(matches!(action, AppAction::None));
        assert!(app.status.is_error);
        assert_eq!(app.status.text, "no message selected");
    }

    /// Phase 10.6 H-3: without `AGMSG_IDENTITY`, the self-reset guard, the
    /// own-message marker, and the composer `from` default all quietly
    /// degrade — surface that once at startup instead of leaving it
    /// undiscoverable.
    #[test]
    fn startup_without_identity_sets_warning_status() {
        let (_temp, app) = fixture_app();
        assert!(app.current_identity.is_none());
        assert!(app.status.text.starts_with("⚠ AGMSG_IDENTITY unset"));
        assert!(!app.status.is_error);
    }

    /// Phase 10.6 M-3: `c` used to hardcode `from_index: 0`, so it silently
    /// sent as roster[0] even when `AGMSG_IDENTITY` named a different
    /// registered agent. It must resolve the same way the MEMBER-pane Enter
    /// composer path (`open_composer_for_member`) already does.
    #[test]
    fn composer_c_defaults_from_to_current_identity() {
        let (_temp, mut app) = fixture_app();
        app.current_identity = Some("codex-worker".to_owned());
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE))
            .expect("open composer");
        let composer = app.composer.as_ref().expect("composer open");
        assert_eq!(composer.from_agent(), Some("codex-worker"));
    }

    #[test]
    fn compose_on_remote_host_team_is_rejected_with_status_message() {
        let (_temp, mut app) = fixture_app();
        // Simulate a Phase 14B remote-host team without spinning up a real
        // ssh fetch: push a second team tagged with a non-local host,
        // select it, and let `reload_selected_team` (invoked by the
        // Down-then-Enter navigation below) memoize `active_team_host`.
        app.teams.push(crate::db::TeamSummary {
            name: "ops".to_owned(),
            unread_count: 0,
            host: "vps".to_owned(),
        });
        app.selected_team = app.teams.len() - 1;
        app.active_team = Some("ops".to_owned());
        app.active_team_host = "vps".to_owned();

        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE))
            .expect("attempt compose");

        assert!(
            app.composer.is_none(),
            "composer must stay closed for a remote team"
        );
        assert!(app.status.is_error);
        assert!(app.status.text.contains("read-only"));
        assert!(app.status.text.contains("vps"));
    }

    #[test]
    fn agent_command_errors_fall_back_to_stdout_and_reset_noop_warns() {
        let (_temp, mut app) = fixture_app();
        app.handle_key(KeyEvent::new(KeyCode::Char('A'), KeyModifiers::NONE))
            .expect("open agents");
        let rename = AgentOperation::Rename {
            team: "ops".to_owned(),
            old: "codex-worker".to_owned(),
            new: "codex-review".to_owned(),
            self_rename: false,
        };
        app.complete_agent_operation(
            &rename,
            &CommandResult {
                success: false,
                exit_code: Some(1),
                stdout: "Agent codex-worker not in team".to_owned(),
                stderr: String::new(),
            },
        )
        .expect("failed rename completion");
        assert_eq!(app.status.text, "Agent codex-worker not in team");
        assert!(app.status.is_error);

        let join = AgentOperation::Join {
            team: "new-team".to_owned(),
            agent: "codex-worker".to_owned(),
            agent_type: "codex".to_owned(),
            project: "/tmp/ops".to_owned(),
        };
        app.complete_agent_operation(
            &join,
            &CommandResult {
                success: false,
                exit_code: Some(1),
                stdout: String::new(),
                stderr: "'codex-worker' was renamed to 'codex-review'".to_owned(),
            },
        )
        .expect("join tombstone completion");
        assert!(matches!(
            app.agent_modal,
            Some(AgentModal::JoinForce { .. })
        ));
        let force = app
            .handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE))
            .expect("force join confirmation");
        assert!(matches!(
            force,
            AppAction::ManageAgent(AgentOperation::JoinForce { .. })
        ));

        let reset = AgentOperation::Reset {
            project: "/tmp/ops".to_owned(),
            agent_type: "codex".to_owned(),
            agent: "codex-worker".to_owned(),
        };
        app.complete_agent_operation(
            &reset,
            &CommandResult {
                success: true,
                exit_code: Some(0),
                stdout: "No registrations removed.".to_owned(),
                stderr: String::new(),
            },
        )
        .expect("reset no-op completion");
        assert_eq!(app.status.text, "⚠ No registrations removed.");
        assert!(!app.status.is_error);
    }

    fn unread_message(id: i64, from: &str) -> Message {
        Message {
            id,
            team: "ops".to_owned(),
            from_agent: from.to_owned(),
            to_agent: "claude-main".to_owned(),
            body: format!("ping {id}"),
            created_at: "2026-01-01T01:00:00Z".to_owned(),
            read_at: None,
        }
    }

    #[test]
    fn new_unread_message_for_selected_team_queues_bell_and_desktop_notification() {
        let (_temp, mut app) = fixture_app();
        app.receive_new_messages(vec![unread_message(1, "codex-worker")])
            .expect("receive");
        let queued = app.drain_pending_notifications();
        assert_eq!(
            queued,
            vec![
                PendingNotification::Bell,
                PendingNotification::Desktop {
                    from: "codex-worker".to_owned(),
                    body: "ping 1".to_owned(),
                },
            ]
        );
    }

    #[test]
    fn muted_bell_setting_suppresses_only_the_bell_notification() {
        let (_temp, mut app) = fixture_app();
        app.notify_settings.bell = false;
        app.receive_new_messages(vec![unread_message(1, "codex-worker")])
            .expect("receive");
        let queued = app.drain_pending_notifications();
        assert_eq!(
            queued,
            vec![PendingNotification::Desktop {
                from: "codex-worker".to_owned(),
                body: "ping 1".to_owned(),
            }]
        );
    }

    #[test]
    fn ctrl_b_toggles_bell_mute_and_reports_status() {
        let (_temp, mut app) = fixture_app();
        assert!(app.notify_settings.bell);
        app.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL))
            .expect("mute");
        assert!(!app.notify_settings.bell);
        assert_eq!(app.status.text, "terminal bell muted");
        app.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL))
            .expect("unmute");
        assert!(app.notify_settings.bell);
        assert_eq!(app.status.text, "terminal bell unmuted");
    }

    #[test]
    fn ctrl_n_opens_popup_and_enter_toggles_selected_row() {
        let (_temp, mut app) = fixture_app();
        app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL))
            .expect("open popup");
        assert_eq!(app.notify_popup, Some(0));
        assert!(app.notify_settings.desktop);

        app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE))
            .expect("move down");
        assert_eq!(app.notify_popup, Some(1));
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .expect("toggle desktop row");
        assert!(!app.notify_settings.desktop);

        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
            .expect("close popup");
        assert_eq!(app.notify_popup, None);
    }

    #[test]
    fn burst_of_messages_sets_alert_and_suppresses_bell_and_desktop() {
        let (_temp, mut app) = fixture_app();
        let now = std::time::Instant::now();
        let flood: Vec<Message> = (1..=25)
            .map(|id| unread_message(id, "codex-worker"))
            .collect();
        app.notify_for_arrivals(flood.len(), flood.last().cloned(), now);
        assert!(app.burst_alert.is_some());
        assert!(app.is_burst_active(now));
        assert!(app.drain_pending_notifications().is_empty());
    }

    #[test]
    fn burst_alert_expires_after_its_display_window() {
        let (_temp, mut app) = fixture_app();
        let now = std::time::Instant::now();
        app.notify_for_arrivals(25, Some(unread_message(1, "codex-worker")), now);
        assert!(app.is_burst_active(now));
        let later = now + crate::notify::BURST_ALERT_DURATION + std::time::Duration::from_secs(1);
        assert!(!app.is_burst_active(later));
    }

    #[test]
    fn in_flight_suppresses_duplicate_send_and_mark_and_reports_recipient_scope() {
        let (_temp, mut app) =
            fixture_app_with_messages(&[("claude-main", "codex-worker", "unread")]);
        app.focus = Focus::Room;
        let mark = app
            .handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE))
            .expect("mark action");
        assert!(matches!(
            mark,
            AppAction::MarkRecipient {
                unread_count: 1,
                ..
            }
        ));
        assert!(app.start_operation(InFlightOperation::MarkRead));
        let duplicate = app
            .handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE))
            .expect("duplicate mark");
        assert!(matches!(duplicate, AppAction::None));
        app.finish_operation();
        app.complete_mark_read(
            &CommandResult {
                success: true,
                exit_code: Some(0),
                stdout: String::new(),
                stderr: String::new(),
            },
            "codex-worker",
            1,
        )
        .expect("mark completion");
        assert_eq!(
            app.status.text,
            "marked read: all for codex-worker (1 msgs)"
        );

        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE))
            .expect("compose");
        app.composer.as_mut().expect("composer").body = "hello".to_owned();
        let send = app
            .handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL))
            .expect("send action");
        assert!(matches!(send, AppAction::Send(_)));
        assert!(app.start_operation(InFlightOperation::Send));
        let duplicate = app
            .handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL))
            .expect("duplicate send");
        assert!(matches!(duplicate, AppAction::None));
        assert!(app.advance_spinner());
        assert!(app.status.text.starts_with("sending... "));
    }

    #[test]
    fn robust_navigation_and_database_search_cover_unloaded_history() {
        let (_temp, mut app) = fixture_app();
        let connection = Connection::open(&app.paths.db).expect("writable fixture db");
        for index in 0..215 {
            let from = if matches!(index, 20 | 150) {
                "cursor-1"
            } else {
                "claude-main"
            };
            let body = if index == 0 {
                "needle outside initial page"
            } else {
                "ordinary"
            };
            let read_at = (!matches!(index, 20 | 80)).then_some("2026-01-02T00:00:00Z");
            connection
                .execute(
                    "INSERT INTO messages
                     (team, from_agent, to_agent, body, created_at, read_at)
                     VALUES ('ops', ?1, 'codex-worker', ?2, ?3, ?4)",
                    rusqlite::params![from, body, format!("2026-01-01T00:{index:03}:00Z"), read_at],
                )
                .expect("insert history");
        }
        drop(connection);
        app.reload_selected_team().expect("reload history");
        assert_eq!(app.messages.len(), 200);

        app.focus = Focus::Room;
        app.member_filter = Some("cursor-1".to_owned());
        app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE))
            .expect("filtered first");
        assert_eq!(
            app.selected_message().expect("first").from_agent,
            "cursor-1"
        );
        let first_cursor_id = app.selected_message().expect("first").id;
        app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL))
            .expect("filtered half page up");
        assert_eq!(
            app.selected_message()
                .expect("filtered first stays selected")
                .id,
            first_cursor_id
        );
        app.handle_key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::NONE))
            .expect("filtered last");
        assert_eq!(app.selected_message().expect("last").from_agent, "cursor-1");
        assert_ne!(app.selected_message().expect("last").id, first_cursor_id);

        app.member_filter = None;
        app.selected_message = 0;
        app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL))
            .expect("half page down");
        assert_eq!(app.selected_message, 10);
        app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL))
            .expect("half page up");
        assert_eq!(app.selected_message, 0);
        app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE))
            .expect("next unread");
        assert_eq!(app.selected_message().expect("unread").read_at, None);

        for key in [
            KeyCode::Char('/'),
            KeyCode::Char('n'),
            KeyCode::Char('e'),
            KeyCode::Char('e'),
            KeyCode::Char('d'),
            KeyCode::Char('l'),
            KeyCode::Char('e'),
            KeyCode::Enter,
        ] {
            app.handle_key(KeyEvent::new(key, KeyModifiers::NONE))
                .expect("database search");
        }
        assert_eq!(
            app.selected_message().expect("global hit").body,
            "needle outside initial page"
        );
        assert!(app.messages.len() > 200);
    }

    #[test]
    fn fold_state_survives_team_round_trip_and_app_state_restores() {
        let long_body = "x".repeat(600);
        let (_temp, mut app) =
            fixture_app_with_messages(&[("claude-main", "codex-worker", &long_body)]);
        fs::create_dir_all(app.paths.teams_dir.join("zeta")).expect("zeta team");
        fs::write(
            app.paths.teams_dir.join("zeta/config.json"),
            r#"{"agents":{"claude-main":{},"codex-worker":{}}}"#,
        )
        .expect("zeta config");
        Connection::open(&app.paths.db)
            .expect("fixture db")
            .execute(
                "INSERT INTO messages (team, from_agent, to_agent, body, created_at)
                 VALUES ('zeta', 'claude-main', 'codex-worker', 'zeta', '2026-01-02T00:00:00Z')",
                [],
            )
            .expect("zeta message");
        app.refresh_team_summaries().expect("refresh teams");

        app.focus = Focus::Room;
        let expanded_id = app.selected_message().expect("ops message").id;
        app.handle_key(KeyEvent::new(KeyCode::Char('X'), KeyModifiers::NONE))
            .expect("expand");
        app.handle_key(KeyEvent::new(KeyCode::Char(']'), KeyModifiers::NONE))
            .expect("next team");
        assert_eq!(app.selected_team_name(), Some("zeta"));
        app.handle_key(KeyEvent::new(KeyCode::Char('['), KeyModifiers::NONE))
            .expect("previous team");
        assert_eq!(app.selected_team_name(), Some("ops"));
        assert!(
            app.expanded_messages
                .get("ops")
                .is_some_and(|ids| ids.contains(&expanded_id))
        );

        app.sidebar_pct = 47;
        app.notify_settings.desktop = false;
        app.drafts.insert(
            "ops".to_owned(),
            ComposerState {
                roster: vec!["claude-main".to_owned(), "codex-worker".to_owned()],
                from_index: 0,
                to_index: 1,
                body: "saved for ops".to_owned(),
                cursor: 13,
            },
        );
        app.handle_key(KeyEvent::new(KeyCode::Char(']'), KeyModifiers::NONE))
            .expect("persist zeta as last team");
        app.save_state().expect("save app state");

        let restored = App::load(app.paths.clone()).expect("restore app state");
        assert_eq!(restored.sidebar_pct, 47);
        assert_eq!(restored.selected_team_name(), Some("zeta"));
        assert!(!restored.notify_settings.desktop);
        assert_eq!(
            restored.drafts.get("ops").map(|draft| draft.body.as_str()),
            Some("saved for ops")
        );
    }

    /// M-1: ManageAgent scripts used to `.await` directly inside
    /// `execute_action`, freezing key input/poll/render for up to
    /// SCRIPT_TIMEOUT. Confirming a modal must hand back an `AppAction`
    /// synchronously (never block `handle_key` itself), and once the
    /// caller marks the operation in flight via `start_operation`, a second
    /// confirm attempt must be dropped instead of firing a second script —
    /// same re-entrancy shape Send/MarkRead already have.
    #[test]
    fn agent_operation_start_returns_control_immediately_and_blocks_reentry() {
        let (_temp, mut app) = fixture_app();
        app.handle_key(KeyEvent::new(KeyCode::Char('A'), KeyModifiers::NONE))
            .expect("open agents");
        app.handle_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE))
            .expect("team focus");
        app.handle_key(KeyEvent::new(KeyCode::Char('T'), KeyModifiers::NONE))
            .expect("open rename team modal");
        for character in "ops2".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE))
                .expect("type new team name");
        }
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .expect("confirm stage");
        let action = app
            .handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE))
            .expect("confirm rename team");
        // handle_key returned the action to run synchronously — it never
        // blocked on the script itself.
        assert!(matches!(
            action,
            AppAction::ManageAgent(AgentOperation::RenameTeam { .. })
        ));

        assert!(app.start_operation(InFlightOperation::Agent));
        let reentry = app
            .handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE))
            .expect("reentrant key while agent op in flight");
        assert!(matches!(reentry, AppAction::None));
        assert!(
            app.agent_modal.is_none(),
            "reentry must not open a second modal while the first op is running"
        );
        assert!(app.advance_spinner());
        assert!(app.status.text.starts_with("running agent op... "));

        app.finish_operation();
        assert!(app.start_operation(InFlightOperation::Agent));
    }

    /// M-2: `f` used to be entirely unbound. First press folds nothing (all
    /// foldable messages start collapsed by default), so it should unfold
    /// everything in the team at once; pressing again re-collapses them.
    #[test]
    fn fold_all_toggles_every_foldable_message_in_the_team() {
        let long_body = "x".repeat(FOLD_CHAR_THRESHOLD + 10);
        let (_temp, mut app) = fixture_app_with_messages(&[
            ("claude-main", "codex-worker", &long_body),
            ("codex-worker", "claude-main", &long_body),
            ("claude-main", "codex-worker", "short"),
        ]);
        let team = app.selected_team_name().unwrap().to_owned();
        assert!(
            !app.expanded_messages.contains_key(&team),
            "starts collapsed"
        );

        app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE))
            .expect("fold-all unfolds first");
        assert_eq!(
            app.expanded_messages.get(&team).map(|ids| ids.len()),
            Some(2)
        );
        assert!(app.status.text.starts_with("unfolded"));

        app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE))
            .expect("fold-all collapses second");
        assert!(
            app.expanded_messages
                .get(&team)
                .is_none_or(|ids| ids.is_empty())
        );
        assert!(app.status.text.starts_with("folded"));
    }

    /// M-2: `s` used to be entirely unbound. It should jump the selection
    /// to the nearest other message from the same sender as the currently
    /// selected one.
    #[test]
    fn jump_to_sender_selects_nearest_message_from_same_sender() {
        let (_temp, mut app) = fixture_app_with_messages(&[
            ("claude-main", "codex-worker", "one"),
            ("codex-worker", "claude-main", "two"),
            ("claude-main", "codex-worker", "three"),
        ]);
        app.focus = Focus::Room;
        app.selected_message = 0;
        app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE))
            .expect("jump to sender");
        assert_eq!(app.selected_message, 2);
        assert_eq!(app.status.text, "jumped to claude-main");
    }

    /// M-2: `s` with no other message from that sender must say so instead
    /// of silently leaving the selection unchanged.
    #[test]
    fn jump_to_sender_without_another_match_sets_status() {
        let (_temp, mut app) = fixture_app_with_messages(&[("claude-main", "codex-worker", "one")]);
        app.focus = Focus::Room;
        app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE))
            .expect("jump to sender with no other match");
        assert_eq!(app.selected_message, 0);
        assert_eq!(app.status.text, "no other message from claude-main");
    }

    /// M-2: audit `x` (export) and `g` (jump to top) were both listed in the
    /// requirements doc but unbound in the implementation.
    #[test]
    fn audit_x_exports_and_g_jumps_to_top() {
        let (_temp, mut app) = fixture_app();
        app.screen = Screen::Audit;
        let export = app
            .handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE))
            .expect("audit x");
        assert!(matches!(export, AppAction::ExportReport));

        app.audit_selected = 3;
        app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE))
            .expect("audit g");
        assert_eq!(app.audit_selected, 0);
    }

    /// M-4: the MEMBER pane's `R` used to silently no-op with no member
    /// selected (e.g. an empty roster) — only the *downstream* failure
    /// modes (team not found, identity not registered) surfaced a status.
    #[test]
    fn member_rename_without_selection_sets_status() {
        let (_temp, mut app) = fixture_app_with_messages(&[]);
        assert!(!app.members.is_empty(), "fixture roster seeds MEMBER rows");
        // Out-of-bounds cursor stands in for "nothing selected" — the same
        // shape a freshly-emptied roster or a stale index after a reload
        // would produce.
        app.selected_member = app.members.len();
        app.focus = Focus::Members;
        app.handle_key(KeyEvent::new(KeyCode::Char('R'), KeyModifiers::NONE))
            .expect("rename with no member selected");
        assert_eq!(app.screen, Screen::Main);
        assert!(app.status.is_error);
        assert_eq!(app.status.text, "no member selected");
    }

    /// M-5: `n`/`N` used to no-op with no active search, giving no hint that
    /// `/` needs to be pressed first.
    #[test]
    fn search_next_without_query_sets_hint() {
        let (_temp, mut app) = fixture_app_with_messages(&[("claude-main", "codex-worker", "hi")]);
        app.focus = Focus::Room;
        let next = app
            .handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE))
            .expect("n without active search");
        assert!(matches!(next, AppAction::None));
        assert!(!app.status.is_error);
        assert_eq!(app.status.text, "no active search (press /)");

        let previous = app
            .handle_key(KeyEvent::new(KeyCode::Char('N'), KeyModifiers::NONE))
            .expect("N without active search");
        assert!(matches!(previous, AppAction::None));
        assert_eq!(app.status.text, "no active search (press /)");
    }

    /// L-1: `x`/`X` on a message short enough that it was never foldable
    /// used to no-op with no explanation.
    #[test]
    fn fold_toggle_on_short_message_sets_status() {
        let (_temp, mut app) =
            fixture_app_with_messages(&[("claude-main", "codex-worker", "short")]);
        app.focus = Focus::Room;
        app.handle_key(KeyEvent::new(KeyCode::Char('X'), KeyModifiers::NONE))
            .expect("fold toggle on short message");
        assert!(!app.status.is_error);
        assert_eq!(app.status.text, "message too short to fold");
    }

    /// L-1: `x`/`X` with no message selected (empty room) used to no-op.
    #[test]
    fn fold_toggle_without_message_sets_status() {
        let (_temp, mut app) = fixture_app_with_messages(&[]);
        app.focus = Focus::Room;
        app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE))
            .expect("fold toggle with no message");
        assert!(app.status.is_error);
        assert_eq!(app.status.text, "no message selected");
    }

    /// L-3: Enter on an Identities-focus Agents-screen row used to do
    /// nothing at all — there was no equivalent of the MEMBER pane's `I`
    /// info popup on this screen. It now opens/closes one, and reports a
    /// status instead of no-op'ing when nothing is selected.
    #[test]
    fn identities_focus_enter_opens_and_closes_identity_info_popup() {
        let (_temp, mut app) = fixture_app();
        app.handle_key(KeyEvent::new(KeyCode::Char('A'), KeyModifiers::NONE))
            .expect("open agents");
        assert_eq!(app.agent_focus, AgentFocus::Identities);

        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .expect("open identity info");
        let info = app.agent_identity_info.clone().expect("info popup open");
        assert!(info.contains("Agent: claude-main"));

        // While open, other Agents-screen keys are swallowed except close.
        app.handle_key(KeyEvent::new(KeyCode::Char('T'), KeyModifiers::NONE))
            .expect("swallowed while popup open");
        assert!(app.agent_modal.is_none());

        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
            .expect("close identity info");
        assert!(app.agent_identity_info.is_none());
    }

    /// L-4: `pbcopy` failing used to be swallowed inside `clipboard::yank`,
    /// so a broken clipboard bridge left the "yanked N chars" status even
    /// though nothing actually reached the clipboard. `complete_yank_fallback`
    /// is what `main.rs` now calls on that path — it must log the body and
    /// say so instead of claiming success.
    #[test]
    fn complete_yank_fallback_logs_body_and_reports_path() {
        let (_temp, mut app) = fixture_app();
        app.complete_yank_fallback("fallback body");
        assert!(!app.status.is_error);
        assert!(
            app.status
                .text
                .starts_with("clipboard unavailable, message logged to")
        );
        let path = app
            .paths
            .report_dir
            .join("agmsg-tui-clipboard-fallback.txt");
        assert_eq!(
            fs::read_to_string(path).expect("fallback file"),
            "fallback body"
        );
    }

    /// L-4: bell/OSC 9/title notification IO used to be dropped outright
    /// (`let _ = ...`) in `main.rs`. `warn_notify_failure_once` is the
    /// method it now calls on failure — verify it fires exactly once so a
    /// broken terminal doesn't spam the status line on every message.
    #[test]
    fn warn_notify_failure_once_fires_a_single_time() {
        let (_temp, mut app) = fixture_app();
        app.status = StatusLine {
            text: "ready".to_owned(),
            is_error: false,
        };
        app.warn_notify_failure_once();
        assert_eq!(app.status.text, "⚠ notification unavailable");
        app.status = StatusLine {
            text: "something else".to_owned(),
            is_error: false,
        };
        app.warn_notify_failure_once();
        assert_eq!(
            app.status.text, "something else",
            "second warning must be muted"
        );
    }

    #[test]
    fn bulk_mark_read_requires_exact_yes_then_tracks_message_progress() {
        let (_temp, mut app) =
            fixture_app_with_messages(&[("claude-main", "codex-worker", "bulk me")]);
        app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL))
            .expect("open bulk");
        let filter = app.bulk_filter.as_mut().expect("filter loaded");
        filter.period = FilterPeriod::All;
        filter.recompute(chrono::Utc::now());
        app.handle_key(KeyEvent::new(KeyCode::Char('M'), KeyModifiers::NONE))
            .expect("preview");
        for character in ['Y', 'E', 'S'] {
            app.handle_key(KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE))
                .expect("confirm text");
        }
        let action = app
            .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .expect("confirm");
        assert!(matches!(
            action,
            AppAction::RunBulk {
                target: BulkTarget::MarkRead(_),
                force_despawn: false
            }
        ));
        let target = app
            .bulk_operation
            .as_ref()
            .and_then(|operation| operation.current_target())
            .cloned()
            .expect("target");
        let next = app
            .complete_bulk_target(
                target,
                Ok(CommandResult {
                    success: true,
                    exit_code: Some(0),
                    stdout: "1 new message(s)".to_owned(),
                    stderr: String::new(),
                }),
            )
            .expect("completion");
        assert!(matches!(next, AppAction::None));
        assert_eq!(app.status.text, "marked 1 msgs as read (0 failed)");
        assert!(matches!(
            app.bulk_operation
                .as_ref()
                .map(|operation| &operation.state),
            Some(BulkRunState::Complete { aborted: false })
        ));
    }

    #[test]
    fn bulk_failure_waits_for_continue_before_dispatching_next_target() {
        let (_temp, mut app) = fixture_app();
        app.screen = Screen::BulkFilter;
        let first = BulkTarget::MarkRead(MarkReadTarget {
            team: "ops".to_owned(),
            recipient: "codex-worker".to_owned(),
            message_count: 2,
        });
        let second = BulkTarget::MarkRead(MarkReadTarget {
            team: "ops".to_owned(),
            recipient: "claude-main".to_owned(),
            message_count: 1,
        });
        app.begin_bulk_operation(BulkKind::MarkRead, vec![first.clone(), second.clone()])
            .expect("begin");
        app.complete_bulk_target(
            first,
            Ok(CommandResult {
                success: false,
                exit_code: Some(2),
                stdout: String::new(),
                stderr: "inbox failed".to_owned(),
            }),
        )
        .expect("failed step");
        assert!(matches!(
            app.bulk_operation
                .as_ref()
                .map(|operation| &operation.state),
            Some(BulkRunState::AwaitDecision { .. })
        ));
        let continue_action = app
            .handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE))
            .expect("continue");
        assert!(matches!(
            continue_action,
            AppAction::RunBulk { target, .. } if target == second
        ));
        assert_eq!(
            app.bulk_operation
                .as_ref()
                .map(|operation| operation.failed_units),
            Some(2)
        );
    }

    #[test]
    fn graceful_despawn_failure_requires_explicit_force_choice() {
        let (_temp, mut app) = fixture_app();
        app.screen = Screen::Agents;
        let target = BulkTarget::Despawn(DespawnTarget {
            team: "ops".to_owned(),
            from: "claude-main".to_owned(),
            name: "codex-worker".to_owned(),
        });
        app.begin_bulk_operation(BulkKind::Despawn, vec![target.clone()])
            .expect("begin");
        app.complete_bulk_target(
            target.clone(),
            Ok(CommandResult {
                success: false,
                exit_code: Some(3),
                stdout: "status=timeout".to_owned(),
                stderr: "retry with --force".to_owned(),
            }),
        )
        .expect("graceful failure");
        assert!(matches!(
            app.bulk_operation
                .as_ref()
                .map(|operation| &operation.state),
            Some(BulkRunState::AwaitForce { .. })
        ));
        let force = app
            .handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE))
            .expect("force choice");
        assert!(matches!(
            force,
            AppAction::RunBulk {
                target: force_target,
                force_despawn: true
            } if force_target == target
        ));
    }

    #[test]
    fn escape_signals_bulk_cancel_channel_and_finishes_aborted() {
        let (_temp, mut app) = fixture_app();
        app.screen = Screen::BulkFilter;
        let target = BulkTarget::MarkRead(MarkReadTarget {
            team: "ops".to_owned(),
            recipient: "codex-worker".to_owned(),
            message_count: 1,
        });
        app.begin_bulk_operation(BulkKind::MarkRead, vec![target.clone()])
            .expect("begin");
        let receiver = app.bulk_cancel_receiver().expect("cancel receiver");
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
            .expect("cancel key");
        assert!(*receiver.borrow());
        app.complete_bulk_target(target, Err("cancelled: inbox.sh".to_owned()))
            .expect("cancel completion");
        assert!(matches!(
            app.bulk_operation
                .as_ref()
                .map(|operation| &operation.state),
            Some(BulkRunState::Complete { aborted: true })
        ));
        assert_eq!(
            app.bulk_operation
                .as_ref()
                .map(|operation| operation.failed_units),
            Some(0)
        );
    }

    #[test]
    fn identity_info_reports_actas_lock_owner() {
        let (temp, mut app) =
            fixture_app_with_messages(&[("claude-main", "codex-worker", "hello")]);
        let run_dir = temp.path().join("run");
        fs::create_dir_all(&run_dir).expect("run dir");
        fs::write(
            run_dir.join("actas.ops__codex-worker.session"),
            "session-owner.123\n",
        )
        .expect("lock");
        app.handle_key(KeyEvent::new(KeyCode::Char('A'), KeyModifiers::NONE))
            .expect("agents");
        app.agent_focus = AgentFocus::Identities;
        app.agent_identity_index = app
            .selected_agent_team()
            .and_then(|team| {
                team.identities
                    .iter()
                    .position(|identity| identity.name == "codex-worker")
            })
            .expect("codex identity");
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .expect("info");
        assert!(
            app.agent_identity_info
                .as_deref()
                .is_some_and(|info| info.contains("Actas lock: session-owner.123"))
        );
    }
}
