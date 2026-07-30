//! モーダル起動・トグル・エクスポート等、ユーザー操作の発火点。

use super::*;

impl App {
    pub(crate) fn mark_state_changed(&mut self) {
        self.state_dirty_since = Some(Instant::now());
    }

    pub fn start_operation(&mut self, operation: InFlightOperation) -> bool {
        if self.in_flight.is_some() {
            return false;
        }
        self.in_flight = Some(operation);
        self.spinner_frame = 0;
        self.update_spinner_status();
        true
    }

    /// Phase 14E: `r` on the HISTORY tab's selected sample. Refuses while
    /// split is active (see `App.replay`'s doc comment for why the two modes
    /// don't compose) rather than deciding what a replayed *second* pane
    /// would even mean; routes to `Screen::Main` with `data_as_of` now
    /// returning that sample's timestamp, same trigger/route the plan doc
    /// specifies.
    pub(crate) fn enter_replay_from_history(&mut self) -> Result<AppAction> {
        if matches!(self.split, SplitMode::Split { .. }) {
            self.status = StatusLine {
                text: "replay disabled while split view is active".to_owned(),
                is_error: true,
            };
            return Ok(AppAction::None);
        }
        let Some(sample) = self.audit_history.get(self.audit_history_selected) else {
            self.status = StatusLine {
                text: "no history sample selected".to_owned(),
                is_error: true,
            };
            return Ok(AppAction::None);
        };
        let snapshot_ts = sample.timestamp.format("%Y-%m-%dT%H:%M:%SZ").to_string();
        let label = sample.timestamp.format("%Y-%m-%d %H:%M:%S UTC").to_string();
        self.status = StatusLine {
            text: format!("replay @ {label} — Esc to exit"),
            is_error: false,
        };
        self.replay = Some(ReplayState {
            snapshot_ts,
            label,
            return_to_audit: true,
        });
        self.screen = Screen::Main;
        self.reload_selected_team()?;
        Ok(AppAction::None)
    }

    /// Clears replay and reloads live data — called from `Esc` on Main
    /// (`return_to_audit` routes back to Audit/History) and from the Main
    /// keymap's `Action::Replay` (Ctrl+R toggles replay off the same way,
    /// per the "wire up the reserved 14C binding" ask — HISTORY-tab `r`
    /// remains the sole *entry* point, this is only ever an exit).
    pub(crate) fn exit_replay(&mut self) -> Result<()> {
        let Some(state) = self.replay.take() else {
            return Ok(());
        };
        self.reload_selected_team()?;
        if state.return_to_audit {
            self.screen = Screen::Audit;
            self.audit_tab = AuditTab::History;
        }
        self.status = StatusLine {
            text: "replay ended".to_owned(),
            is_error: false,
        };
        Ok(())
    }

    pub fn export_audit_report(&mut self) -> Result<()> {
        let report = self
            .audit_report
            .as_ref()
            .context("audit未取得です。Rでrefreshしてください")?;
        let stamp = report_stamp(&report.ts)?;
        let path = self
            .paths
            .report_dir
            .join(format!("agmsg-report-{stamp}.md"));
        fs::create_dir_all(&self.paths.report_dir).with_context(|| {
            format!(
                "reportディレクトリを作成できません: {}",
                self.paths.report_dir.display()
            )
        })?;
        let markdown = build_markdown_for_window(
            report,
            &self.pair_matrices,
            &self.zombies,
            &self.stale_unreads,
            self.audit_pair_window_days,
        );
        fs::write(&path, markdown)
            .with_context(|| format!("reportを書き込めません: {}", path.display()))?;
        self.status = StatusLine {
            text: format!("exported: {}", path.display()),
            is_error: false,
        };
        Ok(())
    }

    pub(crate) fn open_agents(&mut self) {
        self.screen = Screen::Agents;
        self.agent_modal = None;
        if let Err(error) = self.reload_agents() {
            self.set_error(&error);
        }
    }

