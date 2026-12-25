//! The head agent's side: its session, the events it emits, and the native subagents it starts.

use super::*;

/// Past this many tokens, the head agent's conversation is not carried on: it starts
/// fresh with a recap. Its floor (instructions, tools, the brief) is around 20k, so this
/// leaves room for a good stretch of conversation while keeping every request well under
/// what a long-resumed one costs.
pub const HEAD_FRESH_START_TOKENS: u64 = 60_000;

/// Below this many uncached tokens a turn is not worth a warning, whatever its share.
const CACHE_MISS_MIN_TOKENS: u64 = 20_000;

/// Whether a head agent turn missed the cache: past its process's first turn, it read
/// at least [`CACHE_MISS_MIN_TOKENS`] uncached and more uncached than cached. The first
/// turn writes the cache by design, so it never counts.
pub fn cache_missed(usage: &crate::event::Usage, first_turn: bool) -> bool {
    let uncached = usage.input_tokens + usage.cache_creation_input_tokens;
    !first_turn && uncached >= CACHE_MISS_MIN_TOKENS && uncached > usage.cache_read_input_tokens
}

impl Harness {
    /// Register the head agent's run so [`Harness::note_event`] can attribute its usage.
    ///
    /// The orchestrator is the single largest consumer of subscription quota — it pays
    /// the context floor and every planning turn — so leaving it out of the meter would
    /// understate burn by most of it.
    pub async fn register_orchestrator(&self, run_id: &str, model: Option<&str>) {
        *self.orchestrator_run.write().await = Some(run_id.to_string());
        self.head_turns
            .store(0, std::sync::atomic::Ordering::SeqCst);

        self.store
            .lock()
            .await
            .create_run(
                run_id,
                &self.session_id,
                "orchestrator",
                Provider::Claude.as_str(),
                model,
                crate::roles::Isolation::Readonly.as_str(),
            )
            .ok();
    }

    /// The head agent's most recent backend conversation for this project, if any.
    ///
    /// Resuming that conversation is what makes suspending a project cheap: the head
    /// agent comes back where it left off instead of paying the context floor again.
    pub async fn resumable_backend_session(&self) -> Result<Option<String>> {
        let root = self.workspaces.project_root();
        let key = root
            .canonicalize()
            .unwrap_or_else(|_| root.to_path_buf())
            .display()
            .to_string();
        self.store
            .lock()
            .await
            .latest_orchestrator_backend_session(&key)
    }

    /// The project's key in the store: its canonical path.
    fn project_key(&self) -> String {
        let root = self.workspaces.project_root();
        root.canonicalize()
            .unwrap_or_else(|_| root.to_path_buf())
            .display()
            .to_string()
    }

    /// How the head agent should start: which conversation to resume, if any, and the
    /// recap of earlier exchanges to brief it with when it starts fresh.
    ///
    /// A conversation past [`HEAD_FRESH_START_TOKENS`] is not resumed: every request in
    /// it re-reads all of it, so three short questions on a 150k-token conversation cost
    /// over a million and a half tokens. The head agent starts fresh instead, with a few
    /// thousand tokens of recap from Meridian's own record of the chat. The chat the
    /// person sees is unchanged; only what the model carries is.
    pub async fn head_start(&self, resume: Option<String>) -> (Option<String>, Option<String>) {
        let key = self.project_key();
        let context = match *self.head_context.read().await {
            Some(tokens) => Some(tokens),
            None => self
                .store
                .lock()
                .await
                .latest_head_context(&key)
                .ok()
                .flatten(),
        };
        let resume = match resume {
            Some(_) if context.is_some_and(|tokens| tokens > HEAD_FRESH_START_TOKENS) => {
                tracing::info!(
                    "head agent conversation is {} tokens; starting fresh with a recap",
                    context.unwrap_or_default()
                );
                if let Err(err) = self.store.lock().await.forget_orchestrator_sessions(&key) {
                    tracing::warn!("could not set the old conversation aside: {err:#}");
                }
                None
            }
            other => other,
        };
        self.head_busy
            .store(false, std::sync::atomic::Ordering::SeqCst);
        if resume.is_some() {
            *self.head_context.write().await = context;
            return (resume, None);
        }
        *self.head_context.write().await = None;
        let history = self
            .store
            .lock()
            .await
            .project_history(&key, 400)
            .unwrap_or_default();
        (None, crate::orchestrator::recap(&history))
    }

