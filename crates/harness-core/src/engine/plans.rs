//! Plans: multi-step work, its steps' handovers, and retries.

use super::*;

impl Harness {
    /// Whether any plan is still moving — its next step may be seconds from starting.
    pub async fn plans_running(&self) -> bool {
        self.plans
            .read()
            .await
            .values()
            .any(|plan| plan.status == crate::plan::PlanStatus::Running)
    }

    pub async fn plans(&self) -> Vec<crate::plan::Plan> {
        self.plans.read().await.values().cloned().collect()
    }

    /// What the head agent's `propose_plan` does: under `Ask` the plan waits on the
    /// board for the person; at any other level it starts at once, and the board is
    /// where they follow it and can stop it. Running freely is what those levels already
    /// mean for a single delegation, and a plan is only several of them.
    pub async fn propose_or_run_plan(
        self: &Arc<Self>,
        title: &str,
        summary: &str,
        steps: Vec<crate::plan::StepInput>,
    ) -> Result<crate::plan::Plan> {
        let start = !self.autonomy().await.delegation_needs_approval();
        let plan = self.add_plan(title, summary, steps, start).await?;
        if start {
            let harness = Arc::clone(self);
            let plan_id = plan.id.clone();
            tokio::spawn(async move { harness.drive_plan(plan_id).await });
        }
        Ok(plan)
    }

    /// Put a plan in front of the person. It replaces any plan still being reviewed —
    /// a revision, usually — and runs nothing.
    pub async fn propose_plan(
        &self,
        title: &str,
        summary: &str,
        steps: Vec<crate::plan::StepInput>,
    ) -> Result<crate::plan::Plan> {
        self.add_plan(title, summary, steps, false).await
    }

    /// A new plan, as a draft or already running (the caller then drives it).
    async fn add_plan(
        &self,
        title: &str,
        summary: &str,
        steps: Vec<crate::plan::StepInput>,
        running: bool,
    ) -> Result<crate::plan::Plan> {
        use crate::plan::{Plan, PlanStatus};
        crate::plan::validate(&steps, &*self.registry.read().await)?;
        let mut plan = Plan::new(
            format!("p-{}", Uuid::new_v4().simple()),
            title.trim().to_string(),
            summary.trim().to_string(),
            steps,
        );
        if running {
            plan.status = PlanStatus::Running;
        }
        let replaced: Vec<Plan> = {
            let mut plans = self.plans.write().await;
            let drafts: Vec<String> = plans
                .values()
                .filter(|p| p.status == PlanStatus::Draft)
                .map(|p| p.id.clone())
                .collect();
            let replaced = drafts
                .iter()
                .filter_map(|id| plans.remove(id))
                .map(|mut p| {
                    p.status = PlanStatus::Discarded;
                    p
                })
                .collect();
            plans.insert(plan.id.clone(), plan.clone());
            replaced
        };
        for old in replaced {
            self.record(HarnessEvent::PlanUpdated { plan: old }).await;
        }
        self.record(HarnessEvent::PlanUpdated { plan: plan.clone() })
            .await;
        Ok(plan)
    }

    /// The person's edits to a plan they are still reviewing.
    pub async fn edit_plan(
        &self,
        plan_id: &str,
        steps: Vec<crate::plan::StepInput>,
    ) -> Result<crate::plan::Plan> {
        use crate::plan::{PlanStatus, PlanStep, StepState};
        crate::plan::validate(&steps, &*self.registry.read().await)?;
        let plan = {
            let mut plans = self.plans.write().await;
            let plan = plans
                .get_mut(plan_id)
                .with_context(|| format!("no plan `{plan_id}`"))?;
            if plan.status != PlanStatus::Draft {
                bail!(
                    "the plan is already {}",
                    if plan.status == PlanStatus::Running {
                        "running"
                    } else {
                        "over"
                    }
                );
            }
            plan.steps = steps
                .into_iter()
                .map(|input| PlanStep {
                    input,
                    state: StepState::Planned,
                    worker_id: None,
                    note: None,
                })
                .collect();
            plan.clone()
        };
        self.record(HarnessEvent::PlanUpdated { plan: plan.clone() })
            .await;
        Ok(plan)
    }

    /// Drop a plan being reviewed, or stop a running one: steps not yet started never
    /// will. Steps already running carry on — each can be stopped from its own card.
    pub async fn discard_plan(&self, plan_id: &str) -> Result<()> {
        use crate::plan::{PlanStatus, StepState};
        let plan = {
            let mut plans = self.plans.write().await;
            let plan = plans
                .get_mut(plan_id)
                .with_context(|| format!("no plan `{plan_id}`"))?;
            if plan.status == PlanStatus::Running {
                for step in plan.steps.iter_mut().filter(|s| s.worker_id.is_none()) {
                    step.state = StepState::Skipped;
                    step.note = Some("the plan was stopped".into());
                }
            }
            plan.status = PlanStatus::Discarded;
            plan.clone()
        };
        self.record(HarnessEvent::PlanUpdated { plan }).await;
        Ok(())
    }

