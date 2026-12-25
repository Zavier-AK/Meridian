//! Checks before merge: running them on a proposed change and running them again when the branch moves.

use super::*;

impl Harness {
    /// Propose landing a worker's branch. Records the request and surfaces it; it does
    /// not merge. Only [`Harness::approve_merge`], driven by a human click, does that.
    pub async fn request_merge(self: &Arc<Self>, worker_id: &str) -> Result<DiffStat> {
        let record = self
            .worker(worker_id)
            .await
            .with_context(|| format!("no worker `{worker_id}`"))?;

        let branch = record.branch.clone().with_context(|| {
            format!("worker `{worker_id}` ran with isolation that produces nothing mergeable")
        })?;

        let diff = record.diff.clone().unwrap_or_default();
        if diff.files_changed == 0 {
            bail!("worker `{worker_id}` changed nothing");
        }
        if self.discarded.read().await.contains(worker_id) {
            bail!("worker `{worker_id}`'s change was discarded by the person");
        }
        // Already waiting for review (proposed on its own when it finished, say): asking
        // again is not an error and must not put it in front of the person twice.
        if self.pending_merges.read().await.get(worker_id) == Some(&branch) {
            return Ok(diff);
        }

        self.pending_merges
            .write()
            .await
            .insert(worker_id.to_string(), branch.clone());

        self.record(HarnessEvent::MergeRequested {
            worker_id: worker_id.to_string(),
            branch: branch.clone(),
            diff: diff.clone(),
        })
        .await;

        // Checked in the background, so proposing returns at once. A merge proposed twice
        // — natively, then again by the head agent — is checked once.
        let fresh = {
            let mut verifications = self.verifications.write().await;
            if verifications.contains_key(worker_id) {
                false
            } else {
                verifications.insert(
                    worker_id.to_string(),
                    VerificationState::Running { checks: Vec::new() },
                );
                true
            }
        };
        if fresh {
            let harness = Arc::clone(self);
            let worker_id = worker_id.to_string();
            tokio::spawn(async move { harness.verify(worker_id, branch).await });
        }

        Ok(diff)
    }

    /// How many proposed merges are still being checked.
    pub async fn verifications_running(&self) -> usize {
        self.verifications
            .read()
            .await
            .values()
            .filter(|state| matches!(state, VerificationState::Running { .. }))
            .count()
    }

    /// Where a proposed merge's checks stand, if it has any.
    /// Workers whose merge landed and can still be undone, most recent last.
    pub async fn landed_workers(&self) -> Vec<String> {
        let landed = self.landed.read().await;
        let mut ids: Vec<(&String, std::time::Instant)> =
            landed.iter().map(|(id, l)| (id, l.at)).collect();
        ids.sort_by_key(|(_, at)| *at);
        ids.into_iter().map(|(id, _)| id.clone()).collect()
    }

    pub async fn verification(&self, worker_id: &str) -> Option<VerificationState> {
        self.verifications.read().await.get(worker_id).cloned()
    }

    /// The same, as one line for the head agent — enough to act on a failure (delegate a
    /// fix) without reading the whole report.
    pub async fn verification_line(&self, worker_id: &str) -> Option<String> {
        if let Some(landed) = self.landed.read().await.get(worker_id) {
            let how = if landed.automatic {
                "landed automatically"
            } else {
                "merged by the person"
            };
            return Some(match landed.risk {
                Some(risk) => format!("{how} ({} risk)", risk.as_str()),
                None => how.to_string(),
            });
        }
        let state = self.verification(worker_id).await;
        if state.is_none() && self.auto_fixing(worker_id).await {
            return Some(format!(
                "its checks failed, so Meridian sent it back to fix them (automatic round {}); \
                 it is proposed and checked again when done",
                self.auto_fix_rounds(worker_id).await
            ));
        }
        Some(match state? {
            VerificationState::Running { checks } => {
                format!("verifying ({} check(s) done so far)", checks.len())
            }
            VerificationState::Done { report } => {
                let mut line = format!("{} risk", report.risk.as_str());
                if !report.verified {
                    line.push_str(", unverified");
                }
                if let Some(done) = report.done_line() {
                    line.push_str(", ");
                    line.push_str(&done);
                }
                if !report.reasons.is_empty() {
                    line.push_str(": ");
                    line.push_str(&report.reasons.join("; "));
                }
                line
            }
        })
    }