    /// Whether the head agent's conversation has grown past what is worth carrying, and
    /// it is between turns, so it can be started afresh before the next message.
    pub async fn head_needs_fresh_start(&self) -> bool {
        !self.head_busy.load(std::sync::atomic::Ordering::SeqCst)
            && self
                .head_context
                .read()
                .await
                .is_some_and(|tokens| tokens > HEAD_FRESH_START_TOKENS)
    }

    /// Set the head agent's conversation aside so its next start is fresh (with a recap),
    /// without starting the chat over: the person's history stays as it is.
    pub async fn set_head_conversation_aside(&self) -> Result<()> {
        self.store
            .lock()
            .await
            .forget_orchestrator_sessions(&self.project_key())?;
        *self.head_context.write().await = None;
        Ok(())
    }

    /// Start the head agent's conversation over: the next head agent starts fresh rather
    /// than resuming, and the chat history starts again from here. Workers, merges and the
    /// project's notes are untouched; only the conversation goes.
    pub async fn start_new_conversation(&self) -> Result<()> {
        let root = self.workspaces.project_root();
        let key = root
            .canonicalize()
            .unwrap_or_else(|_| root.to_path_buf())
            .display()
            .to_string();
        self.store.lock().await.forget_orchestrator_sessions(&key)?;
        let run_id = self
            .orchestrator_run
            .read()
            .await
            .clone()
            .unwrap_or_default();
        self.record(HarnessEvent::ConversationReset { run_id })
            .await;
        Ok(())
    }