    /// Shared by the Agents screen `n` handler and the Phase 8.5 MEMBER-pane
    /// `n` shortcut — both just need a default team index to seed the wizard.
    pub(crate) fn open_spawn_modal(&mut self, team_index: usize) {
        self.agent_modal = Some(AgentModal::Spawn(SpawnModalState::new(team_index)));
    }

    /// Shared by the Agents screen `R` handler and the Phase 8.5 MEMBER-pane
    /// `R` shortcut — both just need a resolved rename target.
    pub(crate) fn open_rename_modal(&mut self, target: AgentIdentitySummary) {
        let self_rename = self.current_identity.as_deref() == Some(&target.name);
        self.agent_modal = Some(AgentModal::Rename {
            target,
            input: String::new(),
            confirming: false,
            self_rename,
        });
    }

    /// Phase 8.5: `n` from the MEMBER pane opens the same spawn wizard as
    /// the Agents screen, defaulting the team to whatever team the MEMBER
    /// pane is currently showing (falls back to the prior agents-screen team
    /// if the MEMBER-pane team has no agent-inventory entry yet, e.g. a
    /// brand new team dir). No member needs to be selected — only the team
    /// default is required.
    pub(crate) fn open_agents_spawn_from_members(&mut self) {
        self.screen = Screen::Agents;
        self.agent_modal = None;
        if let Err(error) = self.reload_agents() {
            self.set_error(&error);
            return;
        }
        self.agent_focus = AgentFocus::Teams;
        let team_index = self
            .selected_team_name()
            .and_then(|name| self.agent_teams.iter().position(|team| team.name == name))
            .unwrap_or(self.agent_team_index);
        self.agent_team_index = team_index;
        self.open_spawn_modal(team_index);
    }

    /// Phase 8.5: `R` from the MEMBER pane opens the same rename modal as
    /// the Agents screen `R` handler, pre-resolved to the currently
    /// selected member (matched by name within the MEMBER pane's team).
    /// No-op if no member is selected or the member isn't a known agent
    /// identity (e.g. a human/legacy sender with no team/config.json entry).
    pub(crate) fn open_agents_rename_from_members(&mut self) {
        let Some(member) = self.members.get(self.selected_member).cloned() else {
            self.status = validation_status("no member selected".to_owned());
            return;
        };
        self.screen = Screen::Agents;
        self.agent_modal = None;
        if let Err(error) = self.reload_agents() {
            self.set_error(&error);
            return;
        }
        let Some(team_name) = self.selected_team_name().map(str::to_owned) else {
            return;
        };
        let Some(team_index) = self
            .agent_teams
            .iter()
            .position(|team| team.name == team_name)
        else {
            self.status = StatusLine {
                text: "team情報が見つかりません".to_owned(),
                is_error: true,
            };
            return;
        };
        self.agent_team_index = team_index;
        self.agent_focus = AgentFocus::Identities;
        let Some(identity_index) = self.agent_teams[team_index]
            .identities
            .iter()
            .position(|identity| identity.name == member.name)
        else {
            self.status = StatusLine {
                text: format!("{} はagent identityとして未登録です", member.name),
                is_error: true,
            };
            return;
        };
        self.agent_identity_index = identity_index;
        let target = self.agent_teams[team_index].identities[identity_index].clone();
        self.open_rename_modal(target);
    }

    /// `L` from Teams focus. `leave.sh` only needs `<team> <agent>`, so
    /// `AGMSG_IDENTITY` is a convenience default, not a requirement: when set
    /// and registered in the selected team it's used as before, otherwise we
    /// fall back to the team's first identity so the modal always opens.
    pub(crate) fn open_leave_modal_from_team_focus(&mut self) {
        let Some(team) = self.selected_agent_team() else {
            return;
        };
        let team_name = team.name.clone();
        if let Some(identity) = self.current_identity.clone() {
            let registered = team.identities.iter().any(|row| row.name == identity);
            if !registered {
                self.status = StatusLine {
                    text: format!("{identity} is not registered in {team_name}"),
                    is_error: true,
                };
                return;
            }
            self.open_leave_modal(team_name, identity);
            return;
        }
        let Some(agent) = team.identities.first().map(|row| row.name.clone()) else {
            self.status = StatusLine {
                text: format!("{team_name} has no identities to leave"),
                is_error: true,
            };
            return;
        };
        self.open_leave_modal(team_name, agent);
    }

