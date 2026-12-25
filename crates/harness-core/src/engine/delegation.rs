//! Handing work to workers: the approval queue, delegation itself, and the token budget.

use super::*;

/// How a worker's final message should read. The head agent is told only its first
/// line when the worker finishes, and a clipped digest when it asks, so a result that
/// opens with the outcome and keeps to the facts is what lets the head agent act without
/// reading the rest into its own, re-read-every-turn context.
pub const REPORT_SHAPE: &str = "\n\nWhen you finish, end with a short report. First line: \
the outcome in one sentence (done, blocked on what, or what needs a decision). Then, briefly: \
files changed, checks or tests run and their result, and anything left open.";

impl Harness {
    /// Hold a delegation for the person's approval instead of running it. Returns at once
    /// with the worker id: a tool call blocked on a person would time out long before most
    /// people answer.
    pub async fn queue_for_approval(
        &self,
        requested_role: &str,
        task: &str,
        context_files: Vec<String>,
    ) -> Result<String> {
        self.queue_for_approval_with(requested_role, task, context_files, None)
            .await
    }

    /// [`Harness::queue_for_approval`], with the checking level asked for.
    pub async fn queue_for_approval_with(
        &self,
        requested_role: &str,
        task: &str,
        context_files: Vec<String>,
        rigor: Option<crate::rigor::Rigor>,
    ) -> Result<String> {
        let role_name = self.resolve_role(requested_role).await?;
        self.registry.read().await.get(&role_name)?;
        let worker_id = format!("w-{}", Uuid::new_v4().simple());
        self.approvals.write().await.insert(
            worker_id.clone(),
            PendingDelegation {
                role: role_name.clone(),
                task: task.to_string(),
                context_files,
                rigor,
            },
        );
        self.upsert(WorkerRecord {
            id: worker_id.clone(),
            role: role_name.clone(),
            status: WorkerStatus::AwaitingApproval,
            task: task.to_string(),
            summary: String::new(),
            usage: Usage::default(),
            diff: None,
            branch: None,
            is_error: false,
        })
        .await;
        self.record(HarnessEvent::DelegationRequested {
            worker_id: worker_id.clone(),
            role: role_name,
            task: task.to_string(),
        })
        .await;
        Ok(worker_id)
    }

    /// Start a delegation the person approved — with their edit of the task, if they made
    /// one. It runs in the background under the id it was proposed with.
    pub async fn approve_delegation(
        self: &Arc<Self>,
        worker_id: &str,
        task_override: Option<String>,
    ) -> Result<()> {
        let pending = self
            .approvals
            .write()
            .await
            .remove(worker_id)
            .with_context(|| format!("no delegation `{worker_id}` is waiting for approval"))?;
        let task = task_override
            .map(|task| task.trim().to_string())
            .filter(|task| !task.is_empty())
            .unwrap_or(pending.task);
        self.approved.write().await.insert(worker_id.to_string());
        let task = match pending.rigor {
            Some(rigor) => {
                self.set_rigor(worker_id, rigor).await;
                with_rigor_note(&task, rigor)
            }
            None => task,
        };
        self.record(HarnessEvent::DelegationApproved {
            worker_id: worker_id.to_string(),
        })
        .await;
        self.record_queued(
            worker_id,
            &pending.role,
            &task,
            &pending.context_files,
            None,
        )
        .await;

        let harness = Arc::clone(self);
        let worker_id = worker_id.to_string();
        tokio::spawn(async move {
            if let Err(err) = harness
                .run_delegation(
                    worker_id.clone(),
                    &pending.role,
                    &task,
                    pending.context_files,
                )
                .await
            {
                harness
                    .fail_before_start(&worker_id, &format!("{err:#}"))
                    .await;
            }
        });
        Ok(())
    }

    /// Say durably that approved work is waiting to start, so it isn't lost if Meridian
    /// closes before it does. See [`HarnessEvent::WorkerQueued`].
    pub(super) async fn record_queued(
        &self,
        worker_id: &str,
        role: &str,
        task: &str,
        context_files: &[String],
        plan_step: Option<(&str, &str)>,
    ) {
        self.record(HarnessEvent::WorkerQueued {
            worker_id: worker_id.to_string(),
            role: role.to_string(),
            task: task.to_string(),
            context_files: context_files.to_vec(),
            plan_id: plan_step.map(|(plan, _)| plan.to_string()),
            step_id: plan_step.map(|(_, step)| step.to_string()),
        })
        .await;
    }