    /// Watch an event stream for rate-limit retries and shed load when one appears.
    ///
    /// Wired to the orchestrator's stream, this turns "am I near the limit?" from a guess
    /// into something the engine reacts to.
    pub async fn note_event(self: &Arc<Self>, event: &HarnessEvent) {
        let head = self.orchestrator_run.read().await.clone();
        let is_head = |run_id: &str| head.as_deref() == Some(run_id);

        // The head agent's side of the conversation is persisted here, because its events
        // never pass through `record` — they come straight off its stdout. Only settled
        // events: partial text deltas would bloat the store and replay as noise.
        let persist = match event {
            HarnessEvent::AssistantText {
                run_id,
                partial: false,
                ..
            }
            | HarnessEvent::ToolCall { run_id, .. }
            | HarnessEvent::RunFinished { run_id, .. }
            | HarnessEvent::ContextSize { run_id, .. }
            | HarnessEvent::Error { run_id, .. } => is_head(run_id),
            _ => false,
        };
        match event {
            HarnessEvent::ContextSize { run_id, tokens } if is_head(run_id) => {
                *self.head_context.write().await = Some(*tokens);
            }
            HarnessEvent::RunFinished { run_id, .. } | HarnessEvent::HeadExited { run_id }
                if is_head(run_id) =>
            {
                self.head_busy
                    .store(false, std::sync::atomic::Ordering::SeqCst);
            }
            _ => {}
        }
        if persist {
            if let Err(err) = self
                .store
                .lock()
                .await
                .append_event(&self.session_id, event)
            {
                tracing::warn!("failed to persist head-agent event: {err}");
            }
        }

        // A worker's own transcript, settled lines only, so what it did can still be read
        // after its card is gone or the app restarts. Tool inputs are trimmed: a `Write`
        // carries the whole file, and the diff already has it.
        let worker_line = match event {
            HarnessEvent::AssistantText {
                run_id,
                partial: false,
                ..
            }
            | HarnessEvent::ToolCall { run_id, .. }
            | HarnessEvent::Error { run_id, .. }
                if !is_head(run_id) && self.worker(run_id).await.is_some() =>
            {
                Some(trim_for_transcript(event))
            }
            _ => None,
        };
        if let Some(line) = worker_line {
            if let Err(err) = self
                .store
                .lock()
                .await
                .append_event(&self.session_id, &line)
            {
                tracing::warn!("failed to persist a worker's transcript: {err}");
            }
        }

        match event {
            HarnessEvent::SessionStarted {
                run_id,
                backend_session_id: Some(backend_session_id),
                ..
            } if is_head(run_id) => {
                self.store
                    .lock()
                    .await
                    .set_backend_session_id(run_id, backend_session_id)
                    .ok();
            }

            // Claude Code's own subagents, seen only through the head agent's stream. Turned
            // into ordinary workers so the rail, the diff drawer and the merge gate need
            // not know a worker ran natively rather than as a process of ours.
            HarnessEvent::SubagentStarted {
                task_id,
                tool_use_id,
                subagent_type,
                description,
                done_when,
                ..
            } => {
                // The card shows the short description; what was agreed as done goes with
                // it, for the merge check to read.
                let task = crate::done::with_points(description, done_when);
                self.native_started(task_id, tool_use_id, subagent_type, &task)
                    .await;
            }

            HarnessEvent::SubagentProgress {
                task_id,
                description,
                last_tool,
                ..
            } => {
                let worker_id = crate::native::worker_id(task_id);
                if self.worker(&worker_id).await.is_some() {
                    // Emitted, not recorded: progress is for the card, not for history.
                    self.emit(HarnessEvent::ToolCall {
                        run_id: worker_id,
                        tool_use_id: String::new(),
                        name: last_tool.clone().unwrap_or_else(|| "Working".into()),
                        input: serde_json::json!({ "description": description }),
                    });
                }
            }

            HarnessEvent::SubagentFinished {
                task_id,
                status,
                summary,
                total_tokens,
                ..
            } => {
                self.native_finished(task_id, status, summary, *total_tokens)
                    .await;
            }

            HarnessEvent::QuotaReport {
                provider,
                status,
                windows,
                ..
            } if provider == "claude" => {
                if !windows.is_empty() {
                    let observed = time::OffsetDateTime::now_utc().unix_timestamp();
                    let mut quota = self.claude_quota.write().await;
                    // For the hook that sets a native subagent's model.
                    if quota.as_ref().map(|(_, known)| known) != Some(windows) {
                        crate::difficulty::save_windows(self.workspaces.project_root(), windows);
                    }
                    *quota = Some((observed, windows.clone()));
                }
                // The server saying no is a firmer signal than a retry, and it arrives
                // before the turn has been spent waiting on one.
                if status == "rejected" {
                    self.mark_rate_limited(Provider::Claude.as_str()).await;
                }
            }

            HarnessEvent::ApiRetry { error, .. } if error == "rate_limit" => {
                self.mark_rate_limited(Provider::Claude.as_str()).await;
            }

            HarnessEvent::RunFinished {
                run_id,
                usage,
                cost_usd,
                is_error,
                ..
            } => {
                // Only a successful turn is evidence the limit has lifted.
                if !is_error {
                    self.clear_rate_limit(Provider::Claude.as_str()).await;
                }

                // Recorded whether or not the turn succeeded: a failed or stopped turn
                // still spent quota, and leaving it out would understate burn exactly
                // when something went wrong. Worker usage is recorded by `delegate` once
                // the run settles; recording it here too would double count it.
                if is_head(run_id) {
                    let turn = self
                        .head_turns
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    if cache_missed(usage, turn == 0) {
                        tracing::warn!(
                            "head agent turn missed the cache: {} uncached, {} cached",
                            usage.input_tokens + usage.cache_creation_input_tokens,
                            usage.cache_read_input_tokens
                        );
                        self.record(HarnessEvent::CacheMiss {
                            run_id: run_id.clone(),
                            uncached: usage.input_tokens + usage.cache_creation_input_tokens,
                            cached: usage.cache_read_input_tokens,
                        })
                        .await;
                    }
                    self.store
                        .lock()
                        .await
                        .record_usage(
                            &self.session_id,
                            run_id,
                            Provider::Claude.as_str(),
                            None,
                            usage,
                            *cost_usd,
                        )
                        .ok();
                }
            }

            _ => {}
        }
    }

