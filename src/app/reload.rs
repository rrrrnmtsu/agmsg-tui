//! データの再取得と状態への反映。

use super::*;

impl App {
    pub(crate) fn update_spinner_status(&mut self) {
        const FRAMES: [char; 4] = ['|', '/', '-', '\\'];
        if let Some(operation) = self.in_flight {
            self.status = StatusLine {
                text: format!(
                    "{}... {}",
                    operation.status_label(),
                    FRAMES[self.spinner_frame]
                ),
                is_error: false,
            };
        }
    }

    pub(crate) fn refresh_after_agent_operation(&mut self) -> Result<()> {
        self.refresh_team_summaries()?;
        self.reload_selected_team()?;
        self.reload_agents()?;
        Ok(())
    }

    pub(crate) fn reload_agents(&mut self) -> Result<()> {
        let selected_team = self.selected_agent_team().map(|team| team.name.clone());
        let selected_identity = self.selected_agent_identity().map(|identity| {
            (
                identity.name.clone(),
                identity.agent_type.clone(),
                identity.project.clone(),
            )
        });
        self.agent_teams = self.database.agent_inventory(&self.paths.teams_dir)?;
        self.agent_team_index = selected_team
            .as_deref()
            .and_then(|name| self.agent_teams.iter().position(|team| team.name == name))
            .unwrap_or_else(|| {
                self.agent_team_index
                    .min(self.agent_teams.len().saturating_sub(1))
            });
        self.agent_identity_index = selected_identity
            .as_ref()
            .and_then(|(name, agent_type, project)| {
                self.selected_agent_team().and_then(|team| {
                    team.identities.iter().position(|identity| {
                        &identity.name == name
                            && &identity.agent_type == agent_type
                            && &identity.project == project
                    })
                })
            })
            .unwrap_or_else(|| {
                self.agent_identity_index.min(
                    self.selected_agent_team()
                        .map(|team| team.identities.len().saturating_sub(1))
                        .unwrap_or_default(),
                )
            });
        Ok(())
    }

    /// Probes `com.remma.agmsg-audit-daily`'s current state (loaded/
    /// unloaded/missing/unsupported + next-run) via the injected
    /// `launchagent_runner` and stores it on `self.launchagent`. Synchronous
    /// (unlike `request_health_refresh`'s channel-based async pattern):
    /// `launchctl list` + `plutil -convert json` are two short-lived local
    /// subprocess calls, not the kind of open-ended I/O (remote scripts,
    /// audit runs) the async `AppAction` pipeline exists to keep off the
    /// input-handling path for.
    pub(crate) fn refresh_launchagent(&mut self) {
        let plist_path = launchagent::default_plist_path(launchagent::AUDIT_DAILY_LABEL);
        self.launchagent = Some(launchagent::probe(
            self.launchagent_runner.as_ref(),
            launchagent::AUDIT_DAILY_LABEL,
            &plist_path,
        ));
    }

    pub(crate) fn refresh_audit_analytics(&mut self) -> Result<()> {
        self.pair_matrices = self.database.pair_matrices(self.audit_pair_window_days)?;
        self.zombies = self
            .database
            .zombie_identities(&self.paths.teams_dir, ANALYTICS_WINDOW_DAYS)?;
        self.stale_unreads = self.database.stale_unreads(STALE_UNREAD_DAYS)?;
        self.audit_team_index = self
            .audit_team_index
            .min(self.pair_matrices.len().saturating_sub(1));
        self.audit_selected = self
            .audit_selected
            .min(self.audit_item_count().saturating_sub(1));
        Ok(())
    }

    pub(crate) fn refresh_audit_insights(&mut self) -> Result<()> {
        self.audit_history = read_audit_history(&self.paths.audit_history)?;
        self.audit_history_selected = self
            .audit_history_selected
            .min(self.audit_history.len().saturating_sub(1));
        self.body_size_distribution = self.database.body_size_distribution()?;
        Ok(())
    }

