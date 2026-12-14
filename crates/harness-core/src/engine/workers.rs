//! The worker table: lookups, restoring workers from an earlier run, and the snapshot the UI replays.

use super::*;

impl Harness {
    /// Stop a running worker. Returns false if it is not running, or already finished.
    ///
    /// Its process is killed, whatever it had written is committed to its branch so
    /// nothing is lost, and it finishes with status `Cancelled`.
    pub async fn cancel_worker(&self, worker_id: &str) -> bool {
        // Stopping one that never started is declining it.
        if self.approvals.read().await.contains_key(worker_id) {
            return self
                .decline_delegation(worker_id, "stopped by the person")
                .await
                .is_ok();
        }
        match self.cancels.read().await.get(worker_id) {
            Some(stop) => stop.send(true).is_ok(),
            None => false,
        }
    }

    pub async fn worker(&self, worker_id: &str) -> Option<WorkerRecord> {
        self.workers.read().await.get(worker_id).cloned()
    }

    /// Spoken numbers by worker id — "worker 3" — in the order this session started them.
    pub async fn worker_numbers(&self) -> HashMap<String, u32> {
        self.worker_numbers.read().await.clone()
    }

    pub async fn workers(&self) -> Vec<WorkerRecord> {
        let mut all: Vec<_> = self.workers.read().await.values().cloned().collect();
        all.sort_by(|a, b| a.id.cmp(&b.id));
        all
    }

    /// Pick up the work an earlier run of the app left behind. Everything a session
    /// knows lives in memory, but finished work is on `harness/…` branches and its story
    /// is in the event log: a branch with changes not yet in the checkout comes back as a
    /// finished worker, and one that had been proposed comes back waiting for review,
    /// with its checks if they had finished. Returns how many came back.
    ///
    /// Workers that never committed anything (a crash mid-run) are not touched: their
    /// worktree is left where it is, since this process cannot tell it from one another
    /// copy of Meridian is still using.
    pub async fn restore(&self) -> Result<usize> {
        let branches = self.workspaces.harness_branches().await?;
        let mut restored = 0;
        for branch in branches {
            let Some(worker_id) = branch
                .strip_prefix(&format!("{}/", crate::isolation::BRANCH_PREFIX))
                .map(str::to_string)
            else {
                continue;
            };
            if self.worker(&worker_id).await.is_some() {
                continue;
            }
            if self.workspaces.is_merged(&branch).await.unwrap_or(true) {
                continue;
            }
            let history = self
                .store
                .lock()
                .await
                .worker_history(&worker_id)
                .unwrap_or_default();
            // A branch with no story is not one of ours to explain (a night shift's, or
            // made by hand); it stays where it is, unlisted.
            let Some(record) = restored_record(&worker_id, &branch, &history) else {
                continue;
            };
            let Ok(diff) = self.workspaces.branch_diffstat(&branch).await else {
                continue;
            };
            if diff.files_changed == 0 {
                continue;
            }
            let proposed = history
                .iter()
                .any(|e| matches!(e, HarnessEvent::MergeRequested { .. }));
            let report = history.iter().rev().find_map(|e| match e {
                HarnessEvent::VerificationFinished { report, .. } => Some(report.clone()),
                _ => None,
            });

            {
                let mut numbers = self.worker_numbers.write().await;
                let next = numbers.len() as u32 + 1;
                numbers.entry(worker_id.clone()).or_insert(next);
            }
            self.upsert(WorkerRecord {
                diff: Some(diff),
                ..record
            })
            .await;
            if proposed {
                self.pending_merges
                    .write()
                    .await
                    .insert(worker_id.clone(), branch.clone());
                if let Some(report) = report {
                    self.verifications
                        .write()
                        .await
                        .insert(worker_id.clone(), VerificationState::Done { report });
                }
            }
            restored += 1;
        }
        restored += self.restore_waiting_on_the_person().await?;
        Ok(restored)
    }