    /// `L` from Identities focus: leave whichever identity row is under the
    /// cursor. This is the common case (no `AGMSG_IDENTITY` juggling needed)
    /// and previously did nothing at all.
    pub(crate) fn open_leave_modal_from_identity_focus(&mut self) {
        let Some(team) = self.selected_agent_team().map(|team| team.name.clone()) else {
            return;
        };
        let Some(agent) = self.selected_agent_identity().map(|row| row.name.clone()) else {
            self.status = StatusLine {
                text: "select an identity row to leave, or focus a team".to_owned(),
                is_error: true,
            };
            return;
        };
        self.open_leave_modal(team, agent);
    }

    fn open_leave_modal(&mut self, team: String, agent: String) {
        self.agent_modal = Some(AgentModal::Leave {
            team,
            agent,
            confirm: String::new(),
        });
    }

    pub(crate) fn open_health(&mut self) -> AppAction {
        self.screen = Screen::Health;
        if self.launchagent.is_none() {
            self.refresh_launchagent();
        }
        if self.health_snapshot.is_none() {
            self.request_health_refresh()
        } else {
            AppAction::None
        }
    }

    /// `L` on the Health screen: loads the LaunchAgent if unloaded, unloads
    /// it if loaded, then re-probes so the row reflects the *actual*
    /// resulting state rather than trusting the toggle command's own exit
    /// code (a `launchctl load` on an already-loaded agent still exits 0).
    pub(crate) fn toggle_launchagent(&mut self) {
        let Some(status) = self.launchagent.as_ref() else {
            self.refresh_launchagent();
            return;
        };
        match status.state {
            launchagent::LaState::Missing => {
                self.status = StatusLine {
                    text: format!("{}: plist not found", launchagent::AUDIT_DAILY_LABEL),
                    is_error: true,
                };
                return;
            }
            launchagent::LaState::Unsupported => {
                self.status = StatusLine {
                    text: "LaunchAgent control: unsupported on this OS".to_owned(),
                    is_error: true,
                };
                return;
            }
            launchagent::LaState::Loaded { .. } | launchagent::LaState::Unloaded => {}
        }
        let currently_loaded = status.is_loaded();
        let plist_path = launchagent::default_plist_path(launchagent::AUDIT_DAILY_LABEL);
        match launchagent::toggle(
            self.launchagent_runner.as_ref(),
            &plist_path,
            currently_loaded,
        ) {
            Ok(outcome) if outcome.success => {
                self.refresh_launchagent();
                let verb = if currently_loaded {
                    "unloaded"
                } else {
                    "loaded"
                };
                self.status = StatusLine {
                    text: format!("{} {verb}", launchagent::AUDIT_DAILY_LABEL),
                    is_error: false,
                };
            }
            Ok(outcome) => {
                self.status = StatusLine {
                    text: format!(
                        "launchctl failed: {}",
                        if outcome.stderr.is_empty() {
                            "unknown error"
                        } else {
                            outcome.stderr.as_str()
                        }
                    ),
                    is_error: true,
                };
            }
            Err(error) => {
                self.status = StatusLine {
                    text: format!("launchctl failed: {error}"),
                    is_error: true,
                };
            }
        }
    }

    pub(crate) fn open_audit(&mut self) -> Result<AppAction> {
        self.screen = Screen::Audit;
        self.refresh_audit_insights()?;
        if self.audit_report.is_none() {
            Ok(self.request_audit_refresh())
        } else {
            Ok(AppAction::None)
        }
    }