    async fn push_check(&self, worker_id: &str, check: crate::verify::Check) {
        if let Some(VerificationState::Running { checks }) =
            self.verifications.write().await.get_mut(worker_id)
        {
            checks.push(check.clone());
        }
        self.record(HarnessEvent::VerificationCheck {
            worker_id: worker_id.to_string(),
            check,
        })
        .await;
    }

    /// Check a proposed merge: signals from the diff, the project's own commands in a
    /// fresh checkout, then an independent review. See [`crate::verify`].
    async fn verify(self: Arc<Self>, worker_id: String, branch: String) {
        self.verify_attempt(worker_id, branch, 0).await
    }

    /// [`Harness::verify_attempt`] again, boxed: a future that spawns itself needs its
    /// type spelled out somewhere, or the compiler cannot tell it is `Send`.
    fn reverify(
        self: Arc<Self>,
        worker_id: String,
        branch: String,
        attempt: u32,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(self.verify_attempt(worker_id, branch, attempt))
    }

    /// The first reviewer for a change by `builder`, and why, when it is another vendor's
    /// than configured. Probes each candidate, so one whose CLI is missing or signed out
    /// is passed over and the configured reviewer stands.
    async fn cross_reviewer(
        &self,
        builder: Option<&str>,
        config: &crate::roles::VerifyConfig,
        rigor: crate::rigor::Rigor,
    ) -> (Option<String>, Option<String>) {
        use crate::cross_review::{plan, why, Plan};
        let roles = self.registry.read().await.roles.clone();
        let builder = builder.and_then(|name| roles.get(name));
        let configured = config.reviewer.as_deref().and_then(|name| roles.get(name));
        let Plan::Try { names, instead_of } = plan(
            builder,
            configured,
            rigor == crate::rigor::Rigor::Thorough,
            &roles,
            config.reviewer.as_deref(),
        ) else {
            return (config.reviewer.clone(), None);
        };
        for name in names {
            let role = &roles[&name];
            if crate::availability::probe(role).await.available {
                let note = builder.map(|b| why(b, role, instead_of.as_deref()));
                return (Some(name), note);
            }
        }
        (config.reviewer.clone(), None)
    }

