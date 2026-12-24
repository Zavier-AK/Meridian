//! Fixing before the person looks: a change whose checks fail goes back to its worker,
//! with exactly what failed, before it is put in front of anyone.
//!
//! The night shift has always done this; daytime work used to stop at a red card and
//! wait. Now a failed command, a merge that no longer applies, an agreed "done" point that
//! isn't met, or a reviewer's serious finding is sent back automatically, up to `[verify] fix_rounds` times (2 unless set),
//! and the person sees the change only once it passes or the rounds run out, with a note
//! saying how many were tried. Each round is an ordinary revision: same branch, same
//! worker, checked again from scratch when it finishes.
//!
//! What it does not chase: a reviewer's medium worries (often taste, and a loop on taste
//! never ends), signals like "no test touched", and a checkout that could not be made
//! (nothing the worker can change). Under the Ask autonomy level nothing goes back on its
//! own, the same as the head agent's `revise`.

use super::*;
use crate::verify::{CheckKind, CheckStatus, Risk, VerificationReport};

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct AutoFix {
    /// Rounds sent back so far.
    rounds: u32,
    /// How many lines the change had when it was first checked.
    first_lines: Option<usize>,
    /// Whether a round is in flight: sent back and not yet checked again.
    running: bool,
}

/// Whether what failed is something the worker can fix by changing its branch.
pub fn fixable(report: &VerificationReport) -> bool {
    let failed_command = report.checks.iter().any(|c| {
        c.kind == CheckKind::Command
            && c.name != "Checkout"
            && matches!(c.status, CheckStatus::Failed | CheckStatus::Error)
    });
    // The last verdict is the one that counts: a second opinion overrules the first. A
    // thorough change has its reviewer's medium worries chased too.
    let thorough = report.rigor == Some(crate::rigor::Rigor::Thorough);
    let serious_review = report
        .checks
        .iter()
        .rfind(|c| c.kind == CheckKind::Review && c.risk.is_some())
        .is_some_and(|review| {
            review.risk == Some(Risk::High)
                || (thorough && review.risk == Some(Risk::Medium) && !review.findings.is_empty())
                || review.findings.iter().any(|f| {
                    f.severity.eq_ignore_ascii_case("high")
                        || (thorough && f.severity.eq_ignore_ascii_case("medium"))
                })
        });
    failed_command || serious_review || report.unmet().next().is_some()
}

/// Whether fix rounds have grown a change past what fixing it should take.
pub fn ballooned(first: usize, now: usize) -> bool {
    now > first.saturating_mul(3).max(first + 400)
}

/// What the worker is told for an automatic round.
pub fn fix_brief(report: &VerificationReport, commands: &[String], round: u32, of: u32) -> String {
    let findings = crate::night::review_feedback(report);
    let mut brief = String::from(
        "Meridian checked your change before showing it to the person, and it did not pass. \
         Your earlier work is already committed on this branch: build on it rather than \
         starting again. Fix every point below and nothing else.\n\nWhat failed:\n- ",
    );
    if findings.is_empty() {
        brief.push_str("the checks did not pass; run them and make them pass");
    } else {
        brief.push_str(&findings.join("\n- "));
    }
    if !commands.is_empty() {
        brief.push_str("\n\nThe checks it must pass, run from the project root:\n");
        for command in commands {
            brief.push_str(&format!("- `{command}`\n"));
        }
        brief.push_str("Run them yourself before you finish.");
    }
    brief.push_str(&format!(
        "\n\n(Automatic round {round} of {of}. If a point is wrong rather than your change, \
         say so plainly in your summary instead of working around it.)"
    ));
    brief
}

impl Harness {
    /// Whether an automatic fix round is in flight for this change.
    pub async fn auto_fixing(&self, worker_id: &str) -> bool {
        self.auto_fixes
            .read()
            .await
            .get(worker_id)
            .is_some_and(|fix| fix.running)
    }

    /// How many automatic fix rounds this change has had.
    pub async fn auto_fix_rounds(&self, worker_id: &str) -> u32 {
        self.auto_fixes
            .read()
            .await
            .get(worker_id)
            .map(|fix| fix.rounds)
            .unwrap_or(0)
    }