    pub async fn decline_delegation(&self, worker_id: &str, reason: &str) -> Result<()> {
        self.approvals
            .write()
            .await
            .remove(worker_id)
            .with_context(|| format!("no delegation `{worker_id}` is waiting for approval"))?;
        let reason = if reason.trim().is_empty() {
            "no reason given"
        } else {
            reason.trim()
        };
        if let Some(mut record) = self.worker(worker_id).await {
            record.status = WorkerStatus::Cancelled;
            record.summary = format!("Declined: {reason}");
            self.upsert(record).await;
        }
        self.record(HarnessEvent::WorkerStatusChanged {
            worker_id: worker_id.to_string(),
            status: WorkerStatus::Cancelled,
        })
        .await;
        self.record(HarnessEvent::DelegationDeclined {
            worker_id: worker_id.to_string(),
            reason: reason.to_string(),
        })
        .await;
        Ok(())
    }

    /// Whether the head agent should be told how this worker ended, forgetting it once
    /// asked — so its outcome is reported exactly once.
    pub async fn take_reportable(&self, worker_id: &str) -> bool {
        self.approved.write().await.remove(worker_id)
    }

    /// A worker that could not start: failed, said once. A worker already settled is left
    /// as it is, and one that never got a record (its role didn't resolve) gets one, so
    /// nothing waiting on it — a plan step, the rail — waits forever.
    pub(super) async fn fail_before_start(&self, worker_id: &str, reason: &str) {
        let existing = self.worker(worker_id).await;
        if existing.as_ref().is_some_and(|r| r.status.is_terminal()) {
            return;
        }
        let mut record = existing.unwrap_or_else(|| WorkerRecord {
            id: worker_id.to_string(),
            role: String::new(),
            status: WorkerStatus::Queued,
            task: String::new(),
            summary: String::new(),
            usage: Usage::default(),
            diff: None,
            branch: None,
            is_error: false,
        });
        record.status = WorkerStatus::Failed;
        record.is_error = true;
        record.summary = reason.to_string();
        self.upsert(record).await;
        self.cancels.write().await.remove(worker_id);
        self.record(HarnessEvent::WorkerFinished {
            worker_id: worker_id.to_string(),
            summary: reason.to_string(),
            usage: Usage::default(),
            diff: None,
            is_error: true,
        })
        .await;
    }

    /// Pick the role that will actually run, shedding to a fallback if the requested
    /// role's provider is rate-limited.
    ///
    /// Follows at most one hop: a fallback chain that is itself limited means the work
    /// runs anyway rather than searching, since the registry forbids cycles but not
    /// chains, and a degraded run beats no run.
    async fn resolve_role(&self, requested: &str) -> Result<String> {
        let registry = self.registry.read().await;
        let role = registry.get(requested)?;

        if !self.is_rate_limited(role.provider.as_str()).await {
            return Ok(requested.to_string());
        }

        match &role.fallback_role {
            Some(fallback) => {
                tracing::info!("{requested} is rate-limited; falling back to {fallback}");
                Ok(fallback.clone())
            }
            None => Ok(requested.to_string()),
        }
    }

