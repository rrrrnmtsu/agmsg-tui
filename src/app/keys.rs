//! 画面ごとのキー入力処理と、カーソル/タブの移動。

use super::*;

impl App {
    pub fn handle_key(&mut self, key: KeyEvent) -> Result<AppAction> {
        if key.kind != KeyEventKind::Press {
            return Ok(AppAction::None);
        }
        let before = self.persistence_snapshot();
        let result = match self.screen {
            Screen::Composer => self.handle_composer_key(key),
            Screen::Help => {
                match key.code {
                    KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q') => {
                        self.screen = self.help_return_screen;
                        self.help_scroll = 0;
                    }
                    KeyCode::Char('j') | KeyCode::Down => {
                        self.help_scroll = self.help_scroll.saturating_add(1);
                    }
                    KeyCode::Char('k') | KeyCode::Up => {
                        self.help_scroll = self.help_scroll.saturating_sub(1);
                    }
                    KeyCode::PageDown => {
                        self.help_scroll = self.help_scroll.saturating_add(10);
                    }
                    KeyCode::PageUp => {
                        self.help_scroll = self.help_scroll.saturating_sub(10);
                    }
                    _ => {}
                }
                Ok(AppAction::None)
            }
            Screen::Audit => self.handle_audit_key(key),
            Screen::Agents => self.handle_agents_key(key),
            Screen::Health => self.handle_health_key(key),
            Screen::BulkFilter => self.handle_bulk_filter_key(key),
            Screen::Main => self.handle_main_key(key),
        };
        if self.persistence_snapshot() != before {
            self.mark_state_changed();
        }
        result
    }

    /// Mouse handling only touches focus/resize state, so it never needs to
    /// return an `AppAction` — unlike key handling, no mouse gesture here
    /// triggers a send/mark-read/audit subprocess.
    pub fn handle_mouse(&mut self, event: MouseEvent, terminal_area: Rect) {
        self.term_area = terminal_area;
        // Composer/Audit/Help screens keep their own keyboard-only nav for now;
        // mouse focus/resize is scoped to the 3-pane main screen (§1 of the ask).
        if self.screen != Screen::Main {
            return;
        }
        // Phase 14A non-goal: cross-pane drag-and-drop, and click-to-focus
        // hit-testing in general isn't pane-aware yet — `compute_layout`
        // below still assumes a single full-area pane, which doesn't match
        // what's on screen once split is on. Refusing mouse input here
        // (rather than hit-testing against the wrong regions) avoids
        // corrupting the active pane's focus from stale coordinates.
        if matches!(self.split, SplitMode::Split { .. }) {
            return;
        }
        let previous_sidebar_pct = self.sidebar_pct;
        let layout = compute_layout(terminal_area, self.sidebar_pct, self.focus);
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                match hit_test(&layout, event.column, event.row) {
                    MouseTarget::ResizeHandle => self.resize_dragging = true,
                    MouseTarget::Teams => self.focus = Focus::Teams,
                    MouseTarget::Members => self.focus = Focus::Members,
                    MouseTarget::Room => self.focus = Focus::Room,
                    MouseTarget::None => {}
                }
            }
            MouseEventKind::Drag(MouseButton::Left) if self.resize_dragging => {
                self.sidebar_pct = resize_pct_from_column(terminal_area, event.column);
            }
            MouseEventKind::Up(MouseButton::Left) => {
                self.resize_dragging = false;
            }
            _ => {}
        }
        if self.sidebar_pct != previous_sidebar_pct {
            self.mark_state_changed();
        }
    }

    fn handle_main_key(&mut self, key: KeyEvent) -> Result<AppAction> {
        // Modal: the notification settings popup swallows everything except
        // its own nav/close keys, same shape as the MEMBER info popup below.
        if self.notify_popup.is_some() {
            self.handle_notify_popup_key(key);
            return Ok(AppAction::None);
        }
        // Modal: the MEMBER info popup swallows everything except its own
        // close keys, same as the audit detail popup does in handle_audit_key.
        if self.member_info.is_some() {
            if matches!(key.code, KeyCode::Esc | KeyCode::Char('I')) {
                self.member_info = None;
            }
            return Ok(AppAction::None);
        }
        if self.input_mode == InputMode::Search {
            return self.handle_search_key(key);
        }
        // Phase 14C: the scoped global/screen-entry actions (quit, help,
        // compose, audit, agents, health, bulk, filter, notif_settings,
        // nav_up, nav_down, tab_next) are dispatched through the remappable
        // keymap instead of hardcoded `if`/`match` arms — this is the sole
        // trigger for those actions now, so a user remap is authoritative
        // (e.g. remapping `audit` away from ctrl+a means ctrl+a stops
        // opening Audit). `Split`/`Replay` are reserved names for 14A/14E:
        // matched here but intentionally left as no-ops so control falls
        // through to the unchanged code below (today that means ctrl+s/
        // ctrl+r behave exactly as they did pre-14C, since the `match
        // key.code` arms below never checked modifiers either).
        if let Some(action) = self.keymap.lookup(key) {
            match action {
                Action::Quit => return Ok(AppAction::Quit),
                Action::Help => {
                    self.help_return_screen = Screen::Main;
                    self.help_scroll = 0;
                    self.screen = Screen::Help;
                    return Ok(AppAction::None);
                }
                Action::Compose => {
                    self.open_composer()?;
                    return Ok(AppAction::None);
                }
                Action::Audit => return self.open_audit(),
                Action::Agents => {
                    self.open_agents();
                    return Ok(AppAction::None);
                }
                Action::Health => return Ok(self.open_health()),
                Action::Bulk => {
                    self.open_bulk_filter()?;
                    return Ok(AppAction::None);
                }
                Action::Filter => {
                    self.toggle_member_filter();
                    return Ok(AppAction::None);
                }
                Action::NotifSettings => {
                    self.notify_popup = Some(0);
                    return Ok(AppAction::None);
                }
                Action::NavUp => {
                    self.move_up()?;
                    return Ok(AppAction::None);
                }
                Action::NavDown => {
                    self.move_down();
                    return Ok(AppAction::None);
                }
                Action::TabNext => {
                    // Phase 14A: while split is on, Tab switches which pane
                    // is active instead of cycling TEAMS/MEMBERS/ROOM focus
                    // within one pane — the plan doc calls this out
                    // explicitly ("takes precedence over Tab's current
                    // Main-screen behavior only in split mode"). Off-mode
                    // behavior (focus_next) is untouched.
                    if matches!(self.split, SplitMode::Split { .. }) {
                        self.swap_active_pane();
                    } else {
                        self.focus = self.focus_next();
                    }
                    return Ok(AppAction::None);
                }
                Action::Split => {
                    // Phase 14E: split and replay are mutually exclusive
                    // Main-mode modifiers (see `App.replay`'s doc comment) —
                    // refuse rather than let `Ctrl+S` silently corrupt a
                    // frozen replay view by seeding a second live pane.
                    if self.replay.is_some() {
                        self.status = StatusLine {
                            text: "split disabled while replaying".to_owned(),
                            is_error: true,
                        };
                        return Ok(AppAction::None);
                    }
                    self.toggle_split()?;
                    return Ok(AppAction::None);
                }
                // Phase 14E: Ctrl+R was reserved as a no-op by 14C; wired up
                // here as replay's *exit* path (mirrors Esc — see
                // `exit_replay`'s doc comment). Entry stays HISTORY-tab-only
                // (`r` there, not globalized onto Main — bare `r` on Main
                // already means "mark recipient read", see the `match
                // key.code` arm below).
                Action::Replay => {
                    if self.replay.is_some() {
                        self.exit_replay()?;
                    }
                    return Ok(AppAction::None);
                }
                // Reserved/screen-local: LaunchagentToggle is deliberately
                // screen-local to Health only (see
                // `Action::LaunchagentToggle` doc comment) and is dispatched
                // from `handle_health_key` instead.
                Action::LaunchagentToggle => {}
            }
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('b') {
            self.notify_settings.bell = !self.notify_settings.bell;
            self.status = StatusLine {
                text: if self.notify_settings.bell {
                    "terminal bell unmuted".to_owned()
                } else {
                    "terminal bell muted".to_owned()
                },
                is_error: false,
            };
            return Ok(AppAction::None);
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('d') {
            self.move_half_page(1)?;
            return Ok(AppAction::None);
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('u') {
            self.move_half_page(-1)?;
            return Ok(AppAction::None);
        }
        if key.code == KeyCode::Esc {
            if self.search_query.is_some() {
                self.clear_search();
                return Ok(AppAction::None);
            }
            if self.member_filter.is_some() {
                self.member_filter = None;
                self.status = StatusLine {
                    text: "filter cleared".to_owned(),
                    is_error: false,
                };
                return Ok(AppAction::None);
            }
            // Phase 14A: outermost mode wins first — search/filter (inner,
            // per-pane-ish state) already returned above, so a bare Esc
            // that reaches here with split on means "leave split", matching
            // the plan doc's "Esc also exits split" contract.
            if matches!(self.split, SplitMode::Split { .. }) {
                self.exit_split();
                return Ok(AppAction::None);
            }
            // Phase 14E: replay is a Main-mode modifier same as split (see
            // `App.replay`'s doc comment on why the two never coexist), so
            // it slots into this same outermost-mode-wins-last chain.
            if self.replay.is_some() {
                self.exit_replay()?;
                return Ok(AppAction::None);
            }
            return Ok(AppAction::None);
        }
        match key.code {
            // Bare 'q', Tab, bare 'j'/'k', 'c', 'A', 'H', 'F', '?' moved to
            // the keymap dispatch above (Phase 14C scoped actions). Arrow
            // keys (Down/Up) and BackTab stay hardcoded here as an
            // always-on navigation fallback — not remappable, so a bad
            // keys.toml can never lock a user out of moving the cursor or
            // reversing focus.
            KeyCode::BackTab => self.focus = self.focus_previous(),
            KeyCode::Down => self.move_down(),
            KeyCode::Up => self.move_up()?,
            KeyCode::Char('g') => self.move_first(),
            KeyCode::Char('G') => self.move_last(),
            KeyCode::Char('u') => self.move_to_next_unread(),
            KeyCode::Char('[') => self.cycle_team(-1)?,
            KeyCode::Char(']') => self.cycle_team(1)?,
            KeyCode::Enter => self.activate_selection()?,
            KeyCode::Char('r') => return self.mark_selected_action(),
            // Guarded arms must precede the plain 'n'/'R' ones below: with
            // MEMBER pane focus these are agents-adjacent actions (Phase
            // 8.5), everywhere else they keep their Phase 1-7 meaning
            // (search-next / mark-team-read).
            KeyCode::Char('n') if self.focus == Focus::Members => {
                self.open_agents_spawn_from_members();
            }
            KeyCode::Char('R') if self.focus == Focus::Members => {
                self.open_agents_rename_from_members();
            }
            KeyCode::Char('R') => return self.mark_team_action(),
            // Bare 'a' stays as a hardcoded convenience alias for Audit,
            // alongside (not through) the remappable Ctrl+A keymap binding
            // — see keys.rs's `default_bindings()` doc comment for why. The
            // CONTROL guard keeps this arm from incidentally re-catching
            // Ctrl+A once a user remaps `audit` away from it — crossterm
            // reports Ctrl+A as the same `KeyCode::Char('a')`, and a plain
            // `match key.code` (like the pre-14C code this replaces) can't
            // tell the two apart on its own.
            KeyCode::Char('a') if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                return self.open_audit();
            }
            KeyCode::Char('x') | KeyCode::Char('X') => self.toggle_message_fold(),
            KeyCode::Char('f') => self.toggle_fold_all(),
            KeyCode::Char('s') => self.jump_to_sender(),
            KeyCode::Char('I') => self.toggle_member_info()?,
            KeyCode::Char('M') => return self.mark_member_action(),
            KeyCode::Char('/') => self.begin_search(),
            KeyCode::Char('n') => self.cycle_search_match(1),
            KeyCode::Char('N') => self.cycle_search_match(-1),
            KeyCode::Char('y') => {
                if let Some(body) = self.selected_message_body() {
                    return Ok(AppAction::Yank(body.to_owned()));
                }
                self.status = validation_status("no message selected".to_owned());
            }
            _ => {}
        }
        Ok(AppAction::None)
    }

    /// `Ctrl+N` popup: `j/k` move the highlighted row, `Enter`/`Space` toggle
    /// it, `Esc` closes. No `AppAction` ever comes out of here — like mouse
    /// handling, this only flips in-memory flags, no subprocess involved.
    fn handle_notify_popup_key(&mut self, key: KeyEvent) {
        let Some(selected) = self.notify_popup else {
            return;
        };
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.notify_popup = None,
            KeyCode::Char('j') | KeyCode::Down => {
                self.notify_popup = Some((selected + 1).min(NOTIFY_SETTING_COUNT - 1));
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.notify_popup = Some(selected.saturating_sub(1));
            }
            KeyCode::Enter | KeyCode::Char(' ') => self.notify_settings.toggle(selected),
            _ => {}
        }
    }

    fn handle_agents_key(&mut self, key: KeyEvent) -> Result<AppAction> {
        if let Some(action) = self.handle_bulk_overlay_key(key)? {
            return Ok(action);
        }
        // M-1: agent management scripts now run off the render thread
        // (`InFlightOperation::Agent`), same shape as Send. While one is in
        // flight we swallow input here too — same as `handle_composer_key`
        // does for `InFlightOperation::Send` — so a second modal can't fire
        // a second script against the same identity/team mid-flight.
        if self.in_flight == Some(InFlightOperation::Agent) {
            self.update_spinner_status();
            return Ok(AppAction::None);
        }
        if self.agent_modal.is_some() {
            return self.handle_agent_modal_key(key);
        }
        // L-3: the identity info popup swallows everything except its own
        // close keys, same shape as `member_info` on the Main screen.
        if self.agent_identity_info.is_some() {
            if matches!(key.code, KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q')) {
                self.agent_identity_info = None;
            }
            return Ok(AppAction::None);
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('A') => {
                self.screen = Screen::Main;
            }
            KeyCode::Tab => {
                self.agent_focus = match self.agent_focus {
                    AgentFocus::Teams => AgentFocus::Identities,
                    AgentFocus::Identities => AgentFocus::Teams,
                };
            }
            KeyCode::Char('t') => self.agent_focus = AgentFocus::Teams,
            KeyCode::Enter if self.agent_focus == AgentFocus::Teams => {
                self.agent_focus = AgentFocus::Identities;
            }
            // L-3: Enter on an Identities-focus row used to do nothing —
            // there was no equivalent of the MEMBER pane's `I` info popup
            // on this screen at all. Reuses the same registration + traffic
            // lookups `toggle_member_info` already does for Main.
            KeyCode::Enter if self.agent_focus == AgentFocus::Identities => {
                self.toggle_agent_identity_info()?;
            }
            KeyCode::Char('j') | KeyCode::Down => self.move_agent_cursor(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_agent_cursor(-1),
            KeyCode::Char('g') => self.move_agent_edge(false),
            KeyCode::Char('G') => self.move_agent_edge(true),
            KeyCode::Char('r') => {
                if let Err(error) = self.reload_agents() {
                    self.set_error(&error);
                } else {
                    self.status = StatusLine {
                        text: "agents reloaded".to_owned(),
                        is_error: false,
                    };
                }
            }
            KeyCode::Char('n') => {
                self.open_spawn_modal(self.agent_team_index);
            }
            // Both `R` and `T` used to guard on `agent_focus` matching their
            // "natural" pane (Identities for R, Teams for T), silently
            // no-op'ing from the other pane even though the target row is
            // visibly selected there too — same silent-guard bug L had
            // before Phase 10.5. Rename doesn't destroy anything, so both
            // now resolve their target from whichever cursor is live
            // instead of requiring a Tab first.
            KeyCode::Char('R') => match self.agent_focus {
                AgentFocus::Identities => {
                    if let Some(target) = self.selected_agent_identity().cloned() {
                        self.open_rename_modal(target);
                    } else {
                        self.status = validation_status("no identity selected".to_owned());
                    }
                }
                AgentFocus::Teams => {
                    let target = self.selected_agent_team().and_then(|team| {
                        team.identities
                            .get(self.agent_identity_index)
                            .or_else(|| team.identities.first())
                            .cloned()
                    });
                    match target {
                        Some(target) => self.open_rename_modal(target),
                        None => {
                            let team_name = self
                                .selected_agent_team()
                                .map(|team| team.name.clone())
                                .unwrap_or_default();
                            self.status = validation_status(format!(
                                "no identities to rename in {team_name}"
                            ));
                        }
                    }
                }
            },
            KeyCode::Char('T') => {
                if let Some(team) = self.selected_agent_team() {
                    self.agent_modal = Some(AgentModal::RenameTeam {
                        old: team.name.clone(),
                        input: String::new(),
                        confirming: false,
                    });
                } else {
                    self.status = validation_status("no team selected".to_owned());
                }
            }
            // Reset is destructive, so unlike R/T it does not fall back to
            // an implicit target from Teams focus — it just tells the user
            // how to get to a selectable one, matching the audit's H-1
            // guidance (no silent fallback for `X`).
            KeyCode::Char('X') | KeyCode::Delete => {
                if self.agent_focus == AgentFocus::Teams {
                    self.status = validation_status(
                        "X: switch to identity focus (Tab) and select a target".to_owned(),
                    );
                } else if let Some(target) = self.selected_agent_identity().cloned() {
                    let blocked = self.current_identity.as_deref() == Some(&target.name);
                    if blocked {
                        self.status = StatusLine {
                            text: "self-reset refused; use the session-side drop command"
                                .to_owned(),
                            is_error: true,
                        };
                    }
                    self.agent_modal = Some(AgentModal::Reset {
                        target,
                        confirm: String::new(),
                        blocked,
                    });
                }
            }
            KeyCode::Char('D') => self.open_despawn_preview(),
            KeyCode::Char('L') if self.agent_focus == AgentFocus::Teams => {
                self.open_leave_modal_from_team_focus();
            }
            KeyCode::Char('L') if self.agent_focus == AgentFocus::Identities => {
                self.open_leave_modal_from_identity_focus();
            }
            KeyCode::Char('?') => {
                self.help_return_screen = Screen::Agents;
                self.help_scroll = 0;
                self.screen = Screen::Help;
            }
            _ => {}
        }
        Ok(AppAction::None)
    }

    fn move_agent_cursor(&mut self, step: isize) {
        match self.agent_focus {
            AgentFocus::Teams => {
                self.agent_team_index =
                    move_bounded(self.agent_team_index, self.agent_teams.len(), step);
                self.agent_identity_index = 0;
            }
            AgentFocus::Identities => {
                let length = self
                    .selected_agent_team()
                    .map(|team| team.identities.len())
                    .unwrap_or_default();
                self.agent_identity_index = move_bounded(self.agent_identity_index, length, step);
            }
        }
    }

    fn move_agent_edge(&mut self, last: bool) {
        match self.agent_focus {
            AgentFocus::Teams => {
                self.agent_team_index = if last {
                    self.agent_teams.len().saturating_sub(1)
                } else {
                    0
                };
                self.agent_identity_index = 0;
            }
            AgentFocus::Identities => {
                self.agent_identity_index = if last {
                    self.selected_agent_team()
                        .map(|team| team.identities.len().saturating_sub(1))
                        .unwrap_or_default()
                } else {
                    0
                };
            }
        }
    }

    /// `AgentModal` のキー処理をバリアント単位のハンドラへ振り分ける。
    ///
    /// `take()` してから各ハンドラに `&mut` を渡しとるので、ハンドラ側は
    /// `&mut self` (status / agent_teams 参照用) と modal 内部の可変借用を
    /// 同時に持てる。`keep_open` が真のときだけ差し戻す。
    fn handle_agent_modal_key(&mut self, key: KeyEvent) -> Result<AppAction> {
        let Some(mut modal) = self.agent_modal.take() else {
            return Ok(AppAction::None);
        };
        let outcome = match &mut modal {
            AgentModal::Spawn(state) => self.handle_spawn_modal_key(key, state)?,
            AgentModal::Rename {
                target,
                input,
                confirming,
                self_rename,
            } => self.handle_rename_modal_key(key, target, input, confirming, *self_rename),
            AgentModal::RenameTeam {
                old,
                input,
                confirming,
            } => self.handle_rename_team_modal_key(key, old, input, confirming),
            AgentModal::Reset {
                target,
                confirm,
                blocked,
            } => self.handle_reset_modal_key(key, target, confirm, *blocked),
            AgentModal::Leave {
                team,
                agent,
                confirm,
            } => self.handle_leave_modal_key(key, team, agent, confirm),
            AgentModal::JoinForce {
                team,
                agent,
                agent_type,
                project,
            } => Self::handle_join_force_modal_key(key, team, agent, agent_type, project),
        };
        if outcome.keep_open {
            self.agent_modal = Some(modal);
        }
        Ok(outcome.action)
    }

    /// Spawn ウィザードを現在のステップへ振り分ける。
    fn handle_spawn_modal_key(
        &mut self,
        key: KeyEvent,
        state: &mut SpawnModalState,
    ) -> Result<ModalOutcome> {
        match state.step {
            SpawnStep::Team => Ok(self.handle_spawn_team_step(key, state)),
            SpawnStep::NewTeam => Ok(self.handle_spawn_new_team_step(key, state)),
            SpawnStep::CliType => Ok(Self::handle_spawn_cli_type_step(key, state)),
            SpawnStep::Name => self.handle_spawn_name_step(key, state),
        }
    }

    /// 既存チーム選択。末尾の1件分は「新規チーム」の枠として数える。
    fn handle_spawn_team_step(
        &mut self,
        key: KeyEvent,
        state: &mut SpawnModalState,
    ) -> ModalOutcome {
        let rows = self.agent_teams.len().saturating_add(1);
        match key.code {
            KeyCode::Esc => return ModalOutcome::close(),
            KeyCode::Char('j') | KeyCode::Down => {
                state.team_index = move_bounded(state.team_index, rows, 1);
            }
            KeyCode::Char('k') | KeyCode::Up => {
                state.team_index = move_bounded(state.team_index, rows, -1);
            }
            KeyCode::Enter => {
                state.new_team = state.team_index == self.agent_teams.len();
                state.step = if state.new_team {
                    SpawnStep::NewTeam
                } else {
                    SpawnStep::CliType
                };
            }
            _ => {}
        }
        ModalOutcome::open()
    }

    /// 新規チーム名の入力。
    fn handle_spawn_new_team_step(
        &mut self,
        key: KeyEvent,
        state: &mut SpawnModalState,
    ) -> ModalOutcome {
        match key.code {
            KeyCode::Esc => {
                state.step = SpawnStep::Team;
                state.new_team = false;
            }
            KeyCode::Backspace => {
                state.team_input.pop();
            }
            KeyCode::Enter => match validate_team_name(&state.team_input) {
                Ok(()) => state.step = SpawnStep::CliType,
                Err(error) => self.status = validation_status(error),
            },
            KeyCode::Char(character) if plain_text_key(key) => {
                state.team_input.push(character);
            }
            _ => {}
        }
        ModalOutcome::open()
    }

    /// CLI 種別の選択。`new_team` かどうかで Esc の戻り先が変わる。
    fn handle_spawn_cli_type_step(key: KeyEvent, state: &mut SpawnModalState) -> ModalOutcome {
        match key.code {
            KeyCode::Esc => {
                state.step = if state.new_team {
                    SpawnStep::NewTeam
                } else {
                    SpawnStep::Team
                };
            }
            KeyCode::Char('j') | KeyCode::Right | KeyCode::Down => {
                state.type_index = (state.type_index + 1) % CLI_TYPES.len();
            }
            KeyCode::Char('k') | KeyCode::Left | KeyCode::Up => {
                state.type_index = if state.type_index == 0 {
                    CLI_TYPES.len() - 1
                } else {
                    state.type_index - 1
                };
            }
            KeyCode::Enter => state.step = SpawnStep::Name,
            _ => {}
        }
        ModalOutcome::open()
    }

    /// エージェント名の入力と確定。既存名は新規チームへの Join のみ許す。
    fn handle_spawn_name_step(
        &mut self,
        key: KeyEvent,
        state: &mut SpawnModalState,
    ) -> Result<ModalOutcome> {
        match key.code {
            KeyCode::Esc => state.step = SpawnStep::CliType,
            KeyCode::Backspace => {
                state.name.pop();
            }
            KeyCode::Enter => return self.confirm_spawn_name(state),
            KeyCode::Char(character) if plain_text_key(key) => state.name.push(character),
            _ => {}
        }
        Ok(ModalOutcome::open())
    }

    /// エージェント改名。入力 → y/n 確認の2段。
    fn handle_rename_modal_key(
        &mut self,
        key: KeyEvent,
        target: &AgentIdentitySummary,
        input: &mut String,
        confirming: &mut bool,
        self_rename: bool,
    ) -> ModalOutcome {
        if *confirming {
            return match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    ModalOutcome::close_with(AppAction::ManageAgent(AgentOperation::Rename {
                        team: target.team.clone(),
                        old: target.name.clone(),
                        new: input.clone(),
                        self_rename,
                    }))
                }
                KeyCode::Char('n') | KeyCode::Char('N') => {
                    *confirming = false;
                    ModalOutcome::open()
                }
                KeyCode::Esc => ModalOutcome::close(),
                _ => ModalOutcome::open(),
            };
        }
        match key.code {
            KeyCode::Esc => return ModalOutcome::close(),
            KeyCode::Backspace => {
                input.pop();
            }
            KeyCode::Enter => match validate_agent_name(input, &target.agent_type) {
                Ok(()) => *confirming = true,
                Err(error) => self.status = validation_status(error),
            },
            KeyCode::Char(character) if plain_text_key(key) => input.push(character),
            _ => {}
        }
        ModalOutcome::open()
    }

    /// チーム改名。入力 → y/n 確認の2段。
    fn handle_rename_team_modal_key(
        &mut self,
        key: KeyEvent,
        old: &str,
        input: &mut String,
        confirming: &mut bool,
    ) -> ModalOutcome {
        if *confirming {
            return match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    ModalOutcome::close_with(AppAction::ManageAgent(AgentOperation::RenameTeam {
                        old: old.to_owned(),
                        new: input.clone(),
                    }))
                }
                KeyCode::Char('n') | KeyCode::Char('N') => {
                    *confirming = false;
                    ModalOutcome::open()
                }
                KeyCode::Esc => ModalOutcome::close(),
                _ => ModalOutcome::open(),
            };
        }
        match key.code {
            KeyCode::Esc => return ModalOutcome::close(),
            KeyCode::Backspace => {
                input.pop();
            }
            KeyCode::Enter => match validate_team_name(input) {
                Ok(()) => *confirming = true,
                Err(error) => self.status = validation_status(error),
            },
            KeyCode::Char(character) if plain_text_key(key) => input.push(character),
            _ => {}
        }
        ModalOutcome::open()
    }

    /// リセット。`blocked` のときは Esc しか受け付けん。
    fn handle_reset_modal_key(
        &mut self,
        key: KeyEvent,
        target: &AgentIdentitySummary,
        confirm: &mut String,
        blocked: bool,
    ) -> ModalOutcome {
        if blocked {
            return if key.code == KeyCode::Esc {
                ModalOutcome::close()
            } else {
                ModalOutcome::open()
            };
        }
        match key.code {
            KeyCode::Esc => return ModalOutcome::close(),
            KeyCode::Backspace => {
                confirm.pop();
            }
            KeyCode::Enter if confirm == "YES" => {
                return ModalOutcome::close_with(AppAction::ManageAgent(AgentOperation::Reset {
                    project: target.project.clone(),
                    agent_type: target.agent_type.clone(),
                    agent: target.name.clone(),
                }));
            }
            KeyCode::Enter => {
                self.status = validation_status("type YES exactly".to_owned());
            }
            KeyCode::Char(character) if plain_text_key(key) => confirm.push(character),
            _ => {}
        }
        ModalOutcome::open()
    }

    /// 離脱。`YES` の完全一致だけを確定とみなす。
    fn handle_leave_modal_key(
        &mut self,
        key: KeyEvent,
        team: &str,
        agent: &str,
        confirm: &mut String,
    ) -> ModalOutcome {
        match key.code {
            KeyCode::Esc => return ModalOutcome::close(),
            KeyCode::Backspace => {
                confirm.pop();
            }
            KeyCode::Enter if confirm == "YES" => {
                return ModalOutcome::close_with(AppAction::ManageAgent(AgentOperation::Leave {
                    team: team.to_owned(),
                    agent: agent.to_owned(),
                }));
            }
            KeyCode::Enter => {
                self.status = validation_status("type YES exactly".to_owned());
            }
            KeyCode::Char(character) if plain_text_key(key) => confirm.push(character),
            _ => {}
        }
        ModalOutcome::open()
    }

    /// 強制 Join の y/n 確認。status を触らんので `&mut self` 不要。
    fn handle_join_force_modal_key(
        key: KeyEvent,
        team: &str,
        agent: &str,
        agent_type: &str,
        project: &str,
    ) -> ModalOutcome {
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                ModalOutcome::close_with(AppAction::ManageAgent(AgentOperation::JoinForce {
                    team: team.to_owned(),
                    agent: agent.to_owned(),
                    agent_type: agent_type.to_owned(),
                    project: project.to_owned(),
                }))
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => ModalOutcome::close(),
            _ => ModalOutcome::open(),
        }
    }

    fn handle_composer_key(&mut self, key: KeyEvent) -> Result<AppAction> {
        if self.in_flight == Some(InFlightOperation::Send) {
            return Ok(AppAction::None);
        }
        if key.code == KeyCode::Esc {
            let team = self.selected_team_name().map(str::to_owned);
            if let (Some(team), Some(composer)) = (team, self.composer.take()) {
                self.drafts.insert(team, composer);
            }
            self.screen = Screen::Main;
            self.status = StatusLine {
                text: "draft saved".to_owned(),
                is_error: false,
            };
            return Ok(AppAction::None);
        }

        let Some(composer) = self.composer.as_mut() else {
            self.screen = Screen::Main;
            return Ok(AppAction::None);
        };

        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('s') => {
                    if self.in_flight.is_some() {
                        self.update_spinner_status();
                        return Ok(AppAction::None);
                    }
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
                    if composer.body_size_level() == BodySizeLevel::Blocked {
                        self.status = StatusLine {
                            text: format!(
                                "body {}B exceeds {}B; share a file path instead",
                                composer.body_bytes(),
                                BODY_BLOCK_BYTES
                            ),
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
                KeyCode::Char('k') => {
                    composer.body.clear();
                    composer.cursor = 0;
                    if let Some(team) = self.selected_team_name().map(str::to_owned) {
                        self.drafts.remove(&team);
                    }
                    self.status = StatusLine {
                        text: "draft cleared".to_owned(),
                        is_error: false,
                    };
                }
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

    fn handle_audit_key(&mut self, key: KeyEvent) -> Result<AppAction> {
        if let Some(action) = self.handle_bulk_overlay_key(key)? {
            return Ok(action);
        }
        if self.audit_detail.is_some()
            && matches!(key.code, KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q'))
        {
            self.audit_detail = None;
            return Ok(AppAction::None);
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('a') {
            self.screen = Screen::Main;
            return Ok(AppAction::None);
        }
        if key.code == KeyCode::Char('H') {
            self.audit_tab = AuditTab::History;
            return Ok(AppAction::None);
        }
        if self.audit_tab == AuditTab::History {
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Tab => self.screen = Screen::Main,
                KeyCode::Char('D') => self.audit_tab = AuditTab::Dashboard,
                KeyCode::Char('R') | KeyCode::Char('a') => {
                    return Ok(self.request_audit_refresh());
                }
                KeyCode::Char('E') | KeyCode::Char('x') => return Ok(AppAction::ExportReport),
                // Phase 14E: which sample `r` replays — j/k here are net-new
                // (the HISTORY tab had no row selection before this phase;
                // the chart/histogram views don't need one).
                KeyCode::Char('j') | KeyCode::Down => {
                    self.audit_history_selected = (self.audit_history_selected + 1)
                        .min(self.audit_history.len().saturating_sub(1));
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    self.audit_history_selected = self.audit_history_selected.saturating_sub(1);
                }
                KeyCode::Char('r') => return self.enter_replay_from_history(),
                KeyCode::Char('?') => {
                    self.help_return_screen = Screen::Audit;
                    self.help_scroll = 0;
                    self.screen = Screen::Help;
                }
                _ => {}
            }
            return Ok(AppAction::None);
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Tab => self.screen = Screen::Main,
            KeyCode::Char('l') | KeyCode::Right => {
                if !self.pair_matrices.is_empty() {
                    self.audit_team_index = (self.audit_team_index + 1) % self.pair_matrices.len();
                }
            }
            KeyCode::Char('h') | KeyCode::Left => {
                if !self.pair_matrices.is_empty() {
                    self.audit_team_index = if self.audit_team_index == 0 {
                        self.pair_matrices.len() - 1
                    } else {
                        self.audit_team_index - 1
                    };
                }
            }
            KeyCode::Char('R') | KeyCode::Char('a') => {
                return Ok(self.request_audit_refresh());
            }
            KeyCode::Char('t') => self.cycle_audit_pair_window()?,
            // M-2: `E` already exports to `report_dir` (default `~/tmp`);
            // `x` was in the requirements doc as a second export trigger and
            // was previously unbound. Aliasing it to the same action instead
            // of adding a second export path with a different hardcoded
            // filename avoids fragmenting "export" into two mechanisms.
            KeyCode::Char('E') | KeyCode::Char('x') => return Ok(AppAction::ExportReport),
            KeyCode::Char('j') | KeyCode::Down => {
                self.audit_selected =
                    (self.audit_selected + 1).min(self.audit_item_count().saturating_sub(1));
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.audit_selected = self.audit_selected.saturating_sub(1);
            }
            // M-2: jump to the top of the currently selected list.
            KeyCode::Char('g') => self.audit_selected = 0,
            KeyCode::Char('D') => self.show_reset_command(),
            KeyCode::Char('B') => self.open_bulk_reset_preview(),
            KeyCode::Char('W') => self.open_bulk_rename_wizard(),
            KeyCode::Char('M') => return self.mark_stale_action(),
            KeyCode::Enter => self.show_audit_detail(),
            KeyCode::Char('?') => {
                self.help_return_screen = Screen::Audit;
                self.help_scroll = 0;
                self.screen = Screen::Help;
            }
            _ => {}
        }
        Ok(AppAction::None)
    }

    fn handle_health_key(&mut self, key: KeyEvent) -> Result<AppAction> {
        // Phase 14D: routed through the keymap (like the Main-screen global
        // actions) even though this dispatch point is screen-local — see
        // `keys::Action::LaunchagentToggle` doc comment for why.
        if matches!(self.keymap.lookup(key), Some(Action::LaunchagentToggle)) {
            self.toggle_launchagent();
            return Ok(AppAction::None);
        }
        match key.code {
            KeyCode::Char('q') => return Ok(AppAction::Quit),
            KeyCode::Esc | KeyCode::Char('H') => self.screen = Screen::Main,
            KeyCode::Char('j') | KeyCode::Down => {
                let team_count = self
                    .health_snapshot
                    .as_ref()
                    .map(|snapshot| snapshot.teams.len())
                    .unwrap_or_default();
                self.health_team_index =
                    (self.health_team_index + 1).min(team_count.saturating_sub(1));
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.health_team_index = self.health_team_index.saturating_sub(1);
            }
            KeyCode::Char('t') => {
                self.health_window_days = if self.health_window_days == 7 { 30 } else { 7 };
            }
            KeyCode::Char('R') => return Ok(self.request_health_refresh()),
            KeyCode::Char('?') => {
                self.help_return_screen = Screen::Health;
                self.help_scroll = 0;
                self.screen = Screen::Help;
            }
            _ => {}
        }
        Ok(AppAction::None)
    }

    fn handle_bulk_filter_key(&mut self, key: KeyEvent) -> Result<AppAction> {
        if let Some(action) = self.handle_bulk_overlay_key(key)? {
            return Ok(action);
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('f') {
            self.screen = Screen::Main;
            return Ok(AppAction::None);
        }
        let Some(filter) = self.bulk_filter.as_mut() else {
            self.open_bulk_filter()?;
            return Ok(AppAction::None);
        };
        let mut recompute = false;
        match key.code {
            KeyCode::Esc => self.screen = Screen::Main,
            KeyCode::Char('q') if filter.focus == BulkFilterFocus::Results => {
                return Ok(AppAction::Quit);
            }
            KeyCode::Tab => filter.focus = filter.focus.next(false),
            KeyCode::BackTab => filter.focus = filter.focus.next(true),
            KeyCode::Char('j') | KeyCode::Down if filter.focus == BulkFilterFocus::Results => {
                filter.selected = (filter.selected + 1).min(filter.results.len().saturating_sub(1));
            }
            KeyCode::Char('k') | KeyCode::Up if filter.focus == BulkFilterFocus::Results => {
                filter.selected = filter.selected.saturating_sub(1);
            }
            KeyCode::Char('g') if filter.focus == BulkFilterFocus::Results => {
                filter.selected = 0;
            }
            KeyCode::Char('G') if filter.focus == BulkFilterFocus::Results => {
                filter.selected = filter.results.len().saturating_sub(1);
            }
            KeyCode::Left if filter.focus == BulkFilterFocus::Period => {
                filter.period = filter.period.cycle(-1);
                recompute = true;
            }
            KeyCode::Right | KeyCode::Char(' ') if filter.focus == BulkFilterFocus::Period => {
                filter.period = filter.period.cycle(1);
                recompute = true;
            }
            KeyCode::Char('7') if filter.focus == BulkFilterFocus::Period => {
                filter.period = crate::bulk::FilterPeriod::SevenDays;
                recompute = true;
            }
            KeyCode::Char('3') if filter.focus == BulkFilterFocus::Period => {
                filter.period = crate::bulk::FilterPeriod::ThirtyDays;
                recompute = true;
            }
            KeyCode::Char('a') if filter.focus == BulkFilterFocus::Period => {
                filter.period = crate::bulk::FilterPeriod::All;
                recompute = true;
            }
            KeyCode::Backspace if filter.focus == BulkFilterFocus::Agent => {
                filter.agent.pop();
                recompute = true;
            }
            KeyCode::Backspace if filter.focus == BulkFilterFocus::Body => {
                filter.body.pop();
                recompute = true;
            }
            KeyCode::Char(character)
                if filter.focus == BulkFilterFocus::Agent
                    && plain_text_key(key)
                    && !matches!(character, 'M' | 'E' | '?') =>
            {
                filter.agent.push(character);
                recompute = true;
            }
            KeyCode::Char(character)
                if filter.focus == BulkFilterFocus::Body
                    && plain_text_key(key)
                    && !matches!(character, 'M' | 'E' | '?') =>
            {
                filter.body.push(character);
                recompute = true;
            }
            KeyCode::Char('M') => {
                let targets = mark_read_targets(filter.messages().cloned());
                if targets.is_empty() {
                    self.status = StatusLine {
                        text: "filter has no unread messages".to_owned(),
                        is_error: false,
                    };
                } else {
                    self.bulk_modal = Some(BulkModal::Preview {
                        kind: BulkKind::MarkRead,
                        targets,
                        confirm: String::new(),
                        scroll: 0,
                    });
                }
            }
            KeyCode::Char('E') => {
                if filter.results.is_empty() {
                    self.status = validation_status("filter has no results".to_owned());
                } else {
                    self.bulk_modal = Some(BulkModal::ExportFormat {
                        selected: ExportFormat::Markdown,
                    });
                }
            }
            KeyCode::Char('?') => {
                self.help_return_screen = Screen::BulkFilter;
                self.help_scroll = 0;
                self.screen = Screen::Help;
            }
            _ => {}
        }
        if recompute {
            filter.recompute(chrono::Utc::now());
        }
        Ok(AppAction::None)
    }

    fn handle_bulk_overlay_key(&mut self, key: KeyEvent) -> Result<Option<AppAction>> {
        if self.bulk_operation.is_some() {
            return self.handle_bulk_operation_key(key).map(Some);
        }
        if self.bulk_modal.is_some() {
            return self.handle_bulk_modal_key(key).map(Some);
        }
        Ok(None)
    }

    fn handle_bulk_modal_key(&mut self, key: KeyEvent) -> Result<AppAction> {
        let Some(mut modal) = self.bulk_modal.take() else {
            return Ok(AppAction::None);
        };
        let mut keep_open = true;
        let mut action = AppAction::None;
        match &mut modal {
            BulkModal::Preview {
                kind,
                targets,
                confirm,
                scroll,
            } => match key.code {
                KeyCode::Esc => keep_open = false,
                KeyCode::Up | KeyCode::Char('k') => *scroll = scroll.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => {
                    *scroll = (*scroll + 1).min(targets.len().saturating_sub(1));
                }
                KeyCode::Backspace => {
                    confirm.pop();
                }
                KeyCode::Enter if confirm == "YES" => {
                    let kind = *kind;
                    let targets = targets.clone();
                    keep_open = false;
                    action = self.begin_bulk_operation(kind, targets)?;
                }
                KeyCode::Enter => {
                    self.status = validation_status("type YES exactly".to_owned());
                }
                KeyCode::Char(character) if plain_text_key(key) => confirm.push(character),
                _ => {}
            },
            BulkModal::ExportFormat { selected } => match key.code {
                KeyCode::Esc => keep_open = false,
                KeyCode::Left | KeyCode::Right => {
                    *selected = match selected {
                        ExportFormat::Markdown => ExportFormat::Json,
                        ExportFormat::Json => ExportFormat::Markdown,
                    };
                }
                KeyCode::Char('m') | KeyCode::Char('k') | KeyCode::Up => {
                    *selected = ExportFormat::Markdown;
                }
                KeyCode::Char('j') | KeyCode::Down => *selected = ExportFormat::Json,
                KeyCode::Enter => {
                    action = AppAction::ExportBulk(*selected);
                    keep_open = false;
                }
                _ => {}
            },
            BulkModal::RenameEdit {
                targets,
                selected,
                editing,
            } => match key.code {
                KeyCode::Esc => keep_open = false,
                KeyCode::Up => {
                    *selected = selected.saturating_sub(1);
                    *editing = false;
                }
                KeyCode::Down | KeyCode::Tab => {
                    *selected = (*selected + 1).min(targets.len().saturating_sub(1));
                    *editing = false;
                }
                KeyCode::BackTab => {
                    *selected = selected.saturating_sub(1);
                    *editing = false;
                }
                KeyCode::Backspace => {
                    *editing = true;
                    if let Some(target) = targets.get_mut(*selected) {
                        target.new.pop();
                    }
                }
                KeyCode::Enter => match self.validate_bulk_renames(targets) {
                    Ok(()) => {
                        self.bulk_modal = Some(BulkModal::RenameConfirm {
                            targets: targets.clone(),
                            confirm: String::new(),
                            scroll: 0,
                        });
                        keep_open = false;
                    }
                    Err(error) => self.status = validation_status(error),
                },
                KeyCode::Char(character) if plain_text_key(key) => {
                    if let Some(target) = targets.get_mut(*selected) {
                        if !*editing {
                            target.new.clear();
                            *editing = true;
                        }
                        target.new.push(character);
                    }
                }
                _ => {}
            },
            BulkModal::RenameConfirm {
                targets,
                confirm,
                scroll,
            } => match key.code {
                KeyCode::Esc => keep_open = false,
                KeyCode::Up | KeyCode::Char('k') => *scroll = scroll.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => {
                    *scroll = (*scroll + 1).min(targets.len().saturating_sub(1));
                }
                KeyCode::Backspace => {
                    confirm.pop();
                }
                KeyCode::Enter if confirm == "YES" => {
                    let targets = targets.iter().cloned().map(BulkTarget::Rename).collect();
                    keep_open = false;
                    action = self.begin_bulk_operation(BulkKind::Rename, targets)?;
                }
                KeyCode::Enter => self.status = validation_status("type YES exactly".to_owned()),
                KeyCode::Char(character) if plain_text_key(key) => confirm.push(character),
                _ => {}
            },
        }
        if keep_open {
            self.bulk_modal = Some(modal);
        }
        Ok(action)
    }

    fn handle_bulk_operation_key(&mut self, key: KeyEvent) -> Result<AppAction> {
        let Some(state) = self
            .bulk_operation
            .as_ref()
            .map(|operation| operation.state.clone())
        else {
            return Ok(AppAction::None);
        };
        match state {
            BulkRunState::Running => {
                if matches!(key.code, KeyCode::Esc | KeyCode::Char('q')) {
                    if let Some(operation) = self.bulk_operation.as_mut() {
                        operation.cancel_requested = true;
                    }
                    if let Some(cancel) = self.bulk_cancel.as_ref() {
                        let _ = cancel.send(true);
                    }
                    self.status = StatusLine {
                        text: "bulk abort requested; cancelling current command".to_owned(),
                        is_error: false,
                    };
                }
                Ok(AppAction::None)
            }
            BulkRunState::AwaitDecision { .. } => match key.code {
                KeyCode::Char('c') | KeyCode::Char('C') => {
                    if let Some(operation) = self.bulk_operation.as_mut() {
                        operation.skip_failed_and_continue();
                    }
                    self.next_bulk_action_or_finish(false)
                }
                KeyCode::Char('a') | KeyCode::Char('A') | KeyCode::Esc => {
                    if let Some(operation) = self.bulk_operation.as_mut() {
                        operation.skip_failed_and_continue();
                    }
                    self.finish_bulk_operation(true)?;
                    Ok(AppAction::None)
                }
                _ => Ok(AppAction::None),
            },
            BulkRunState::AwaitForce { .. } => match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Char('f') => {
                    if let Some(operation) = self.bulk_operation.as_mut() {
                        operation.retry_force();
                    }
                    Ok(self.current_bulk_action().unwrap_or(AppAction::None))
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    if let Some(operation) = self.bulk_operation.as_mut() {
                        operation.skip_failed_and_continue();
                    }
                    self.finish_bulk_operation(true)?;
                    Ok(AppAction::None)
                }
                _ => Ok(AppAction::None),
            },
            BulkRunState::Complete { .. } => {
                match key.code {
                    KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') => {
                        self.bulk_operation = None;
                        self.bulk_cancel = None;
                    }
                    KeyCode::Char('j') | KeyCode::Down => {
                        if let Some(operation) = self.bulk_operation.as_mut() {
                            operation.results_cursor = (operation.results_cursor + 1)
                                .min(operation.results.len().saturating_sub(1));
                        }
                    }
                    KeyCode::Char('k') | KeyCode::Up => {
                        if let Some(operation) = self.bulk_operation.as_mut() {
                            operation.results_cursor = operation.results_cursor.saturating_sub(1);
                        }
                    }
                    KeyCode::Char('g') => {
                        if let Some(operation) = self.bulk_operation.as_mut() {
                            operation.results_cursor = 0;
                        }
                    }
                    KeyCode::Char('G') => {
                        if let Some(operation) = self.bulk_operation.as_mut() {
                            operation.results_cursor = operation.results.len().saturating_sub(1);
                        }
                    }
                    _ => {}
                }
                Ok(AppAction::None)
            }
        }
    }

    fn cycle_audit_pair_window(&mut self) -> Result<()> {
        let selected_team = self.current_pair_matrix().map(|matrix| matrix.team.clone());
        self.audit_pair_window_days = match self.audit_pair_window_days {
            7 => 30,
            30 => 90,
            _ => 7,
        };
        self.pair_matrices = self.database.pair_matrices(self.audit_pair_window_days)?;
        self.audit_team_index = selected_team
            .as_ref()
            .and_then(|team| {
                self.pair_matrices
                    .iter()
                    .position(|matrix| &matrix.team == team)
            })
            .unwrap_or_else(|| {
                self.audit_team_index
                    .min(self.pair_matrices.len().saturating_sub(1))
            });
        self.status = StatusLine {
            text: format!("pair matrix window: {}d", self.audit_pair_window_days),
            is_error: false,
        };
        Ok(())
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
                if let Some(next) = self.next_matching_message(self.selected_message, 1) {
                    self.selected_message = next;
                }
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
            Focus::Room => {
                if let Some(previous) = self.next_matching_message(self.selected_message, -1) {
                    self.selected_message = previous;
                }
            }
        }
        Ok(())
    }

    fn move_first(&mut self) {
        match self.focus {
            Focus::Teams => self.selected_team = 0,
            Focus::Members => self.selected_member = 0,
            Focus::Room => {
                if let Some(first) = self
                    .messages
                    .iter()
                    .position(|message| self.message_matches_filters(message))
                {
                    self.selected_message = first;
                }
            }
        }
    }

    fn move_last(&mut self) {
        match self.focus {
            Focus::Teams => self.selected_team = self.teams.len().saturating_sub(1),
            Focus::Members => self.selected_member = self.members.len().saturating_sub(1),
            Focus::Room => {
                if let Some(last) = self
                    .messages
                    .iter()
                    .rposition(|message| self.message_matches_filters(message))
                {
                    self.selected_message = last;
                }
            }
        }
    }

    fn move_half_page(&mut self, step: isize) -> Result<()> {
        if self.focus != Focus::Room {
            return Ok(());
        }
        let selected_id = self.selected_message().map(|message| message.id);
        if step < 0 {
            loop {
                let older_matches = self
                    .messages
                    .iter()
                    .filter(|message| self.message_matches_filters(message))
                    .take_while(|message| Some(message.id) != selected_id)
                    .count();
                if older_matches >= HALF_PAGE_MESSAGES || !self.has_more_history {
                    break;
                }
                let previous_len = self.messages.len();
                self.load_older_history()?;
                if let Some(selected_id) = selected_id
                    && let Some(index) = self
                        .messages
                        .iter()
                        .position(|message| message.id == selected_id)
                {
                    self.selected_message = index;
                }
                if self.messages.len() == previous_len {
                    break;
                }
            }
        }
        let visible: Vec<usize> = self
            .messages
            .iter()
            .enumerate()
            .filter_map(|(index, message)| self.message_matches_filters(message).then_some(index))
            .collect();
        if visible.is_empty() {
            return Ok(());
        }
        let current = visible
            .iter()
            .position(|&index| index == self.selected_message)
            .unwrap_or_else(|| {
                visible
                    .partition_point(|&index| index < self.selected_message)
                    .saturating_sub(usize::from(step < 0))
                    .min(visible.len() - 1)
            });
        let target = if step < 0 {
            current.saturating_sub(HALF_PAGE_MESSAGES)
        } else {
            (current + HALF_PAGE_MESSAGES).min(visible.len() - 1)
        };
        self.selected_message = visible[target];
        Ok(())
    }

    fn move_to_next_unread(&mut self) {
        if self.messages.is_empty() {
            return;
        }
        let mut unread: Vec<usize> = self
            .messages
            .iter()
            .enumerate()
            .filter_map(|(index, message)| {
                (message.read_at.is_none() && self.message_matches_filters(message))
                    .then_some(index)
            })
            .collect();
        unread.sort_unstable();
        if unread.is_empty() {
            self.status = StatusLine {
                text: "no unread messages".to_owned(),
                is_error: false,
            };
            return;
        }
        self.selected_message = unread
            .iter()
            .copied()
            .find(|&index| index > self.selected_message)
            .unwrap_or(unread[0]);
    }

    fn cycle_team(&mut self, step: isize) -> Result<()> {
        if self.teams.is_empty() {
            return Ok(());
        }
        self.selected_team = if step < 0 {
            self.selected_team
                .checked_sub(1)
                .unwrap_or(self.teams.len() - 1)
        } else {
            (self.selected_team + 1) % self.teams.len()
        };
        self.reload_selected_team()
    }

    fn handle_search_key(&mut self, key: KeyEvent) -> Result<AppAction> {
        match key.code {
            KeyCode::Esc => {
                self.clear_search();
                return Ok(AppAction::None);
            }
            KeyCode::Enter => {
                self.input_mode = InputMode::Normal;
                if self.search_query.as_deref().is_none_or(str::is_empty) {
                    self.clear_search();
                    return Ok(AppAction::None);
                }
                self.load_database_search_matches()?;
                if let Some(first) = self
                    .messages
                    .iter()
                    .position(|message| self.message_matches_filters(message))
                {
                    self.selected_message = first;
                    self.update_match_status();
                } else {
                    self.update_search_status();
                }
                return Ok(AppAction::None);
            }
            KeyCode::Backspace => {
                if let Some(query) = self.search_query.as_mut() {
                    query.pop();
                }
            }
            KeyCode::Char(character)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.search_query
                    .get_or_insert_with(String::new)
                    .push(character);
            }
            _ => return Ok(AppAction::None),
        }
        self.update_search_status();
        Ok(AppAction::None)
    }

    fn cycle_search_match(&mut self, step: isize) {
        let Some(query) = self.search_query.as_deref() else {
            self.status = StatusLine {
                text: "no active search (press /)".to_owned(),
                is_error: false,
            };
            return;
        };
        if query.is_empty() {
            self.status = StatusLine {
                text: "no active search (press /)".to_owned(),
                is_error: false,
            };
            return;
        }
        let matches: Vec<usize> = self
            .messages
            .iter()
            .enumerate()
            .filter_map(|(index, message)| self.message_matches_filters(message).then_some(index))
            .collect();
        if matches.is_empty() {
            self.update_search_status();
            return;
        }
        let next_position = match matches
            .iter()
            .position(|&index| index == self.selected_message)
        {
            Some(position) if step > 0 => (position + 1) % matches.len(),
            Some(position) => position.checked_sub(1).unwrap_or(matches.len() - 1),
            None if step > 0 => 0,
            None => matches.len() - 1,
        };
        self.selected_message = matches[next_position];
        self.update_match_status();
    }
}
