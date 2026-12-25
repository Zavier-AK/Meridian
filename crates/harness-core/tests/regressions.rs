//! Regression tests for the failure classes a comparable product's planning agent hit
//! again and again (Infinitary issue #1017: ~90 failures in four days). Each class is
//! turned into an invariant the engine must keep; every test is driven through the `mock`
//! backend, so none needs a network or a logged-in CLI.
//!
//! | Class | Failure                                         | Tests                                                     |
//! |-------|-------------------------------------------------|-----------------------------------------------------------|
//! | 1     | Reporting task states it never checked          | `c1_*`: worker list, snapshot and plan steps follow what really happened; a reopened engine reports the same |
//! | 2     | Leaving capacity idle                           | `c2_*`: a freed slot is taken at once; the limit is kept but filled; held or failed work doesn't sit on a slot |
//! | 3     | Rate-limit retries with no stop                 | `c3_*`: a released hold isn't held again; a rate-limited failure isn't retried by itself; shedding is one hop and lifts |
//! | 4     | Queued work lost on restart                     | `c4_*`: reviews, findings, approvals waiting, queued and held workers and draft and running plans come back after a reopen |
//! | 5     | Stale cards left open                           | `c5_*`: landed, rejected, declined, stopped, started and dismissed items leave, and stay gone after a reopen |
//! | 6     | Asking for clicks a standing rule already covers | `c6_*`: an "always" rule starts the next head agent approved; the dial off Ask asks nothing |
//! | 7     | Agreed rules never saved                        | `c7_*`: autonomy, role assignments, role tools, permission rules and trust persist |

use harness_core::autonomy::Autonomy;
use harness_core::engine::{Harness, WorkerRecord};
use harness_core::event::{HarnessEvent, WorkerStatus};
use harness_core::isolation::Workspaces;
use harness_core::plan::{PlanStatus, StepInput, StepState};
use harness_core::roles::RoleRegistry;
use harness_core::store::Store;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::process::Command;

const ROLES: &str = r#"
default_role = "local_builder"

[roles.builder]
provider = "claude"
model = "sonnet"
isolation = "worktree"
tools = ["Read", "Edit", "Write"]
fallback_role = "local_builder"

[roles.local_builder]
provider = "mock"
isolation = "worktree"
tools = ["Read", "Write"]

[roles.reviewer]
provider = "mock"
isolation = "readonly"
tools = ["Read", "Edit"]
"#;

/// Work never moves early to the fallback here, so a nearly spent window holds it.
fn with_parallel(n: usize) -> String {
    format!("{ROLES}\n[limits]\nmax_parallel_workers = {n}\nshift_at_window_percent = 0\n")
}

// ------------------------------------------------------------------------- helpers

/// How long a test waits for something that should happen soon. A wait that succeeds
/// returns as soon as it does.
const PATIENCE: std::time::Duration = std::time::Duration::from_secs(30);