    /// Send a worker to its role's fallback when the role's subscription is nearly spent
    /// and the fallback clearly has more room. See [`crate::allowance`].
    ///
    /// A hard task isn't handed to a local model this way: a small model failing at it
    /// saves nothing. It stays put, and waits for the window if it has to.
    async fn route_by_allowance(&self, worker_id: &str, role_name: String, hard: bool) -> String {
        use crate::allowance;
        let (role, fallback, shift_at) = {
            let registry = self.registry.read().await;
            let Some(role) = registry.roles.get(&role_name).cloned() else {
                return role_name;
            };
            let fallback = role
                .fallback_role
                .as_ref()
                .and_then(|name| registry.roles.get(name).map(|r| (name.clone(), r.clone())));
            (role, fallback, registry.limits.shift_at_window_percent)
        };
        let Some((fallback_name, fallback)) = fallback else {
            return role_name;
        };
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let used = |meter: &allowance::Meter| {
            let provider = match meter {
                allowance::Meter::Subscription(p) => Some(*p),
                _ => None,
            };
            async move {
                match provider {
                    Some(p) => self
                        .provider_windows(p)
                        .await
                        .and_then(|w| allowance::five_hour_used(&w, now)),
                    None => None,
                }
            }
        };
        let (from, to) = (allowance::meter(&role), allowance::meter(&fallback));
        if !matches!(from, allowance::Meter::Subscription(_))
            || shift_at == 0
            || (hard && to == allowance::Meter::Local)
        {
            return role_name;
        }
        let from_used = used(&from).await;
        let to_used = used(&to).await;
        match allowance::shift(&from, from_used, &to, to_used, shift_at) {
            Some(reason) => {
                tracing::info!("{role_name} → {fallback_name}: {reason}");
                self.record(HarnessEvent::WorkerRouted {
                    worker_id: worker_id.to_string(),
                    from: role_name,
                    to: fallback_name.clone(),
                    reason,
                })
                .await;
                fallback_name
            }
            None => role_name,
        }
    }