    /// A native subagent started: register it as a worker.
    async fn native_started(
        &self,
        task_id: &str,
        tool_use_id: &str,
        subagent_type: &str,
        task: &str,
    ) {
        let worker_id = crate::native::worker_id(task_id);
        // A role from roles.toml gets its worktree from our hook. Claude Code's built-in
        // subagents (Explore, general-purpose) have no role here, run in the project with
        // the head's read-only permissions, and are shown without a worktree.
        let role = self.registry.read().await.roles.get(subagent_type).cloned();
        let native = role.as_ref().is_some_and(|role| {
            role.provider == Provider::Claude
                && matches!(
                    role.isolation,
                    crate::roles::Isolation::Worktree | crate::roles::Isolation::Readonly
                )
        });
        let isolation = if native {
            role.as_ref().map(|r| r.isolation).unwrap_or_default()
        } else {
            crate::roles::Isolation::None
        };
        // What the hook set as Claude Code started it, if anything.
        let choice = crate::difficulty::take_choice(self.workspaces.project_root(), tool_use_id);
        let model_reason = choice
            .as_ref()
            .filter(|c| c.model.is_some())
            .map(|c| format!("{}: {}", c.difficulty.as_str(), c.reason));
        let model = choice
            .as_ref()
            .and_then(|c| c.model.clone())
            .or_else(|| role.as_ref().and_then(|r| r.model.clone()));
        if let Some(choice) = choice {
            self.choices.write().await.insert(worker_id.clone(), choice);
        }
        let cwd = if native {
            self.workspaces
                .project_root()
                .join(crate::isolation::WORKTREE_DIR)
                .join(&worker_id)
        } else {
            self.workspaces.project_root().to_path_buf()
        };

        self.upsert(WorkerRecord {
            id: worker_id.clone(),
            role: subagent_type.to_string(),
            status: WorkerStatus::Running,
            task: task.to_string(),
            summary: String::new(),
            usage: Usage::default(),
            diff: None,
            branch: None,
            is_error: false,
        })
        .await;
        self.store
            .lock()
            .await
            .create_run(
                &worker_id,
                &self.session_id,
                subagent_type,
                Provider::Claude.as_str(),
                model.as_deref(),
                isolation.as_str(),
            )
            .ok();
        self.record(HarnessEvent::WorkerSpawned {
            worker_id,
            role: subagent_type.to_string(),
            provider: Provider::Claude.as_str().to_string(),
            model,
            isolation: isolation.as_str().to_string(),
            cwd: cwd.display().to_string(),
            number: 0,
            task: task.to_string(),
            model_reason,
        })
        .await;
    }

    /// A native subagent finished: keep its work on its branch, account for what it spent,
    /// and put anything it changed in front of the person for review.
    ///
    /// Claude Code leaves a subagent's worktree on disk, uncommitted, when it made changes
    /// — so this is where the harness does what it does for its own workers: commit to the
    /// branch, then remove the worktree. The merge is proposed automatically, because the
    /// head agent cannot see the work in the checkout (by design) and would otherwise have
    /// to be told a worker id it never chose. Proposing lands nothing; only the person can.
    async fn native_finished(
        self: &Arc<Self>,
        task_id: &str,
        status: &str,
        summary: &str,
        total_tokens: u64,
    ) {
        let worker_id = crate::native::worker_id(task_id);
        let Some(record) = self.worker(&worker_id).await else {
            return;
        };
        let role = self.registry.read().await.roles.get(&record.role).cloned();
        let isolation = role.as_ref().map(|r| r.isolation).unwrap_or_default();

        let mut diff = None;
        let mut branch = None;
        if let Some(workspace) = self.workspaces.adopt(&worker_id, isolation) {
            let stat = workspace.diff().await.unwrap_or_default();
            if stat.files_changed > 0 && isolation.is_mergeable() {
                workspace
                    .commit(&format!("harness: {} ({worker_id})", record.role))
                    .await
                    .ok();
                branch = workspace.mergeable_branch().map(str::to_string);
                diff = Some(stat);
            }
            if let Err(err) = workspace.release().await {
                tracing::warn!("failed to release native worktree {worker_id}: {err:#}");
            }
        }

        let model = self
            .choices
            .read()
            .await
            .get(&worker_id)
            .and_then(|c| c.model.clone())
            .or_else(|| role.as_ref().and_then(|r| r.model.clone()));

        let is_error = status != "completed";
        // The notification reports one total, not an input/output split. It is recorded as
        // input so the window's total is right; the split is not knowable from here.
        let usage = Usage {
            input_tokens: total_tokens,
            ..Default::default()
        };
        {
            let store = self.store.lock().await;
            store
                .record_usage(
                    &self.session_id,
                    &worker_id,
                    Provider::Claude.as_str(),
                    model.as_deref(),
                    &usage,
                    None,
                )
                .ok();
            store
                .finish_run(&worker_id, if is_error { "failed" } else { "done" })
                .ok();
        }

        let finished = WorkerRecord {
            status: if is_error {
                WorkerStatus::Failed
            } else {
                WorkerStatus::Done
            },
            summary: summary.to_string(),
            usage,
            diff: diff.clone(),
            branch: branch.clone(),
            is_error,
            ..record
        };
        self.upsert(finished).await;
        self.record(HarnessEvent::WorkerFinished {
            worker_id: worker_id.clone(),
            summary: summary.to_string(),
            usage,
            diff,
            is_error,
        })
        .await;

        if branch.is_some() {
            if let Err(err) = self.request_merge(&worker_id).await {
                tracing::warn!("could not propose {worker_id} for review: {err:#}");
            }
        }
    }