    /// One pass of checks on a proposed merge. `attempt` counts the passes made because
    /// the person's branch moved while an earlier one ran.
    async fn verify_attempt(self: Arc<Self>, worker_id: String, branch: String, attempt: u32) {
        use crate::isolation::MergedCheckout;
        use crate::verify::{self as v, Check, CheckKind, CheckStatus};

        self.record(HarnessEvent::VerificationStarted {
            worker_id: worker_id.clone(),
        })
        .await;
        let _slot = self.verify_slots.acquire().await;

        let config = self.registry.read().await.verify.clone();
        let record = self.worker(&worker_id).await;
        let diff = record
            .as_ref()
            .and_then(|r| r.diff.clone())
            .unwrap_or_default();
        let patch = self
            .workspaces
            .patch(&branch, v::REVIEW_PATCH_LINES)
            .await
            .unwrap_or(crate::isolation::Patch {
                text: String::new(),
                truncated: false,
                total_lines: 0,
            });

        let signals = v::signals(&diff, &patch.text);
        self.push_check(&worker_id, v::signals_check(&signals))
            .await;

        // How hard to look: what was asked for, raised to what the change calls for.
        let requested = self.rigors.read().await.get(&worker_id).copied();
        let (rigor, rigor_reason) = crate::rigor::decide(requested, &diff, &signals);
        use crate::rigor::Rigor;
        // What was agreed "done" means, from the task as it was handed over.
        let points = record
            .as_ref()
            .map(|r| crate::done::points_of(&r.task))
            .unwrap_or_default();
        // A quick change's review is skipped only when the commands still check it, and
        // leave no agreed point unanswered.
        let skip_review = rigor == Rigor::Quick
            && !config.commands.is_empty()
            && crate::done::settled_by_commands(&points, &config.commands);

        // Who reviews first: the configured reviewer, or another vendor's when it would be
        // the builder's own (or when a thorough change has none) and one can run.
        let (first_reviewer, cross_note) = if config.cross_review && !skip_review {
            self.cross_reviewer(record.as_ref().map(|r| r.role.as_str()), &config, rigor)
                .await
        } else {
            (config.reviewer.clone(), None)
        };

        let wants_proof = config.preview.is_some() && crate::proof::touches_ui(&diff.files);
        // Only pay for a checkout (and its setup, e.g. `npm ci`) when something will use it.
        // It is the branch merged with the checkout as it is now: what would land, not
        // what the worker saw when it started.
        let mut base: Option<String> = None;
        let checkout = if config.commands.is_empty()
            && (first_reviewer.is_none() || skip_review)
            && !wants_proof
        {
            None
        } else {
            match self.workspaces.checkout_merged(&worker_id, &branch).await {
                Ok(MergedCheckout::Clean {
                    workspace,
                    base: merged_with,
                }) => {
                    base = Some(merged_with);
                    Some(workspace)
                }
                Ok(MergedCheckout::Conflict {
                    base: merged_with,
                    files,
                }) => {
                    base = Some(merged_with);
                    self.push_check(
                        &worker_id,
                        Check {
                            kind: CheckKind::Command,
                            name: "Merge".into(),
                            status: CheckStatus::Failed,
                            summary: format!(
                                "no longer merges cleanly with your branch; {} changed on \
                                 both sides: {}",
                                if files.len() == 1 {
                                    "this file"
                                } else {
                                    "these files"
                                },
                                files.join(", ")
                            ),
                            output: None,
                            risk: None,
                            findings: Vec::new(),
                            reviewer: None,
                        },
                    )
                    .await;
                    None
                }
                Err(err) => {
                    self.push_check(
                        &worker_id,
                        Check {
                            kind: CheckKind::Command,
                            name: "Checkout".into(),
                            status: CheckStatus::Error,
                            summary: format!("could not check the branch out: {err:#}"),
                            output: None,
                            risk: None,
                            findings: Vec::new(),
                            reviewer: None,
                        },
                    )
                    .await;
                    None
                }
            }
        };

        if let Some(workspace) = &checkout {
            for command in &config.commands {
                let check = v::run_command(
                    &workspace.cwd,
                    command,
                    std::time::Duration::from_secs(config.timeout_secs),
                )
                .await;
                self.push_check(&worker_id, check).await;
            }
        }

        // What it looks like: the app served from exactly what would land, beside the
        // branch as it is now.
        let mut shots = Vec::new();
        if let (true, Some(preview), Some(workspace)) = (wants_proof, &config.preview, &checkout) {
            let (check, taken) = self.take_proof(&worker_id, preview, &workspace.cwd).await;
            shots = taken;
            self.push_check(&worker_id, check).await;
        }

        let later = self.instructions_since(&worker_id).await;
        let request = v::ReviewRequest {
            task: record.as_ref().map(|r| r.task.as_str()).unwrap_or_default(),
            summary: record
                .as_ref()
                .map(|r| r.summary.as_str())
                .unwrap_or_default(),
            patch: &patch.text,
            patch_truncated: patch.truncated,
            has_checkout: checkout.is_some(),
            done: &points,
            later: &later,
        };
        let mut previous: Option<v::Risk> = None;
        let mut answers: Vec<Vec<crate::done::Answer>> = Vec::new();
        if skip_review && config.reviewer.is_some() {
            self.push_check(
                &worker_id,
                Check {
                    kind: CheckKind::Review,
                    name: "Review".into(),
                    status: CheckStatus::Skipped,
                    summary: format!(
                        "skipped: a quick change ({rigor_reason}), and the commands check it"
                    ),
                    output: None,
                    risk: None,
                    findings: Vec::new(),
                    reviewer: None,
                },
            )
            .await;
        }
        let reviewers: Vec<&String> = if skip_review {
            Vec::new()
        } else {
            first_reviewer
                .iter()
                .chain(config.escalate_to.iter())
                .collect()
        };
        for (index, name) in reviewers.into_iter().enumerate() {
            // The second reviewer is the escalation: only when the first found something, a
            // point not met included (always, for a thorough change), and never the same
            // role twice.
            let worried = previous.is_some_and(|risk| risk >= v::Risk::Medium)
                || answers
                    .iter()
                    .flatten()
                    .any(|a| a.status == crate::done::DoneStatus::Unmet);
            if index > 0
                && ((!worried && rigor != Rigor::Thorough)
                    || first_reviewer.as_deref() == Some(name.as_str()))
            {
                break;
            }
            let role = self.registry.read().await.roles.get(name).cloned();
            let check = match role {
                None => Check {
                    kind: CheckKind::Review,
                    name: format!("Review by {name}"),
                    status: CheckStatus::Skipped,
                    summary: format!("skipped: no role named `{name}`"),
                    output: None,
                    risk: None,
                    findings: Vec::new(),
                    reviewer: None,
                },
                // A CLI reviewer runs in the checkout; without one, only a reviewer that
                // needs no files can be trusted to read the right code.
                Some(role) if checkout.is_none() && role.provider != Provider::OpenaiCompat => {
                    Check {
                        kind: CheckKind::Review,
                        name: format!("Review by {name}"),
                        status: CheckStatus::Skipped,
                        summary: "skipped: there is no checkout of the branch to review in".into(),
                        output: None,
                        risk: None,
                        findings: Vec::new(),
                        reviewer: Some(v::reviewer_label(name, &role)),
                    }
                }
                Some(role) => {
                    let cwd = checkout
                        .as_ref()
                        .map(|w| w.cwd.clone())
                        .unwrap_or_else(|| self.workspaces.project_root().to_path_buf());
                    let run_id = format!("review-{worker_id}-{name}");
                    let (mut check, usage, answered) =
                        v::review(name, &role, &run_id, &cwd, &v::review_prompt(&request)).await;
                    answers.extend(answered);
                    if index == 0 {
                        if let (Some(note), Some(label)) = (&cross_note, check.reviewer.as_mut()) {
                            label.push_str(" · ");
                            label.push_str(note);
                        }
                    }
                    if usage.total_input() + usage.output_tokens > 0 {
                        self.store
                            .lock()
                            .await
                            .record_usage(
                                &self.session_id,
                                &run_id,
                                role.billed_as(),
                                role.model.as_deref(),
                                &usage,
                                None,
                            )
                            .ok();
                    }
                    check
                }
            };
            previous = check.risk.or(previous);
            self.push_check(&worker_id, check).await;
        }

        if let Some(workspace) = checkout {
            if let Err(err) = workspace.release().await {
                tracing::warn!(
                    "failed to release the verification checkout for {worker_id}: {err:#}"
                );
            }
        }

        let checks = match self.verifications.read().await.get(&worker_id) {
            Some(VerificationState::Running { checks }) => checks.clone(),
            _ => Vec::new(),
        };
        let done = crate::done::measure(&points, &checks, &answers);
        let mut report = v::assess(checks);
        report.set_done(done);
        report.rigor = Some(rigor);
        report.shots = shots;
        report.rigor_reason = Some(rigor_reason);
        // Failed in a way the worker can fix: it goes back before anyone has to look.
        let fix = self.plan_auto_fix(&worker_id, &mut report).await;
        self.verifications.write().await.insert(
            worker_id.clone(),
            VerificationState::Done {
                report: report.clone(),
            },
        );
        let lands = fix.is_none() && self.autonomy().await.lands(&report);
        self.record(HarnessEvent::VerificationFinished {
            worker_id: worker_id.clone(),
            report,
            fixing: fix.is_some(),
        })
        .await;
        if let Some(brief) = fix {
            Arc::clone(&self).start_auto_fix(worker_id, brief).await;
            return;
        }

        // The person chose a level that lets verified, safe-enough changes land on their
        // own. Still only a proposal that is pending — one they already merged or
        // discarded is left alone.
        if lands && self.pending_merges.read().await.contains_key(&worker_id) {
            // The checks ran against the checkout as it was. If something landed since,
            // that is not what they passed: check again before landing anything.
            let moved = match (&base, self.workspaces.head().await) {
                (Some(checked), Ok(now)) => *checked != now,
                _ => false,
            };
            if moved {
                if attempt < MAX_REVERIFY {
                    self.verifications.write().await.insert(
                        worker_id.clone(),
                        VerificationState::Running { checks: Vec::new() },
                    );
                    tokio::spawn(Arc::clone(&self).reverify(worker_id, branch, attempt + 1));
                } else {
                    self.record(HarnessEvent::MergeNotLanded {
                        worker_id,
                        reason: "your branch kept changing while it was being checked".into(),
                    })
                    .await;
                }
                return;
            }
            if let Err(err) = self.land(&worker_id, true).await {
                self.record(HarnessEvent::MergeNotLanded {
                    worker_id,
                    reason: format!("{err:#}"),
                })
                .await;
            }
        }
    }

