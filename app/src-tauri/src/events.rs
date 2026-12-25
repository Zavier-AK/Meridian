//! Engine events on their way to the window, and the notices the head agent gets about its workers.

use crate::commands::chat::allow_if_trusted;
use crate::commands::sessions::{flush_head, head_exited, message_head, HeadMessage};
use crate::plugins;
use crate::AppState;
use harness_core::engine::Harness;
use harness_core::event::HarnessEvent;
use serde::Serialize;
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager};

/// Event channel the UI subscribes to.
const EVENT_CHANNEL: &str = "harness://event";

/// Forward engine events to the webview, and feed them back to the engine so rate-limit
/// backpressure works the same here as it does in the CLI.
pub(crate) fn forward_events(
    app: AppHandle,
    harness: Arc<Harness>,
    project: String,
    mut events: tokio::sync::mpsc::UnboundedReceiver<HarnessEvent>,
) {
    tokio::spawn(async move {
        while let Some(event) = events.recv().await {
            // An agent's image is saved and swapped for its path before anything else
            // sees it: the log and the UI get a path, never the bytes.
            let event = harness.keep_image(event);
            harness.note_event(&event).await;
            plugins::fire_hooks(harness.workspaces().project_root(), &event);
            match &event {
                // Going back to its worker on its own: nothing for the head agent to do.
                HarnessEvent::VerificationFinished { fixing: true, .. } => {}
                HarnessEvent::VerificationFinished {
                    worker_id, report, ..
                } => {
                    tell_head_about_failed_checks(&app, &project, worker_id, report).await;
                }
                HarnessEvent::PermissionRequest { request_id, .. } => {
                    // On its own task: answering waits for the head agent's lock, which a
                    // turn being sent may hold, and this loop must keep draining events
                    // meanwhile. The answer's own event comes after this one either way.
                    let (app, project, request_id) =
                        (app.clone(), project.clone(), request_id.clone());
                    tokio::spawn(async move {
                        allow_if_trusted(&app, &project, &request_id).await;
                    });
                }
                // The head agent isn't waiting on this worker — it ran in the background,
                // or after the person approved it — so tell it how it ended. Then it never
                // has to poll, and never misses a result by ending its turn.
                HarnessEvent::WorkerFinished {
                    worker_id,
                    summary,
                    diff,
                    is_error,
                    ..
                } if harness.take_reportable(worker_id).await => {
                    let role = harness
                        .worker(worker_id)
                        .await
                        .map(|w| w.role)
                        .filter(|r| !r.is_empty())
                        .unwrap_or_else(|| "worker".into());
                    let notice = worker_notice(worker_id, &role, summary, diff.as_ref(), *is_error);
                    let how = worker_urgency(diff.as_ref(), *is_error);
                    let state = app.state::<AppState>();
                    if let Err(error) = message_head(&state, &project, &notice, how).await {
                        tracing::warn!("could not send the head agent a notice: {error:#}");
                    }
                }
                // Its turn is over: what came in meanwhile goes now, as one message.
                HarnessEvent::RunFinished { run_id, .. } if harness.is_head_run(run_id).await => {
                    flush_head(&app.state::<AppState>()).await;
                }
                HarnessEvent::PlanFinished { title, outcome, .. } => {
                    tell_head(&app, &project, &format!(
                        "The plan \"{title}\" has finished. Step by step: {outcome}. Tell the person \
                         where that leaves the work, and what, if anything, is still to do. If it \
                         settled something a later session would need, note it with notes_write."
                    ))
                    .await;
                }
                HarnessEvent::HeadExited { run_id } => {
                    let message = head_exited(&app, &project).await;
                    if !message.is_empty() {
                        let _ = app.emit(
                            EVENT_CHANNEL,
                            ProjectEvent {
                                project: &project,
                                event: &HarnessEvent::Error {
                                    run_id: run_id.clone(),
                                    message,
                                },
                            },
                        );
                    }
                }
                HarnessEvent::DelegationDeclined { worker_id, reason } => {
                    tell_head(
                        &app,
                        &project,
                        &format!(
                        "The person declined delegation {worker_id}: {reason}. Do not retry it \
                         as it was; ask them, or take a different approach."
                    ),
                    )
                    .await;
                }
                _ => {}
            }
            if let Err(err) = app.emit(
                EVENT_CHANNEL,
                ProjectEvent {
                    project: &project,
                    event: &event,
                },
            ) {
                // The window missing one event is no reason to stop: the loop also keeps
                // the record (transcripts, usage, notices), which must go on regardless.
                tracing::warn!("could not show an event in the window: {err}");
            }
        }
    });
}