    pub(crate) fn load_older_history(&mut self) -> Result<()> {
        let Some(team) = self.selected_team_name().map(str::to_owned) else {
            return Ok(());
        };
        let Some(database) = self.database_for_host(&self.active_team_host) else {
            return Ok(()); // remote host has no snapshot yet
        };
        let before_id = self.messages.first().map(|message| message.id);
        let page =
            database.history_as_of(&team, before_id, HISTORY_PAGE_SIZE, self.data_as_of())?;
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

    pub(crate) fn refresh_team_summaries(&mut self) -> Result<()> {
        // Track selection by (name, host) rather than name alone — once
        // remote hosts are configured, two teams can share a bare name
        // across hosts and a name-only lookup would risk re-selecting the
        // wrong one after a refresh.
        let selected = self
            .teams
            .get(self.selected_team)
            .map(|team| (team.name.clone(), team.host.clone()));
        self.teams = self.merged_team_summaries()?;
        if let Some((name, host)) = selected
            && let Some(index) = self
                .teams
                .iter()
                .position(|team| team.name == name && team.host == host)
        {
            self.selected_team = index;
        }
        self.selected_team = self.selected_team.min(self.teams.len().saturating_sub(1));
        Ok(())
    }

    pub(crate) fn refresh_members(&mut self) -> Result<()> {
        let Some(team) = self.selected_team_name().map(str::to_owned) else {
            self.members.clear();
            self.selected_member = 0;
            return Ok(());
        };
        if self.active_team_host != LOCAL_HOST {
            // Remote hosts have no local roster (config.json) mirror —
            // non-goal per the 14B plan doc. Message history still loads
            // (below, in reload_selected_team); only the MEMBER pane is
            // empty for a remote team.
            self.members.clear();
            self.selected_member = 0;
            return Ok(());
        }
        self.members = self.database.member_summaries_as_of(
            &self.paths.teams_dir,
            &team,
            self.data_as_of(),
        )?;
        self.selected_member = self
            .selected_member
            .min(self.members.len().saturating_sub(1));
        Ok(())
    }

    pub(crate) fn reload_selected_team(&mut self) -> Result<()> {
        let selected = self.teams.get(self.selected_team);
        self.active_team = selected.map(|team| team.name.clone());
        self.active_team_host = selected
            .map(|team| team.host.clone())
            .unwrap_or_else(|| LOCAL_HOST.to_owned());
        self.refresh_members()?;
        let Some(team) = self.selected_team_name().map(str::to_owned) else {
            self.messages.clear();
            self.selected_message = 0;
            self.has_more_history = false;
            return Ok(());
        };
        let Some(database) = self.database_for_host(&self.active_team_host) else {
            self.messages.clear();
            self.selected_message = 0;
            self.has_more_history = false;
            self.status = StatusLine {
                text: format!("host '{}' snapshot not ready yet", self.active_team_host),
                is_error: true,
            };
            return Ok(());
        };
        let page = database.history_as_of(&team, None, HISTORY_PAGE_SIZE, self.data_as_of())?;
        self.messages = page.messages;
        self.has_more_history = page.has_more;
        self.selected_message = self.messages.len().saturating_sub(1);
        Ok(())
    }

    pub(crate) fn load_database_search_matches(&mut self) -> Result<()> {
        let Some(team) = self.selected_team_name().map(str::to_owned) else {
            return Ok(());
        };
        let Some(query) = self.search_query.as_deref() else {
            return Ok(());
        };
        let target_id =
            self.database
                .first_search_match_id(&team, query, self.member_filter.as_deref())?;
        let Some(target_id) = target_id else {
            return Ok(());
        };
        while self.has_more_history && !self.messages.iter().any(|message| message.id == target_id)
        {
            let previous_len = self.messages.len();
            self.load_older_history()?;
            if self.messages.len() == previous_len {
                break;
            }
        }
        Ok(())
    }

    pub(crate) fn update_search_status(&mut self) {
        let query = self.search_query.as_deref().unwrap_or_default();
        let has_match = query.is_empty()
            || self
                .messages
                .iter()
                .any(|message| self.message_matches_filters(message));
        self.status = StatusLine {
            text: if has_match {
                format!("search: {query}_")
            } else {
                format!("no match: {query}")
            },
            is_error: !has_match,
        };
    }

    pub(crate) fn update_match_status(&mut self) {
        let Some(query) = self.search_query.as_deref() else {
            return;
        };
        let matches: Vec<usize> = self
            .messages
            .iter()
            .enumerate()
            .filter_map(|(index, message)| self.message_matches_filters(message).then_some(index))
            .collect();
        let position = matches
            .iter()
            .position(|&index| index == self.selected_message)
            .unwrap_or_default();
        self.status = StatusLine {
            text: format!("match {}/{}: {query}", position + 1, matches.len()),
            is_error: false,
        };
    }
}