    /// What the person and the head agent said when they sent the change back, oldest
    /// first. The reviewer needs it: an agreed point they have since dropped would
    /// otherwise be sent back for, against their word. Meridian's own rounds are left out,
    /// as they only repeat what failed.
    async fn instructions_since(&self, worker_id: &str) -> Vec<String> {
        const CHARS: usize = 2_000;
        self.store
            .lock()
            .await
            .worker_history(worker_id)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|event| match event {
                HarnessEvent::WorkerRevising {
                    feedback,
                    by: RevisedBy::Person | RevisedBy::Head,
                    ..
                } => Some(crate::mcp::clip(feedback.trim(), CHARS)),
                _ => None,
            })
            .collect()
    }

    /// Screenshots of the change's pages, after and (when set) before. See
    /// [`crate::proof`].
    async fn take_proof(
        &self,
        worker_id: &str,
        preview: &crate::proof::PreviewConfig,
        after_cwd: &std::path::Path,
    ) -> (crate::verify::Check, Vec<crate::proof::Shot>) {
        use crate::verify::{Check, CheckKind, CheckStatus};
        let check = |status, summary: String| Check {
            kind: CheckKind::Proof,
            name: "Screenshots".into(),
            status,
            summary,
            output: None,
            risk: None,
            findings: Vec::new(),
            reviewer: None,
        };
        if crate::screenshot::find_browser().is_none() {
            return (
                check(
                    CheckStatus::Skipped,
                    "skipped: no Chrome or Chromium on this machine to take them with".into(),
                ),
                Vec::new(),
            );
        }
        let root = self.workspaces.project_root().to_path_buf();
        let mut shots = match crate::proof::shoot(after_cwd, &root, preview, "after").await {
            Ok(shots) => shots,
            Err(err) => {
                return (
                    check(
                        CheckStatus::Error,
                        format!("couldn't serve the app: {err:#}"),
                    ),
                    Vec::new(),
                )
            }
        };
        // Why there is no "before", for the card: an "after" alone otherwise looks complete.
        let mut no_before = None;
        if preview.before {
            // The port is given back a moment after the server stops.
            tokio::time::sleep(std::time::Duration::from_millis(800)).await;
            let id = format!("{worker_id}-before");
            match self
                .workspaces
                .prepare_from(&id, crate::roles::Isolation::Readonly, "HEAD")
                .await
            {
                Ok(base) => {
                    match crate::proof::shoot(&base.cwd, &root, preview, "before").await {
                        Ok(before) => {
                            shots.splice(0..0, before);
                        }
                        Err(err) => no_before = Some(format!("{err:#}")),
                    }
                    if let Err(err) = base.release().await {
                        tracing::warn!("could not release the before checkout: {err:#}");
                    }
                }
                Err(err) => no_before = Some(format!("{err:#}")),
            }
        }
        let mut summary = crate::proof::summary(&shots);
        if let Some(reason) = no_before {
            tracing::warn!("no before screenshots: {reason}");
            summary.push_str(&format!("; no before: {reason}"));
        }
        let taken = shots.iter().any(|s| !s.path.is_empty());
        (
            check(
                if taken {
                    CheckStatus::Passed
                } else {
                    CheckStatus::Error
                },
                summary,
            ),
            shots,
        )
    }
}