    /// Put `role` on the model its task calls for, and remember what was chosen. Returns
    /// why, when that isn't the role's own model. See [`crate::difficulty`].
    pub(super) async fn fit_model(
        &self,
        worker_id: &str,
        role: &mut crate::roles::Role,
        call: &crate::difficulty::Call,
    ) -> Option<String> {
        let limits = self.registry.read().await.limits.clone();
        // Only a step up looks at them, and reading Codex's means reading its files.
        let windows = if call.difficulty == crate::difficulty::Difficulty::Hard {
            self.provider_windows(role.provider.as_str())
                .await
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let choice = crate::difficulty::choose(role, call, &limits, &windows, now);
        let reason = choice.model.as_ref().map(|model| {
            tracing::info!(
                "{worker_id} runs on {model}: {} ({})",
                choice.difficulty.as_str(),
                choice.reason
            );
            role.model = Some(model.clone());
            format!("{}: {}", choice.difficulty.as_str(), choice.reason)
        });
        self.choices
            .write()
            .await
            .insert(worker_id.to_string(), choice);
        reason
    }

    /// Run one worker to completion.
    ///
    /// Never held for the usage window: the caller is waiting on the answer, and a tool
    /// call that waits hours would time out anyway.
    pub async fn delegate(
        self: &Arc<Self>,
        requested_role: &str,
        task: &str,
        context_files: Vec<String>,
    ) -> Result<WorkerRecord> {
        self.delegate_with(requested_role, task, context_files, None)
            .await
    }

    /// [`Harness::delegate`], with the checking level asked for. See [`crate::rigor`].
    pub async fn delegate_with(
        self: &Arc<Self>,
        requested_role: &str,
        task: &str,
        context_files: Vec<String>,
        rigor: Option<crate::rigor::Rigor>,
    ) -> Result<WorkerRecord> {
        let worker_id = format!("w-{}", Uuid::new_v4().simple());
        let task = match rigor {
            Some(rigor) => {
                self.set_rigor(&worker_id, rigor).await;
                with_rigor_note(task, rigor)
            }
            None => task.to_string(),
        };
        self.run_worker(worker_id, requested_role, &task, context_files, None, false)
            .await
    }

    /// Ask for a checking level for a worker's change. Its next verification uses it,
    /// raised if the change itself calls for more.
    pub async fn set_rigor(&self, worker_id: &str, rigor: crate::rigor::Rigor) {
        self.rigors
            .write()
            .await
            .insert(worker_id.to_string(), rigor);
    }

    /// [`Harness::delegate`], under an id chosen beforehand — the one an approved
    /// delegation was proposed with, so its card carries straight on. Work for the head
    /// agent or a plan: a clean finish is proposed for review by itself.
    pub(super) async fn run_delegation(
        self: &Arc<Self>,
        worker_id: String,
        requested_role: &str,
        task: &str,
        context_files: Vec<String>,
    ) -> Result<WorkerRecord> {
        let record = self
            .run_delegation_on(worker_id, requested_role, task, context_files, None)
            .await?;
        self.propose_finished(&record).await;
        Ok(record)
    }

    /// [`Harness::run_delegation`], with the worker's worktree branched from `base`
    /// instead of the current checkout.
    pub(crate) async fn run_delegation_on(
        self: &Arc<Self>,
        worker_id: String,
        requested_role: &str,
        task: &str,
        context_files: Vec<String>,
        base: Option<&str>,
    ) -> Result<WorkerRecord> {
        self.run_worker(worker_id, requested_role, task, context_files, base, true)
            .await
    }

    async fn run_worker(
        self: &Arc<Self>,
        worker_id: String,
        requested_role: &str,
        task: &str,
        context_files: Vec<String>,
        base: Option<&str>,
        may_hold: bool,
    ) -> Result<WorkerRecord> {
        let role_name = self.resolve_role(requested_role).await?;
        // The night shift (the one caller with a base) works on an open-ended goal round
        // after round, so its brief says nothing about how hard any one round is.
        let call = if base.is_none() {
            let rigor = self.rigors.read().await.get(&worker_id).copied();
            crate::difficulty::judge(task, context_files.len(), rigor)
        } else {
            crate::difficulty::Call {
                difficulty: Default::default(),
                reason: String::new(),
            }
        };
        let hard = call.difficulty == crate::difficulty::Difficulty::Hard
            && self.registry.read().await.limits.match_difficulty;
        let role_name = self.route_by_allowance(&worker_id, role_name, hard).await;
        self.check_budget().await?;
        // Cloned out of the lock: the worker runs for minutes and must not hold it.
        let mut role = self.registry.read().await.get(&role_name)?.clone();

        let (stop, mut stopped) = tokio::sync::watch::channel(false);
        self.cancels.write().await.insert(worker_id.clone(), stop);

        self.upsert(WorkerRecord {
            id: worker_id.clone(),
            role: role_name.clone(),
            status: WorkerStatus::Queued,
            task: task.to_string(),
            summary: String::new(),
            usage: Usage::default(),
            diff: None,
            branch: None,
            is_error: false,
        })
        .await;

        let mut closed = self.closed.subscribe();
        if may_hold {
            self.hold_for_window(
                &worker_id,
                &role_name,
                &role,
                task,
                &mut stopped,
                &mut closed,
            )
            .await;
        }

        // At most so many run at once; the rest stay queued until one finishes. Stopping a
        // queued worker stops the wait too, and so does closing the project.
        let _slot = tokio::select! {
            permit = Arc::clone(&self.worker_slots).acquire_owned() => permit.ok(),
            _ = stopped.wait_for(|stop| *stop) => None,
            _ = closed.wait_for(|closed| *closed) => None,
        };
        // Stopped while held or queued: it never started, so nothing is prepared for it.
        // A worktree's setup can take minutes, and would only be thrown away along with an
        // empty branch left behind.
        if *stopped.borrow() {
            return Ok(self
                .stopped_before_start(&worker_id, &role_name, task)
                .await);
        }
        // The project closed before it started: nothing is recorded, so the next open of
        // the project finds it still queued (or held) and picks it up from there.
        if self.is_closed() {
            self.cancels.write().await.remove(&worker_id);
            self.approved.write().await.remove(&worker_id);
            let record = self.worker(&worker_id).await;
            return record.context("the worker's record went missing");
        }
        let (timeout_mins, stall_secs) = {
            let limits = &self.registry.read().await.limits;
            (limits.worker_timeout_mins, limits.stall_secs)
        };

        // Chosen as it starts, not when it was queued: a window can fill while it waits.
        let model_reason = self.fit_model(&worker_id, &mut role, &call).await;

        // Shared-mode workers queue behind each other; say so rather than looking hung.
        if role.isolation == crate::roles::Isolation::Shared {
            self.set_status(&worker_id, WorkerStatus::Blocked).await;
        }

        // Bootstrapping a worktree can take minutes on a cold `npm ci`; without a status
        // of its own the worker just looks hung.
        if matches!(
            role.isolation,
            crate::roles::Isolation::Worktree | crate::roles::Isolation::Readonly
        ) {
            self.set_status(&worker_id, WorkerStatus::Preparing).await;
        }

        let workspace = match self
            .workspaces
            .prepare_from(&worker_id, role.isolation, base.unwrap_or("HEAD"))
            .await
            .context("preparing the worker's workspace")
        {
            Ok(workspace) => workspace,
            Err(err) => {
                // Settled here, not left "preparing" for good: a worker stuck in a live
                // state also keeps its project from ever suspending.
                self.fail_before_start(&worker_id, &format!("{err:#}"))
                    .await;
                return Err(err);
            }
        };

        self.record(HarnessEvent::WorkerSpawned {
            worker_id: worker_id.clone(),
            role: role_name.clone(),
            provider: role.provider.as_str().to_string(),
            model: role.model.clone(),
            isolation: role.isolation.as_str().to_string(),
            cwd: workspace.cwd.display().to_string(),
            number: 0,
            task: task.to_string(),
            model_reason,
        })
        .await;

        self.store
            .lock()
            .await
            .create_run(
                &worker_id,
                &self.session_id,
                &role_name,
                role.provider.as_str(),
                role.model.as_deref(),
                role.isolation.as_str(),
            )
            .ok();

        self.set_status(&worker_id, WorkerStatus::Running).await;

        // What the notes say that bears on this task travels with it: the worker can't
        // reach the notes folder, and the head agent may not have thought to pass it on.
        let mut task_text = task.to_string();
        if let Some(notes) = self.notes().await {
            let given = notes.worker_context(task, self.workspaces.project_root());
            if !given.is_empty() {
                task_text = format!("{}\n\n{given}", task.trim_end());
            }
        }

        // The mock backend is scripted by its task text and echoes it back.
        if role.provider != crate::roles::Provider::Mock {
            task_text.push_str(REPORT_SHAPE);
            if !crate::done::points_of(task).is_empty() {
                task_text.push_str(crate::done::WORKER_NOTE);
            }
        }

        let spec = WorkerSpec {
            run_id: worker_id.clone(),
            role_name: role_name.clone(),
            role: role.clone(),
            task: task_text,
            cwd: workspace.cwd.clone(),
            context_files,
            extras: self.extras_snapshot().await,
            resume_session_id: None,
        };

        // Dropping the worker's future kills its process: `claude` and `codex` are spawned
        // with `kill_on_drop`, and an HTTP request is abandoned when its future goes. So
        // one select here stops every backend the same way.
        let mut stall = None;
        let outcome = if *stopped.borrow() {
            // Stopped while its workspace was still being prepared: never start it.
            Ok(stopped_outcome())
        } else {
            let (sink, activity, forwarded) = recovery::watched_sink(&self.events);
            let outcome = tokio::select! {
                outcome = agents::run_worker(&spec, &sink) => outcome,
                _ = stopped.wait_for(|stop| *stop) => Ok(stopped_outcome()),
                // A CLI that hangs would otherwise hold its slot, and its worktree, for
                // good. Dropping the future kills it, as a stop does.
                _ = tokio::time::sleep(std::time::Duration::from_secs(timeout_mins.saturating_mul(60))) => {
                    Ok(timed_out_outcome(timeout_mins))
                }
                // Long before that, a worker that has gone quiet or is going round in
                // circles is stopped, and given one more go below.
                found = recovery::stalled(activity, std::time::Duration::from_secs(stall_secs)) => {
                    let outcome = agents::RunOutcome {
                        text: found.describe(),
                        is_error: true,
                        ..Default::default()
                    };
                    stall = Some(found);
                    Ok(outcome)
                }
            };
            // Everything it said reaches the app before it is announced finished.
            drop(sink);
            let _ = forwarded.await;
            outcome
        };
        self.cancels.write().await.remove(&worker_id);

        // A backend that failed to launch is still a finished worker, not a lost one.
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(err) => {
                tracing::warn!(worker_id = %worker_id, "worker failed: {err:#}");
                agents::RunOutcome {
                    text: format!("{err:#}"),
                    is_error: true,
                    ..Default::default()
                }
            }
        };

        // Commit before teardown so a reviewable diff outlives the worktree.
        let diff = workspace.diff().await.unwrap_or_default();
        let branch = workspace.mergeable_branch().map(str::to_string);
        if branch.is_some() && diff.files_changed > 0 {
            let message = if outcome.cancelled {
                format!("harness: {role_name} ({worker_id}) — stopped before finishing")
            } else {
                format!("harness: {role_name} ({worker_id})")
            };
            workspace.commit(&message).await.ok();
        }
        let workspace_cwd = workspace.cwd.clone();
        if let Err(err) = workspace.release().await {
            tracing::warn!(
                "failed to release workspace {}: {err:#}",
                workspace_cwd.display()
            );
        }

        {
            let store = self.store.lock().await;
            store
                .record_usage(
                    &self.session_id,
                    &worker_id,
                    role.billed_as(),
                    role.model.as_deref(),
                    &outcome.usage,
                    outcome.cost_usd,
                )
                .ok();
            store
                .finish_run(
                    &worker_id,
                    if outcome.cancelled {
                        "cancelled"
                    } else if outcome.is_error {
                        "failed"
                    } else {
                        "done"
                    },
                )
                .ok();
            if let Some(backend_session_id) = &outcome.backend_session_id {
                store
                    .set_backend_session_id(&worker_id, backend_session_id)
                    .ok();
            }
        }

        let mut record = WorkerRecord {
            id: worker_id.clone(),
            role: role_name,
            status: if outcome.cancelled {
                WorkerStatus::Cancelled
            } else if outcome.is_error {
                WorkerStatus::Failed
            } else {
                WorkerStatus::Done
            },
            task: task.to_string(),
            summary: outcome.text.clone(),
            usage: outcome.usage,
            diff: (diff.files_changed > 0).then(|| diff.clone()),
            branch,
            is_error: outcome.is_error,
        };
        // Stalled, or its provider failed under it: one more go, said on its card.
        let recovery = self.plan_recovery(&record, stall.as_ref()).await;
        if recovery.is_some() {
            record.summary = format!(
                "{}\n\n{}",
                record.summary.trim_end(),
                recovery::RECOVERY_NOTE
            );
        }
        // The record is final before anything reads it as over: a status of Cancelled set
        // while the branch was still being committed showed a stopped worker with no
        // summary, no diff and no error to whatever polled it in between.
        self.upsert(record.clone()).await;
        // Announced before `WorkerFinished`, which carries only `is_error`: without this a
        // stopped worker would be indistinguishable from a failed one.
        if outcome.cancelled {
            self.record(HarnessEvent::WorkerStatusChanged {
                worker_id: worker_id.clone(),
                status: WorkerStatus::Cancelled,
            })
            .await;
        }

        self.record(HarnessEvent::WorkerFinished {
            worker_id: worker_id.clone(),
            summary: record.summary.clone(),
            usage: outcome.usage,
            diff: record.diff.clone(),
            is_error: outcome.is_error,
        })
        .await;
        if let Some(recovery) = recovery {
            self.start_recovery(&worker_id, recovery).await;
        }

        Ok(record)
    }

