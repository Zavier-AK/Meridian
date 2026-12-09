//! Watchers, run from the engine: one pass finds what's new, keeps it, and starts what
//! may start by itself. See [`crate::watch`] for what is watched.

use super::*;
use crate::watch::{self, Action, Finding, FindingState, WatchConfig, WatchState};
use serde::Serialize;

/// What a pass, or a Start, needs the caller to do: a message for the head agent, which
/// the engine doesn't own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HeadDelivery {
    pub finding_id: String,
    pub text: String,
}

/// The watchers' state for Settings and the inbox.
#[derive(Debug, Clone, Serialize)]
pub struct WatchStatus {
    pub config: WatchConfig,
    pub findings: Vec<Finding>,
    pub last_poll: i64,
    pub note: Option<String>,
}

impl Harness {
    fn watch_root(&self) -> std::path::PathBuf {
        self.workspaces.project_root().to_path_buf()
    }

    pub async fn watch_status(&self) -> Result<WatchStatus> {
        let root = self.watch_root();
        let state = WatchState::load(&root);
        Ok(WatchStatus {
            config: WatchConfig::load(&root)?,
            findings: state.findings,
            last_poll: state.last_poll,
            note: state.note,
        })
    }

    pub async fn save_watch_config(&self, config: &WatchConfig) -> Result<()> {
        config.save(&self.watch_root())
    }

    /// One pass. Schedules are checked every time; GitHub once `interval_mins` has gone
    /// by since the last look, or now when `force` is set. `utc_offset_mins` is the
    /// person's time zone, which schedules are written in.
    ///
    /// Returns the messages the head agent should get now, from findings that start by
    /// themselves. Their findings are already marked started.
    pub async fn watch_tick(
        self: &Arc<Self>,
        utc_offset_mins: i32,
        force: bool,
    ) -> Result<Vec<HeadDelivery>> {
        let _pass = self.watch_pass.lock().await;
        let root = self.watch_root();
        let config = WatchConfig::load(&root)?;
        if !config.enabled {
            return Ok(Vec::new());
        }
        let mut state = WatchState::load(&root);
        let now_utc = time::OffsetDateTime::now_utc();
        let now = now_utc.unix_timestamp();
        let offset = time::UtcOffset::from_whole_seconds(utc_offset_mins.clamp(-1080, 1080) * 60)
            .unwrap_or(time::UtcOffset::UTC);

        let mut found: Vec<Finding> =
            watch::due_schedules(&config.schedules, now_utc.to_offset(offset), &state)
                .into_iter()
                .map(|(schedule, id)| watch::schedule_finding(schedule, id, now))
                .collect();

        let due = force || now - state.last_poll >= config.interval_mins as i64 * 60;
        if due {
            let look = watch::look_at_github(&root, &config, &state, now).await;
            state.last_poll = now;
            state.note = look.note;
            found.extend(look.findings.into_iter().filter(|f| !state.has_seen(&f.id)));
        }

        let ask_everything = self.autonomy().await == crate::autonomy::Autonomy::Ask;
        let mut deliveries = Vec::new();
        for mut finding in found {
            if finding.auto && !ask_everything {
                match self.start_action(&finding).await {
                    Ok(Started::Worker(id)) => {
                        finding.state = FindingState::Started {
                            worker_id: Some(id),
                        }
                    }
                    Ok(Started::Head(text)) => {
                        finding.state = FindingState::Started { worker_id: None };
                        deliveries.push(HeadDelivery {
                            finding_id: finding.id.clone(),
                            text,
                        });
                    }
                    // Left waiting, with why, rather than lost.
                    Err(err) => {
                        finding.summary = format!("{} · couldn't start: {err:#}", finding.summary);
                    }
                }
            }
            state.add(finding.clone());
            self.record(HarnessEvent::WatchUpdated { finding }).await;
        }
        state.save(&root)?;
        Ok(deliveries)
    }

    /// Start a finding by hand. A delegation starts here; a message for the head agent
    /// comes back for the caller to send.
    pub async fn start_finding(self: &Arc<Self>, id: &str) -> Result<Option<HeadDelivery>> {
        let _pass = self.watch_pass.lock().await;
        let root = self.watch_root();
        let mut state = WatchState::load(&root);
        let finding = state
            .get_mut(id)
            .with_context(|| format!("no finding `{id}`"))?;
        if finding.state != FindingState::Waiting {
            bail!("that finding was already started or dismissed");
        }
        let snapshot = finding.clone();
        let started = self.start_action(&snapshot).await?;
        let finding = state.get_mut(id).expect("still there");
        let delivery = match started {
            Started::Worker(worker_id) => {
                finding.state = FindingState::Started {
                    worker_id: Some(worker_id),
                };
                None
            }
            Started::Head(text) => {
                finding.state = FindingState::Started { worker_id: None };
                Some(HeadDelivery {
                    finding_id: id.to_string(),
                    text,
                })
            }
        };
        let finding = finding.clone();
        state.save(&root)?;
        self.record(HarnessEvent::WatchUpdated { finding }).await;
        Ok(delivery)
    }

    /// Put a started finding back to waiting: its message couldn't reach the head agent
    /// (suspended, say), so it shouldn't look done.
    pub async fn reopen_finding(&self, id: &str, why: &str) -> Result<()> {
        let _pass = self.watch_pass.lock().await;
        let root = self.watch_root();
        let mut state = WatchState::load(&root);
        let finding = state
            .get_mut(id)
            .with_context(|| format!("no finding `{id}`"))?;
        finding.state = FindingState::Waiting;
        finding.summary = format!("{} · {why}", finding.summary);
        let finding = finding.clone();
        state.save(&root)?;
        self.record(HarnessEvent::WatchUpdated { finding }).await;
        Ok(())
    }

    pub async fn dismiss_finding(&self, id: &str) -> Result<()> {
        let _pass = self.watch_pass.lock().await;
        let root = self.watch_root();
        let mut state = WatchState::load(&root);
        let finding = state
            .get_mut(id)
            .with_context(|| format!("no finding `{id}`"))?;
        finding.state = FindingState::Dismissed;
        let finding = finding.clone();
        state.save(&root)?;
        self.record(HarnessEvent::WatchUpdated { finding }).await;
        Ok(())
    }

    async fn start_action(self: &Arc<Self>, finding: &Finding) -> Result<Started> {
        match &finding.action {
            Action::Delegate { role, task } => {
                let role = match role {
                    Some(role) => role.clone(),
                    None => self
                        .registry
                        .read()
                        .await
                        .default_role
                        .clone()
                        .context("the fleet has no default role to hand this to")?,
                };
                let id = self.delegate_async(&role, task, Vec::new()).await?;
                Ok(Started::Worker(id))
            }
            Action::Head { text } => Ok(Started::Head(text.clone())),
        }
    }
}

enum Started {
    Worker(String),
    Head(String),
}
