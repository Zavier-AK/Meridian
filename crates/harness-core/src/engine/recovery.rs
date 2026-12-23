//! A supervisor for running workers: noticing the ones that stopped making progress, and
//! giving a worker that died for a reason that was not its own one more go.
//!
//! **Stalls.** Every event a worker streams is counted on its way to the app. A worker
//! that has said nothing for `[limits] stall_secs` (10 minutes unless set; three times
//! that while one of its tools is still running, since a test suite is quiet) is stopped,
//! and so is one that calls the same tool with the same input [`LOOP_REPEATS`] times in a
//! row. Before this, both held their slot, and their worktree, until the 90-minute limit.
//!
//! **Transient failures.** An API that was overloaded, a gateway error, a connection
//! reset: nothing the worker did. Rate limits are not here; they shed to a fallback role
//! instead (see `availability`).
//!
//! Either way, a worker with a branch is sent back once ([`MAX_RECOVERIES`]), on the same
//! branch, told what happened. Its first run's card says so, and the head agent hears how
//! the second one went. A worker that was stopped by the person, ran out of time, or has
//! no branch (readonly, none) is left as it ended.

use super::*;
use std::sync::Mutex as SyncMutex;
use std::time::{Duration, Instant};

/// The same call, input and all, this many times in a row is a loop.
pub const LOOP_REPEATS: u32 = 6;
/// How many times one worker is recovered automatically.
pub const MAX_RECOVERIES: u32 = 1;
/// While a tool runs, a worker may be quiet this many times longer.
const TOOL_QUIET_FACTOR: u32 = 3;

/// What a worker has been doing, as far as its event stream shows.
#[derive(Debug)]
pub(super) struct Activity {
    last: Instant,
    /// Tool calls started and not yet answered.
    open_tools: usize,
    last_call: Option<String>,
    repeats: u32,
}

impl Activity {
    fn new() -> Self {
        Self {
            last: Instant::now(),
            open_tools: 0,
            last_call: None,
            repeats: 0,
        }
    }

    fn saw(&mut self, event: &HarnessEvent) {
        self.last = Instant::now();
        match event {
            HarnessEvent::ToolCall { name, input, .. } => {
                self.open_tools += 1;
                let key = format!("{name} {input}");
                if self.last_call.as_deref() == Some(key.as_str()) {
                    self.repeats += 1;
                } else {
                    self.last_call = Some(key);
                    self.repeats = 1;
                }
            }
            HarnessEvent::ToolResult { .. } => {
                self.open_tools = self.open_tools.saturating_sub(1);
            }
            _ => {}
        }
    }
}

/// Why a worker was stopped by the supervisor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stall {
    Quiet { secs: u64 },
    Loop { call: String, times: u32 },
}

impl Stall {
    pub fn describe(&self) -> String {
        match self {
            Self::Quiet { secs } => format!(
                "Stopped: it showed no progress for {}, so Meridian stopped it ([limits] \
                 stall_secs in roles.toml). Anything written so far was kept on its branch.",
                duration_words(*secs)
            ),
            Self::Loop { call, times } => format!(
                "Stopped: it made the same call {times} times in a row ({}), so Meridian \
                 stopped it as stuck in a loop. Anything written so far was kept on its branch.",
                clip(call, 120)
            ),
        }
    }
}

fn duration_words(secs: u64) -> String {
    if secs >= 120 {
        format!("{} minutes", secs / 60)
    } else {
        format!("{secs} seconds")
    }
}

fn clip(text: &str, chars: usize) -> String {
    if text.chars().count() > chars {
        format!("{}…", text.chars().take(chars).collect::<String>())
    } else {
        text.to_string()
    }
}