    pub(crate) fn open_bulk_filter(&mut self) -> Result<()> {
        let messages = self.database.all_messages()?;
        self.bulk_filter = Some(BulkFilterState::new(messages, chrono::Utc::now()));
        self.bulk_modal = None;
        self.bulk_operation = None;
        self.bulk_cancel = None;
        self.screen = Screen::BulkFilter;
        self.status = StatusLine {
            text: "bulk filter loaded".to_owned(),
            is_error: false,
        };
        Ok(())
    }

    pub fn export_bulk_filter(&mut self, format: ExportFormat) -> Result<()> {
        let filter = self
            .bulk_filter
            .as_ref()
            .context("bulk filter is not loaded")?;
        let messages = filter.messages().cloned().collect::<Vec<_>>();
        anyhow::ensure!(!messages.is_empty(), "filter has no results");
        let path = export_bulk_messages(
            &self.paths.report_dir,
            &messages,
            format,
            chrono::Utc::now(),
        )?;
        self.status = StatusLine {
            text: format!("exported: {}", path.display()),
            is_error: false,
        };
        Ok(())
    }

    pub(crate) fn open_bulk_reset_preview(&mut self) {
        if let Some(operation) = &self.bulk_operation
            && !matches!(operation.state, BulkRunState::Complete { .. })
        {
            self.status = validation_status("bulk operation already running".to_owned());
            return;
        }
        if self.agent_teams.is_empty()
            && let Err(error) = self.reload_agents()
        {
            self.set_error(&error);
            return;
        }
        let candidates = self
            .zombies
            .iter()
            .map(|row| (row.team.clone(), row.agent.clone()))
            .chain(
                self.stale_unreads
                    .iter()
                    .map(|row| (row.team.clone(), row.to_agent.clone())),
            )
            .collect::<HashSet<_>>();
        let mut seen = HashSet::new();
        let targets = self
            .agent_teams
            .iter()
            .flat_map(|team| &team.identities)
            .filter(|identity| candidates.contains(&(identity.team.clone(), identity.name.clone())))
            .filter(|identity| self.current_identity.as_deref() != Some(&identity.name))
            .filter(|identity| {
                seen.insert((
                    identity.team.clone(),
                    identity.name.clone(),
                    identity.agent_type.clone(),
                    identity.project.clone(),
                ))
            })
            .map(|identity| {
                BulkTarget::Reset(ResetTarget {
                    team: identity.team.clone(),
                    agent: identity.name.clone(),
                    agent_type: identity.agent_type.clone(),
                    project: identity.project.clone(),
                })
            })
            .collect::<Vec<_>>();
        if targets.is_empty() {
            self.status = validation_status("no resettable stale/zombie identities".to_owned());
            return;
        }
        self.bulk_operation = None;
        self.bulk_cancel = None;
        self.bulk_modal = Some(BulkModal::Preview {
            kind: BulkKind::Reset,
            targets,
            confirm: String::new(),
            scroll: 0,
        });
    }

    pub(crate) fn open_bulk_rename_wizard(&mut self) {
        if self.agent_teams.is_empty()
            && let Err(error) = self.reload_agents()
        {
            self.set_error(&error);
            return;
        }
        let targets = naming_violations(&self.agent_teams);
        if targets.is_empty() {
            self.status = StatusLine {
                text: "no naming violations".to_owned(),
                is_error: false,
            };
            return;
        }
        self.bulk_operation = None;
        self.bulk_cancel = None;
        self.bulk_modal = Some(BulkModal::RenameEdit {
            targets,
            selected: 0,
            editing: false,
        });
    }

    pub(crate) fn open_despawn_preview(&mut self) {
        if self.agent_focus != AgentFocus::Identities {
            self.status = validation_status(
                "D: switch to identity focus (Tab) and select a target".to_owned(),
            );
            return;
        }
        let Some(identity) = self.selected_agent_identity().cloned() else {
            self.status = validation_status("no identity selected".to_owned());
            return;
        };
        let from = self
            .current_identity
            .as_ref()
            .filter(|name| {
                name.as_str() != identity.name
                    && self.selected_agent_team().is_some_and(|team| {
                        team.identities.iter().any(|row| row.name == name.as_str())
                    })
            })
            .cloned()
            .or_else(|| {
                self.selected_agent_team().and_then(|team| {
                    team.identities
                        .iter()
                        .find(|row| row.name != identity.name)
                        .map(|row| row.name.clone())
                })
            })
            .unwrap_or_else(|| identity.name.clone());
        self.bulk_operation = None;
        self.bulk_cancel = None;
        self.bulk_modal = Some(BulkModal::Preview {
            kind: BulkKind::Despawn,
            targets: vec![BulkTarget::Despawn(DespawnTarget {
                team: identity.team,
                from,
                name: identity.name,
            })],
            confirm: String::new(),
            scroll: 0,
        });
    }