    /// A worker stopped before it started: cancelled, with nothing to show.
    async fn stopped_before_start(
        &self,
        worker_id: &str,
        role_name: &str,
        task: &str,
    ) -> WorkerRecord {
        self.cancels.write().await.remove(worker_id);
        let outcome = stopped_outcome();
        let record = WorkerRecord {
            id: worker_id.to_string(),
            role: role_name.to_string(),
            status: WorkerStatus::Cancelled,
            task: task.to_string(),
            summary: outcome.text.clone(),
            usage: Usage::default(),
            diff: None,
            branch: None,
            is_error: true,
        };
        // Final before it reads as over, as for a worker stopped mid-run.
        self.upsert(record.clone()).await;
        self.record(HarnessEvent::WorkerStatusChanged {
            worker_id: worker_id.to_string(),
            status: WorkerStatus::Cancelled,
        })
        .await;
        self.record(HarnessEvent::WorkerFinished {
            worker_id: worker_id.to_string(),
            summary: outcome.text,
            usage: Usage::default(),
            diff: None,
            is_error: true,
        })
        .await;
        record
    }

    /// Put a worker's finished change in front of the person, as a native subagent's
    /// is. Waiting for the head agent to call `request_merge` left work stranded whenever
    /// it forgot, or named the wrong project. Proposing lands nothing; a failed or
    /// stopped worker's partial change is left to be proposed on purpose.
    pub async fn propose_finished(self: &Arc<Self>, record: &WorkerRecord) {
        if record.branch.is_none() || record.diff.is_none() || record.status != WorkerStatus::Done {
            return;
        }
        if let Err(err) = self.request_merge(&record.id).await {
            tracing::warn!("could not propose {} for review: {err:#}", record.id);
        }
    }

