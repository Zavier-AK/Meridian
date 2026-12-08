//! The head agent's side: its session, the events it emits, and the native subagents it starts.

use super::*;

impl Harness {
    /// Register the head agent's run so [`Harness::note_event`] can attribute its usage.
    ///
    /// The orchestrator is the single largest consumer of subscription quota — it pays
    /// the context floor and every planning turn — so leaving it out of the meter would
    /// understate burn by most of it.
    pub async fn register_orchestrator(&self, run_id: &str, model: Option<&str>) {
        *self.orchestrator_run.write().await = Some(run_id.to_string());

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
            | HarnessEvent::Error { run_id, .. } => is_head(run_id),
            _ => false,
        };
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
                subagent_type,
                description,
                ..
            } => {
                self.native_started(task_id, subagent_type, description)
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
                    *self.claude_quota.write().await = Some((observed, windows.clone()));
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
    async fn native_started(&self, task_id: &str, subagent_type: &str, description: &str) {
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
        let model = role.as_ref().and_then(|r| r.model.clone());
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
            task: description.to_string(),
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
            task: description.to_string(),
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
                    role.as_ref().and_then(|r| r.model.as_deref()),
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

    pub async fn record_head_event(&self, event: HarnessEvent) {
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