    pub(crate) fn show_reset_command(&mut self) {
        let command = match self.selected_audit_item() {
            Some(AuditSelection::Zombie(zombie)) => {
                Database::agent_registration(&self.paths.teams_dir, &zombie.team, &zombie.agent)
                    .ok()
                    .flatten()
                    .map(|registration| {
                        reset_command_display(
                            &self.paths.scripts_dir,
                            &registration.project,
                            &registration.agent_type,
                            &zombie.agent,
                        )
                    })
            }
            _ => None,
        };
        self.status = StatusLine {
            text: command.unwrap_or_else(|| "D is available for zombie identities".to_owned()),
            is_error: false,
        };
    }

    pub(crate) fn mark_stale_action(&mut self) -> Result<AppAction> {
        if self.in_flight.is_some() {
            self.update_spinner_status();
            return Ok(AppAction::None);
        }
        match self.selected_audit_item() {
            Some(AuditSelection::Stale(stale)) => {
                let team = stale.team.clone();
                let recipient = stale.to_agent.clone();
                let unread_count = self
                    .database
                    .unread_count_for_recipient(&team, &recipient)?;
                Ok(AppAction::MarkRecipient {
                    team,
                    recipient,
                    unread_count,
                })
            }
            _ => {
                self.status = StatusLine {
                    text: "M is available for stale unread messages".to_owned(),
                    is_error: false,
                };
                Ok(AppAction::None)
            }
        }
    }

    pub(crate) fn show_audit_detail(&mut self) {
        self.audit_detail = match self.selected_audit_item() {
            Some(AuditSelection::Zombie(zombie)) => Some(format!(
                "Zombie identity\n\nteam: {}\nagent: {}\nreason: no traffic in {} days\n\nD shows its reset.sh command. B previews and batch-confirms every stale/zombie reset before execution.",
                zombie.team, zombie.agent, ANALYTICS_WINDOW_DAYS
            )),
            Some(AuditSelection::Stale(stale)) => Some(format!(
                "Stale unread #{}\n\nteam: {}\nfrom: {}\nto: {}\ncreated: {}\n\n{}\n\nM delegates read marking to inbox.sh. B includes its recipient in the reset preview when registered.",
                stale.id,
                stale.team,
                stale.from_agent,
                stale.to_agent,
                stale.created_at,
                stale.body
            )),
            None => None,
        };
    }

    /// Shared by Enter (Room focus) and the dedicated `X` key — both mean
    /// "toggle this message's fold state", so they share one code path
    /// instead of two copies of the same threshold check.
    pub(crate) fn toggle_message_fold(&mut self) {
        let Some(message) = self.selected_message() else {
            self.status = validation_status("no message selected".to_owned());
            return;
        };
        if message.body.chars().count() <= FOLD_CHAR_THRESHOLD {
            self.status = StatusLine {
                text: "message too short to fold".to_owned(),
                is_error: false,
            };
            return;
        }
        let team = message.team.clone();
        let id = message.id;
        let expanded = self.expanded_messages.entry(team).or_default();
        if !expanded.remove(&id) {
            expanded.insert(id);
        }
    }

