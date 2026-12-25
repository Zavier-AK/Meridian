//! Sending a finished change back to its worker with what to fix.

use super::*;

impl Harness {
    /// Send a finished worker's change back for another pass, with the person's review.
    ///
    /// The worker reopens its own branch at the path it had, so a Claude worker carries on
    /// its conversation; other backends get the original task with the review appended.
    /// Its proposed merge is withdrawn while it works and proposed again — and checked
    /// again — when it finishes. Returns the revision number; the work runs in the
    /// background and reports through the usual worker events.
    pub async fn revise(
        self: &Arc<Self>,
        worker_id: &str,
        note: &str,
        comments: &[crate::revise::ReviewComment],
    ) -> Result<u32> {
        if crate::revise::is_empty(note, comments) {
            bail!("say what should change — a comment or a note");
        }
        self.revise_with(
            worker_id,
            crate::revise::feedback(note, comments),
            RevisedBy::Person,
        )
        .await
    }

    /// The head agent sends a finished worker's change back, typically after its checks
    /// failed: the same pass as [`Harness::revise`], briefed as coming from the head
    /// agent rather than the person, and capped so the two cannot loop forever. Its
    /// outcome is reported to the head agent when it finishes.
    pub async fn revise_from_head(
        self: &Arc<Self>,
        worker_id: &str,
        feedback: &str,
    ) -> Result<u32> {
        if feedback.trim().is_empty() {
            bail!("say what should change");
        }
        if self.auto_fixing(worker_id).await {
            bail!(
                "its checks failed and Meridian already sent it back to fix them; you will \
                 hear how it went, so end your turn rather than sending it back again"
            );
        }
        let done = self.revision_count(worker_id).await;
        if done >= MAX_HEAD_REVISIONS {
            bail!(
                "this change has been sent back {done} times already; tell the person what is \
                 still wrong and let them decide, rather than sending it back again"
            );
        }
        let revision = self
            .revise_with(
                worker_id,
                crate::revise::head_feedback(feedback),
                RevisedBy::Head,
            )
            .await?;
        self.approved.write().await.insert(worker_id.to_string());
        Ok(revision)
    }

