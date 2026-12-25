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
    ///
    /// Work that was approved but hadn't started — queued for a slot, or held for the
    /// usage window — is queued (or held) again and starts as it would have. A plan that
    /// was running comes back paused, to be run again by the person.
    pub async fn restore(self: &Arc<Self>) -> Result<usize> {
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
        restored += self.restore_queued().await?;
        Ok(restored)
    }

    /// Approved work an earlier run hadn't started when it closed: each
    /// [`HarnessEvent::WorkerQueued`] with nothing after it saying the worker started,
    /// finished or was stopped. It is queued again under the same id and starts when a
    /// slot frees, as it would have; one that was held is held again, with its reason,
    /// until its window resets or the person releases it. A plan's steps are left to
    /// their plan, which re-queues them when it is run again.
    async fn restore_queued(self: &Arc<Self>) -> Result<usize> {
        let queued = self
            .store
            .lock()
            .await
            .project_events_of(&self.session_id, "worker_queued")?;
        let mut restored = 0;
        for event in queued {
            let HarnessEvent::WorkerQueued {
                worker_id,
                role,
                task,
                context_files,
                plan_id: None,
                ..
            } = event
            else {
                continue;
            };
            if self.worker(&worker_id).await.is_some() {
                continue;
            }
            let history = self
                .store
                .lock()
                .await
                .worker_history(&worker_id)
                .unwrap_or_default();
            let Some(hold) = still_waiting(&history) else {
                continue;
            };
            self.upsert(WorkerRecord {
                id: worker_id.clone(),
                role: role.clone(),
                status: if hold.is_some() {
                    WorkerStatus::Held
                } else {
                    WorkerStatus::Queued
                },
                task: task.clone(),
                summary: String::new(),
                usage: Usage::default(),
                diff: None,
                branch: None,
                is_error: false,
            })
            .await;
            if let Some(hold) = hold {
                self.restored_holds
                    .write()
                    .await
                    .insert(worker_id.clone(), hold);
            }
            // The head agent hears how it ended, as it would have.
            self.approved.write().await.insert(worker_id.clone());
            let harness = Arc::clone(self);
            tokio::spawn(async move {
                if let Err(err) = harness
                    .run_delegation(worker_id.clone(), &role, &task, context_files)
                    .await
                {
                    harness
                        .fail_before_start(&worker_id, &format!("{err:#}"))
                        .await;
                }
            });
            restored += 1;
        }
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
                    // Nor is this: the change's own risk decides how closely it's checked.
                    rigor: None,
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
        // One that was running (or already paused) comes back paused: nothing moves until
        // the person runs it again.
        for id in &order {
            let Some(plan) = latest.get(id) else {
                continue;
            };
            if !matches!(
                plan.status,
                crate::plan::PlanStatus::Running | crate::plan::PlanStatus::Paused
            ) || self.plans.read().await.contains_key(id)
            {
                continue;
            }
            let paused = self.paused_after_restart(plan.clone()).await;
            self.plans
                .write()
                .await
                .insert(paused.id.clone(), paused.clone());
            self.record(HarnessEvent::PlanUpdated { plan: paused })
                .await;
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
            let choice = self.choices.read().await.get(&worker.id).cloned();
            let chosen = choice.filter(|c| c.model.is_some());
            out.push(HarnessEvent::WorkerSpawned {
                worker_id: worker.id.clone(),
                role: worker.role.clone(),
                provider: role
                    .map(|r| r.provider.as_str().to_string())
                    .unwrap_or_default(),
                model: chosen
                    .as_ref()
                    .and_then(|c| c.model.clone())
                    .or_else(|| role.and_then(|r| r.model.clone())),
                isolation: role
                    .map(|r| r.isolation.as_str().to_string())
                    .unwrap_or_default(),
                cwd: String::new(),
                number: numbers.get(&worker.id).copied().unwrap_or(0),
                task: worker.task.clone(),
                model_reason: chosen.map(|c| format!("{}: {}", c.difficulty.as_str(), c.reason)),
            });
            // Its saved transcript, the latest lines, so its card shows what it did.
            let history = self
                .store
                .lock()
                .await
                .worker_history(&worker.id)
                .unwrap_or_default();
            // Why it is held, so its card can say so and offer to start it now.
            let hold = (worker.status == WorkerStatus::Held)
                .then(|| {
                    history
                        .iter()
                        .rev()
                        .find(|e| matches!(e, HarnessEvent::WorkerHeld { .. }))
                        .cloned()
                })
                .flatten();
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
            out.extend(hold);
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
                        fixing: false,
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

/// Whether a queued worker's story (everything recorded about it) leaves it still waiting
/// to start: `None` if it started, finished or was stopped since it was last queued;
/// otherwise whether it was held, with the hold's reason and end.
fn still_waiting(history: &[HarnessEvent]) -> Option<Option<(String, i64)>> {
    let queued_at = history
        .iter()
        .rposition(|e| matches!(e, HarnessEvent::WorkerQueued { .. }))?;
    let mut hold = None;
    for event in &history[queued_at + 1..] {
        match event {
            HarnessEvent::WorkerSpawned { .. }
            | HarnessEvent::WorkerFinished { .. }
            | HarnessEvent::DelegationDeclined { .. } => return None,
            HarnessEvent::WorkerStatusChanged { status, .. } => match status {
                WorkerStatus::Held => {}
                WorkerStatus::Queued | WorkerStatus::AwaitingApproval => hold = None,
                _ => return None,
            },
            HarnessEvent::WorkerHeld { reason, until, .. } => {
                hold = Some((reason.clone(), *until));
            }
            _ => {}
        }
    }
    Some(hold)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queued() -> HarnessEvent {
        HarnessEvent::WorkerQueued {
            worker_id: "w-1".into(),
            role: "builder".into(),
            task: "t".into(),
            context_files: vec![],
            plan_id: None,
            step_id: None,
        }
    }

    fn status(status: WorkerStatus) -> HarnessEvent {
        HarnessEvent::WorkerStatusChanged {
            worker_id: "w-1".into(),
            status,
        }
    }

    fn held(until: i64) -> HarnessEvent {
        HarnessEvent::WorkerHeld {
            worker_id: "w-1".into(),
            role: "builder".into(),
            task: "t".into(),
            reason: "window".into(),
            until,
        }
    }

    #[test]
    fn a_queued_event_with_only_its_required_fields_reads() {
        let event: HarnessEvent = serde_json::from_str(
            r#"{"type":"worker_queued","worker_id":"w-1","role":"builder","task":"t"}"#,
        )
        .unwrap();
        assert_eq!(event, queued());
        // A loose worker's event doesn't carry an empty plan link.
        let json = serde_json::to_value(&event).unwrap();
        assert!(json.get("plan_id").is_none(), "{json}");
    }

    #[test]
    fn only_work_that_never_started_is_still_waiting() {
        assert_eq!(still_waiting(&[]), None, "never queued");
        assert_eq!(still_waiting(&[queued()]), Some(None));
        assert_eq!(
            still_waiting(&[queued(), status(WorkerStatus::Held), held(9)]),
            Some(Some(("window".into(), 9)))
        );
        // Released from its hold, then closed while waiting for a slot: queued, not held.
        assert_eq!(
            still_waiting(&[queued(), held(9), status(WorkerStatus::Queued)]),
            Some(None)
        );
        assert_eq!(
            still_waiting(&[queued(), status(WorkerStatus::Preparing)]),
            None
        );
        assert_eq!(
            still_waiting(&[queued(), status(WorkerStatus::Cancelled)]),
            None
        );
        assert_eq!(
            still_waiting(&[
                queued(),
                HarnessEvent::WorkerFinished {
                    worker_id: "w-1".into(),
                    summary: String::new(),
                    usage: Usage::default(),
                    diff: None,
                    is_error: true,
                }
            ]),
            None
        );
    }
}