    /// Called with a finished verification, before anyone is told of it: decides whether
    /// the change goes back to its worker, and returns the brief if so. When the rounds
    /// have run out, says so in the report's reasons instead.
    pub(super) async fn plan_auto_fix(
        &self,
        worker_id: &str,
        report: &mut VerificationReport,
    ) -> Option<String> {
        let lines = self
            .worker(worker_id)
            .await
            .and_then(|r| r.diff)
            .map(|d| d.insertions + d.deletions)
            .unwrap_or(0);
        let (previous, first_lines) = {
            let mut fixes = self.auto_fixes.write().await;
            let fix = fixes.entry(worker_id.to_string()).or_default();
            fix.running = false;
            let first = *fix.first_lines.get_or_insert(lines);
            (fix.rounds, first)
        };
        if !fixable(report) {
            return None;
        }
        // Fixes that pile on code are a sign the approach is wrong: the person looks
        // before another round makes it bigger still.
        if previous > 0 && ballooned(first_lines, lines) {
            report.reasons.insert(
                0,
                format!(
                    "the automatic fixes grew the change from {first_lines} to {lines} lines, \
                     so it stopped to let you look"
                ),
            );
            return None;
        }
        let (limit, commands) = {
            let registry = self.registry.read().await;
            (
                report
                    .rigor
                    .unwrap_or_default()
                    .fix_rounds(registry.verify.fix_rounds),
                registry.verify.commands.clone(),
            )
        };
        if previous >= limit {
            if previous > 0 {
                report.reasons.insert(
                    0,
                    format!(
                        "sent back {previous} time{} automatically and still failing",
                        if previous == 1 { "" } else { "s" }
                    ),
                );
            }
            return None;
        }
        if self.autonomy().await.delegation_needs_approval() {
            return None;
        }
        let record = self.worker(worker_id).await?;
        // A failed or stopped worker's partial change is the person's call; so is work
        // from something that is not a role (the night shift's branch).
        if record.status != WorkerStatus::Done
            || !self.registry.read().await.roles.contains_key(&record.role)
            || self.discarded.read().await.contains(worker_id)
        {
            return None;
        }
        Some(fix_brief(report, &commands, previous + 1, limit))
    }

    /// Send the change back for an automatic round. Its checks' card has already been
    /// shown; this replaces it with the revision. Boxed: the revision it starts proposes
    /// and verifies the change again, which comes back here, and the compiler needs the
    /// future's type spelled out to see that it is `Send`.
    pub(super) fn start_auto_fix(
        self: Arc<Self>,
        worker_id: String,
        brief: String,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(async move {
            if !self.pending_merges.read().await.contains_key(&worker_id) {
                return; // merged or discarded meanwhile: the person decided
            }
            // Counted before it starts, so the next check (which can come quickly) sees it.
            {
                let mut fixes = self.auto_fixes.write().await;
                let fix = fixes.entry(worker_id.clone()).or_default();
                fix.rounds += 1;
                fix.running = true;
            }
            if let Err(err) = self.revise_with(&worker_id, brief, RevisedBy::Checks).await {
                tracing::warn!("could not send {worker_id} back automatically: {err:#}");
                if let Some(fix) = self.auto_fixes.write().await.get_mut(&worker_id) {
                    fix.rounds = fix.rounds.saturating_sub(1);
                    fix.running = false;
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verify::{assess, Check, Finding};

    fn command(name: &str, status: CheckStatus) -> Check {
        Check {
            kind: CheckKind::Command,
            name: name.into(),
            status,
            summary: "exit 1".into(),
            output: Some("1 test failed".into()),
            risk: None,
            findings: Vec::new(),
            reviewer: None,
        }
    }

    fn review(risk: Risk, severity: &str) -> Check {
        Check {
            kind: CheckKind::Review,
            name: "Review".into(),
            status: CheckStatus::Passed,
            summary: "has a problem".into(),
            output: None,
            risk: Some(risk),
            findings: vec![Finding {
                severity: severity.into(),
                file: Some("src/a.rs".into()),
                line: Some(3),
                message: "unwrap on input".into(),
            }],
            reviewer: None,
        }
    }

    #[test]
    fn failed_commands_and_conflicts_are_fixable_a_broken_checkout_is_not() {
        assert!(fixable(&assess(vec![command(
            "npm test",
            CheckStatus::Failed
        )])));
        assert!(fixable(&assess(vec![command(
            "Merge",
            CheckStatus::Failed
        )])));
        assert!(!fixable(&assess(vec![command(
            "Checkout",
            CheckStatus::Error
        )])));
        assert!(!fixable(&assess(vec![command(
            "npm test",
            CheckStatus::Passed
        )])));
    }

    #[test]
    fn only_a_serious_review_is_chased() {
        assert!(fixable(&assess(vec![review(Risk::High, "medium")])));
        assert!(fixable(&assess(vec![review(Risk::Medium, "high")])));
        assert!(!fixable(&assess(vec![review(Risk::Medium, "medium")])));
        // The second opinion has the last word.
        assert!(!fixable(&assess(vec![
            review(Risk::High, "high"),
            review(Risk::Low, "low"),
        ])));
    }

    #[test]
    fn a_change_that_triples_and_grows_by_400_lines_has_ballooned() {
        assert!(!ballooned(100, 450));
        assert!(ballooned(100, 501));
        assert!(!ballooned(10, 400));
        assert!(ballooned(300, 901));
    }

    #[test]
    fn the_brief_names_what_failed_and_the_checks_to_run() {
        let report = assess(vec![
            command("npm test", CheckStatus::Failed),
            review(Risk::High, "high"),
        ]);
        let brief = fix_brief(&report, &["npm test".into()], 1, 2);
        assert!(brief.contains("1 test failed"), "{brief}");
        assert!(brief.contains("src/a.rs:3: unwrap on input"), "{brief}");
        assert!(brief.contains("- `npm test`"), "{brief}");
        assert!(brief.contains("round 1 of 2"), "{brief}");
    }
}