    /// `f`: fold or unfold every foldable message in the currently loaded
    /// team at once, instead of toggling them one at a time with `x`/`X`.
    /// Mirrors `toggle_message_fold`'s per-message logic but decides the
    /// target state up front from whether *any* foldable message in the
    /// team is still collapsed — so one `f` press always converges the
    /// whole list to a single state rather than alternating row-by-row.
    pub(crate) fn toggle_fold_all(&mut self) {
        let Some(team) = self.selected_team_name().map(str::to_owned) else {
            self.status = validation_status("no team selected".to_owned());
            return;
        };
        let foldable_ids: Vec<i64> = self
            .messages
            .iter()
            .filter(|message| message.body.chars().count() > FOLD_CHAR_THRESHOLD)
            .map(|message| message.id)
            .collect();
        if foldable_ids.is_empty() {
            self.status = StatusLine {
                text: "no foldable messages in this team".to_owned(),
                is_error: false,
            };
            return;
        }
        let expanded = self.expanded_messages.entry(team).or_default();
        let any_collapsed = foldable_ids.iter().any(|id| !expanded.contains(id));
        if any_collapsed {
            expanded.extend(foldable_ids.iter().copied());
            self.status = StatusLine {
                text: format!("unfolded {} messages", foldable_ids.len()),
                is_error: false,
            };
        } else {
            for id in &foldable_ids {
                expanded.remove(id);
            }
            self.status = StatusLine {
                text: format!("folded {} messages", foldable_ids.len()),
                is_error: false,
            };
        }
    }

    /// Enter on the MEMBER column: open the composer pre-addressed to the
    /// selected member, defaulting `from` to `current_identity` when it's
    /// present in the roster (falls back to roster[0], same default `c`
    /// already uses for an unset `to`).
    pub(crate) fn open_composer_for_member(&mut self) -> Result<()> {
        if self.replay_blocks_write() {
            return Ok(());
        }
        if self.active_team_is_remote() {
            return Ok(());
        }
        let Some(team) = self.selected_team_name().map(str::to_owned) else {
            return Ok(());
        };
        if self.restore_draft(&team) {
            return Ok(());
        }
        let Some(member) = self.members.get(self.selected_member) else {
            return Ok(());
        };
        let member_name = member.name.clone();
        let roster = Database::load_roster(&self.paths.teams_dir, &team)?;
        if roster.is_empty() {
            self.status = StatusLine {
                text: "selected team has no roster".to_owned(),
                is_error: true,
            };
            return Ok(());
        }
        let to_index = roster
            .iter()
            .position(|name| name == &member_name)
            .unwrap_or(0);
        let from_index = self
            .current_identity
            .as_deref()
            .and_then(|identity| roster.iter().position(|name| name == identity))
            .unwrap_or(0);
        self.composer = Some(ComposerState {
            roster,
            from_index,
            to_index,
            body: String::new(),
            cursor: 0,
        });
        self.screen = Screen::Composer;
        Ok(())
    }

    /// `F` on the MEMBER column: filter the room to messages where the
    /// selected member is sender or recipient. Re-pressing on the same
    /// member clears it — a toggle, not a stack.
    pub(crate) fn toggle_member_filter(&mut self) {
        let Some(member) = self.members.get(self.selected_member) else {
            return;
        };
        let name = member.name.clone();
        if self.member_filter.as_deref() == Some(name.as_str()) {
            self.member_filter = None;
            self.status = StatusLine {
                text: "filter cleared".to_owned(),
                is_error: false,
            };
        } else {
            self.status = StatusLine {
                text: format!("filter: {name}"),
                is_error: false,
            };
            self.member_filter = Some(name);
        }
    }

    /// `M` on the MEMBER column: mark every unread message addressed to the
    /// selected member as read, delegated to inbox.sh like every other
    /// mark-read path in this app (memory: agmsg write-path discipline).
    pub(crate) fn mark_member_action(&mut self) -> Result<AppAction> {
        if self.in_flight.is_some() {
            self.update_spinner_status();
            return Ok(AppAction::None);
        }
        let Some(team) = self.selected_team_name().map(str::to_owned) else {
            self.status = validation_status("no team selected".to_owned());
            return Ok(AppAction::None);
        };
        let Some(member) = self.members.get(self.selected_member) else {
            self.status = validation_status("no member selected".to_owned());
            return Ok(AppAction::None);
        };
        let name = member.name.clone();
        if member.unread_count == 0 {
            self.status = StatusLine {
                text: format!("{name} has no unread"),
                is_error: false,
            };
            return Ok(AppAction::None);
        }
        Ok(AppAction::MarkRecipient {
            team,
            recipient: name,
            unread_count: member.unread_count,
        })
    }