    /// [`Harness::revise`] with the brief already written.
    pub(super) async fn revise_with(
        self: &Arc<Self>,
        worker_id: &str,
        feedback: String,
        by: RevisedBy,
    ) -> Result<u32> {
        let record = self
            .worker(worker_id)
            .await
            .with_context(|| format!("no worker `{worker_id}`"))?;
        let branch = record
            .branch
            .clone()
            .with_context(|| format!("worker `{worker_id}` left nothing on a branch to revise"))?;
        if !matches!(
            record.status,
            WorkerStatus::Done | WorkerStatus::Failed | WorkerStatus::Cancelled
        ) {
            bail!("it is still working — send comments once it has finished");
        }
        if self.landed.read().await.contains_key(worker_id) {
            bail!("this change has already landed; ask for a follow-up instead");
        }
        if self.discarded.read().await.contains(worker_id) {
            bail!("this change was discarded");
        }
        // A check still running would finish against the old tip — and might land it.
        if matches!(
            self.verification(worker_id).await,
            Some(VerificationState::Running { .. })
        ) {
            bail!("its checks are still running — send the comments when they finish");
        }
        let mut role = self.registry.read().await.get(&record.role)?.clone();

        // Claimed in one step, checked and taken together: two sends-back at once (the
        // person's and the head agent's) must not both start a pass on one worktree.
        let (stop, stopped) = tokio::sync::watch::channel(false);
        {
            let mut cancels = self.cancels.write().await;
            if cancels.contains_key(worker_id) {
                bail!("it is still working — send comments once it has finished");
            }
            cancels.insert(worker_id.to_string(), stop);
        }

        let revision = {
            let mut revisions = self.revisions.write().await;
            let n = revisions.entry(worker_id.to_string()).or_insert(0);
            *n += 1;
            *n
        };
        // Withdrawn until the new pass is done, so nothing lands the old version meanwhile.
        self.pending_merges.write().await.remove(worker_id);
        self.verifications.write().await.remove(worker_id);

        let resume = if role.provider.runs_claude_cli() {
            self.store
                .lock()
                .await
                .backend_session_id(worker_id)
                .ok()
                .flatten()
        } else {
            None
        };
        let task = if resume.is_some() {
            feedback.clone()
        } else {
            format!("{}\n\n---\n\n{feedback}", record.task.trim())
        };

        // What it ran on wasn't enough, so the next pass may get a stronger model. After a
        // restart the choice is made again from the task, which gives the same answer.
        let before = match self.choices.read().await.get(worker_id) {
            Some(choice) => choice.difficulty,
            None => {
                let rigor = self.rigors.read().await.get(worker_id).copied();
                crate::difficulty::judge(&record.task, 0, rigor).difficulty
            }
        };
        let failed_rounds = if by == RevisedBy::Checks {
            self.auto_fix_rounds(worker_id).await
        } else {
            0
        };
        let call = crate::difficulty::after_send_back(before, failed_rounds);
        let model_reason = self.fit_model(worker_id, &mut role, &call).await;

        // Before returning, so nobody reads the old pass's "done" as this one's.
        self.set_status(worker_id, WorkerStatus::Preparing).await;
        self.record(HarnessEvent::WorkerRevising {
            worker_id: worker_id.to_string(),
            revision,
            feedback,
            by,
            model: role.model.clone(),
            model_reason,
        })
        .await;

        // A branch that no longer merges with the checkout first takes in what landed
        // since, so this pass can resolve the conflict rather than add to it.
        let catch_up = !self.workspaces.merges_cleanly(&branch).await;

        let harness = Arc::clone(self);
        let worker_id = worker_id.to_string();
        tokio::spawn(async move {
            harness
                .run_revision(
                    worker_id, record, role, branch, task, resume, revision, stopped, catch_up,
                )
                .await;
        });
        Ok(revision)
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_revision(
        self: Arc<Self>,
        worker_id: String,
        record: WorkerRecord,
        role: crate::roles::Role,
        branch: String,
        task: String,
        resume: Option<String>,
        revision: u32,
        mut stopped: tokio::sync::watch::Receiver<bool>,
        catch_up: bool,
    ) {
        let workspace = match self.workspaces.reopen(&worker_id, &branch).await {
            Ok(workspace) => workspace,
            Err(err) => {
                self.cancels.write().await.remove(&worker_id);
                // The earlier work is untouched on its branch: put it back up for review.
                self.finish_revision(
                    &worker_id,
                    &record,
                    &branch,
                    agents::RunOutcome {
                        text: format!("could not start another pass: {err:#}"),
                        is_error: true,
                        ..Default::default()
                    },
                )
                .await;
                return;
            }
        };
        self.set_status(&worker_id, WorkerStatus::Running).await;

        let mut task = task;
        let mut conflicts = Vec::new();
        if catch_up {
            if let Ok(head) = self.workspaces.head().await {
                match workspace.merge_in(&head).await {
                    Ok(files) => conflicts = files,
                    Err(err) => {
                        tracing::warn!("could not merge the checkout into {branch}: {err:#}")
                    }
                }
            }
            if !conflicts.is_empty() {
                task = format!(
                    "{}\n\nFirst: the person's branch has changed since you started, and it \
                     has just been merged into yours. These files have merge conflicts: {}. \
                     Resolve every conflict marker (<<<<<<<, =======, >>>>>>>), keeping what \
                     both sides meant, before anything else. Do not commit; that is done for \
                     you.",
                    task.trim_end(),
                    conflicts.join(", ")
                );
            }
        }

        let spec = WorkerSpec {
            run_id: worker_id.clone(),
            role_name: record.role.clone(),
            role: role.clone(),
            task,
            cwd: workspace.cwd.clone(),
            context_files: Vec::new(),
            extras: self.extras_snapshot().await,
            resume_session_id: resume,
        };
        let (timeout_mins, stall_secs) = {
            let limits = &self.registry.read().await.limits;
            (limits.worker_timeout_mins, limits.stall_secs)
        };
        let outcome = if *stopped.borrow() {
            Ok(stopped_outcome())
        } else {
            // The same rails as a first run: a pass that hangs or loops is stopped, with
            // what it wrote kept. It is not given yet another go.
            let (sink, activity, forwarded) = recovery::watched_sink(&self.events);
            let outcome = tokio::select! {
                outcome = agents::run_worker(&spec, &sink) => outcome,
                _ = stopped.wait_for(|stop| *stop) => Ok(stopped_outcome()),
                // The same limit as a first pass: a CLI that hangs would otherwise hold
                // its worktree, and keep the change from ever being proposed again.
                _ = tokio::time::sleep(std::time::Duration::from_secs(timeout_mins.saturating_mul(60))) => {
                    Ok(timed_out_outcome(timeout_mins))
                }
                found = recovery::stalled(activity, std::time::Duration::from_secs(stall_secs)) => {
                    Ok(agents::RunOutcome {
                        text: found.describe(),
                        is_error: true,
                        ..Default::default()
                    })
                }
            };
            drop(sink);
            let _ = forwarded.await;
            outcome
        };
        self.cancels.write().await.remove(&worker_id);
        let mut outcome = outcome.unwrap_or_else(|err| agents::RunOutcome {
            text: format!("{err:#}"),
            is_error: true,
            ..Default::default()
        });
        // Conflict markers left behind would land as text: back the merge out instead, and
        // say so. The branch keeps everything it had before this pass.
        if !conflicts.is_empty() && workspace.conflicts_remain(&conflicts) {
            if let Err(err) = workspace.abort_merge().await {
                tracing::warn!("could not back out the merge on {branch}: {err:#}");
            }
            outcome.is_error = true;
            outcome.text = format!(
                "Left merge conflicts unresolved in {}, so the merge was backed out and the \
                 branch is as it was. {}",
                conflicts.join(", "),
                outcome.text
            );
        }

        let message = if outcome.cancelled {
            format!(
                "harness: {} ({worker_id}) — revision {revision}, stopped",
                record.role
            )
        } else {
            format!(
                "harness: {} ({worker_id}) — revision {revision}",
                record.role
            )
        };
        workspace.commit(&message).await.ok();
        if let Err(err) = workspace.release().await {
            tracing::warn!("failed to release the revision worktree for {worker_id}: {err:#}");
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
            if let Some(backend_session_id) = &outcome.backend_session_id {
                store
                    .set_backend_session_id(&worker_id, backend_session_id)
                    .ok();
            }
        }
        self.finish_revision(&worker_id, &record, &branch, outcome)
            .await;
    }

    /// Record how a pass ended, and put the branch — all of its passes — back up for review.
    async fn finish_revision(
        self: &Arc<Self>,
        worker_id: &str,
        before: &WorkerRecord,
        branch: &str,
        outcome: agents::RunOutcome,
    ) {
        if outcome.cancelled {
            self.set_status(worker_id, WorkerStatus::Cancelled).await;
        }
        let diff = self
            .workspaces
            .branch_diffstat(branch)
            .await
            .unwrap_or_default();
        let mut usage = before.usage;
        usage.add(&outcome.usage);
        let record = WorkerRecord {
            id: worker_id.to_string(),
            role: before.role.clone(),
            status: if outcome.cancelled {
                WorkerStatus::Cancelled
            } else if outcome.is_error {
                WorkerStatus::Failed
            } else {
                WorkerStatus::Done
            },
            task: before.task.clone(),
            summary: outcome.text.clone(),
            usage,
            diff: (diff.files_changed > 0).then(|| diff.clone()),
            branch: Some(branch.to_string()),
            is_error: outcome.is_error,
        };
        self.upsert(record.clone()).await;
        self.record(HarnessEvent::WorkerFinished {
            worker_id: worker_id.to_string(),
            summary: outcome.text,
            // Every pass so far, as the card shows it.
            usage: record.usage,
            diff: record.diff.clone(),
            is_error: outcome.is_error,
        })
        .await;
        if record.diff.is_some() {
            if let Err(err) = self.request_merge(worker_id).await {
                tracing::warn!("could not propose {worker_id} again: {err:#}");
            }
        }
    }

    /// How many times a worker's change has been sent back.
    pub async fn revision_count(&self, worker_id: &str) -> u32 {
        self.revisions
            .read()
            .await
            .get(worker_id)
            .copied()
            .unwrap_or(0)
    }
}
