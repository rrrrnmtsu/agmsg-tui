//! 非同期処理の完了ハンドラ。外部コマンドやDBの結果を状態へ畳み込む。

use super::*;

impl App {
    pub fn receive_new_messages(&mut self, messages: Vec<Message>) -> Result<()> {
        // Phase 14E: a frozen replay view must stay frozen — live arrivals
        // would otherwise silently mutate the "as of" snapshot the user is
        // looking at out from under them. The poller keeps running (so
        // `last_seen_id` doesn't fall behind and flood in on exit); this is
        // just where the results get dropped instead of applied.
        if messages.is_empty() || self.replay.is_some() {
            return Ok(());
        }
        let was_following = self.messages.is_empty()
            || self.selected_message == self.messages.len().saturating_sub(1);
        let selected_team = self.selected_team_name().map(str::to_owned);
        let mut relevant_count = 0usize;
        let mut latest_relevant: Option<Message> = None;
        for message in &messages {
            let matches_selected_team = selected_team.as_deref() == Some(message.team.as_str());
            if matches_selected_team
                && !self
                    .messages
                    .iter()
                    .any(|existing| existing.id == message.id)
            {
                self.messages.push(message.clone());
            }
            // Only the currently selected team's unread traffic should ring/
            // pop a notification — otherwise every background team's chatter
            // would fire alerts the user isn't looking at.
            if matches_selected_team && message.read_at.is_none() {
                relevant_count += 1;
                latest_relevant = Some(message.clone());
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
        self.notify_for_arrivals(relevant_count, latest_relevant, Instant::now());
        Ok(())
    }

    pub fn complete_send(&mut self, result: &CommandResult) -> Result<()> {
        if result.success {
            if let Some(team) = self.selected_team_name().map(str::to_owned) {
                self.drafts.remove(&team);
            }
            self.screen = Screen::Main;
            self.composer = None;
            self.mark_state_changed();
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

    pub fn complete_mark_read(
        &mut self,
        result: &CommandResult,
        label: &str,
        unread_count: usize,
    ) -> Result<()> {
        self.refresh_team_summaries()?;
        self.reload_selected_team()?;
        if self.screen == Screen::Audit {
            self.refresh_audit_analytics()?;
        }
        if result.success {
            self.status = StatusLine {
                text: format!("marked read: all for {label} ({unread_count} msgs)"),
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

    pub fn complete_audit(&mut self, result: &CommandResult) -> Result<()> {
        self.audit_loading = false;
        if !result.success {
            self.status = StatusLine {
                text: if result.stderr.is_empty() {
                    format!("agmsg-audit failed (exit {:?})", result.exit_code)
                } else {
                    result.stderr.clone()
                },
                is_error: true,
            };
            return Ok(());
        }
        self.audit_report = Some(parse_audit_stdout(&result.stdout)?);
        self.refresh_audit_insights()?;
        self.refresh_audit_analytics()?;
        self.audit_detail = None;
        self.status = StatusLine {
            text: if result.stderr.is_empty() {
                "audit refreshed".to_owned()
            } else {
                format!("audit refreshed; warning: {}", result.stderr)
            },
            is_error: false,
        };
        Ok(())
    }

    pub fn complete_audit_error(&mut self, message: String) {
        self.audit_loading = false;
        self.status = StatusLine {
            text: message,
            is_error: true,
        };
    }

    pub fn complete_health(&mut self, snapshot: HealthSnapshot) {
        self.health_loading = false;
        self.health_team_index = self
            .health_team_index
            .min(snapshot.teams.len().saturating_sub(1));
        self.health_snapshot = Some(snapshot);
        self.status = StatusLine {
            text: "health refreshed".to_owned(),
            is_error: false,
        };
    }

    pub fn complete_health_error(&mut self, message: String) {
        self.health_loading = false;
        self.status = StatusLine {
            text: message,
            is_error: true,
        };
    }

    /// L-4: `pbcopy` failing used to be swallowed inside `clipboard::yank`
    /// (OSC 52 alone was treated as success), so a broken clipboard bridge
    /// left the user thinking the copy worked. When `pbcopy` fails we still
    /// keep the OSC 52 escape sequence (some terminals honor it), but also
    /// persist the body to disk and say so, instead of claiming "yanked".
    pub fn complete_yank_fallback(&mut self, body: &str) {
        let path = self
            .paths
            .report_dir
            .join("agmsg-tui-clipboard-fallback.txt");
        match fs::create_dir_all(&self.paths.report_dir).and_then(|()| fs::write(&path, body)) {
            Ok(()) => {
                self.status = StatusLine {
                    text: format!(
                        "clipboard unavailable, message logged to {}",
                        path.display()
                    ),
                    is_error: false,
                };
            }
            Err(error) => {
                self.status = StatusLine {
                    text: format!("clipboard unavailable and fallback log failed: {error}"),
                    is_error: true,
                };
            }
        }
    }

    pub fn complete_agent_operation(
        &mut self,
        operation: &AgentOperation,
        result: &CommandResult,
    ) -> Result<()> {
        self.refresh_after_agent_operation()?;
        if !result.success {
            let detail = command_failure_detail(result);
            if let AgentOperation::Join {
                team,
                agent,
                agent_type,
                project,
            } = operation
                && detail.contains("was renamed to")
            {
                self.agent_modal = Some(AgentModal::JoinForce {
                    team: team.clone(),
                    agent: agent.clone(),
                    agent_type: agent_type.clone(),
                    project: project.clone(),
                });
            }
            self.status = StatusLine {
                text: detail,
                is_error: true,
            };
            return Ok(());
        }

        if matches!(operation, AgentOperation::Reset { .. })
            && result.stdout.contains("No registrations removed.")
        {
            self.status = StatusLine {
                text: "⚠ No registrations removed.".to_owned(),
                is_error: false,
            };
            return Ok(());
        }

        self.status = match operation {
            AgentOperation::Spawn { .. } => StatusLine {
                text: "spawned --no-wait; agent is starting in another pane/window".to_owned(),
                is_error: false,
            },
            AgentOperation::Rename {
                new,
                self_rename: true,
                ..
            } => {
                self.agent_restart_needed = Some(new.clone());
                StatusLine {
                    text: "renamed; bridge restart required".to_owned(),
                    is_error: false,
                }
            }
            AgentOperation::RenameTeam { .. } => StatusLine {
                text: "⚠ renamed team; members in other projects must rerun whoami".to_owned(),
                is_error: false,
            },
            _ => StatusLine {
                text: if result.stdout.is_empty() {
                    "agent operation completed".to_owned()
                } else {
                    result.stdout.clone()
                },
                is_error: false,
            },
        };
        Ok(())
    }

    pub fn complete_agent_error(&mut self, error: &anyhow::Error) {
        let refresh_error = self.refresh_after_agent_operation().err();
        self.status = StatusLine {
            text: refresh_error
                .map(|refresh| format!("{error}; reload failed: {refresh}"))
                .unwrap_or_else(|| error.to_string()),
            is_error: true,
        };
    }

    pub fn complete_bulk_target(
        &mut self,
        target: BulkTarget,
        result: Result<CommandResult, String>,
    ) -> Result<AppAction> {
        let cancel_requested = self
            .bulk_operation
            .as_ref()
            .is_some_and(|operation| operation.cancel_requested);
        let succeeded = result.as_ref().is_ok_and(|result| result.success);
        if cancel_requested {
            if succeeded {
                let result = result.as_ref().expect("checked above");
                if let Some(operation) = self.bulk_operation.as_mut() {
                    operation.record_success(target, result);
                }
            } else if let Some(operation) = self.bulk_operation.as_mut() {
                operation.record_cancelled(target);
            }
            self.finish_bulk_operation(true)?;
            return Ok(AppAction::None);
        }
        if succeeded {
            let result = result.as_ref().expect("checked above");
            if let Some(operation) = self.bulk_operation.as_mut() {
                operation.record_success(target, result);
            }
        } else {
            let detail = match result {
                Ok(result) => command_failure_detail(&result),
                Err(error) => error,
            };
            if let Some(operation) = self.bulk_operation.as_mut() {
                operation.record_failure(target, detail.clone());
            }
            self.status = StatusLine {
                text: detail,
                is_error: true,
            };
            return Ok(AppAction::None);
        }

        self.next_bulk_action_or_finish(false)
    }

    /// Applies one background fetch outcome (Phase 14B scheduler event,
    /// drained in `main.rs`'s event loop the same way `complete_audit`/
    /// `complete_health` drain their channels) and refreshes the team list
    /// so a newly-successful snapshot's teams appear without waiting for
    /// the next unrelated redraw trigger.
    pub fn complete_host_fetch(&mut self, outcome: remote::HostFetchOutcome) -> Result<()> {
        let remote_dir = self.paths.remote_dir.clone();
        if let Some(host) = self
            .hosts
            .iter_mut()
            .find(|host| host.config.name == outcome.name)
        {
            host.apply_outcome(&outcome, &remote_dir);
        }
        self.refresh_team_summaries()
    }
}