/// A sink that notes each event on its way to `out`. The returned task ends once every
/// copy of the sink is dropped, having forwarded everything: await it before announcing
/// the worker finished, so nothing it said arrives after.
pub(super) fn watched_sink(
    out: &EventSink,
) -> (
    EventSink,
    Arc<SyncMutex<Activity>>,
    tokio::task::JoinHandle<()>,
) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<HarnessEvent>();
    let activity = Arc::new(SyncMutex::new(Activity::new()));
    let seen = Arc::clone(&activity);
    let out = out.clone();
    let forward = tokio::spawn(async move {
        while let Some(event) = rx.recv().await {
            if let Ok(mut activity) = seen.lock() {
                activity.saw(&event);
            }
            let _ = out.send(event);
        }
    });
    (tx, activity, forward)
}

/// Resolves when the worker stalls; never, if `quiet` is zero and it never loops.
pub(super) async fn stalled(activity: Arc<SyncMutex<Activity>>, quiet: Duration) -> Stall {
    let tick = if quiet.is_zero() {
        Duration::from_secs(5)
    } else {
        (quiet / 4).clamp(Duration::from_millis(50), Duration::from_secs(15))
    };
    loop {
        tokio::time::sleep(tick).await;
        let Ok(activity) = activity.lock() else {
            continue;
        };
        if activity.repeats >= LOOP_REPEATS {
            return Stall::Loop {
                call: activity.last_call.clone().unwrap_or_default(),
                times: activity.repeats,
            };
        }
        if quiet.is_zero() {
            continue;
        }
        let allowed = if activity.open_tools > 0 {
            quiet * TOOL_QUIET_FACTOR
        } else {
            quiet
        };
        if activity.last.elapsed() >= allowed {
            return Stall::Quiet {
                secs: allowed.as_secs(),
            };
        }
    }
}

/// Whether a failure reads as the provider's or the network's, not the worker's.
pub fn transient(text: &str) -> bool {
    const SIGNS: &[&str] = &[
        "overloaded",
        "529",
        "internal server error",
        "bad gateway",
        "service unavailable",
        "gateway timeout",
        "502 ",
        "503 ",
        "504 ",
        "econnreset",
        "econnrefused",
        "etimedout",
        "connection reset",
        "socket hang up",
        "network error",
        "fetch failed",
        "stream ended unexpectedly",
    ];
    let lower = text.to_lowercase();
    // Our own limits and the person's stop are never retried.
    if lower.contains("rate limit")
        || lower.contains("rate_limit")
        || lower.contains("time limit for a worker")
        || lower.contains("stopped by the user")
    {
        return false;
    }
    SIGNS.iter().any(|sign| lower.contains(sign))
}

/// What a recovered worker is told.
pub fn recovery_brief(why: &str) -> String {
    format!(
        "Your last run on this task did not finish: {why}\n\nYour earlier work is already \
         committed on this branch. Look at where it stands, then carry the task through to \
         the end. If you were repeating yourself or waiting on something, take a different \
         approach rather than trying the same thing again. If the task cannot be done, \
         say why plainly instead."
    )
}

/// A recovery decided on, to start once the failed run has been announced.
pub(super) struct Recovery {
    brief: String,
    /// A provider's failure is retried after a pause; a stall goes straight back.
    wait: bool,
}

/// What a recovered worker's first run says on its card.
pub const RECOVERY_NOTE: &str =
    "Meridian is giving it one more go on the same branch; you will hear how it ends.";

impl Harness {
    /// After a worker's first run: whether it stalled or failed for a passing reason and
    /// should go back once.
    pub(super) async fn plan_recovery(
        &self,
        record: &WorkerRecord,
        stall: Option<&Stall>,
    ) -> Option<Recovery> {
        if record.status != WorkerStatus::Failed || record.branch.is_none() {
            return None;
        }
        let why = match stall {
            Some(stall) => stall.describe(),
            None if transient(&record.summary) => format!(
                "the model's service failed partway ({})",
                clip(record.summary.lines().next().unwrap_or_default(), 160)
            ),
            None => return None,
        };
        let mut recoveries = self.recoveries.write().await;
        let done = recoveries.entry(record.id.clone()).or_insert(0);
        if *done >= MAX_RECOVERIES {
            return None;
        }
        *done += 1;
        Some(Recovery {
            brief: recovery_brief(&why),
            wait: stall.is_none(),
        })
    }

