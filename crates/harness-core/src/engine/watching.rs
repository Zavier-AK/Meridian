//! Watchers, run from the engine: one pass finds what's new, keeps it, and starts what
//! may start by itself. See [`crate::watch`] for what is watched.

use super::*;
use crate::watch::{self, Action, Finding, FindingState, WatchConfig, WatchState};
use serde::Serialize;

/// What a finding's summary gains when its message couldn't reach the head agent.
const NOT_DELIVERED: &str = " · not delivered: ";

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
    /// Each agent watcher's last look and, when it didn't go well, why.
    pub agent_runs: std::collections::BTreeMap<String, i64>,
    pub agent_notes: std::collections::BTreeMap<String, String>,
    /// Each metric's readings and, when its last look failed, why.
    pub metrics: std::collections::BTreeMap<String, crate::metric_watch::MetricState>,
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
            agent_runs: state.agent_runs,
            agent_notes: state.agent_notes,
            metrics: state.metrics,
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

        let due = force || watch::github_due(&config, &state, now);
        if due {
            let look = watch::look_at_github(&root, &config, &state, now).await;
            state.last_poll = now;
            state.note = look.note;
            found.extend(look.findings.into_iter().filter(|f| !state.has_seen(&f.id)));
        }

        let mut deliveries = Vec::new();
        self.take_findings(&mut state, found, &mut deliveries).await;

        // Agent watchers run outside the lock: a model run takes seconds, and a Dismiss
        // clicked meanwhile shouldn't wait on it. Their turn is marked first, so a second
        // pass doesn't start the same look.
        let due: Vec<(watch::AgentWatch, i64)> = watch::due_agents(&config, &state, now, force)
            .into_iter()
            .map(|(agent, since)| (agent.clone(), since))
            .collect();
        for (agent, _) in &due {
            state.agent_runs.insert(agent.name.trim().to_string(), now);
        }
        // Metric commands likewise: a build or a benchmark can take a while.
        let metrics: Vec<crate::metric_watch::MetricWatch> = config
            .metrics
            .iter()
            .filter(|m| crate::metric_watch::due(m, state.metrics.get(m.name.trim()), now, force))
            .cloned()
            .collect();
        for metric in &metrics {
            state
                .metrics
                .entry(metric.name.trim().to_string())
                .or_default()
                .last_run = now;
        }
        state.save(&root)?;
        drop(_pass);
        if due.is_empty() && metrics.is_empty() {
            return Ok(deliveries);
        }

        let mut read = Vec::new();
        for metric in metrics {
            let value = crate::night::run_metric(
                &root,
                &metric.command,
                std::time::Duration::from_secs(metric.timeout_secs),
            )
            .await;
            read.push((metric, value));
        }

        let window_full = if due.is_empty() {
            None
        } else {
            self.claude_window_nearly_spent().await
        };
        let mut looked = Vec::new();
        for (agent, since) in due {
            let outcome = match &window_full {
                Some(why) => Err(anyhow::anyhow!("skipped: {why}")),
                None => self.run_agent_watch(&agent, since).await,
            };
            looked.push((agent, outcome));
        }

        let _pass = self.watch_pass.lock().await;
        let mut state = WatchState::load(&root);
        let mut found = Vec::new();
        for (metric, value) in read {
            let entry = state
                .metrics
                .entry(metric.name.trim().to_string())
                .or_default();
            match value {
                Ok(value) => {
                    if let Some(why) = entry.record(&metric, value, now) {
                        found.push(crate::metric_watch::finding(&metric, entry, &why, now));
                    }
                }
                Err(why) => entry.note = Some(why),
            }
        }
        for (agent, outcome) in looked {
            let name = agent.name.trim().to_string();
            match outcome {
                Ok(hits) => {
                    state.agent_notes.remove(&name);
                    // The next look picks up from this one's start. A look that failed
                    // leaves this alone, so its window is looked at again next time.
                    state.agent_since.insert(name.clone(), now);
                    found.extend(
                        hits.iter()
                            .map(|hit| watch::agent_finding(&agent, hit, now))
                            .filter(|f| !state.has_seen(&f.id)),
                    );
                }
                Err(err) => {
                    state.agent_notes.insert(name, format!("{err:#}"));
                }
            }
        }
        self.take_findings(&mut state, found, &mut deliveries).await;
        state.save(&root)?;
        Ok(deliveries)
    }

    /// Keep new findings, starting the ones that may start by themselves.
    async fn take_findings(
        self: &Arc<Self>,
        state: &mut WatchState,
        found: Vec<Finding>,
        deliveries: &mut Vec<HeadDelivery>,
    ) {
        let ask_everything = self.autonomy().await == crate::autonomy::Autonomy::Ask;
        for mut finding in found {
            // Found twice in one pass (a watcher that reported an item twice, two
            // schedules given one name by hand): one finding, started once.
            if state.has_seen(&finding.id) {
                continue;
            }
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
    }

    /// Why Claude shouldn't spend on a watcher now, when it shouldn't: rate-limited, or
    /// its five-hour window past the line set for holding edit work.
    async fn claude_window_nearly_spent(&self) -> Option<String> {
        if self.is_rate_limited("claude").await {
            return Some("Claude is rate-limited right now".into());
        }
        let threshold = self.registry.read().await.limits.hold_at_window_percent;
        let (_, windows) = self.claude_quota_snapshot().await?;
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        crate::quota::hold_until(&windows, threshold, now).map(|(used, _)| {
            format!("Claude's five-hour window is {used:.0}% used; it looks again after the reset")
        })
    }

    /// One look by an agent watcher: a short run of its model with only its own tools,
    /// answering in the fixed JSON shape.
    async fn run_agent_watch(
        &self,
        agent: &watch::AgentWatch,
        since: i64,
    ) -> Result<Vec<watch::AgentHit>> {
        use crate::roles::{Isolation, Provider, Role};
        let tools: Vec<String> = agent
            .tools
            .iter()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect();
        // Checked again here, not only on save: the file can be edited by hand.
        if let Some(why) = tools.iter().find_map(|t| watch::refuse_tool(t)) {
            bail!("{why}");
        }
        let spec = crate::agents::WorkerSpec {
            run_id: format!("watch-{}", Uuid::new_v4().simple()),
            role_name: "watcher".into(),
            role: Role {
                provider: Provider::Claude,
                model: Some(agent.model.trim().to_string()).filter(|m| !m.is_empty()),
                isolation: Isolation::None,
                tools,
                brief: None,
                permission_mode: None,
                base_url: None,
                provider_opts: Default::default(),
                fallback_role: None,
                easy_model: None,
                hard_model: None,
                max_turns: Some(12),
            },
            task: watch::agent_prompt(agent, since),
            cwd: self.watch_root(),
            context_files: Vec::new(),
            extras: self.extras_snapshot().await,
            resume_session_id: None,
        };
        // Its own sink: a watcher's transcript isn't the conversation's.
        let (sink, _events) = tokio::sync::mpsc::unbounded_channel();
        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(180),
            crate::agents::claude::run(&spec, &sink),
        )
        .await
        .context("the look took longer than three minutes")??;
        if outcome.is_error {
            bail!("the look failed: {}", outcome.text.trim());
        }
        watch::parse_agent_answer(&outcome.text)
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
    ///
    /// Only a message for the head agent is put back. One handed to a worker has its work
    /// under way, and back in the inbox it could be started a second time; one dismissed
    /// was the person's decision, and must not reappear.
    pub async fn reopen_finding(&self, id: &str, why: &str) -> Result<()> {
        let _pass = self.watch_pass.lock().await;
        let root = self.watch_root();
        let mut state = WatchState::load(&root);
        let finding = state
            .get_mut(id)
            .with_context(|| format!("no finding `{id}`"))?;
        if finding.state != (FindingState::Started { worker_id: None }) {
            bail!("only a message that didn't reach the head agent goes back to waiting");
        }
        finding.state = FindingState::Waiting;
        // Said once, and replaced by the newest reason, however often it comes back.
        let base = match finding.summary.find(NOT_DELIVERED) {
            Some(at) => &finding.summary[..at],
            None => &finding.summary,
        };
        finding.summary = format!("{base}{NOT_DELIVERED}{why}");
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