    /// `I` on the MEMBER column: build (or close, if already open) the info
    /// popup. Registration details come from `config.json`; traffic/unread
    /// counts come straight from the DB — same sources `member_summaries`
    /// and `agent_registration` already expose, just assembled for display.
    pub(crate) fn toggle_member_info(&mut self) -> Result<()> {
        if self.member_info.is_some() {
            self.member_info = None;
            return Ok(());
        }
        let Some(team) = self.selected_team_name().map(str::to_owned) else {
            return Ok(());
        };
        let Some(member) = self.members.get(self.selected_member).cloned() else {
            return Ok(());
        };
        let registration =
            Database::agent_registration(&self.paths.teams_dir, &team, &member.name)?;
        let (sent, received) =
            self.database
                .agent_traffic_counts(&team, &member.name, ANALYTICS_WINDOW_DAYS)?;
        let (agent_type, project) = registration
            .map(|registration| (registration.agent_type, registration.project))
            .unwrap_or_else(|| ("-".to_owned(), "-".to_owned()));
        self.member_info = Some(format!(
            "Agent: {}\nCli-type: {}\nProject: {}\nLast seen: {}\nSent (30d): {}\nReceived (30d): {}\nUnread (all-time): {}",
            member.name,
            agent_type,
            project,
            member.last_message_at.as_deref().unwrap_or("-"),
            sent,
            received,
            member.unread_count,
        ));
        Ok(())
    }

    /// L-3: `Enter` on an Identities-focus Agents-screen row. Same
    /// open/close toggle shape as `toggle_member_info`, but the summary is
    /// already fully populated on `AgentIdentitySummary` (it backs the
    /// IDENTITIES list itself), so this needs no extra DB round-trip.
    pub(crate) fn toggle_agent_identity_info(&mut self) -> Result<()> {
        if self.agent_identity_info.is_some() {
            self.agent_identity_info = None;
            return Ok(());
        }
        let Some(identity) = self.selected_agent_identity().cloned() else {
            self.status = validation_status("no identity selected".to_owned());
            return Ok(());
        };
        let run_dir = self
            .paths
            .scripts_dir
            .parent()
            .map(|path| path.join("run"))
            .unwrap_or_else(|| self.paths.scripts_dir.join("../run"));
        let lock = match actas_lock_status(&run_dir, &identity.team, &identity.name) {
            LockStatus::Unlocked => "unlocked".to_owned(),
            LockStatus::Owned(owner) => owner,
            LockStatus::ParseError => "lock parse error".to_owned(),
        };
        self.agent_identity_info = Some(format!(
            "Agent: {}\nTeam: {}\nCli-type: {}\nProject: {}\nActas lock: {}\nLast seen: {}\nSent (30d): {}\nReceived (30d): {}",
            identity.name,
            identity.team,
            identity.agent_type,
            identity.project,
            lock,
            identity.last_seen_at.as_deref().unwrap_or("-"),
            identity.sent_30d,
            identity.received_30d,
        ));
        Ok(())
    }