    /// Send it back. Call once its failed run has been recorded, so the revision does not
    /// find it still running.
    pub(super) async fn start_recovery(self: &Arc<Self>, worker_id: &str, recovery: Recovery) {
        let delay = Duration::from_secs(self.registry.read().await.limits.retry_after_secs);
        // The head agent hears how the second go ends, whether or not it was waiting.
        self.approved.write().await.insert(worker_id.to_string());
        let harness = Arc::clone(self);
        let worker_id = worker_id.to_string();
        tokio::spawn(async move {
            if recovery.wait {
                tokio::time::sleep(delay).await;
            }
            if let Err(err) = harness
                .revise_with(&worker_id, recovery.brief, RevisedBy::Supervisor)
                .await
            {
                tracing::warn!("could not recover {worker_id}: {err:#}");
                harness.approved.write().await.remove(&worker_id);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(name: &str, input: serde_json::Value) -> HarnessEvent {
        HarnessEvent::ToolCall {
            run_id: "w".into(),
            tool_use_id: "t".into(),
            name: name.into(),
            input,
        }
    }

    fn result() -> HarnessEvent {
        HarnessEvent::ToolResult {
            run_id: "w".into(),
            tool_use_id: "t".into(),
            content: String::new(),
            is_error: false,
        }
    }

    #[test]
    fn the_same_call_over_and_over_is_a_loop_and_a_different_one_resets_it() {
        let mut activity = Activity::new();
        for _ in 0..5 {
            activity.saw(&call("Bash", serde_json::json!({"command": "npm test"})));
            activity.saw(&result());
        }
        assert_eq!(activity.repeats, 5);
        activity.saw(&call("Read", serde_json::json!({"file_path": "a"})));
        assert_eq!(activity.repeats, 1);
        assert_eq!(activity.open_tools, 1);
    }

    #[tokio::test]
    async fn a_quiet_worker_stalls_and_a_busy_tool_gets_longer() {
        let activity = Arc::new(SyncMutex::new(Activity::new()));
        let stall = stalled(Arc::clone(&activity), Duration::from_millis(200)).await;
        assert!(matches!(stall, Stall::Quiet { .. }));

        let activity = Arc::new(SyncMutex::new(Activity::new()));
        activity
            .lock()
            .unwrap()
            .saw(&call("Bash", serde_json::json!({"command": "cargo test"})));
        let started = Instant::now();
        stalled(Arc::clone(&activity), Duration::from_millis(200)).await;
        assert!(started.elapsed() >= Duration::from_millis(600));
    }

    #[tokio::test]
    async fn a_loop_is_caught_even_with_stall_checks_off() {
        let activity = Arc::new(SyncMutex::new(Activity::new()));
        for _ in 0..LOOP_REPEATS {
            activity
                .lock()
                .unwrap()
                .saw(&call("Grep", serde_json::json!({"pattern": "x"})));
        }
        let stall =
            tokio::time::timeout(Duration::from_secs(10), stalled(activity, Duration::ZERO))
                .await
                .expect("a loop is caught");
        assert!(stall.describe().contains("6 times in a row"), "{stall:?}");
    }

    #[test]
    fn transient_failures_are_told_apart_from_the_workers_own() {
        assert!(transient("API Error: 529 {\"type\":\"overloaded_error\"}"));
        assert!(transient("request failed: ECONNRESET"));
        assert!(transient("502 Bad Gateway"));
        assert!(!transient("tests failed: 3 assertions"));
        assert!(!transient("API Error: rate limit reached (overloaded)"));
        assert!(!transient(
            "Stopped by the user before finishing. Anything written so far was kept"
        ));
    }
}