/// Wait until `check` holds, polling; panic saying `what` if it never does.
async fn eventually<F, Fut>(what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = std::time::Instant::now() + PATIENCE;
    while !check().await {
        assert!(
            std::time::Instant::now() < deadline,
            "never happened: {what}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

async fn git(cwd: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .await
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A git repository and a database on disk, so the engine can be closed and opened again
/// on the same project, as the app does across a restart.
struct Project {
    _dir: tempfile::TempDir,
    root: PathBuf,
    db: PathBuf,
    roles: String,
}

impl Project {
    async fn new(roles: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        std::fs::create_dir(&root).unwrap();
        git(&root, &["init", "-q", "-b", "main"]).await;
        git(&root, &["config", "user.email", "harness@test"]).await;
        git(&root, &["config", "user.name", "Harness Test"]).await;
        std::fs::write(root.join("README.md"), "base\n").unwrap();
        git(&root, &["add", "-A"]).await;
        git(&root, &["commit", "-q", "-m", "init"]).await;
        let db = dir.path().join("sessions.db");
        Self {
            _dir: dir,
            root,
            db,
            roles: roles.to_string(),
        }
    }

    /// One run of the app on this project: a fresh engine under a new session id, with
    /// nothing in memory from earlier runs. Restores what earlier runs left, as the app
    /// does when it opens a project.
    async fn open(&self, session: &str) -> Arc<Harness> {
        let harness = self.open_bare(session);
        harness.restore().await.unwrap();
        harness
    }

    fn open_bare(&self, session: &str) -> Arc<Harness> {
        let (tx, _events) = tokio::sync::mpsc::unbounded_channel();
        let store = Store::open(&self.db).unwrap();
        store
            .create_session(session, None, &store_key(&self.root))
            .unwrap();
        let registry = RoleRegistry::from_toml(&self.roles).unwrap();
        let workspaces = Workspaces::with_setup(self.root.clone(), registry.worktree.clone());
        Arc::new(Harness::new(registry, workspaces, store, session, tx))
    }

    fn worktree_file(&self, worker_id: &str, file: &str) -> PathBuf {
        self.root
            .join(harness_core::isolation::WORKTREE_DIR)
            .join(worker_id)
            .join(file)
    }
}

async fn finished(harness: &Harness, worker_id: &str) -> WorkerRecord {
    let deadline = std::time::Instant::now() + PATIENCE;
    loop {
        if let Some(record) = harness.worker(worker_id).await {
            if record.status.is_terminal() {
                return record;
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{worker_id} never finished"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

async fn status_of(harness: &Harness, worker_id: &str) -> Option<WorkerStatus> {
    harness.worker(worker_id).await.map(|r| r.status)
}

/// A worker that is running for good (until stopped), with its file already written.
async fn start_slow(project: &Project, harness: &Arc<Harness>, file: &str) -> String {
    let id = harness
        .delegate_async("local_builder", &format!("SLOW:{file}:x"), vec![])
        .await
        .unwrap();
    let written = project.worktree_file(&id, file);
    eventually(&format!("{id} is running"), || async {
        written.exists() && status_of(harness, &id).await == Some(WorkerStatus::Running)
    })
    .await;
    id
}

async fn stop(harness: &Harness, worker_id: &str) -> WorkerRecord {
    eventually(&format!("{worker_id} accepts a stop"), || async {
        harness.cancel_worker(worker_id).await
    })
    .await;
    finished(harness, worker_id).await
}

async fn checks_settle(harness: &Harness) {
    eventually("checks settle", || async {
        harness.verifications_running().await == 0
    })
    .await;
}

fn plan_step(id: &str, task: &str, deps: &[&str]) -> StepInput {
    StepInput {
        id: id.into(),
        title: format!("step {id}"),
        role: "local_builder".into(),
        task: task.into(),
        context_files: vec![],
        depends_on: deps.iter().map(|d| d.to_string()).collect(),
        rigor: None,
        done_when: vec![],
        difficulty: None,
    }
}

async fn plan_until(
    harness: &Harness,
    plan_id: &str,
    what: &str,
    done: impl Fn(&harness_core::plan::Plan) -> bool,
) -> harness_core::plan::Plan {
    let deadline = std::time::Instant::now() + PATIENCE;
    loop {
        if let Some(plan) = harness.plans().await.into_iter().find(|p| p.id == plan_id) {
            if done(&plan) {
                return plan;
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "never happened: {what}: {:?}",
            harness.plans().await
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// A Claude quota report saying the five-hour window is 94% spent, resetting in an hour.
async fn nearly_spent_window(harness: &Arc<Harness>) {
    let reset = time::OffsetDateTime::now_utc().unix_timestamp() + 3_600;
    harness
        .note_event(&HarnessEvent::QuotaReport {
            run_id: "orchestrator-s1".into(),
            provider: "claude".into(),
            status: "allowed".into(),
            windows: vec![harness_core::quota::QuotaWindow {
                label: "5h".into(),
                used_percent: 94.0,
                resets_at: Some(reset),
            }],
        })
        .await;
}

/// The time zone, in minutes east of UTC, in which it is `hour`:00-ish right now.
fn offset_where_it_is(hour: i32) -> i32 {
    let now = time::OffsetDateTime::now_utc();
    let utc_mins = now.hour() as i32 * 60 + now.minute() as i32;
    let mut offset = hour * 60 - utc_mins;
    if offset < -1080 {
        offset += 1440;
    }
    if offset > 1080 {
        offset -= 1440;
    }
    offset
}

fn ask_schedule(name: &str, task: &str) -> harness_core::watch::WatchConfig {
    use harness_core::watch::{Mode, Schedule, Target, WatchConfig};
    WatchConfig {
        ci: Mode::Off,
        reviews: Mode::Off,
        schedules: vec![Schedule {
            name: name.into(),
            at: "00:00".into(),
            days: vec![],
            to: Target::Build,
            task: task.into(),
            mode: Mode::Ask,
        }],
        ..WatchConfig::default()
    }
}

// ------------------------------------------- class 1: states it never checked

/// A worker that failed, and one that was stopped, are reported as such everywhere the
/// engine reports them — the worker list, the snapshot a window replays — and never as
/// running or done.
#[tokio::test]
async fn c1_failed_and_stopped_workers_are_never_reported_running() {
    let p = Project::new(ROLES).await;
    let h = p.open("s1").await;

    let failed = h
        .delegate_async("local_builder", "FAIL:the build broke", vec![])
        .await
        .unwrap();
    let slow = start_slow(&p, &h, "partial.txt").await;
    let stopped = stop(&h, &slow).await;
    let failed = finished(&h, &failed).await;

    assert_eq!(failed.status, WorkerStatus::Failed);
    assert!(failed.is_error);
    assert_eq!(failed.summary, "the build broke");
    assert_eq!(stopped.status, WorkerStatus::Cancelled);
    // Read as over only once it is: its summary, its error and what it wrote are there.
    assert!(stopped.is_error);
    assert!(stopped.summary.contains("Stopped"), "{}", stopped.summary);
    assert_eq!(stopped.diff.as_ref().unwrap().files, ["partial.txt"]);

    let listed: Vec<(String, WorkerStatus)> = h
        .workers()
        .await
        .into_iter()
        .map(|w| (w.id, w.status))
        .collect();
    assert!(listed.contains(&(failed.id.clone(), WorkerStatus::Failed)));
    assert!(listed.contains(&(stopped.id.clone(), WorkerStatus::Cancelled)));

    // The last status a window replays for each is the terminal one, and it's finished.
    let snapshot = h.snapshot_events().await;
    for (id, want) in [
        (&failed.id, WorkerStatus::Failed),
        (&stopped.id, WorkerStatus::Cancelled),
    ] {
        let last = snapshot.iter().rev().find_map(|e| match e {
            HarnessEvent::WorkerStatusChanged { worker_id, status } if worker_id == id => {
                Some(*status)
            }
            _ => None,
        });
        assert_eq!(last, Some(want), "{id}: {snapshot:?}");
        assert!(
            snapshot.iter().any(|e| matches!(
                e,
                HarnessEvent::WorkerFinished { worker_id, is_error: true, .. } if worker_id == id
            )),
            "{id}: {snapshot:#?}"
        );
    }
    // Nothing failed or stopped is offered for review.
    assert!(h.pending_merges().await.is_empty());
}

/// What the engine reports after a reopen is what happened, read back from the branches
/// and the event log: a stopped worker is stopped, and a worker that was still running
/// when Meridian closed comes back failed — never "running" with nothing behind it.
#[tokio::test]
async fn c1_state_read_after_a_reopen_matches_what_happened() {
    let p = Project::new(ROLES).await;
    let (stopped, done) = {
        let h = p.open("s1").await;
        let slow = start_slow(&p, &h, "partial.txt").await;
        let stopped = stop(&h, &slow).await;
        let done = h
            .delegate("local_builder", "WRITE:done.txt:d", vec![])
            .await
            .unwrap();
        (stopped, done)
    };

    // A worker that was mid-run when the app went away: it had committed to its branch
    // and said it started, but never finished.
    let crashed = "w-crashedmidrun";
    {
        let store = Store::open(&p.db).unwrap();
        store
            .create_session("s1b", None, &store_key(&p.root))
            .unwrap();
        store
            .append_event(
                "s1b",
                &HarnessEvent::WorkerSpawned {
                    worker_id: crashed.into(),
                    role: "local_builder".into(),
                    provider: "mock".into(),
                    model: None,
                    isolation: "worktree".into(),
                    cwd: String::new(),
                    number: 1,
                    task: "WRITE:crash.txt:c".into(),
                    model_reason: None,
                },
            )
            .unwrap();
        store
            .append_event(
                "s1b",
                &HarnessEvent::WorkerStatusChanged {
                    worker_id: crashed.into(),
                    status: WorkerStatus::Running,
                },
            )
            .unwrap();
        let branch = format!("{}/{crashed}", harness_core::isolation::BRANCH_PREFIX);
        git(&p.root, &["checkout", "-q", "-b", &branch]).await;
        std::fs::write(p.root.join("crash.txt"), "c\n").unwrap();
        git(&p.root, &["add", "-A"]).await;
        git(&p.root, &["commit", "-q", "-m", "half done"]).await;
        git(&p.root, &["checkout", "-q", "main"]).await;
    }

    let h = p.open("s2").await;
    assert_eq!(
        status_of(&h, &stopped.id).await,
        Some(WorkerStatus::Cancelled)
    );
    assert_eq!(status_of(&h, &done.id).await, Some(WorkerStatus::Done));
    let back = h.worker(crashed).await.expect("the crashed worker");
    assert_eq!(back.status, WorkerStatus::Failed);
    assert!(back.is_error);
    assert!(
        back.summary.contains("closed before this worker finished"),
        "{}",
        back.summary
    );
    // None of them is live, so none can be stopped, and no step waits on one.
    for id in [&stopped.id, &done.id, &crashed.to_string()] {
        assert!(!h.cancel_worker(id).await, "{id} is not running");
    }
    assert!(h.workers().await.iter().all(|w| w.status.is_terminal()));
}

/// A plan's steps report what their workers did: a failed step is failed (and what
/// depends on it skipped), a step that wrote something is in review — not "running"
/// after its worker has ended.
#[tokio::test]
async fn c1_plan_steps_follow_their_workers() {
    let p = Project::new(ROLES).await;
    let h = p.open("s1").await;
    let plan = h
        .propose_plan(
            "Two things",
            "",
            vec![
                plan_step("bad", "FAIL:no luck", &[]),
                plan_step("after", "WRITE:after.txt:x", &["bad"]),
                plan_step("good", "WRITE:good.txt:g", &[]),
            ],
        )
        .await
        .unwrap();
    h.run_plan(&plan.id, None).await.unwrap();
    let plan = plan_until(&h, &plan.id, "the steps settle", |plan| {
        plan.steps[0].state.is_final()
            && plan.steps[1].state.is_final()
            && plan.steps[2].state == StepState::Review
    })
    .await;

    let bad = &plan.steps[0];
    assert_eq!(bad.state, StepState::Failed);
    let worker = h.worker(bad.worker_id.as_ref().unwrap()).await.unwrap();
    assert_eq!(worker.status, WorkerStatus::Failed);
    assert_eq!(plan.steps[1].state, StepState::Skipped);
    assert!(plan.steps[1].worker_id.is_none(), "never started");
    let good = h
        .worker(plan.steps[2].worker_id.as_ref().unwrap())
        .await
        .unwrap();
    assert_eq!(good.status, WorkerStatus::Done);
    assert!(h
        .pending_merges()
        .await
        .iter()
        .any(|(id, _)| id == &good.id));
}

// --------------------------------------------------- class 2: capacity left idle

async fn running(harness: &Harness, ids: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for id in ids {
        if status_of(harness, id).await == Some(WorkerStatus::Running) {
            out.push(id.clone());
        }
    }
    out
}

/// With room for two, two run and the third waits; the moment one ends the third takes
/// its slot. The limit is kept, and never under-used while work is waiting.
#[tokio::test]
async fn c2_a_freed_slot_is_taken_by_queued_work_at_once() {
    let p = Project::new(&with_parallel(2)).await;
    let h = p.open("s1").await;
    let mut ids = Vec::new();
    for file in ["a.txt", "b.txt", "c.txt"] {
        ids.push(
            h.delegate_async("local_builder", &format!("SLOW:{file}:x"), vec![])
                .await
                .unwrap(),
        );
    }

    // Both slots are filled: not one worker running while another sits queued.
    eventually("two run at once", || async {
        running(&h, &ids).await.len() == 2
    })
    .await;
    let first_two = running(&h, &ids).await;
    let waiting: Vec<&String> = ids.iter().filter(|id| !first_two.contains(id)).collect();
    assert_eq!(waiting.len(), 1);
    let waiting = waiting[0].clone();
    assert_eq!(status_of(&h, &waiting).await, Some(WorkerStatus::Queued));

    // One ends; the queued one runs, and the limit still holds.
    stop(&h, &first_two[0]).await;
    eventually("the queued worker takes the freed slot", || async {
        let written = ["a.txt", "b.txt", "c.txt"]
            .iter()
            .any(|f| p.worktree_file(&waiting, f).exists());
        written && status_of(&h, &waiting).await == Some(WorkerStatus::Running)
    })
    .await;
    assert_eq!(running(&h, &ids).await.len(), 2);

    stop(&h, &first_two[1]).await;
    stop(&h, &waiting).await;
}

/// A worker that fails, or is stopped while it waits, gives its slot back: the next in
/// line runs to the end.
#[tokio::test]
async fn c2_failed_or_stopped_work_does_not_keep_its_slot() {
    let p = Project::new(&with_parallel(1)).await;
    let h = p.open("s1").await;
    for _ in 0..3 {
        let failed = h
            .delegate_async("local_builder", "FAIL:broken", vec![])
            .await
            .unwrap();
        assert_eq!(finished(&h, &failed).await.status, WorkerStatus::Failed);
    }
    let slow = start_slow(&p, &h, "slow.txt").await;
    let queued = h
        .delegate_async("local_builder", "WRITE:q.txt:q", vec![])
        .await
        .unwrap();
    stop(&h, &queued).await;
    let next = h
        .delegate_async("local_builder", "WRITE:n.txt:n", vec![])
        .await
        .unwrap();
    stop(&h, &slow).await;
    let record = finished(&h, &next).await;
    assert_eq!(record.status, WorkerStatus::Done, "{}", record.summary);
}

/// Work held for the usage window waits outside the slots: with room for one, other
/// work runs while it is held.
#[tokio::test]
async fn c2_held_work_does_not_sit_on_a_slot() {
    let p = Project::new(&with_parallel(1)).await;
    let h = p.open("s1").await;
    nearly_spent_window(&h).await;
    let held = h
        .delegate_async("builder", "WRITE:held.txt:h", vec![])
        .await
        .unwrap();
    eventually("the Claude builder is held", || async {
        status_of(&h, &held).await == Some(WorkerStatus::Held)
    })
    .await;

    let other = h
        .delegate("local_builder", "WRITE:other.txt:o", vec![])
        .await
        .unwrap();
    assert_eq!(other.status, WorkerStatus::Done);
    assert_eq!(status_of(&h, &held).await, Some(WorkerStatus::Held));

    assert_eq!(stop(&h, &held).await.status, WorkerStatus::Cancelled);
}

// ---------------------------------------------- class 3: retries with no stop

/// A held worker started by hand is not held again, even though the window it waited on
/// still reads as nearly spent: one release, one start.
#[tokio::test]
async fn c3_a_released_hold_is_not_held_again() {
    let p = Project::new(&with_parallel(1)).await;
    let h = p.open("s1").await;
    // Fill the only slot, so the released worker waits for it rather than starting a
    // real `claude`.
    let slow = start_slow(&p, &h, "slow.txt").await;
    nearly_spent_window(&h).await;
    let held = h.delegate_async("builder", "say hi", vec![]).await.unwrap();
    eventually("the builder is held", || async {
        status_of(&h, &held).await == Some(WorkerStatus::Held)
    })
    .await;

    assert!(h.release_hold(&held).await);
    eventually("the released worker queues for a slot", || async {
        status_of(&h, &held).await == Some(WorkerStatus::Queued)
    })
    .await;
    assert!(!h.release_hold(&held).await, "no longer held");
    assert_eq!(status_of(&h, &held).await, Some(WorkerStatus::Queued));

    assert_eq!(stop(&h, &held).await.status, WorkerStatus::Cancelled);
    stop(&h, &slow).await;
}

/// A worker that fails on a rate limit ends failed, once. Nothing starts it again by
/// itself — not the engine, not a running plan — so no loop spends quota on retries.
#[tokio::test]
async fn c3_a_rate_limited_failure_is_not_retried_by_itself() {
    let p = Project::new(ROLES).await;
    let h = p.open("s1").await;
    let plan = h
        .propose_plan(
            "Limited",
            "",
            vec![plan_step(
                "a",
                "FAIL:rate_limit: you've hit your usage limit",
                &[],
            )],
        )
        .await
        .unwrap();
    h.run_plan(&plan.id, None).await.unwrap();
    let plan = plan_until(&h, &plan.id, "the plan ends", |plan| {
        plan.status == PlanStatus::Finished
    })
    .await;
    assert_eq!(plan.steps[0].state, StepState::Failed);
    let first = plan.steps[0].worker_id.clone().unwrap();

    // Another engine pass would have started a retry by now if one were coming: drive a
    // second, unrelated worker to the end and check the count after it.
    h.delegate("local_builder", "WRITE:x.txt:x", vec![])
        .await
        .unwrap();
    let workers = h.workers().await;
    assert_eq!(workers.len(), 2, "{workers:?}");
    assert_eq!(status_of(&h, &first).await, Some(WorkerStatus::Failed));
    let plan = h
        .plans()
        .await
        .into_iter()
        .find(|p| p.id == plan.id)
        .unwrap();
    assert_eq!(plan.steps[0].worker_id.as_deref(), Some(first.as_str()));
    assert_eq!(plan.status, PlanStatus::Finished);
}

/// Shedding to a fallback follows one hop, even round a loop of fallbacks whose
/// providers are all limited, so a delegation never searches forever; and a turn that
/// succeeds lifts the limit, so work isn't shed for good.
#[tokio::test]
async fn c3_shedding_is_one_hop_and_lifts_after_a_good_turn() {
    let roles = r#"
[roles.ping]
provider = "mock"
isolation = "none"
fallback_role = "pong"

[roles.pong]
provider = "mock"
isolation = "none"
fallback_role = "ping"
"#;
    let p = Project::new(roles).await;
    let h = p.open("s1").await;
    h.mark_rate_limited("mock").await;
    let record = tokio::time::timeout(PATIENCE, h.delegate("ping", "hello", vec![]))
        .await
        .expect("a loop of limited fallbacks resolves")
        .unwrap();
    assert_eq!(record.role, "pong");
    assert_eq!(record.status, WorkerStatus::Done);

    let p = Project::new(ROLES).await;
    let h = p.open("s1").await;
    h.note_event(&HarnessEvent::ApiRetry {
        run_id: "orchestrator-s1".into(),
        attempt: 1,
        max_retries: 10,
        retry_delay_ms: 1000,
        error: "rate_limit".into(),
    })
    .await;
    assert!(h.is_rate_limited("claude").await);
    h.note_event(&HarnessEvent::RunFinished {
        run_id: "orchestrator-s1".into(),
        text: "ok".into(),
        usage: Default::default(),
        cost_usd: None,
        is_error: false,
    })
    .await;
    assert!(
        !h.is_rate_limited("claude").await,
        "a good turn lifts the limit"
    );
}

// ------------------------------------------------- class 4: lost on restart

/// A change waiting for review and a finding waiting in the inbox are both still there
/// after the app is closed and opened again.
#[tokio::test]
async fn c4_reviews_and_findings_waiting_survive_a_restart() {
    use harness_core::watch::FindingState;
    let p = Project::new(ROLES).await;
    let proposed = {
        let h = p.open("s1").await;
        let record = h
            .delegate("local_builder", "WRITE:p.txt:p", vec![])
            .await
            .unwrap();
        h.request_merge(&record.id).await.unwrap();
        checks_settle(&h).await;
        h.save_watch_config(&ask_schedule("Tidy", "WRITE:tidy.txt:t"))
            .await
            .unwrap();
        h.watch_tick(offset_where_it_is(6), false).await.unwrap();
        record.id
    };

    let h = p.open("s2").await;
    let pending: Vec<String> = h
        .pending_merges()
        .await
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(pending, std::slice::from_ref(&proposed));
    assert!(matches!(
        h.verification(&proposed).await,
        Some(harness_core::engine::VerificationState::Done { .. })
    ));
    let findings = h.watch_status().await.unwrap().findings;
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].state, FindingState::Waiting);
    // And the review can still be acted on.
    h.approve_merge(&proposed).await.unwrap();
    assert!(p.root.join("p.txt").exists());
}

/// A delegation waiting for the person's approval (the dial on Ask) is still waiting
/// after a restart, and approving it then runs exactly the task that was asked for.
#[tokio::test]
async fn c4_a_delegation_awaiting_approval_survives_a_restart() {
    let p = Project::new(ROLES).await;
    let id = {
        let h = p.open("s1").await;
        h.set_autonomy(Autonomy::Ask).await;
        h.queue_for_approval("local_builder", "WRITE:asked.txt:a", vec![])
            .await
            .unwrap()
    };

    let h = p.open("s2").await;
    let back = h.worker(&id).await.expect("the delegation still waits");
    assert_eq!(back.status, WorkerStatus::AwaitingApproval);
    assert_eq!(back.task, "WRITE:asked.txt:a");
    assert_eq!(back.role, "local_builder");

    h.approve_delegation(&id, None).await.unwrap();
    let record = finished(&h, &id).await;
    assert_eq!(record.status, WorkerStatus::Done);
    assert_eq!(record.diff.unwrap().files, ["asked.txt"]);

    // Once run, it never comes back as waiting.
    let again = p.open("s3").await;
    assert_ne!(
        status_of(&again, &id).await,
        Some(WorkerStatus::AwaitingApproval)
    );
}

/// A plan proposed for the person's review is still there to review after a restart,
/// and can be run from the new session.
#[tokio::test]
async fn c4_a_draft_plan_survives_a_restart() {
    let p = Project::new(ROLES).await;
    let (old, plan) = {
        let h = p.open("s1").await;
        let old = h
            .propose_plan("First go", "", vec![plan_step("a", "WRITE:a.txt:a", &[])])
            .await
            .unwrap();
        // A revision replaces the first draft; only the revision should come back.
        let plan = h
            .propose_plan(
                "Second go",
                "why",
                vec![
                    plan_step("a", "WRITE:a.txt:a", &[]),
                    plan_step("b", "WRITE:b.txt:b", &["a"]),
                ],
            )
            .await
            .unwrap();
        (old.id, plan)
    };

    let h = p.open("s2").await;
    let plans = h.plans().await;
    assert_eq!(plans.len(), 1, "{plans:?}");
    assert_eq!(plans[0].id, plan.id);
    assert_ne!(plans[0].id, old);
    assert_eq!(plans[0].status, PlanStatus::Draft);
    assert_eq!(plans[0].steps.len(), 2);
    assert!(h.workers().await.is_empty(), "a draft runs nothing");

    h.run_plan(&plan.id, None).await.unwrap();
    plan_until(&h, &plan.id, "the first step runs", |plan| {
        plan.steps[0].worker_id.is_some()
    })
    .await;
}

/// Work that was queued for a slot, or held for the usage window, when the app closed
/// comes back as it was: the queued one queued (and it runs once there is room), the held
/// one held with its reason, until the window resets or the person starts it.
#[tokio::test]
async fn c4_queued_and_held_workers_survive_a_restart() {
    let p = Project::new(&with_parallel(1)).await;
    let (queued, held) = {
        let h = p.open("s1").await;
        start_slow(&p, &h, "slow.txt").await;
        let queued = h
            .delegate_async("local_builder", "WRITE:q.txt:q", vec![])
            .await
            .unwrap();
        nearly_spent_window(&h).await;
        let held = h
            .delegate_async("builder", "WRITE:h.txt:h", vec![])
            .await
            .unwrap();
        eventually("held", || async {
            status_of(&h, &held).await == Some(WorkerStatus::Held)
        })
        .await;
        assert_eq!(status_of(&h, &queued).await, Some(WorkerStatus::Queued));
        h.close();
        (queued, held)
    };

    let h = p.open("s2").await;
    // The held one is held again, saying why, and the snapshot a window replays says so.
    let back = h.worker(&held).await.expect("held work is lost");
    assert_eq!(back.status, WorkerStatus::Held);
    assert_eq!(
        (back.role.as_str(), back.task.as_str()),
        ("builder", "WRITE:h.txt:h")
    );
    eventually("the hold is announced again", || async {
        h.snapshot_events().await.iter().any(|e| {
            matches!(e, HarnessEvent::WorkerHeld { worker_id, reason, .. }
                if *worker_id == held && reason.contains("94%"))
        })
    })
    .await;

    // The queued one had room this time, and ran: exactly the task that was asked for.
    let record = finished(&h, &queued).await;
    assert_eq!(record.status, WorkerStatus::Done, "{}", record.summary);
    assert_eq!(record.task, "WRITE:q.txt:q");
    assert_eq!(record.diff.unwrap().files, ["q.txt"]);
    assert_eq!(status_of(&h, &held).await, Some(WorkerStatus::Held));

    // Stopping the held one works as it always has, and nothing comes back a third time.
    assert_eq!(stop(&h, &held).await.status, WorkerStatus::Cancelled);
    h.close();
    let again = p.open("s3").await;
    assert!(
        again.worker(&held).await.is_none(),
        "a stopped hold stays gone"
    );
    assert_eq!(status_of(&again, &queued).await, Some(WorkerStatus::Done));
}

/// Queued work the person stopped before the app closed stays stopped: it isn't queued
/// again on reopening.
#[tokio::test]
async fn c4_a_queued_worker_stopped_before_a_restart_stays_gone() {
    let p = Project::new(&with_parallel(1)).await;
    let queued = {
        let h = p.open("s1").await;
        start_slow(&p, &h, "slow.txt").await;
        let queued = h
            .delegate_async("local_builder", "WRITE:q.txt:q", vec![])
            .await
            .unwrap();
        assert_eq!(stop(&h, &queued).await.status, WorkerStatus::Cancelled);
        h.close();
        queued
    };

    let h = p.open("s2").await;
    assert!(h.worker(&queued).await.is_none(), "{:?}", h.workers().await);
    assert!(!p.worktree_file(&queued, "q.txt").exists());
}

/// A worker held when the app closed can still be started by hand after reopening; it
/// then queues for a slot like any other.
#[tokio::test]
async fn c4_a_held_worker_can_be_released_after_a_restart() {
    let p = Project::new(&with_parallel(1)).await;
    let held = {
        let h = p.open("s1").await;
        nearly_spent_window(&h).await;
        let held = h.delegate_async("builder", "say hi", vec![]).await.unwrap();
        eventually("held", || async {
            status_of(&h, &held).await == Some(WorkerStatus::Held)
        })
        .await;
        h.close();
        held
    };

    let h = p.open("s2").await;
    // Fill the only slot, so the released worker waits for it rather than starting a
    // real `claude`.
    let slow = start_slow(&p, &h, "slow.txt").await;
    assert_eq!(status_of(&h, &held).await, Some(WorkerStatus::Held));
    eventually("the hold can be released", || async {
        h.release_hold(&held).await
    })
    .await;
    eventually("the released worker queues for a slot", || async {
        status_of(&h, &held).await == Some(WorkerStatus::Queued)
    })
    .await;
    assert!(!h.release_hold(&held).await, "no longer held");

    assert_eq!(stop(&h, &held).await.status, WorkerStatus::Cancelled);
    stop(&h, &slow).await;
}

/// A plan that was running when the app closed comes back paused, as far as it had got:
/// the step cut off mid-run has failed and can be retried, the step after it is still to
/// come, and nothing moves until the person runs the plan again.
#[tokio::test]
async fn c4_a_running_plan_survives_a_restart() {
    let p = Project::new(&with_parallel(1)).await;
    let (plan, first) = {
        let h = p.open("s1").await;
        let plan = h
            .propose_plan(
                "Long",
                "",
                vec![
                    plan_step("a", "SLOW:a.txt:a", &[]),
                    plan_step("b", "WRITE:b.txt:b", &["a"]),
                ],
            )
            .await
            .unwrap();
        h.run_plan(&plan.id, None).await.unwrap();
        let running = plan_until(&h, &plan.id, "a runs", |plan| {
            plan.steps[0].state == StepState::Running
        })
        .await;
        let first = running.steps[0].worker_id.clone().unwrap();
        eventually("a's worker is running", || async {
            status_of(&h, &first).await == Some(WorkerStatus::Running)
        })
        .await;
        h.close();
        (plan, first)
    };

    let h = p.open("s2").await;
    let plans = h.plans().await;
    let back = plans
        .iter()
        .find(|p| p.id == plan.id)
        .expect("the running plan is lost");
    assert_eq!(back.status, PlanStatus::Paused);
    assert_eq!(back.steps[0].state, StepState::Failed);
    assert_eq!(back.steps[0].worker_id.as_deref(), Some(first.as_str()));
    assert!(
        back.steps[0]
            .note
            .as_deref()
            .unwrap_or_default()
            .contains("closed"),
        "{:?}",
        back.steps[0].note
    );
    assert_eq!(back.steps[1].state, StepState::Planned);
    assert_eq!(back.steps[1].worker_id, None);
    assert!(
        !h.plans_running().await,
        "a paused plan runs nothing by itself"
    );
    assert!(h.workers().await.is_empty(), "{:?}", h.workers().await);

    // Retrying the failed step while paused puts it back in line, and still runs nothing.
    h.retry_step(&plan.id, "a").await.unwrap();
    let retried = h
        .plans()
        .await
        .into_iter()
        .find(|p| p.id == plan.id)
        .unwrap();
    assert_eq!(retried.status, PlanStatus::Paused);
    assert_eq!(retried.steps[0].state, StepState::Planned);
    assert!(h.workers().await.is_empty());

    // Its steps can't be changed now, but running it as it is carries on.
    let mut edited: Vec<StepInput> = retried.steps.iter().map(|s| s.input.clone()).collect();
    edited[1].task = "WRITE:c.txt:c".into();
    assert!(h.run_plan(&plan.id, Some(edited)).await.is_err());
    h.run_plan(&plan.id, None).await.unwrap();
    let resumed = plan_until(&h, &plan.id, "a runs again", |plan| {
        plan.steps[0].state == StepState::Running && plan.steps[0].worker_id.is_some()
    })
    .await;
    assert_eq!(resumed.status, PlanStatus::Running);
    assert_ne!(resumed.steps[0].worker_id.as_deref(), Some(first.as_str()));
    h.discard_plan(&plan.id).await.unwrap();
    stop(&h, resumed.steps[0].worker_id.as_deref().unwrap()).await;
}

/// A plan whose next step was queued for a slot when the app closed comes back paused
/// with that step still to run; running it again runs the step once — not once for the
/// plan and again as a loose queued worker — and the plan finishes.
#[tokio::test]
async fn c4_a_resumed_plan_finishes_without_running_a_step_twice() {
    let p = Project::new(&with_parallel(1)).await;
    let (old, plan, queued) = {
        let h = p.open("s1").await;
        start_slow(&p, &h, "slow.txt").await;
        let plan = h
            .propose_plan(
                "Two",
                "",
                vec![
                    plan_step("a", "WRITE:a.txt:a", &[]),
                    plan_step("b", "WRITE:b.txt:b", &["a"]),
                ],
            )
            .await
            .unwrap();
        h.run_plan(&plan.id, None).await.unwrap();
        let queued = plan_until(&h, &plan.id, "a is given a worker", |plan| {
            plan.steps[0].worker_id.is_some()
        })
        .await
        .steps[0]
            .worker_id
            .clone()
            .unwrap();
        eventually("a's worker queues for the slot", || async {
            status_of(&h, &queued).await == Some(WorkerStatus::Queued)
        })
        .await;
        h.close();
        (h, plan, queued)
    };

    let h = p.open("s2").await;
    let back = h
        .plans()
        .await
        .into_iter()
        .find(|p| p.id == plan.id)
        .unwrap();
    assert_eq!(back.status, PlanStatus::Paused);
    assert_eq!(back.steps[0].state, StepState::Planned);
    assert_eq!(back.steps[0].worker_id, None);
    assert!(
        h.worker(&queued).await.is_none(),
        "a plan's queued step is its plan's to run, not a loose worker"
    );

    h.run_plan(&plan.id, None).await.unwrap();
    for (index, step) in ["a", "b"].iter().enumerate() {
        let ready = plan_until(&h, &plan.id, &format!("{step} is up for review"), |plan| {
            plan.steps[index].state == StepState::Review
        })
        .await;
        h.approve_merge(ready.steps[index].worker_id.as_deref().unwrap())
            .await
            .unwrap();
    }
    let done = plan_until(&h, &plan.id, "the plan finishes", |plan| {
        plan.status == PlanStatus::Finished
    })
    .await;
    assert!(
        done.steps.iter().all(|s| s.state == StepState::Landed),
        "{done:?}"
    );
    assert!(p.root.join("a.txt").exists() && p.root.join("b.txt").exists());
    let runs_of_a = h
        .workers()
        .await
        .into_iter()
        .filter(|w| w.task.starts_with("WRITE:a.txt"))
        .count();
    assert_eq!(runs_of_a, 1, "{:?}", h.workers().await);
    // And the first run's queued worker, left behind by the close, never started.
    assert_eq!(status_of(&old, &queued).await, Some(WorkerStatus::Queued));
    assert!(!p.worktree_file(&queued, "a.txt").exists());
}

/// A database written before queued work was recorded opens as it always did: held work
/// it only knows as held stays where it was, and a running plan comes back paused.
#[tokio::test]
async fn c4_an_older_database_without_queued_events_still_opens() {
    use harness_core::event::Usage;
    let p = Project::new(ROLES).await;
    let plan = {
        let store = Store::open(&p.db).unwrap();
        store
            .create_session("old", None, &store_key(&p.root))
            .unwrap();
        let events = [
            HarnessEvent::WorkerHeld {
                worker_id: "w-held".into(),
                role: "builder".into(),
                task: "later".into(),
                reason: "window".into(),
                until: i64::MAX / 2,
            },
            HarnessEvent::WorkerSpawned {
                worker_id: "w-cut".into(),
                role: "local_builder".into(),
                provider: "mock".into(),
                model: None,
                isolation: "worktree".into(),
                cwd: String::new(),
                number: 1,
                task: "SLOW:a.txt:a".into(),
                model_reason: None,
            },
            HarnessEvent::WorkerSpawned {
                worker_id: "w-done".into(),
                role: "local_builder".into(),
                provider: "mock".into(),
                model: None,
                isolation: "readonly".into(),
                cwd: String::new(),
                number: 2,
                task: "look".into(),
                model_reason: None,
            },
            HarnessEvent::WorkerFinished {
                worker_id: "w-done".into(),
                summary: "looked".into(),
                usage: Usage::default(),
                diff: None,
                is_error: false,
            },
        ];
        for event in &events {
            store.append_event("old", event).unwrap();
        }
        let mut plan = harness_core::plan::Plan::new(
            "p-old".into(),
            "Old".into(),
            String::new(),
            vec![
                plan_step("a", "SLOW:a.txt:a", &[]),
                plan_step("look", "look", &[]),
                plan_step("b", "WRITE:b.txt:b", &["a"]),
            ],
        );
        plan.status = PlanStatus::Running;
        plan.steps[0].state = StepState::Running;
        plan.steps[0].worker_id = Some("w-cut".into());
        plan.steps[1].state = StepState::Running;
        plan.steps[1].worker_id = Some("w-done".into());
        plan.steps[2].state = StepState::Waiting;
        store
            .append_event("old", &HarnessEvent::PlanUpdated { plan: plan.clone() })
            .unwrap();
        plan
    };

    let h = p.open("s2").await;
    assert!(h.workers().await.is_empty(), "{:?}", h.workers().await);
    let back = h
        .plans()
        .await
        .into_iter()
        .find(|p| p.id == plan.id)
        .unwrap();
    assert_eq!(back.status, PlanStatus::Paused);
    let states: Vec<StepState> = back.steps.iter().map(|s| s.state).collect();
    assert_eq!(
        states,
        [StepState::Failed, StepState::Landed, StepState::Planned]
    );
    assert_eq!(back.steps[1].note.as_deref(), Some("looked"));

    // Paused once, still paused at the next open, as it was left.
    h.close();
    let again = p.open("s3").await;
    let still = again
        .plans()
        .await
        .into_iter()
        .find(|p| p.id == plan.id)
        .unwrap();
    assert_eq!(still, back);
}

// ------------------------------------------------------ class 5: stale cards

/// A review that landed and one that was rejected leave the review list, and neither
/// comes back after a restart.
#[tokio::test]
async fn c5_landed_and_rejected_reviews_leave_and_stay_gone() {
    let p = Project::new(ROLES).await;
    let (landed, rejected) = {
        let h = p.open("s1").await;
        let landed = h
            .delegate("local_builder", "WRITE:l.txt:l", vec![])
            .await
            .unwrap();
        let rejected = h
            .delegate("local_builder", "WRITE:r.txt:r", vec![])
            .await
            .unwrap();
        h.request_merge(&landed.id).await.unwrap();
        h.request_merge(&rejected.id).await.unwrap();
        checks_settle(&h).await;
        h.approve_merge(&landed.id).await.unwrap();
        h.reject_merge(&rejected.id).await.unwrap();
        assert!(h.pending_merges().await.is_empty());
        // The replayed picture has no review for either.
        assert!(!h
            .snapshot_events()
            .await
            .iter()
            .any(|e| matches!(e, HarnessEvent::MergeRequested { .. })));
        (landed.id, rejected.id)
    };

    let h = p.open("s2").await;
    assert!(h.pending_merges().await.is_empty());
    assert!(h.worker(&landed).await.is_none(), "already in the checkout");
    assert!(h.worker(&rejected).await.is_none(), "thrown away");
    assert!(!h
        .snapshot_events()
        .await
        .iter()
        .any(|e| matches!(e, HarnessEvent::MergeRequested { .. })));
}

/// A delegation the person declined, or stopped before approving, leaves the approvals
/// and doesn't come back after a restart; nor does one that was approved and ran.
#[tokio::test]
async fn c5_answered_approvals_leave_and_stay_gone() {
    let p = Project::new(ROLES).await;
    let (declined, stopped, approved) = {
        let h = p.open("s1").await;
        h.set_autonomy(Autonomy::Ask).await;
        let declined = h
            .queue_for_approval("local_builder", "WRITE:d.txt:d", vec![])
            .await
            .unwrap();
        let stopped = h
            .queue_for_approval("local_builder", "WRITE:s.txt:s", vec![])
            .await
            .unwrap();
        let approved = h
            .queue_for_approval("local_builder", "WRITE:a.txt:a", vec![])
            .await
            .unwrap();
        h.decline_delegation(&declined, "not now").await.unwrap();
        assert!(h.cancel_worker(&stopped).await);
        h.approve_delegation(&approved, None).await.unwrap();
        finished(&h, &approved).await;
        for id in [&declined, &stopped] {
            assert_eq!(status_of(&h, id).await, Some(WorkerStatus::Cancelled));
            assert!(h.approve_delegation(id, None).await.is_err(), "{id}");
        }
        (declined, stopped, approved)
    };

    let h = p.open("s2").await;
    for id in [&declined, &stopped, &approved] {
        assert_ne!(
            status_of(&h, id).await,
            Some(WorkerStatus::AwaitingApproval),
            "{id} came back as waiting"
        );
        assert!(h.approve_delegation(id, None).await.is_err(), "{id}");
    }
}

/// A finding that was started or dismissed leaves the inbox and stays out of it, across
/// a restart; and one already handed to a worker, or dismissed, can't be put back to
/// waiting (where it could be started a second time).
#[tokio::test]
async fn c5_started_and_dismissed_findings_stay_resolved() {
    use harness_core::watch::{FindingState, Mode, Schedule, Target, WatchConfig};
    let p = Project::new(ROLES).await;
    let schedule = |name: &str, task: &str| Schedule {
        name: name.into(),
        at: "00:00".into(),
        days: vec![],
        to: Target::Build,
        task: task.into(),
        mode: Mode::Ask,
    };
    let (started, dismissed, worker) = {
        let h = p.open("s1").await;
        h.save_watch_config(&WatchConfig {
            ci: Mode::Off,
            reviews: Mode::Off,
            schedules: vec![
                schedule("Build", "WRITE:b.txt:b"),
                schedule("Skip", "WRITE:s.txt:s"),
            ],
            ..WatchConfig::default()
        })
        .await
        .unwrap();
        h.watch_tick(offset_where_it_is(6), false).await.unwrap();
        let findings = h.watch_status().await.unwrap().findings;
        let id_of = |title: &str| {
            findings
                .iter()
                .find(|f| f.title == title)
                .unwrap()
                .id
                .clone()
        };
        let (started, dismissed) = (id_of("Build"), id_of("Skip"));
        assert!(h.start_finding(&started).await.unwrap().is_none());
        h.dismiss_finding(&dismissed).await.unwrap();
        let worker = match &h
            .watch_status()
            .await
            .unwrap()
            .findings
            .iter()
            .find(|f| f.id == started)
            .unwrap()
            .state
        {
            FindingState::Started {
                worker_id: Some(worker),
            } => worker.clone(),
            other => panic!("started on a worker: {other:?}"),
        };
        finished(&h, &worker).await;

        // Neither can be put back in the inbox.
        assert!(h.reopen_finding(&started, "late").await.is_err());
        assert!(h.reopen_finding(&dismissed, "late").await.is_err());
        (started, dismissed, worker)
    };

    let h = p.open("s2").await;
    h.watch_tick(offset_where_it_is(6), true).await.unwrap();
    let findings = h.watch_status().await.unwrap().findings;
    assert_eq!(findings.len(), 2, "nothing found twice: {findings:?}");
    let state = |id: &str| findings.iter().find(|f| f.id == id).unwrap().state.clone();
    assert_eq!(
        state(&started),
        FindingState::Started {
            worker_id: Some(worker)
        }
    );
    assert_eq!(state(&dismissed), FindingState::Dismissed);
    assert_eq!(
        harness_core::watch::waiting(&harness_core::watch::WatchState::load(&p.root)),
        0
    );
    assert!(h.start_finding(&started).await.is_err());
    assert!(h.start_finding(&dismissed).await.is_err());
}

/// A worker stopped mid-run is not left looking live, and its partial work is kept but
/// not put up for review by itself.
#[tokio::test]
async fn c5_a_stopped_worker_leaves_no_live_card() {
    let p = Project::new(ROLES).await;
    let h = p.open("s1").await;
    let slow = start_slow(&p, &h, "partial.txt").await;
    let record = stop(&h, &slow).await;
    assert_eq!(record.status, WorkerStatus::Cancelled);
    assert!(h.pending_merges().await.is_empty());
    let groups = h.changes_overview().await;
    assert!(!groups.iter().any(|g| g.state == "working"), "{groups:?}");
    assert!(!h.release_hold(&slow).await);
    assert!(!h.cancel_worker(&slow).await);
}

// ------------------------------------- class 6: asking what a rule already covers

/// "Always allow" on a request from the head agent is kept for the project, in the form
/// the CLI takes, and the next head agent starts with it approved — so the same thing
/// isn't asked again after a restart.
#[tokio::test]
async fn c6_an_always_rule_starts_the_next_head_agent_approved() {
    let p = Project::new(ROLES).await;
    // A request as the real CLI sends it, with its own rule suggestion.
    let line = r#"{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"npm test"},"permission_suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"npm test:*"}],"behavior":"allow","destination":"localSettings"}],"tool_use_id":"t1"}}"#;
    let parsed = harness_core::agents::claude_stream::parse_line("head", line).unwrap();
    let rules = parsed.permission.unwrap().rules;
    assert_eq!(rules, ["Bash(npm test:*)"]);

    // What `Orchestrator::answer_permission` does with an "always".
    harness_core::permissions::remember(&p.root, &rules).unwrap();
    // Asked again in the same session, then remembered again: kept once.
    harness_core::permissions::remember(&p.root, &rules).unwrap();

    // A restart: nothing in memory, the next head agent's approvals read from disk.
    let approved = harness_core::orchestrator::standing_approvals(&p.root);
    assert_eq!(
        approved
            .iter()
            .filter(|r| r.as_str() == "Bash(npm test:*)")
            .count(),
        1,
        "{approved:?}"
    );
    assert!(!approved.iter().any(|r| r == "Bash"), "not more than asked");

    // Trusting the project approves everything it would otherwise ask for.
    harness_core::permissions::set_trusted(&p.root, true).unwrap();
    let approved = harness_core::orchestrator::standing_approvals(&p.root);
    for tool in harness_core::orchestrator::HEAD_ASKABLE_TOOLS {
        assert!(approved.iter().any(|r| r == tool), "{tool} in {approved:?}");
    }
    assert!(approved.iter().any(|r| r == "Bash(npm test:*)"));
}

/// With the dial off Ask, nothing asks for approval: not a delegation, not a plan, not
/// a native subagent, and not a watcher set to start by itself.
#[tokio::test]
async fn c6_with_the_dial_off_ask_nothing_waits_for_a_click() {
    use harness_core::watch::{FindingState, Mode};
    let p = Project::new(ROLES).await;
    // Saved, as the slider does; the hook reads it from disk.
    harness_core::autonomy::save(&p.root, Autonomy::Review).unwrap();
    let h = p.open("s1").await;
    h.set_autonomy(Autonomy::Review).await;

    let plan = h
        .propose_or_run_plan("Go", "", vec![plan_step("a", "WRITE:a.txt:a", &[])])
        .await
        .unwrap();
    assert_eq!(plan.status, PlanStatus::Running, "no approval asked");

    let mut config = ask_schedule("Auto", "WRITE:auto.txt:x");
    config.schedules[0].mode = Mode::Auto;
    h.save_watch_config(&config).await.unwrap();
    h.watch_tick(offset_where_it_is(6), false).await.unwrap();
    let finding = h.watch_status().await.unwrap().findings.remove(0);
    assert!(
        matches!(finding.state, FindingState::Started { .. }),
        "{:?}",
        finding.state
    );

    std::fs::write(p.root.join("roles.toml"), ROLES).unwrap();
    let hook_input = serde_json::json!({
        "cwd": p.root,
        "tool_input": { "subagent_type": "builder" },
    })
    .to_string();
    assert_eq!(harness_core::hooks::pre_tool_use(&hook_input), None);
    // And the moment it's on Ask again, the hook refuses (read from disk mid-session).
    harness_core::autonomy::save(&p.root, Autonomy::Ask).unwrap();
    assert!(harness_core::hooks::pre_tool_use(&hook_input).is_some());

    assert!(
        !h.workers()
            .await
            .iter()
            .any(|w| w.status == WorkerStatus::AwaitingApproval),
        "nothing waits for approval"
    );
}

// ------------------------------------------------ class 7: rules never saved

/// The autonomy level the person set is the one a reopened engine runs under, with no
/// help from whoever opens it.
#[tokio::test]
async fn c7_the_autonomy_level_persists_across_a_restart() {
    let p = Project::new(ROLES).await;
    {
        let h = p.open("s1").await;
        // What the slider does: saved with the project, live at once.
        harness_core::autonomy::save(&p.root, Autonomy::Ask).unwrap();
        h.set_autonomy(Autonomy::Ask).await;
    }
    let h = p.open("s2").await;
    assert_eq!(h.autonomy().await, Autonomy::Ask);
    assert_eq!(harness_core::autonomy::load(&p.root), Autonomy::Ask);

    harness_core::autonomy::save(&p.root, Autonomy::LandSafe).unwrap();
    assert_eq!(p.open("s3").await.autonomy().await, Autonomy::LandSafe);
}

/// Moving a role to another model, and changing its tools, is written to `roles.toml`,
/// and a reopened engine delegates with what the person chose.
#[tokio::test]
async fn c7_role_assignments_persist_across_a_restart() {
    let p = Project::new(ROLES).await;
    let file = p.root.join("roles.toml");
    std::fs::write(&file, ROLES).unwrap();

    harness_core::roles_patch::apply_role_patches_file(
        &file,
        &[harness_core::RoleModelPatch {
            role_name: "builder".into(),
            model: "opus".into(),
            base_url: None,
            provider: None,
            provider_opts: Default::default(),
        }],
    )
    .unwrap();
    harness_core::roles_patch::apply_tools_patch_file(
        &file,
        "local_builder",
        &["Read".into(), "Write".into(), "Edit".into()],
    )
    .unwrap();

    let reopened = RoleRegistry::load(&file).unwrap();
    let builder = reopened.get("builder").unwrap();
    assert_eq!(builder.model.as_deref(), Some("opus"));
    assert_eq!(builder.fallback_role.as_deref(), Some("local_builder"));
    assert_eq!(
        reopened.get("local_builder").unwrap().tools,
        ["Read", "Write", "Edit"]
    );
    // The rest of the file is as it was.
    assert_eq!(reopened.default_role.as_deref(), Some("local_builder"));

    let p = Project {
        roles: std::fs::read_to_string(&file).unwrap(),
        ..p
    };
    let h = p.open("s2").await;
    let roles = h.list_roles().await;
    let builder = roles.iter().find(|r| r.name == "builder").unwrap();
    assert_eq!(builder.model.as_deref(), Some("opus"));
}

/// Permission rules and trust, set in one run, are what the next run reads — and
/// forgetting them is kept too.
#[tokio::test]
async fn c7_permission_rules_and_trust_persist() {
    let p = Project::new(ROLES).await;
    harness_core::permissions::remember(&p.root, &["Bash(git status)".into()]).unwrap();
    harness_core::permissions::set_trusted(&p.root, true).unwrap();
    assert_eq!(
        harness_core::permissions::load(&p.root),
        ["Bash(git status)"]
    );
    assert!(harness_core::permissions::trusted(&p.root));

    harness_core::permissions::set_trusted(&p.root, false).unwrap();
    assert!(!harness_core::permissions::trusted(&p.root));
    assert_eq!(harness_core::permissions::load(&p.root).len(), 1);
    harness_core::permissions::forget_all(&p.root).unwrap();
    assert!(harness_core::permissions::load(&p.root).is_empty());
    assert!(!harness_core::orchestrator::standing_approvals(&p.root)
        .iter()
        .any(|r| r == "Bash(git status)"));
}

/// The store keys a project by its canonical path, as the app and CLI do. A temp dir
/// on macOS sits under /var, a link to /private/var, so the raw path would miss.
fn store_key(root: &std::path::Path) -> String {
    root.canonicalize()
        .unwrap_or_else(|_| root.to_path_buf())
        .display()
        .to_string()
}