    /// What an earlier run left waiting on the person and nothing else: delegations
    /// proposed under `Ask` and never answered, and the plan they were reviewing. Neither
    /// had run anything, so neither has a branch to come back from; both are in the event
    /// log. They come back exactly as they were — still waiting, nothing started. Returns
    /// how many delegations came back.
    async fn restore_waiting_on_the_person(&self) -> Result<usize> {
        let (requested, plans) = {
            let store = self.store.lock().await;
            (
                store.project_events_of(&self.session_id, "delegation_requested")?,
                store.project_events_of(&self.session_id, "plan_updated")?,
            )
        };

        let mut restored = 0;
        for event in requested {
            let HarnessEvent::DelegationRequested {
                worker_id,
                role,
                task,
            } = event
            else {
                continue;
            };
            if self.worker(&worker_id).await.is_some() {
                continue;
            }
            // Answered — approved, declined, stopped — if anything was said of it since.
            let history = self
                .store
                .lock()
                .await
                .worker_history(&worker_id)
                .unwrap_or_default();
            if !matches!(
                history.last(),
                Some(HarnessEvent::DelegationRequested { .. })
            ) {
                continue;
            }
            self.approvals.write().await.insert(
                worker_id.clone(),
                PendingDelegation {
                    role: role.clone(),
                    task: task.clone(),
                    // Not recorded with the request; the task is self-contained.
                    context_files: Vec::new(),
                },
            );
            self.upsert(WorkerRecord {
                id: worker_id,
                role,
                status: WorkerStatus::AwaitingApproval,
                task,
                summary: String::new(),
                usage: Usage::default(),
                diff: None,
                branch: None,
                is_error: false,
            })
            .await;
            restored += 1;
        }

        // Each plan as it was last recorded; a draft the person was still reviewing comes
        // back. A newer draft replaces older ones, as it did when it was proposed.
        let mut latest: HashMap<String, crate::plan::Plan> = HashMap::new();
        let mut order = Vec::new();
        for event in plans {
            if let HarnessEvent::PlanUpdated { plan } = event {
                order.push(plan.id.clone());
                latest.insert(plan.id.clone(), plan);
            }
        }
        let draft = order
            .iter()
            .rev()
            .filter_map(|id| latest.get(id))
            .find(|plan| plan.status == crate::plan::PlanStatus::Draft);
        if let Some(draft) = draft {
            let mut plans = self.plans.write().await;
            if !plans
                .values()
                .any(|p| p.status == crate::plan::PlanStatus::Draft)
            {
                plans
                    .entry(draft.id.clone())
                    .or_insert_with(|| draft.clone());
            }
        }
        Ok(restored)
    }

    /// Tidy branches and checkouts earlier runs left behind, keeping every branch this
    /// session knows: see [`Workspaces::sweep`](crate::isolation::Workspaces::sweep). Undo
    /// still works for a landing it removed the branch of, since undo reverts the merge
    /// commit, not the branch.
    pub async fn sweep(&self) -> Result<(usize, usize)> {
        let keep: std::collections::HashSet<String> = self
            .workers()
            .await
            .into_iter()
            .filter_map(|w| w.branch)
            .chain(self.pending_merges().await.into_iter().map(|(_, b)| b))
            .collect();
        self.workspaces.sweep(&keep).await
    }

    /// The session's workers as events, in the order they started: what a window that
    /// opens (or comes back to) a project replays to draw the rail, the reviews waiting
    /// and their checks, without having seen any of it happen.
    pub async fn snapshot_events(&self) -> Vec<HarnessEvent> {
        let numbers = self.worker_numbers().await;
        let mut workers = self.workers().await;
        workers.sort_by_key(|w| numbers.get(&w.id).copied().unwrap_or(u32::MAX));
        let pending: HashMap<String, String> = self.pending_merges().await.into_iter().collect();
        let registry = self.registry.read().await;
        let mut out = Vec::new();
        for worker in workers {
            let role = registry.roles.get(&worker.role);
            out.push(HarnessEvent::WorkerSpawned {
                worker_id: worker.id.clone(),
                role: worker.role.clone(),
                provider: role
                    .map(|r| r.provider.as_str().to_string())
                    .unwrap_or_default(),
                model: role.and_then(|r| r.model.clone()),
                isolation: role
                    .map(|r| r.isolation.as_str().to_string())
                    .unwrap_or_default(),
                cwd: String::new(),
                number: numbers.get(&worker.id).copied().unwrap_or(0),
                task: worker.task.clone(),
            });
            // Its saved transcript, the latest lines, so its card shows what it did.
            let history = self
                .store
                .lock()
                .await
                .worker_history(&worker.id)
                .unwrap_or_default();
            let lines: Vec<HarnessEvent> = history
                .into_iter()
                .filter(|e| {
                    matches!(
                        e,
                        HarnessEvent::ToolCall { .. }
                            | HarnessEvent::AssistantText { partial: false, .. }
                            | HarnessEvent::Error { .. }
                    )
                })
                .collect();
            let skip = lines.len().saturating_sub(SNAPSHOT_TRANSCRIPT_LINES);
            out.extend(lines.into_iter().skip(skip));
            out.push(HarnessEvent::WorkerStatusChanged {
                worker_id: worker.id.clone(),
                status: worker.status,
            });
            if worker.status.is_terminal() {
                out.push(HarnessEvent::WorkerFinished {
                    worker_id: worker.id.clone(),
                    summary: worker.summary.clone(),
                    usage: worker.usage,
                    diff: worker.diff.clone(),
                    is_error: worker.is_error,
                });
            }
            if let Some(branch) = pending.get(&worker.id) {
                out.push(HarnessEvent::MergeRequested {
                    worker_id: worker.id.clone(),
                    branch: branch.clone(),
                    diff: worker.diff.clone().unwrap_or_default(),
                });
                if let Some(VerificationState::Done { report }) =
                    self.verification(&worker.id).await
                {
                    out.push(HarnessEvent::VerificationFinished {
                        worker_id: worker.id.clone(),
                        report,
                    });
                }
            }
            if let Some(landed) = self.landed.read().await.get(&worker.id) {
                out.push(HarnessEvent::MergeLanded {
                    worker_id: worker.id.clone(),
                    branch: worker.branch.clone().unwrap_or_default(),
                    commit: landed.commit.clone(),
                    automatic: landed.automatic,
                    risk: landed.risk,
                });
            }
        }
        out
    }
}
