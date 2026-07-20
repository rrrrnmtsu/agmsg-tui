use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use tokio::time::{Instant, Interval, MissedTickBehavior, interval_at, timeout};

use crate::db::{Database, Message};

pub struct LivePoller {
    interval: Interval,
    last_seen_id: i64,
}

impl LivePoller {
    pub fn new(last_seen_id: i64) -> Self {
        let period = Duration::from_secs(1);
        let mut interval = interval_at(Instant::now() + period, period);
        interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
        Self {
            interval,
            last_seen_id,
        }
    }

    pub async fn poll_if_due(
        &mut self,
        database: &Database,
        teams_dir: &Path,
    ) -> Result<Option<Vec<Message>>> {
        if timeout(Duration::from_millis(1), self.interval.tick())
            .await
            .is_err()
        {
            return Ok(None);
        }

        let mut messages = Vec::new();
        for team in database.team_names(teams_dir)? {
            messages.extend(database.new_messages_for_team(&team, self.last_seen_id)?);
        }
        messages.sort_by_key(|message| message.id);
        if let Some(last) = messages.last() {
            self.last_seen_id = last.id;
        }
        Ok(Some(messages))
    }
}