    pub(crate) fn open_composer(&mut self) -> Result<()> {
        if self.replay_blocks_write() {
            return Ok(());
        }
        if self.active_team_is_remote() {
            return Ok(());
        }
        let Some(team) = self.selected_team_name().map(str::to_owned) else {
            return Ok(());
        };
        if self.restore_draft(&team) {
            return Ok(());
        }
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
        // M-3: this used to hardcode `from_index: 0`, so `c` silently sent as
        // roster[0] even when AGMSG_IDENTITY named a different registered
        // agent — a from-spoofing footgun that open_composer_for_member
        // (the MEMBER-pane Enter path) never had. Same resolution both ways
        // now; when it can't resolve to the current identity, say so instead
        // of leaving the mismatch invisible.
        let from_index = self
            .current_identity
            .as_deref()
            .and_then(|identity| roster.iter().position(|name| name == identity));
        if from_index.is_none() {
            self.status = StatusLine {
                text: format!(
                    "sending as {} (AGMSG_IDENTITY not set or not in roster)",
                    roster[0]
                ),
                is_error: false,
            };
        }
        self.composer = Some(ComposerState {
            roster,
            from_index: from_index.unwrap_or(0),
            to_index,
            body: String::new(),
            cursor: 0,
        });
        self.screen = Screen::Composer;
        Ok(())
    }

    pub(crate) fn mark_selected_action(&mut self) -> Result<AppAction> {
        if self.in_flight.is_some() {
            self.update_spinner_status();
            return Ok(AppAction::None);
        }
        if self.active_team_is_remote() {
            return Ok(AppAction::None);
        }
        let Some(message) = self.selected_message() else {
            self.status = validation_status("no message selected".to_owned());
            return Ok(AppAction::None);
        };
        if message.read_at.is_some() {
            self.status = StatusLine {
                text: "message is already read".to_owned(),
                is_error: false,
            };
            return Ok(AppAction::None);
        }
        let team = message.team.clone();
        let recipient = message.to_agent.clone();
        let unread_count = self
            .database
            .unread_count_for_recipient(&team, &recipient)?;
        Ok(AppAction::MarkRecipient {
            team,
            recipient,
            unread_count,
        })
    }

    pub(crate) fn mark_team_action(&mut self) -> Result<AppAction> {
        if self.in_flight.is_some() {
            self.update_spinner_status();
            return Ok(AppAction::None);
        }
        if self.active_team_is_remote() {
            return Ok(AppAction::None);
        }
        let Some(team) = self.selected_team_name().map(str::to_owned) else {
            self.status = validation_status("no team selected".to_owned());
            return Ok(AppAction::None);
        };
        let unread_count = self
            .teams
            .get(self.selected_team)
            .map(|summary| summary.unread_count)
            .unwrap_or_default();
        Ok(AppAction::MarkTeam {
            recipients: self.database.unread_recipients(&team)?,
            team,
            unread_count,
        })
    }

    /// `Ctrl+S` on Main (keymap action `split`): turns split view on if it's
    /// off, off if it's on. Entering split seeds the second pane from the
    /// next team in the list (wrapping; the same team again if only one
    /// team is configured — degenerate but not refused, since a single-team
    /// install has nothing better to show side-by-side).
    pub(crate) fn toggle_split(&mut self) -> Result<()> {
        match self.split {
            SplitMode::Off => {
                if self.term_area.height < MIN_SPLIT_HEIGHT {
                    self.status = StatusLine {
                        text: "terminal too small for split".to_owned(),
                        is_error: true,
                    };
                    return Ok(());
                }
                let second_index = if self.teams.len() > 1 {
                    (self.selected_team + 1) % self.teams.len()
                } else {
                    self.selected_team
                };
                let second = self.build_pane_state(second_index)?;
                self.split = SplitMode::Split {
                    second,
                    active: PaneIdx::First,
                };
                self.status = StatusLine {
                    text: "split view on (Tab switches pane, Esc/Ctrl+S exits)".to_owned(),
                    is_error: false,
                };
            }
            SplitMode::Split { .. } => self.exit_split(),
        }
        Ok(())
    }

    /// `self`'s fields already hold the active pane's data (see
    /// `swap_active_pane`), so exiting split is just dropping `second` —
    /// the resulting single-pane view is "whichever team the active pane
    /// was showing", satisfying the 14A spec's Esc/Ctrl+S-exit contract
    /// with no field copy.
    pub(crate) fn exit_split(&mut self) {
        self.split = SplitMode::Off;
        self.status = StatusLine {
            text: "split view off".to_owned(),
            is_error: false,
        };
    }
}