    /// Hold edit work while its provider's five-hour window is nearly spent, so the
    /// subscription isn't run dry mid-task and the head agent keeps room to talk.
    ///
    /// Only workers that change files are held: reviews and tests are light, and the
    /// merge gate waits on them. Returns when the window resets, when the person starts
    /// the worker by hand, or when it is stopped or the project closes (the caller notices
    /// those itself).
    async fn hold_for_window(
        &self,
        worker_id: &str,
        role_name: &str,
        role: &crate::roles::Role,
        task: &str,
        stopped: &mut tokio::sync::watch::Receiver<bool>,
        closed: &mut tokio::sync::watch::Receiver<bool>,
    ) {
        use crate::roles::Isolation;
        // Held when Meridian last closed: held again, for what is left of that hold.
        let restored = self.restored_holds.write().await.remove(worker_id);
        if restored.is_none() && !matches!(role.isolation, Isolation::Worktree | Isolation::Shared)
        {
            return;
        }
        let threshold = self.registry.read().await.limits.hold_at_window_percent;
        if restored.is_none() && threshold == 0 {
            return;
        }
        let release = Arc::new(tokio::sync::Notify::new());
        self.holds
            .write()
            .await
            .insert(worker_id.to_string(), Arc::clone(&release));

        // Released, stopped or closed: no more holding.
        let mut over = false;
        if let Some((reason, until)) = restored {
            let now = time::OffsetDateTime::now_utc().unix_timestamp();
            if until > now {
                self.set_status(worker_id, WorkerStatus::Held).await;
                self.record(HarnessEvent::WorkerHeld {
                    worker_id: worker_id.to_string(),
                    role: role_name.to_string(),
                    task: task.to_string(),
                    reason,
                    until,
                })
                .await;
                let wait = std::time::Duration::from_secs((until - now) as u64 + 30);
                tokio::select! {
                    _ = tokio::time::sleep(wait) => {}
                    _ = release.notified() => over = true,
                    _ = stopped.wait_for(|stop| *stop) => over = true,
                    _ = closed.wait_for(|closed| *closed) => over = true,
                }
            }
        }

        let provider = role.provider.as_str();
        while !over && threshold > 0 {
            let now = time::OffsetDateTime::now_utc().unix_timestamp();
            let Some((used, until)) = self
                .provider_windows(provider)
                .await
                .and_then(|windows| crate::quota::hold_until(&windows, threshold, now))
            else {
                break;
            };
            let name = match provider {
                "claude" => "Claude",
                "codex" => "Codex",
                other => other,
            };
            let reason = format!(
                "{name}'s five-hour window is {used:.0}% used, so this waits for it to reset \
                 (the line is {threshold}%, under Settings › Build › Limits)"
            );
            self.set_status(worker_id, WorkerStatus::Held).await;
            self.record(HarnessEvent::WorkerHeld {
                worker_id: worker_id.to_string(),
                role: role_name.to_string(),
                task: task.to_string(),
                reason,
                until,
            })
            .await;
            // A little past the reset, so the next figure belongs to the new window.
            let wait = std::time::Duration::from_secs((until - now).max(0) as u64 + 30);
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = release.notified() => over = true,
                _ = stopped.wait_for(|stop| *stop) => over = true,
                _ = closed.wait_for(|closed| *closed) => over = true,
            }
        }