/// Close the loop on a failed check: tell the head agent, once, so it can delegate a fix
/// while the person has not looked yet. Only on an actual failure — a change that is
/// merely large or touches a sensitive path is the person's call, and a passing change
/// costs no turn at all.
async fn tell_head_about_failed_checks(
    app: &AppHandle,
    project: &str,
    worker_id: &str,
    report: &harness_core::verify::VerificationReport,
) {
    use harness_core::verify::CheckStatus;
    let failed: Vec<&str> = report
        .checks
        .iter()
        .filter(|check| check.status == CheckStatus::Failed)
        .map(|check| check.name.as_str())
        // An agreed point that isn't met is a failure too, even if every check passed.
        .chain(report.unmet().next().map(|_| "what was agreed as done"))
        .collect();
    if failed.is_empty() {
        return;
    }
    let notice = format!(
        "Checks on {worker_id}'s proposed merge failed ({}): {}. The person has not merged \
         it. If it can be fixed, send it back to the same worker with `revise` and these \
         findings; otherwise tell the person why it should land as it is.",
        failed.join(", "),
        report.reasons.join("; ")
    );
    tell_head(app, project, &notice).await;
}

/// Tell the head agent one line about a project's work. A head that is down is not
/// woken for it.
async fn tell_head(app: &AppHandle, project: &str, notice: &str) {
    let state = app.state::<AppState>();
    if let Err(error) = message_head(&state, project, notice, HeadMessage::Notify).await {
        tracing::warn!("could not send the head agent a notice: {error:#}");
    }
}

/// Whether a finished worker needs the head agent now. A change that worked is already
/// in the person's review queue, where they will see it; the head agent hears of it with
/// its next turn instead of spending one to repeat what the queue shows. A failure, or a
/// result that is only words (a review, an answer), is the head agent's to act on or
/// pass on.
fn worker_urgency(diff: Option<&harness_core::event::DiffStat>, is_error: bool) -> HeadMessage {
    match diff {
        Some(d) if d.files_changed > 0 && !is_error => HeadMessage::Quiet,
        _ => HeadMessage::Notify,
    }
}

/// What the head agent is told when a worker it isn't waiting on finishes.
fn worker_notice(
    worker_id: &str,
    role: &str,
    summary: &str,
    diff: Option<&harness_core::event::DiffStat>,
    is_error: bool,
) -> String {
    let outcome = if is_error { "failed" } else { "finished" };
    let files = |d: &harness_core::event::DiffStat| {
        format!(
            "{} file{}",
            d.files_changed,
            if d.files_changed == 1 { "" } else { "s" }
        )
    };
    let merge = match diff {
        Some(d) if d.files_changed > 0 && !is_error => format!(
            " It changed {} on its own branch, now waiting for the person's review (Meridian \
             proposed it; no `request_merge` needed).",
            files(d)
        ),
        Some(d) if d.files_changed > 0 => format!(
            " It left {} changed on its own branch, not proposed; call `request_merge` only \
             if that partial change is worth the person's review.",
            files(d)
        ),
        _ => String::new(),
    };
    format!(
        "Worker {worker_id} ({role}) has {outcome}: {}.{merge} Read its full result with \
         `collect` if you need more than this line.",
        first_line(summary)
    )
}

fn first_line(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default().trim();
    if line.chars().count() > 200 {
        format!("{}…", line.chars().take(200).collect::<String>())
    } else {
        line.to_string()
    }
}

/// An engine event, tagged with the project it came from.
///
/// Every project emits on one channel, and `HarnessEvent` carries only run and worker
/// ids — nothing that says which project a run belongs to. Without this tag two open
/// projects' streams would interleave with no way to separate them. Flattened, so the
/// event's own `type` discriminator is unchanged and existing handlers still match.
#[derive(Serialize, Clone)]
struct ProjectEvent<'a> {
    project: &'a str,
    #[serde(flatten)]
    event: &'a HarnessEvent,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_change_already_waiting_for_review_waits_for_the_next_turn() {
        let changed = harness_core::event::DiffStat {
            files_changed: 2,
            ..Default::default()
        };
        let none = harness_core::event::DiffStat::default();
        assert!(matches!(
            worker_urgency(Some(&changed), false),
            HeadMessage::Quiet
        ));
        assert!(matches!(
            worker_urgency(Some(&changed), true),
            HeadMessage::Notify
        ));
        assert!(matches!(
            worker_urgency(Some(&none), false),
            HeadMessage::Notify
        ));
        assert!(matches!(worker_urgency(None, false), HeadMessage::Notify));
    }

    #[test]
    fn events_are_tagged_with_their_project_without_disturbing_the_event() {
        let event = HarnessEvent::WorkerStatusChanged {
            worker_id: "w-1".into(),
            status: harness_core::event::WorkerStatus::Running,
        };
        let json = serde_json::to_value(ProjectEvent {
            project: "/tmp/demo",
            event: &event,
        })
        .unwrap();

        assert_eq!(json["project"], "/tmp/demo");
        // Flattened: the discriminator and payload must be unchanged, or every existing
        // handler in the UI stops matching.
        assert_eq!(json["type"], "worker_status_changed");
        assert_eq!(json["worker_id"], "w-1");
        assert_eq!(json["status"], "running");
    }
}