    /// Persist and broadcast an event on behalf of the head agent — what the person
    /// typed, or that they stopped a turn. These originate in the app rather than in the
    /// agent's output, so nothing else would record them.
    /// An image from an agent's tool, saved to the project and swapped for its path, so
    /// the bytes go no further than this. One that can't be saved is dropped (an empty
    /// path), never forwarded raw.
    pub fn keep_image(&self, event: HarnessEvent) -> HarnessEvent {
        match event {
            HarnessEvent::ToolImage {
                run_id,
                tool_use_id,
                media_type,
                data,
                ..
            } if !data.is_empty() => {
                let path =
                    match crate::attachments::save_shot(self.workspaces.project_root(), &data) {
                        Ok(saved) => saved.display().to_string(),
                        Err(err) => {
                            tracing::warn!("not keeping an agent's image: {err:#}");
                            String::new()
                        }
                    };
                HarnessEvent::ToolImage {
                    run_id,
                    tool_use_id,
                    media_type,
                    data: String::new(),
                    path,
                }
            }
            other => other,
        }
    }

    /// Count a run made outside the fleet (the side chat, the router) in the usage meter,
    /// under `kind` as its role. Without this their tokens came off the subscription
    /// without ever showing in Meridian's own count.
    pub async fn record_side_usage(
        &self,
        kind: &str,
        model: Option<&str>,
        usage: &crate::event::Usage,
        cost_usd: Option<f64>,
    ) {
        if usage.total_input() == 0 && usage.output_tokens == 0 {
            return;
        }
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let run_id = format!("{kind}-{nanos}");
        let store = self.store.lock().await;
        let recorded = store
            .create_run(
                &run_id,
                &self.session_id,
                kind,
                Provider::Claude.as_str(),
                model,
                crate::roles::Isolation::Readonly.as_str(),
            )
            .and_then(|_| {
                store.record_usage(
                    &self.session_id,
                    &run_id,
                    Provider::Claude.as_str(),
                    model,
                    usage,
                    cost_usd,
                )
            })
            .and_then(|_| store.finish_run(&run_id, "done"));
        if let Err(err) = recorded {
            tracing::warn!("could not count the {kind}'s usage: {err:#}");
        }
    }

    /// Whether the head agent is in the middle of a turn.
    pub fn head_is_busy(&self) -> bool {
        self.head_busy.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// A turn is starting that no person's message or recorded notice announced.
    pub fn mark_head_busy(&self) {
        self.head_busy
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Whether `run_id` is the head agent's run.
    pub async fn is_head_run(&self, run_id: &str) -> bool {
        self.orchestrator_run.read().await.as_deref() == Some(run_id)
    }

    /// Keep a notice the head agent will read with its next turn, without starting one.
    pub async fn record_held_notice(&self, text: &str) {
        let run_id = self
            .orchestrator_run
            .read()
            .await
            .clone()
            .unwrap_or_default();
        self.record(HarnessEvent::HeadNotice {
            run_id,
            text: text.to_string(),
            held: true,
        })
        .await;
    }

    pub async fn record_head_event(&self, event: HarnessEvent) {
        if matches!(
            event,
            HarnessEvent::UserMessage { .. } | HarnessEvent::HeadNotice { held: false, .. }
        ) {
            self.head_busy
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
        self.record(event).await;
    }

    /// The head agent's conversation for a project, across every session it has had.
    ///
    /// Each app start is a new session, so a per-session replay would show nothing
    /// after a restart. Newest last, capped at `limit` events.
    pub async fn project_history(&self, limit: usize) -> Result<Vec<HarnessEvent>> {
        let root = self.workspaces.project_root();
        let key = root
            .canonicalize()
            .unwrap_or_else(|_| root.to_path_buf())
            .display()
            .to_string();
        self.store.lock().await.project_history(&key, limit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::Usage;

    fn usage(written: u64, read: u64) -> Usage {
        Usage {
            input_tokens: 50,
            cache_creation_input_tokens: written,
            cache_read_input_tokens: read,
            ..Default::default()
        }
    }

    #[test]
    fn a_later_turn_that_rewrites_its_conversation_missed_the_cache() {
        assert!(cache_missed(&usage(80_000, 2_000), false));
        // A healthy turn: the conversation comes from cache, only the new part is written.
        assert!(!cache_missed(&usage(3_000, 80_000), false));
        // The first turn of a process writes the cache by design.
        assert!(!cache_missed(&usage(80_000, 0), true));
        // Too small to matter, whatever the share.
        assert!(!cache_missed(&usage(5_000, 0), false));
    }
}