        // Closed while held: it stays held as far as the event log knows, so the next
        // open holds it again.
        if self.holds.write().await.remove(worker_id).is_some()
            && !self.is_closed()
            && self
                .worker(worker_id)
                .await
                .is_some_and(|w| w.status == WorkerStatus::Held)
        {
            self.set_status(worker_id, WorkerStatus::Queued).await;
        }
    }

    /// The latest usage windows a provider has reported, when it reports any.
    async fn provider_windows(&self, provider: &str) -> Option<Vec<crate::quota::QuotaWindow>> {
        match provider {
            "claude" => self
                .claude_quota_snapshot()
                .await
                .map(|(_, windows)| windows),
            "codex" => tokio::task::spawn_blocking(crate::quota::codex_quota)
                .await
                .ok()
                .map(|quota| quota.windows),
            _ => None,
        }
    }

    /// Start a held worker now instead of at the window's reset. False when it isn't held.
    pub async fn release_hold(&self, worker_id: &str) -> bool {
        match self.holds.read().await.get(worker_id) {
            Some(release) => {
                release.notify_one();
                true
            }
            None => false,
        }
    }

    /// Fresh tokens this project has spent in the last five hours: input, cache writes and
    /// output, not cache reads. What `limits.budget_tokens_5h` is measured against.
    pub async fn fresh_tokens_5h(&self) -> u64 {
        self.store
            .lock()
            .await
            .usage_window(5 * 60 * 60)
            .unwrap_or_default()
            .iter()
            .map(|p| {
                p.usage.input_tokens + p.usage.cache_creation_input_tokens + p.usage.output_tokens
            })
            .sum()
    }

    /// Refuse new work once the project's five-hour budget is spent, with a reason the
    /// head agent can pass on. Work already running finishes.
    async fn check_budget(&self) -> Result<()> {
        let Some(budget) = self.registry.read().await.limits.budget_tokens_5h else {
            return Ok(());
        };
        let spent = self.fresh_tokens_5h().await;
        if spent >= budget {
            bail!(
                "this project's budget is spent: {spent} of {budget} tokens in the last five \
                 hours (limits.budget_tokens_5h). No new workers start until older usage ages \
                 out of the window, or the person raises the limit under Settings › Build › Limits"
            );
        }
        Ok(())
    }

    /// Start a worker and return immediately, so the orchestrator can fan out. The head
    /// agent is told how it ended when it finishes, so it never has to poll.
    pub async fn delegate_async(
        self: &Arc<Self>,
        role: &str,
        task: &str,
        context_files: Vec<String>,
    ) -> Result<String> {
        self.delegate_async_with(role, task, context_files, None)
            .await
    }

    /// [`Harness::delegate_async`], with the checking level asked for.
    pub async fn delegate_async_with(
        self: &Arc<Self>,
        role: &str,
        task: &str,
        context_files: Vec<String>,
        rigor: Option<crate::rigor::Rigor>,
    ) -> Result<String> {
        // Validate before detaching, so a bad role name is an error the orchestrator sees
        // now rather than a worker that mysteriously fails later.
        let resolved = self.resolve_role(role).await?;
        self.registry.read().await.get(&resolved)?;
        self.check_budget().await?;

        // One id from start to finish: the one returned here is the one the worker runs
        // under, so `check_workers`, the rail and the merge gate all agree on it.
        let worker_id = format!("w-{}", Uuid::new_v4().simple());
        let task = match rigor {
            Some(rigor) => {
                self.set_rigor(&worker_id, rigor).await;
                with_rigor_note(task, rigor)
            }
            None => task.to_string(),
        };
        let task = task.as_str();
        self.upsert(WorkerRecord {
            id: worker_id.clone(),
            role: resolved.clone(),
            status: WorkerStatus::Queued,
            task: task.to_string(),
            summary: String::new(),
            usage: Usage::default(),
            diff: None,
            branch: None,
            is_error: false,
        })
        .await;
        self.approved.write().await.insert(worker_id.clone());
        self.record_queued(&worker_id, &resolved, task, &context_files, None)
            .await;

        let harness = Arc::clone(self);
        let id = worker_id.clone();
        let task = task.to_string();
        tokio::spawn(async move {
            if let Err(err) = harness
                .run_delegation(id.clone(), &resolved, &task, context_files)
                .await
            {
                harness.fail_before_start(&id, &format!("{err:#}")).await;
            }
        });

        Ok(worker_id)
    }
}

/// A task with what its checking level asks of the worker, when it asks anything.
pub(super) fn with_rigor_note(task: &str, rigor: crate::rigor::Rigor) -> String {
    match rigor.worker_note() {
        Some(note) => format!("{}\n\n{note}", task.trim_end()),
        None => task.to_string(),
    }
}