    /// Run a plan the person approved — with their edits, if they sent any. Independent
    /// steps start together; a step with dependencies starts once they have all landed.
    /// Running the plan is the approval, so steps start even under the `Ask` level.
    pub async fn run_plan(
        self: &Arc<Self>,
        plan_id: &str,
        steps: Option<Vec<crate::plan::StepInput>>,
    ) -> Result<()> {
        use crate::plan::PlanStatus;
        if let Some(steps) = steps {
            self.edit_plan(plan_id, steps).await?;
        }
        let plan = {
            let mut plans = self.plans.write().await;
            let plan = plans
                .get_mut(plan_id)
                .with_context(|| format!("no plan `{plan_id}`"))?;
            if plan.status != PlanStatus::Draft {
                bail!("the plan has already been run or dropped");
            }
            plan.status = PlanStatus::Running;
            plan.clone()
        };
        self.record(HarnessEvent::PlanUpdated { plan }).await;

        let harness = Arc::clone(self);
        let plan_id = plan_id.to_string();
        tokio::spawn(async move { harness.drive_plan(plan_id).await });
        Ok(())
    }

    /// Move a running plan along until every step is final. Polls rather than listening,
    /// because a step moves on for many reasons (a worker ending, a check finishing, a
    /// person merging or discarding) and reading the state is simpler than wiring each.
    async fn drive_plan(self: Arc<Self>, plan_id: String) {
        use crate::plan::{readiness, PlanStatus, Readiness, StepState};
        loop {
            let Some(mut plan) = self.plans.read().await.get(&plan_id).cloned() else {
                return;
            };
            if plan.status != PlanStatus::Running {
                return;
            }
            let before = plan.clone();

            for index in 0..plan.steps.len() {
                let step = plan.steps[index].clone();
                if step.state.is_final() {
                    continue;
                }
                match &step.worker_id {
                    None => match readiness(&plan, &step) {
                        Readiness::Wait => plan.steps[index].state = StepState::Waiting,
                        Readiness::Skip(why) => {
                            plan.steps[index].state = StepState::Skipped;
                            plan.steps[index].note = Some(why);
                        }
                        Readiness::Start => {
                            let worker_id = format!("w-{}", Uuid::new_v4().simple());
                            plan.steps[index].worker_id = Some(worker_id.clone());
                            plan.steps[index].state = StepState::Running;
                            // A step that builds on others starts knowing what they did:
                            // its brief carries their reports and the files they changed.
                            let mut input = step.input.clone();
                            let handover = self.handover(&plan, &input.depends_on).await;
                            if !handover.is_empty() {
                                input.task = format!("{}\n\n{handover}", input.task.trim_end());
                            }
                            self.start_step(worker_id, input);
                        }
                    },
                    Some(worker_id) => {
                        let (state, note) = self.step_state(worker_id).await;
                        plan.steps[index].state = state;
                        if note.is_some() {
                            plan.steps[index].note = note;
                        }
                    }
                }
            }

            let mut finished = plan.steps.iter().all(|s| s.state.is_final());
            if finished {
                plan.status = PlanStatus::Finished;
            }
            if plan != before {
                // A person may have stopped the plan while this pass ran; theirs wins. They
                // may also have retried a step: a step changed under this pass keeps their
                // change rather than this pass's stale copy of it.
                let merged = {
                    let mut plans = self.plans.write().await;
                    match plans.get_mut(&plan_id) {
                        Some(current) if current.status == PlanStatus::Running => {
                            for (index, step) in plan.steps.iter().enumerate() {
                                if current.steps.get(index) == before.steps.get(index) {
                                    current.steps[index] = step.clone();
                                }
                            }
                            finished = current.steps.iter().all(|s| s.state.is_final());
                            if finished {
                                current.status = PlanStatus::Finished;
                            }
                            Some(current.clone())
                        }
                        _ => None,
                    }
                };
                let Some(merged) = merged else {
                    return;
                };
                plan = merged;
                self.record(HarnessEvent::PlanUpdated { plan: plan.clone() })
                    .await;
            }
            if finished {
                self.record(HarnessEvent::PlanFinished {
                    plan_id: plan.id.clone(),
                    title: plan.title.clone(),
                    outcome: plan.outcome(),
                })
                .await;
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        }
    }

    /// What the steps `ids` reported and changed, for a step that builds on them. Empty
    /// when none of them ran a worker.
    async fn handover(&self, plan: &crate::plan::Plan, ids: &[String]) -> String {
        let mut lines = Vec::new();
        for id in ids {
            let Some(step) = plan.steps.iter().find(|s| &s.input.id == id) else {
                continue;
            };
            let Some(record) = step.worker_id.as_deref() else {
                continue;
            };
            let Some(record) = self.worker(record).await else {
                continue;
            };
            let report = crate::mcp::clip(record.summary.trim(), HANDOVER_CHARS);
            let files = record
                .diff
                .as_ref()
                .map(|d| d.files.join(", "))
                .filter(|f| !f.is_empty())
                .map(|f| format!("\n  Files it changed (now on your branch): {f}"))
                .unwrap_or_default();
            lines.push(format!("- {} ({id}): {report}{files}", step.input.title));
        }
        if lines.is_empty() {
            return String::new();
        }
        format!(
            "This builds on earlier steps of the same plan, which have landed. What they \
             reported:\n{}",
            lines.join("\n")
        )
    }

    /// Run a failed step of a plan again, with a fresh worker, and put the steps that were
    /// skipped because of it back in line. The plan picks up again if it had finished.
    pub async fn retry_step(self: &Arc<Self>, plan_id: &str, step_id: &str) -> Result<()> {
        use crate::plan::{PlanStatus, StepState};
        let (plan, restart) = {
            let mut plans = self.plans.write().await;
            let plan = plans
                .get_mut(plan_id)
                .with_context(|| format!("no plan `{plan_id}`"))?;
            if !matches!(plan.status, PlanStatus::Running | PlanStatus::Finished) {
                bail!("the plan isn't running");
            }
            let index = plan
                .steps
                .iter()
                .position(|s| s.input.id == step_id)
                .with_context(|| format!("no step `{step_id}`"))?;
            if plan.steps[index].state != StepState::Failed {
                bail!("only a failed step can be retried");
            }
            // The step, and everything skipped downstream of it, back to the start.
            let mut reset = std::collections::HashSet::from([step_id.to_string()]);
            loop {
                let before = reset.len();
                for step in &plan.steps {
                    if step.state == StepState::Skipped
                        && step.input.depends_on.iter().any(|d| reset.contains(d))
                    {
                        reset.insert(step.input.id.clone());
                    }
                }
                if reset.len() == before {
                    break;
                }
            }
            for step in plan.steps.iter_mut() {
                if reset.contains(&step.input.id) {
                    step.state = StepState::Planned;
                    step.worker_id = None;
                    step.note = None;
                }
            }
            let restart = plan.status == PlanStatus::Finished;
            plan.status = PlanStatus::Running;
            (plan.clone(), restart)
        };
        self.record(HarnessEvent::PlanUpdated { plan }).await;
        if restart {
            let harness = Arc::clone(self);
            let plan_id = plan_id.to_string();
            tokio::spawn(async move { harness.drive_plan(plan_id).await });
        }
        Ok(())
    }

    fn start_step(self: &Arc<Self>, worker_id: String, step: crate::plan::StepInput) {
        let harness = Arc::clone(self);
        tokio::spawn(async move {
            match harness
                .run_delegation(
                    worker_id.clone(),
                    &step.role,
                    &step.task,
                    step.context_files,
                )
                .await
            {
                // A finished step that changed something proposes itself (`run_worker`).
                Ok(_) => {}
                Err(err) => {
                    harness
                        .fail_before_start(&worker_id, &format!("{err:#}"))
                        .await
                }
            }
        });
    }

    /// A started step's lane, read from its worker and its merge.
    async fn step_state(&self, worker_id: &str) -> (crate::plan::StepState, Option<String>) {
        use crate::plan::StepState;
        if self.landed.read().await.contains_key(worker_id) {
            return (StepState::Landed, None);
        }
        if self.discarded.read().await.contains(worker_id) {
            return (StepState::Failed, Some("discarded by the person".into()));
        }
        if self.pending_merges.read().await.contains_key(worker_id) {
            let checking = matches!(
                self.verification(worker_id).await,
                Some(VerificationState::Running { .. }) | None
            );
            return (
                if checking {
                    StepState::Checking
                } else {
                    StepState::Review
                },
                None,
            );
        }
        let Some(record) = self.worker(worker_id).await else {
            return (StepState::Running, None);
        };
        let first_line = || {
            record
                .summary
                .lines()
                .next()
                .unwrap_or_default()
                .to_string()
        };
        match record.status {
            WorkerStatus::Done => {
                let changed = record.diff.as_ref().is_some_and(|d| d.files_changed > 0);
                if changed && record.branch.is_some() {
                    // Finished, and about to be proposed for merge.
                    (StepState::Checking, None)
                } else {
                    // A step that changes nothing — a review, an investigation — is done
                    // when it reports.
                    (StepState::Landed, Some(first_line()))
                }
            }
            WorkerStatus::Failed | WorkerStatus::Cancelled => {
                (StepState::Failed, Some(first_line()))
            }
            _ => (StepState::Running, None),
        }
    }
}
