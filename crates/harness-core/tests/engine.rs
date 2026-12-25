//! Engine-level tests: delegation, isolation policy, rate-limit shedding, and the merge
//! gate. All driven through the `mock` backend, so they need no network and no logged-in
//! CLI.

use harness_core::engine::Harness;
use harness_core::event::{HarnessEvent, WorkerStatus};
use harness_core::isolation::Workspaces;
use harness_core::roles::RoleRegistry;
use harness_core::store::Store;
use std::sync::Arc;
use tokio::process::Command;

const ROLES: &str = r#"
default_role = "builder"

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

[roles.shared_worker]
provider = "mock"
isolation = "shared"
tools = ["Read", "Write"]
"#;

async fn git(cwd: &std::path::Path, args: &[&str]) {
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

struct Fixture {
    harness: Arc<Harness>,
    events: tokio::sync::mpsc::UnboundedReceiver<HarnessEvent>,
    _dir: tempfile::TempDir,
    #[allow(dead_code)]
    root: std::path::PathBuf,
}

async fn fixture() -> Fixture {
    fixture_with(ROLES).await
}

async fn fixture_with(roles: &str) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();

    git(&root, &["init", "-q", "-b", "main"]).await;
    git(&root, &["config", "user.email", "harness@test"]).await;
    git(&root, &["config", "user.name", "Harness Test"]).await;
    tokio::fs::write(root.join("README.md"), "base\n")
        .await
        .unwrap();
    git(&root, &["add", "-A"]).await;
    git(&root, &["commit", "-q", "-m", "init"]).await;

    let (tx, events) = tokio::sync::mpsc::unbounded_channel();
    let store = Store::in_memory().unwrap();
    store.create_session("s1", None, &store_key(&root)).unwrap();

    let registry = RoleRegistry::from_toml(roles).unwrap();
    let workspaces = Workspaces::with_setup(root.clone(), registry.worktree.clone());
    let harness = Arc::new(Harness::new(registry, workspaces, store, "s1", tx));

    Fixture {
        harness,
        events,
        _dir: dir,
        root,
    }
}

fn drain(rx: &mut tokio::sync::mpsc::UnboundedReceiver<HarnessEvent>) -> Vec<HarnessEvent> {
    let mut out = Vec::new();
    while let Ok(event) = rx.try_recv() {
        out.push(event);
    }
    out
}

/// How long a test waits for something that should happen soon. Generous: on a loaded
/// machine a worktree, a `git merge` and a mock run can take seconds, and a wait that
/// succeeds returns as soon as it does.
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

#[tokio::test]
async fn delegation_runs_a_worker_and_reports_its_diff() {
    let mut f = fixture().await;

    let record = f
        .harness
        .delegate("local_builder", "WRITE:out.txt:hello", vec![])
        .await
        .unwrap();

    assert_eq!(record.status, WorkerStatus::Done);
    assert!(!record.is_error);
    assert_eq!(record.diff.as_ref().unwrap().files, vec!["out.txt"]);
    assert!(record.branch.is_some());

    // The write stayed inside the worktree.
    assert!(!f.root.join("out.txt").exists());

    let events = drain(&mut f.events);
    assert!(events
        .iter()
        .any(|e| matches!(e, HarnessEvent::WorkerSpawned { .. })));
    assert!(events.iter().any(|e| matches!(
        e,
        HarnessEvent::WorkerFinished {
            is_error: false,
            ..
        }
    )));
}

#[tokio::test]
async fn failed_workers_are_recorded_not_lost() {
    let mut f = fixture().await;

    let record = f
        .harness
        .delegate("local_builder", "FAIL:could not do it", vec![])
        .await
        .unwrap();
    assert_eq!(record.status, WorkerStatus::Failed);
    assert!(record.is_error);
    assert_eq!(record.summary, "could not do it");

    assert!(drain(&mut f.events)
        .iter()
        .any(|e| matches!(e, HarnessEvent::WorkerFinished { is_error: true, .. })));
}

#[tokio::test]
async fn a_missing_backend_fails_the_worker_rather_than_the_engine() {
    let f = fixture().await;

    // `builder` is backed by the real claude CLI. With no rate limit noted it is chosen
    // as-is; if the binary is absent the worker fails cleanly instead of panicking.
    let record = f
        .harness
        .delegate("builder", "say hi", vec![])
        .await
        .unwrap();
    assert!(matches!(
        record.status,
        WorkerStatus::Done | WorkerStatus::Failed
    ));
}

#[tokio::test]
async fn rate_limited_providers_shed_to_their_fallback_role() {
    let f = fixture().await;

    // Before: `builder` runs on claude.
    assert!(!f.harness.is_rate_limited("claude").await);

    f.harness.mark_rate_limited("claude").await;
    let record = f
        .harness
        .delegate("builder", "WRITE:shed.txt:ok", vec![])
        .await
        .unwrap();

    // After: the same request lands on the local fallback instead.
    assert_eq!(record.role, "local_builder");
    assert!(!record.is_error);

    f.harness.clear_rate_limit("claude").await;
    assert!(!f.harness.is_rate_limited("claude").await);
}

#[tokio::test]
async fn a_rate_limit_retry_event_triggers_shedding() {
    let f = fixture().await;

    f.harness
        .note_event(&HarnessEvent::ApiRetry {
            run_id: "r1".into(),
            attempt: 1,
            max_retries: 5,
            retry_delay_ms: 1000,
            error: "rate_limit".into(),
        })
        .await;

    assert!(f.harness.is_rate_limited("claude").await);

    // An unrelated retry category must not shed load.
    let g = fixture().await;
    g.harness
        .note_event(&HarnessEvent::ApiRetry {
            run_id: "r1".into(),
            attempt: 1,
            max_retries: 5,
            retry_delay_ms: 1000,
            error: "overloaded".into(),
        })
        .await;
    assert!(!g.harness.is_rate_limited("claude").await);
}

#[tokio::test]
async fn readonly_workers_produce_nothing_mergeable() {
    let f = fixture().await;

    // Even when the worker writes anyway, its branch is never offered for merge.
    let record = f
        .harness
        .delegate("reviewer", "WRITE:sneaky.txt:x", vec![])
        .await
        .unwrap();
    assert!(
        record.branch.is_none(),
        "readonly work must not be mergeable"
    );
    assert!(!f.root.join("sneaky.txt").exists());

    let err = f.harness.request_merge(&record.id).await.unwrap_err();
    assert!(err.to_string().contains("nothing mergeable"), "{err}");
}

#[tokio::test]
async fn request_merge_queues_but_does_not_land() {
    let mut f = fixture().await;

    let record = f
        .harness
        .delegate("local_builder", "WRITE:feature.txt:shipped", vec![])
        .await
        .unwrap();
    let before = String::from_utf8(
        Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&f.root)
            .output()
            .await
            .unwrap()
            .stdout,
    )
    .unwrap();

    let diff = f.harness.request_merge(&record.id).await.unwrap();
    assert_eq!(diff.files, vec!["feature.txt"]);

    // The proposal is recorded...
    assert_eq!(f.harness.pending_merges().await.len(), 1);
    assert!(drain(&mut f.events)
        .iter()
        .any(|e| matches!(e, HarnessEvent::MergeRequested { .. })));

    // ...and nothing has landed.
    let after = String::from_utf8(
        Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&f.root)
            .output()
            .await
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert_eq!(before, after, "request_merge must not move HEAD");
    assert!(!f.root.join("feature.txt").exists());
}

#[tokio::test]
async fn approval_is_what_actually_lands_the_work() {
    let f = fixture().await;

    let record = f
        .harness
        .delegate("local_builder", "WRITE:feature.txt:shipped", vec![])
        .await
        .unwrap();
    f.harness.request_merge(&record.id).await.unwrap();
    f.harness.approve_merge(&record.id).await.unwrap();

    assert_eq!(
        tokio::fs::read_to_string(f.root.join("feature.txt"))
            .await
            .unwrap(),
        "shipped"
    );
    assert!(f.harness.pending_merges().await.is_empty());

    // The approval is single-use.
    assert!(f.harness.approve_merge(&record.id).await.is_err());
}

#[tokio::test]
async fn rejecting_a_merge_drops_the_branch() {
    let f = fixture().await;

    let record = f
        .harness
        .delegate("local_builder", "WRITE:bad.txt:no", vec![])
        .await
        .unwrap();
    let branch = record.branch.clone().unwrap();
    f.harness.request_merge(&record.id).await.unwrap();
    f.harness.reject_merge(&record.id).await.unwrap();

    let branches = String::from_utf8(
        Command::new("git")
            .args(["branch", "--list"])
            .current_dir(&f.root)
            .output()
            .await
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert!(!branches.contains(&branch));
    assert!(!f.root.join("bad.txt").exists());
}

#[tokio::test]
async fn a_worker_that_changed_nothing_cannot_be_merged() {
    let f = fixture().await;
    let record = f
        .harness
        .delegate("local_builder", "just think about it", vec![])
        .await
        .unwrap();

    let err = f.harness.request_merge(&record.id).await.unwrap_err();
    assert!(err.to_string().contains("changed nothing"), "{err}");
}

#[tokio::test]
async fn async_delegation_fans_out_and_results_are_collectable() {
    let f = fixture().await;

    let mut ids = Vec::new();
    for n in 0..3 {
        ids.push(
            f.harness
                .delegate_async("local_builder", &format!("WRITE:f{n}.txt:v{n}"), vec![])
                .await
                .unwrap(),
        );
    }

    // Poll until all three settle.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let done = {
            let mut count = 0;
            for id in &ids {
                if let Some(record) = f.harness.worker(id).await {
                    if record.status.is_terminal() {
                        count += 1;
                    }
                }
            }
            count
        };
        if done == ids.len() || std::time::Instant::now() > deadline {
            assert_eq!(done, ids.len(), "workers did not all finish");
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    for id in &ids {
        let record = f.harness.worker(id).await.unwrap();
        assert!(!record.is_error, "{record:?}");
        assert_eq!(record.diff.as_ref().unwrap().files_changed, 1);
        // The head agent isn't waiting on these, so each one's ending is owed to it.
        assert!(f.harness.take_reportable(id).await, "{id}");
    }
    // One id per worker: the one handed back is the one it ran under, no aliases.
    assert_eq!(f.harness.workers().await.len(), ids.len());
}

#[tokio::test]
async fn a_worker_whose_workspace_cannot_be_made_fails_instead_of_preparing_forever() {
    let mut f = fixture_with(
        r#"
[worktree]
setup = ["exit 3"]

[roles.builder]
provider = "mock"
isolation = "worktree"
tools = ["Read", "Write"]
"#,
    )
    .await;

    let id = f
        .harness
        .delegate_async("builder", "WRITE:a.txt:a", vec![])
        .await
        .unwrap();
    let record = finished(&f, &id).await;
    assert_eq!(record.status, WorkerStatus::Failed);
    assert!(record.summary.contains("exit 3"), "{}", record.summary);
    let finishes = drain(&mut f.events)
        .into_iter()
        .filter(|e| matches!(e, HarnessEvent::WorkerFinished { worker_id, .. } if worker_id == &id))
        .count();
    assert_eq!(finishes, 1, "said once");
}

#[tokio::test]
async fn delegating_to_an_unknown_role_is_an_error_not_a_ghost_worker() {
    let f = fixture().await;

    let err = f
        .harness
        .delegate("nonexistent", "task", vec![])
        .await
        .unwrap_err();
    assert!(err.to_string().contains("no role named"), "{err}");
    assert!(f
        .harness
        .delegate_async("nonexistent", "task", vec![])
        .await
        .is_err());
    assert!(f.harness.workers().await.is_empty());
}

#[tokio::test]
async fn orchestrator_usage_lands_in_the_meter() {
    let f = fixture().await;
    f.harness
        .register_orchestrator("orchestrator-s1", Some("sonnet"))
        .await;

    // The head agent is the biggest consumer of subscription quota; leaving it out of
    // the meter would understate burn by most of it.
    f.harness
        .note_event(&HarnessEvent::RunFinished {
            run_id: "orchestrator-s1".into(),
            text: "planned".into(),
            usage: harness_core::event::Usage {
                input_tokens: 4,
                output_tokens: 274,
                cache_creation_input_tokens: 39_306,
                cache_read_input_tokens: 77_922,
            },
            cost_usd: Some(0.175),
            is_error: false,
        })
        .await;

    let rows = f.harness.usage_window(3600).await.unwrap();
    let claude = rows
        .iter()
        .find(|r| r.provider == "claude")
        .expect("orchestrator usage");
    assert_eq!(claude.usage.cache_creation_input_tokens, 39_306);
    assert_eq!(claude.usage.output_tokens, 274);
}

#[tokio::test]
async fn worker_usage_is_not_double_counted_by_the_event_hook() {
    let f = fixture().await;
    f.harness
        .register_orchestrator("orchestrator-s1", None)
        .await;

    let record = f
        .harness
        .delegate("local_builder", "WRITE:x.txt:y", vec![])
        .await
        .unwrap();

    // Replay the worker's own RunFinished through the hook, as the renderer does.
    f.harness
        .note_event(&HarnessEvent::RunFinished {
            run_id: record.id.clone(),
            text: record.summary.clone(),
            usage: record.usage,
            cost_usd: None,
            is_error: false,
        })
        .await;

    let rows = f.harness.usage_window(3600).await.unwrap();
    let mock = rows.iter().find(|r| r.provider == "mock").unwrap();
    assert_eq!(mock.runs, 1, "worker usage recorded exactly once");
}

#[tokio::test]
async fn dropping_the_engine_closes_the_event_stream() {
    // The engine owns the event sender, so anything that holds a strong reference to it
    // keeps the stream open. A consumer that holds one and then waits for the stream to
    // end waits forever — which is exactly how the CLI deadlocked on shutdown. Consumers
    // must hold a Weak handle; this test is the invariant that makes that necessary.
    let f = fixture().await;
    let mut events = f.events;

    let weak = Arc::downgrade(&f.harness);
    drop(f.harness);

    assert!(
        weak.upgrade().is_none(),
        "no strong references should remain"
    );
    assert!(
        events.recv().await.is_none(),
        "the event stream must end once the engine is dropped"
    );
}

#[tokio::test]
async fn shared_workers_are_serialized_while_worktree_workers_are_not() {
    let f = fixture().await;

    // Two shared workers must not run concurrently; the engine queues the second.
    let a = f
        .harness
        .delegate_async("shared_worker", "WRITE:a.txt:a", vec![])
        .await
        .unwrap();
    let b = f
        .harness
        .delegate_async("shared_worker", "WRITE:b.txt:b", vec![])
        .await
        .unwrap();

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let settled = [&a, &b]
            .iter()
            .filter(|id| {
                futures::executor::block_on(f.harness.worker(id))
                    .map(|r| r.status.is_terminal())
                    .unwrap_or(false)
            })
            .count();
        if settled == 2 || std::time::Instant::now() > deadline {
            assert_eq!(settled, 2, "shared workers did not both finish");
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    // Shared mode writes to the project root, and both writes survived because they
    // were serialized rather than racing.
    assert_eq!(
        tokio::fs::read_to_string(f.root.join("a.txt"))
            .await
            .unwrap(),
        "a"
    );
    assert_eq!(
        tokio::fs::read_to_string(f.root.join("b.txt"))
            .await
            .unwrap(),
        "b"
    );
}

/// The fleet is editable while a session runs.
///
/// Workers are spawned per delegation, so a swap needs no process restarted — the next
/// delegation simply resolves against the new registry. This is the property the fleet
/// editor depends on, so it is asserted against a real delegation rather than by reading
/// the registry back.
#[tokio::test]
async fn swapping_a_role_changes_what_the_next_delegation_spawns() {
    let mut fixture = fixture().await;

    // `reviewer` starts readonly on the mock backend.
    let before = fixture
        .harness
        .delegate("reviewer", "look", Vec::new())
        .await
        .unwrap();
    assert!(!before.is_error);
    let spawned_before = drain(&mut fixture.events)
        .into_iter()
        .find_map(|event| match event {
            HarnessEvent::WorkerSpawned {
                role, isolation, ..
            } => Some((role, isolation)),
            _ => None,
        })
        .expect("a worker should have been spawned");
    assert_eq!(
        spawned_before,
        ("reviewer".to_string(), "readonly".to_string())
    );

    // Move it into its own worktree, the way the fleet editor would.
    let swapped = RoleRegistry::from_toml(
        r#"
default_role = "builder"

[roles.builder]
provider = "mock"
isolation = "worktree"

[roles.reviewer]
provider = "mock"
isolation = "worktree"
tools = ["Read", "Write"]
"#,
    )
    .unwrap();
    fixture.harness.swap_registry(swapped).await;

    let after = fixture
        .harness
        .delegate("reviewer", "look again", Vec::new())
        .await
        .unwrap();
    assert!(!after.is_error);
    let spawned_after = drain(&mut fixture.events)
        .into_iter()
        .find_map(|event| match event {
            HarnessEvent::WorkerSpawned {
                role, isolation, ..
            } => Some((role, isolation)),
            _ => None,
        })
        .expect("a worker should have been spawned");
    assert_eq!(
        spawned_after,
        ("reviewer".to_string(), "worktree".to_string()),
        "the delegation after a swap must use the new fleet"
    );

    // A worktree role can be merged; the readonly one it replaced could not.
    assert!(
        after.branch.is_some(),
        "the swapped role should now produce a landable branch"
    );
    assert!(before.branch.is_none());
}

/// A role that disappears in a swap stops being delegable, rather than silently running
/// under its old definition.
#[tokio::test]
async fn a_role_removed_by_a_swap_is_no_longer_delegable() {
    let fixture = fixture().await;
    fixture
        .harness
        .delegate("reviewer", "look", Vec::new())
        .await
        .unwrap();

    let without_reviewer = RoleRegistry::from_toml(
        r#"
default_role = "builder"

[roles.builder]
provider = "mock"
isolation = "worktree"
"#,
    )
    .unwrap();
    fixture.harness.swap_registry(without_reviewer).await;

    let error = fixture
        .harness
        .delegate("reviewer", "look again", Vec::new())
        .await
        .expect_err("a role the fleet no longer defines must not run");
    assert!(error.to_string().contains("no role named"), "got: {error}");
}

/// A person can stop a worker that has gone wrong, without losing what it wrote.
#[tokio::test]
async fn stopping_a_worker_kills_it_and_keeps_its_partial_work() {
    let f = fixture().await;
    let harness = Arc::clone(&f.harness);

    let running = tokio::spawn({
        let harness = Arc::clone(&harness);
        async move {
            harness
                .delegate("local_builder", "SLOW:half-done.txt:partial", vec![])
                .await
        }
    });

    // Wait until it is actually running and has written its file, then stop it. Waited
    // for, not slept on: a fixed pause lost the race on a loaded machine.
    let deadline = std::time::Instant::now() + PATIENCE;
    let worker_id = loop {
        if let Some(worker) = harness
            .workers()
            .await
            .into_iter()
            .find(|w| w.status == WorkerStatus::Running)
        {
            break worker.id;
        }
        assert!(std::time::Instant::now() < deadline, "the worker never ran");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    };
    let written = f
        .root
        .join(".harness/worktrees")
        .join(&worker_id)
        .join("half-done.txt");
    eventually("the worker writes its file", || {
        let written = written.clone();
        async move { written.exists() }
    })
    .await;
    assert!(
        harness.cancel_worker(&worker_id).await,
        "a running worker should accept a stop"
    );

    let record = tokio::time::timeout(std::time::Duration::from_secs(10), running)
        .await
        .expect("a stopped worker must finish promptly, not wait out its task")
        .unwrap()
        .unwrap();

    assert_eq!(record.status, WorkerStatus::Cancelled);
    assert!(record.is_error);
    assert!(
        record.summary.contains("do not retry"),
        "the head agent should be told not to redo deliberately stopped work"
    );

    // The partial work is on the branch, reviewable like any other.
    let branch = record.branch.expect("worktree workers keep a branch");
    let show = Command::new("git")
        .args(["show", &format!("{branch}:half-done.txt")])
        .current_dir(&f.root)
        .output()
        .await
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&show.stdout), "partial");

    // And a finished worker no longer accepts a stop.
    assert!(!harness.cancel_worker(&worker_id).await);
}

/// The head agent's conversation outlives the session that produced it.
#[tokio::test]
async fn the_head_agents_conversation_is_kept_across_sessions() {
    let f = fixture().await;
    let harness = &f.harness;
    harness.register_orchestrator("orchestrator-s1", None).await;

    harness
        .record_head_event(HarnessEvent::UserMessage {
            run_id: "orchestrator-s1".into(),
            text: "plan the release".into(),
            attachments: vec![],
        })
        .await;
    // What the agent says arrives through `note_event`, as it does from the real CLI.
    for event in [
        HarnessEvent::AssistantText {
            run_id: "orchestrator-s1".into(),
            text: "partial".into(),
            partial: true,
        },
        HarnessEvent::AssistantText {
            run_id: "orchestrator-s1".into(),
            text: "Here is the plan.".into(),
            partial: false,
        },
        // A worker's own text is not part of the head agent's conversation.
        HarnessEvent::AssistantText {
            run_id: "w-someone-else".into(),
            text: "worker chatter".into(),
            partial: false,
        },
    ] {
        harness.note_event(&event).await;
    }
    harness
        .record_head_event(HarnessEvent::TurnInterrupted {
            run_id: "orchestrator-s1".into(),
        })
        .await;

    let history = harness.project_history(100).await.unwrap();
    let kinds: Vec<String> = history
        .iter()
        .map(|e| {
            serde_json::to_value(e).unwrap()["type"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();

    assert_eq!(
        kinds,
        ["user_message", "assistant_text", "turn_interrupted"],
        "only settled head-agent events belong in the transcript"
    );
    match &history[1] {
        HarnessEvent::AssistantText { text, .. } => assert_eq!(text, "Here is the plan."),
        other => panic!("unexpected {other:?}"),
    }
}

/// A turn that failed or was stopped still spent quota, so it still counts.
#[tokio::test]
async fn a_stopped_head_turn_still_counts_against_the_window() {
    let f = fixture().await;
    f.harness
        .register_orchestrator("orchestrator-s1", None)
        .await;

    f.harness
        .note_event(&HarnessEvent::RunFinished {
            run_id: "orchestrator-s1".into(),
            text: String::new(),
            usage: harness_core::event::Usage {
                input_tokens: 1200,
                output_tokens: 40,
                ..Default::default()
            },
            cost_usd: None,
            is_error: true,
        })
        .await;

    let rows = f.harness.usage_window(3600).await.unwrap();
    let claude = rows
        .iter()
        .find(|r| r.provider == "claude")
        .expect("usage recorded");
    assert_eq!(claude.usage.input_tokens, 1200);
}

/// Claude's own quota report is kept, and a refusal sheds work before a retry is wasted.
#[tokio::test]
async fn claudes_quota_report_is_kept_and_a_refusal_sheds_load() {
    let f = fixture().await;
    assert!(f.harness.claude_quota_snapshot().await.is_none());

    let window = |used: f64| harness_core::quota::QuotaWindow {
        label: "5h".into(),
        used_percent: used,
        resets_at: Some(1_790_122_800),
    };

    f.harness
        .note_event(&HarnessEvent::QuotaReport {
            run_id: "orchestrator-s1".into(),
            provider: "claude".into(),
            status: "allowed".into(),
            windows: vec![window(48.0)],
        })
        .await;
    let (_, windows) = f.harness.claude_quota_snapshot().await.unwrap();
    assert_eq!(windows[0].used_percent, 48.0);
    assert!(!f.harness.is_rate_limited("claude").await);

    f.harness
        .note_event(&HarnessEvent::QuotaReport {
            run_id: "orchestrator-s1".into(),
            provider: "claude".into(),
            status: "rejected".into(),
            windows: vec![window(100.0)],
        })
        .await;
    assert!(
        f.harness.is_rate_limited("claude").await,
        "a refused request should shed Claude roles to their fallbacks"
    );
    let (_, windows) = f.harness.claude_quota_snapshot().await.unwrap();
    assert_eq!(
        windows[0].used_percent, 100.0,
        "the newest report replaces the old one"
    );
}

/// A native subagent — run inside the head agent's process by Claude Code — ends up as an
/// ordinary worker: its work committed to a branch, its spend counted, and its change put
/// in front of the person for review. Nothing lands until they approve it.
#[tokio::test]
async fn a_native_subagent_becomes_a_reviewable_worker() {
    let mut f = fixture().await;

    // What Claude Code does first: ask our hook for a worktree.
    let hook_input = serde_json::json!({ "cwd": f.root, "name": "agent-t1" }).to_string();
    let worktree = harness_core::hooks::worktree_create(&hook_input)
        .await
        .unwrap();

    f.harness
        .note_event(&HarnessEvent::SubagentStarted {
            run_id: "orchestrator-s1".into(),
            task_id: "t1".into(),
            tool_use_id: "toolu_1".into(),
            subagent_type: "builder".into(),
            description: "Add a greeting".into(),
            done_when: vec!["hello.txt exists".into()],
        })
        .await;
    assert_eq!(
        f.harness.worker("agent-t1").await.unwrap().status,
        WorkerStatus::Running
    );

    // The subagent works — in its worktree, never the checkout.
    tokio::fs::write(worktree.join("greeting.txt"), "hello\n")
        .await
        .unwrap();

    f.harness
        .note_event(&HarnessEvent::SubagentFinished {
            run_id: "orchestrator-s1".into(),
            task_id: "t1".into(),
            status: "completed".into(),
            summary: "Added greeting.txt".into(),
            total_tokens: 3682,
        })
        .await;

    let worker = f.harness.worker("agent-t1").await.unwrap();
    assert_eq!(worker.status, WorkerStatus::Done);
    assert_eq!(worker.branch.as_deref(), Some("harness/agent-t1"));
    assert_eq!(worker.diff.as_ref().unwrap().files, ["greeting.txt"]);
    assert!(
        !worktree.exists(),
        "the worktree is removed once its work is committed"
    );
    assert!(
        !f.root.join("greeting.txt").exists(),
        "nothing reaches the checkout before approval"
    );

    // Proposed for review automatically; the person still has to approve.
    let pending = f.harness.pending_merges().await;
    assert!(pending.iter().any(|(id, _)| id == "agent-t1"));
    let events = drain(&mut f.events);
    assert!(events.iter().any(
        |e| matches!(e, HarnessEvent::MergeRequested { worker_id, .. } if worker_id == "agent-t1")
    ));

    // Its spend counts against the window; the head's own result would not include it.
    let claude = f.harness.usage_window(3600).await.unwrap();
    assert_eq!(
        claude
            .iter()
            .find(|r| r.provider == "claude")
            .unwrap()
            .usage
            .input_tokens,
        3682
    );

    // And approving lands it exactly like any other worker.
    f.harness.approve_merge("agent-t1").await.unwrap();
    assert_eq!(
        tokio::fs::read_to_string(f.root.join("greeting.txt"))
            .await
            .unwrap(),
        "hello\n"
    );
}

/// Claude Code's built-in subagents (Explore and friends) have no role and no worktree.
/// They still show in the rail, and never produce anything to merge.
#[tokio::test]
async fn a_built_in_subagent_is_shown_but_offers_nothing_to_merge() {
    let f = fixture().await;
    f.harness
        .note_event(&HarnessEvent::SubagentStarted {
            run_id: "orchestrator-s1".into(),
            task_id: "t2".into(),
            tool_use_id: "toolu_2".into(),
            subagent_type: "Explore".into(),
            description: "Find the retry logic".into(),
            done_when: vec![],
        })
        .await;
    f.harness
        .note_event(&HarnessEvent::SubagentFinished {
            run_id: "orchestrator-s1".into(),
            task_id: "t2".into(),
            status: "completed".into(),
            summary: "It is in src/prices.rs".into(),
            total_tokens: 900,
        })
        .await;

    let worker = f.harness.worker("agent-t2").await.unwrap();
    assert_eq!(worker.status, WorkerStatus::Done);
    assert!(worker.branch.is_none());
    assert!(f.harness.pending_merges().await.is_empty());
}

// ------------------------------------------------------------- verification

use harness_core::verify::{CheckKind, CheckStatus, Risk, VerificationReport};

/// Collect events until this worker's verification finishes.
async fn verification_of(
    f: &mut Fixture,
    worker_id: &str,
) -> (Vec<HarnessEvent>, VerificationReport) {
    let mut seen = Vec::new();
    loop {
        let event = tokio::time::timeout(std::time::Duration::from_secs(30), f.events.recv())
            .await
            .expect("verification did not finish in time")
            .expect("event stream closed");
        let done = match &event {
            HarnessEvent::VerificationFinished {
                worker_id: id,
                report,
                ..
            } if id == worker_id => Some(report.clone()),
            _ => None,
        };
        seen.push(event);
        if let Some(report) = done {
            return (seen, report);
        }
    }
}

fn with_verify(verify: &str) -> String {
    format!("{ROLES}\n[verify]\n{verify}\n")
}

#[tokio::test]
async fn with_nothing_configured_a_merge_is_reported_unverified() {
    let mut f = fixture().await;
    let record = f
        .harness
        .delegate("local_builder", "WRITE:notes.md:hello", vec![])
        .await
        .unwrap();
    f.harness.request_merge(&record.id).await.unwrap();

    let (events, report) = verification_of(&mut f, &record.id).await;
    assert!(
        !report.verified,
        "nothing ran, so nothing may claim to be verified"
    );
    assert!(report.reasons.iter().any(|r| r.contains("[verify]")));
    // Started, then the free signals check, then finished — in that order.
    let order: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            HarnessEvent::VerificationStarted { .. } => Some("started"),
            HarnessEvent::VerificationCheck { .. } => Some("check"),
            HarnessEvent::VerificationFinished { .. } => Some("finished"),
            _ => None,
        })
        .collect();
    assert_eq!(order, ["started", "check", "finished"]);
    assert!(f
        .harness
        .verification_line(&record.id)
        .await
        .unwrap()
        .contains("unverified"));
}

#[tokio::test]
async fn commands_run_against_exactly_what_would_be_merged() {
    // `test -f` only passes if the checkout holds the worker's file.
    let mut f = fixture_with(&with_verify("commands = [\"test -f notes.md\"]")).await;
    let record = f
        .harness
        .delegate("local_builder", "WRITE:notes.md:hello", vec![])
        .await
        .unwrap();
    f.harness.request_merge(&record.id).await.unwrap();

    let (_, report) = verification_of(&mut f, &record.id).await;
    let command = report
        .checks
        .iter()
        .find(|c| c.kind == CheckKind::Command)
        .unwrap();
    assert_eq!(command.status, CheckStatus::Passed, "{command:?}");
    assert!(report.verified);
    assert_eq!(report.risk, Risk::Low);
    // The checkout is gone afterwards; the branch is still there to merge.
    assert!(!f.root.join(".harness/verify").join(&record.id).exists());
    f.harness.approve_merge(&record.id).await.unwrap();
}

#[tokio::test]
async fn a_failing_command_makes_the_merge_high_risk_and_says_why() {
    // No automatic rounds: this is what the person sees when a failure is left to them.
    let mut f = fixture_with(&with_verify(
        "commands = [\"echo 2 tests failed; exit 1\"]\nfix_rounds = 0",
    ))
    .await;
    let record = f
        .harness
        .delegate("local_builder", "WRITE:notes.md:hello", vec![])
        .await
        .unwrap();
    f.harness.request_merge(&record.id).await.unwrap();

    let (_, report) = verification_of(&mut f, &record.id).await;
    assert_eq!(report.risk, Risk::High);
    let command = report
        .checks
        .iter()
        .find(|c| c.kind == CheckKind::Command)
        .unwrap();
    assert_eq!(command.output.as_deref(), Some("2 tests failed"));
    assert!(report.reasons[0].contains("exit 1"), "{:?}", report.reasons);
    // The head agent can see it, and delegate a fix.
    let line = f.harness.verification_line(&record.id).await.unwrap();
    assert!(line.starts_with("high risk"), "{line}");
}

#[tokio::test]
async fn a_person_can_merge_while_checks_are_still_running() {
    let mut f = fixture_with(&with_verify("commands = [\"sleep 2\"]")).await;
    let record = f
        .harness
        .delegate("local_builder", "WRITE:notes.md:hello", vec![])
        .await
        .unwrap();
    f.harness.request_merge(&record.id).await.unwrap();

    // A human decision always wins over a check that has not finished.
    f.harness.approve_merge(&record.id).await.unwrap();
    assert!(f.root.join("notes.md").exists());
    let (_, report) = verification_of(&mut f, &record.id).await;
    assert!(report.verified);
}

#[tokio::test]
async fn a_reviewer_that_does_not_answer_in_json_is_an_error_not_a_verdict() {
    // The mock echoes its prompt back, which contains the contract but no verdict.
    let mut f = fixture_with(&with_verify("reviewer = \"reviewer\"")).await;
    let record = f
        .harness
        .delegate("local_builder", "WRITE:notes.md:hello", vec![])
        .await
        .unwrap();
    f.harness.request_merge(&record.id).await.unwrap();

    let (_, report) = verification_of(&mut f, &record.id).await;
    let review = report
        .checks
        .iter()
        .find(|c| c.kind == CheckKind::Review)
        .unwrap();
    assert_eq!(review.status, CheckStatus::Error);
    assert!(!report.verified);
}

/// An OpenAI-compatible server whose reply depends on the model asked for.
async fn review_server(replies: &'static [(&'static str, &'static str)]) -> String {
    use axum::{routing::get, routing::post, Json, Router};
    let app = Router::new()
        .route("/", get(|| async { "ok" }))
        .route(
            "/v1/models",
            get(move || async move {
                Json(serde_json::json!({
                    "data": replies.iter().map(|(model, _)| serde_json::json!({ "id": model })).collect::<Vec<_>>()
                }))
            }),
        )
        .route(
            "/v1/chat/completions",
            post(move |Json(body): Json<serde_json::Value>| async move {
                let model = body["model"].as_str().unwrap_or_default().to_string();
                let reply = replies.iter().find(|(m, _)| *m == model).map(|(_, r)| *r).unwrap_or("");
                Json(serde_json::json!({
                    "choices": [{ "message": { "role": "assistant", "content": reply } }],
                    "usage": { "prompt_tokens": 100, "completion_tokens": 20 }
                }))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}/v1")
}

fn with_reviewers(url: &str) -> String {
    format!(
        "{ROLES}
[roles.quick]
provider = \"openai_compat\"
base_url = \"{url}\"
model = \"quick\"
isolation = \"none\"

[roles.careful]
provider = \"openai_compat\"
base_url = \"{url}\"
model = \"careful\"
isolation = \"none\"

[verify]
reviewer = \"quick\"
escalate_to = \"careful\"
"
    )
}

#[tokio::test]
async fn a_worrying_first_review_escalates_and_the_second_has_the_last_word() {
    let url = review_server(&[
        ("quick", r#"Sure! {"risk_level": "medium", "summary": "not sure about the parser", "findings": [{"severity": "medium", "file": "notes.md", "line": 1, "message": "unclear"}]}"#),
        ("careful", r#"{"risk_level": "low", "summary": "fine on a closer look", "findings": []}"#),
    ])
    .await;
    let mut f = fixture_with(&with_reviewers(&url)).await;
    let record = f
        .harness
        .delegate("local_builder", "WRITE:notes.md:hello", vec![])
        .await
        .unwrap();
    f.harness.request_merge(&record.id).await.unwrap();

    let (_, report) = verification_of(&mut f, &record.id).await;
    let reviews: Vec<_> = report
        .checks
        .iter()
        .filter(|c| c.kind == CheckKind::Review)
        .collect();
    assert_eq!(
        reviews.len(),
        2,
        "the first review worried, so the second ran"
    );
    assert_eq!(reviews[0].findings[0].file.as_deref(), Some("notes.md"));
    assert_eq!(
        report.risk,
        Risk::Low,
        "the escalated reviewer overrules the first"
    );
    assert!(report.verified);
    assert!(reviews[1].reviewer.as_deref().unwrap().contains("careful"));
}

#[tokio::test]
async fn a_clean_first_review_spends_nothing_on_a_second() {
    let url = review_server(&[
        (
            "quick",
            r#"{"risk_level": "low", "summary": "trivial", "findings": []}"#,
        ),
        (
            "careful",
            r#"{"risk_level": "high", "summary": "should never be asked", "findings": []}"#,
        ),
    ])
    .await;
    let mut f = fixture_with(&with_reviewers(&url)).await;
    let record = f
        .harness
        .delegate("local_builder", "WRITE:notes.md:hello", vec![])
        .await
        .unwrap();
    f.harness.request_merge(&record.id).await.unwrap();

    let (_, report) = verification_of(&mut f, &record.id).await;
    assert_eq!(
        report
            .checks
            .iter()
            .filter(|c| c.kind == CheckKind::Review)
            .count(),
        1
    );
    assert_eq!(report.risk, Risk::Low);
}

// ------------------------------------------------------------------- autonomy

use harness_core::autonomy::Autonomy;

/// Wait for a worker to reach a terminal status.
async fn finished(f: &Fixture, worker_id: &str) -> harness_core::engine::WorkerRecord {
    let deadline = std::time::Instant::now() + PATIENCE;
    while std::time::Instant::now() < deadline {
        if let Some(record) = f.harness.worker(worker_id).await {
            if record.status.is_terminal() {
                return record;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("{worker_id} did not finish");
}

#[tokio::test]
async fn under_ask_a_delegation_waits_and_runs_the_task_the_person_approved() {
    let mut f = fixture().await;
    f.harness.set_autonomy(Autonomy::Ask).await;

    let id = f
        .harness
        .queue_for_approval("local_builder", "WRITE:original.txt:no", vec![])
        .await
        .unwrap();
    assert_eq!(
        f.harness.worker(&id).await.unwrap().status,
        WorkerStatus::AwaitingApproval
    );
    assert!(drain(&mut f.events).iter().any(
        |e| matches!(e, HarnessEvent::DelegationRequested { worker_id, .. } if worker_id == &id)
    ));

    // The person edits the task before approving; the edit is what runs, under the same id.
    f.harness
        .approve_delegation(&id, Some("WRITE:edited.txt:yes".into()))
        .await
        .unwrap();
    let record = finished(&f, &id).await;
    assert_eq!(record.status, WorkerStatus::Done);
    assert_eq!(record.diff.unwrap().files, ["edited.txt"]);
    assert!(
        f.harness.take_reportable(&id).await,
        "its outcome is owed to the head agent"
    );
    assert!(!f.harness.take_reportable(&id).await, "once");
    assert!(
        f.harness.approve_delegation(&id, None).await.is_err(),
        "approval is single-use"
    );
}

#[tokio::test]
async fn a_declined_delegation_never_runs_and_says_why() {
    let mut f = fixture().await;
    let id = f
        .harness
        .queue_for_approval("local_builder", "WRITE:x.txt:no", vec![])
        .await
        .unwrap();
    f.harness
        .decline_delegation(&id, "wrong approach")
        .await
        .unwrap();

    let record = f.harness.worker(&id).await.unwrap();
    assert_eq!(record.status, WorkerStatus::Cancelled);
    assert_eq!(record.summary, "Declined: wrong approach");
    assert!(drain(&mut f.events).iter().any(|e| matches!(
        e,
        HarnessEvent::DelegationDeclined { reason, .. } if reason == "wrong approach"
    )));
    assert!(
        !f.root.join(".harness/worktrees").join(&id).exists(),
        "nothing was prepared"
    );
    // Stop on one that is waiting is the same as declining it.
    let other = f
        .harness
        .queue_for_approval("local_builder", "WRITE:y.txt:no", vec![])
        .await
        .unwrap();
    assert!(f.harness.cancel_worker(&other).await);
    assert_eq!(
        f.harness.worker(&other).await.unwrap().status,
        WorkerStatus::Cancelled
    );
}

fn passing_verify() -> String {
    with_verify("commands = [\"true\"]")
}

/// Passing checks, with failures left for the person to send back rather than the checks.
fn person_fixes_it() -> String {
    with_verify("commands = [\"true\"]\nfix_rounds = 0")
}

#[tokio::test]
async fn land_safe_lands_a_verified_low_risk_change_by_itself() {
    let mut f = fixture_with(&passing_verify()).await;
    f.harness.set_autonomy(Autonomy::LandSafe).await;
    let record = f
        .harness
        .delegate("local_builder", "WRITE:notes.md:hello", vec![])
        .await
        .unwrap();
    f.harness.request_merge(&record.id).await.unwrap();

    verification_of(&mut f, &record.id).await;
    let landed = loop {
        let event = tokio::time::timeout(std::time::Duration::from_secs(10), f.events.recv())
            .await
            .unwrap()
            .unwrap();
        if let HarnessEvent::MergeLanded {
            automatic, commit, ..
        } = event
        {
            break (automatic, commit);
        }
    };
    assert!(landed.0, "landed without a click");
    assert_eq!(landed.1.len(), 40, "the merge commit, so it can be undone");
    assert!(f.root.join("notes.md").exists());
    assert!(f.harness.pending_merges().await.is_empty());
    let line = f.harness.verification_line(&record.id).await.unwrap();
    assert!(line.contains("landed automatically"), "{line}");

    // Undo puts it back, once.
    f.harness.undo_merge(&record.id).await.unwrap();
    assert!(!f.root.join("notes.md").exists());
    assert!(drain(&mut f.events)
        .iter()
        .any(|e| matches!(e, HarnessEvent::MergeReverted { .. })));
    assert!(f.harness.undo_merge(&record.id).await.is_err());
}

#[tokio::test]
async fn nothing_lands_by_itself_that_should_wait() {
    // (level, verify config, what the worker writes)
    let cases = [
        // Review never lands.
        (Autonomy::Review, passing_verify(), "WRITE:notes.md:x"),
        // Unverified: nothing ran.
        (Autonomy::LandMost, ROLES.to_string(), "WRITE:notes.md:x"),
        // A failed check.
        (
            Autonomy::LandMost,
            with_verify("commands = [\"false\"]\nfix_rounds = 0"),
            "WRITE:notes.md:x",
        ),
        // Medium risk (code without tests) is above Land safe's ceiling.
        (
            Autonomy::LandSafe,
            passing_verify(),
            "WRITE:src/lib.rs:fn a() {}",
        ),
        // High risk (a sensitive path) is above Land most's.
        (
            Autonomy::LandMost,
            passing_verify(),
            "WRITE:db/migrations/1.sql:drop table users;",
        ),
    ];
    for (level, roles, task) in cases {
        let mut f = fixture_with(&roles).await;
        f.harness.set_autonomy(level).await;
        let record = f
            .harness
            .delegate("local_builder", task, vec![])
            .await
            .unwrap();
        f.harness.request_merge(&record.id).await.unwrap();
        verification_of(&mut f, &record.id).await;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(
            f.harness.pending_merges().await.len(),
            1,
            "{level:?} / {task} should wait"
        );
    }
}

#[tokio::test]
async fn land_most_takes_medium_risk_that_land_safe_would_not() {
    let mut f = fixture_with(&passing_verify()).await;
    f.harness.set_autonomy(Autonomy::LandMost).await;
    let record = f
        .harness
        .delegate("local_builder", "WRITE:src/lib.rs:fn a() {}", vec![])
        .await
        .unwrap();
    f.harness.request_merge(&record.id).await.unwrap();
    let (_, report) = verification_of(&mut f, &record.id).await;
    assert_eq!(report.risk, Risk::Medium);
    eventually("it lands by itself", || async {
        f.harness.pending_merges().await.is_empty()
    })
    .await;
    assert!(f.root.join("src/lib.rs").exists());
}

#[tokio::test]
async fn a_merge_that_fails_stays_proposed_for_the_person() {
    let f = fixture().await;
    let record = f
        .harness
        .delegate("local_builder", "WRITE:README.md:theirs", vec![])
        .await
        .unwrap();
    f.harness.request_merge(&record.id).await.unwrap();
    // A conflicting commit on the main line.
    tokio::fs::write(f.root.join("README.md"), "ours\n")
        .await
        .unwrap();
    git(&f.root, &["commit", "-qam", "ours"]).await;

    assert!(f.harness.approve_merge(&record.id).await.is_err());
    assert_eq!(
        f.harness.pending_merges().await.len(),
        1,
        "still reviewable after a conflict"
    );
    // And the checkout is not left mid-merge with conflict markers in it.
    let status = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(&f.root)
        .output()
        .await
        .unwrap();
    assert!(
        status.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&status.stdout)
    );
    assert_eq!(
        tokio::fs::read_to_string(f.root.join("README.md"))
            .await
            .unwrap(),
        "ours\n"
    );
}

// ---------------------------------------------------------------------- plans

use harness_core::plan::{PlanStatus, StepInput, StepState};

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
    f: &Fixture,
    plan_id: &str,
    done: impl Fn(&harness_core::plan::Plan) -> bool,
) -> harness_core::plan::Plan {
    for _ in 0..200 {
        let plans = f.harness.plans().await;
        if let Some(plan) = plans.iter().find(|p| p.id == plan_id) {
            if done(plan) {
                return plan.clone();
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("plan did not get there: {:?}", f.harness.plans().await);
}

#[tokio::test]
async fn a_proposed_plan_runs_nothing_until_the_person_runs_it() {
    let mut f = fixture().await;
    let plan = f
        .harness
        .propose_plan("Add notes", "", vec![plan_step("a", "WRITE:a.md:a", &[])])
        .await
        .unwrap();
    assert_eq!(plan.status, PlanStatus::Draft);
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(f.harness.workers().await.is_empty(), "a draft runs nothing");
    assert!(drain(&mut f.events)
        .iter()
        .any(|e| matches!(e, HarnessEvent::PlanUpdated { .. })));

    // A revision replaces the draft rather than piling up.
    let revised = f
        .harness
        .propose_plan(
            "Add notes v2",
            "",
            vec![plan_step("a", "WRITE:a.md:a", &[])],
        )
        .await
        .unwrap();
    let plans = f.harness.plans().await;
    assert_eq!(plans.len(), 1);
    assert_eq!(plans[0].id, revised.id);
}

#[tokio::test]
async fn the_head_agents_plan_starts_by_itself_unless_the_dial_is_on_ask() {
    let f = fixture().await;

    // Review, the default: it runs without anyone pressing Run.
    let plan = f
        .harness
        .propose_or_run_plan("Review it", "", vec![plan_step("a", "WRITE:a.md:a", &[])])
        .await
        .unwrap();
    assert_eq!(plan.status, PlanStatus::Running);
    plan_until(&f, &plan.id, |p| p.steps[0].state == StepState::Review).await;

    // Ask: it waits on the board, and nothing starts.
    f.harness
        .set_autonomy(harness_core::autonomy::Autonomy::Ask)
        .await;
    let held = f
        .harness
        .propose_or_run_plan("Held", "", vec![plan_step("b", "WRITE:b.md:b", &[])])
        .await
        .unwrap();
    assert_eq!(held.status, PlanStatus::Draft);
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(
        f.harness.workers().await.len(),
        1,
        "only the first plan's step ran"
    );
}

#[tokio::test]
async fn a_dependent_step_waits_until_the_one_before_it_has_landed() {
    let f = fixture().await;
    let plan = f
        .harness
        .propose_plan(
            "Two steps",
            "",
            vec![
                plan_step("a", "WRITE:a.md:first", &[]),
                plan_step("b", "WRITE:b.md:second", &["a"]),
            ],
        )
        .await
        .unwrap();
    f.harness.run_plan(&plan.id, None).await.unwrap();

    // `a` finishes and waits for review; `b` must not start on top of unmerged work.
    let waiting = plan_until(&f, &plan.id, |p| p.steps[0].state == StepState::Review).await;
    assert_eq!(waiting.steps[1].state, StepState::Waiting);
    assert!(waiting.steps[1].worker_id.is_none());

    // The person merges `a`; now `b` runs, and sees `a`'s file in its worktree.
    let a_worker = waiting.steps[0].worker_id.clone().unwrap();
    f.harness.approve_merge(&a_worker).await.unwrap();
    let running = plan_until(&f, &plan.id, |p| p.steps[1].state == StepState::Review).await;
    let b_worker = running.steps[1].worker_id.clone().unwrap();
    f.harness.approve_merge(&b_worker).await.unwrap();

    let done = plan_until(&f, &plan.id, |p| p.status == PlanStatus::Finished).await;
    assert!(done.steps.iter().all(|s| s.state == StepState::Landed));
    assert!(f.root.join("a.md").exists() && f.root.join("b.md").exists());
}

#[tokio::test]
async fn a_discarded_step_fails_and_what_depends_on_it_is_skipped() {
    let mut f = fixture().await;
    let plan = f
        .harness
        .propose_plan(
            "Chain",
            "",
            vec![
                plan_step("a", "WRITE:a.md:x", &[]),
                plan_step("b", "WRITE:b.md:y", &["a"]),
            ],
        )
        .await
        .unwrap();
    f.harness.run_plan(&plan.id, None).await.unwrap();
    let review = plan_until(&f, &plan.id, |p| p.steps[0].state == StepState::Review).await;
    f.harness
        .reject_merge(review.steps[0].worker_id.as_ref().unwrap())
        .await
        .unwrap();

    let done = plan_until(&f, &plan.id, |p| p.status == PlanStatus::Finished).await;
    assert_eq!(done.steps[0].state, StepState::Failed);
    assert_eq!(done.steps[1].state, StepState::Skipped);
    assert!(drain(&mut f.events).iter().any(
        |e| matches!(e, HarnessEvent::PlanFinished { outcome, .. } if outcome.contains("skipped"))
    ));
}

#[tokio::test]
async fn independent_steps_run_together_and_land_by_themselves_when_the_level_allows() {
    let f = fixture_with(&with_verify("commands = [\"true\"]")).await;
    f.harness.set_autonomy(Autonomy::LandSafe).await;
    let plan = f
        .harness
        .propose_plan(
            "Parallel",
            "",
            vec![
                plan_step("a", "WRITE:a.md:1", &[]),
                plan_step("b", "WRITE:b.md:2", &[]),
            ],
        )
        .await
        .unwrap();
    f.harness.run_plan(&plan.id, None).await.unwrap();

    let done = plan_until(&f, &plan.id, |p| p.status == PlanStatus::Finished).await;
    assert!(
        done.steps.iter().all(|s| s.state == StepState::Landed),
        "{done:?}"
    );
    assert!(f.root.join("a.md").exists() && f.root.join("b.md").exists());
}

#[tokio::test]
async fn the_person_can_edit_or_stop_a_plan() {
    let f = fixture().await;
    let plan = f
        .harness
        .propose_plan("Edit me", "", vec![plan_step("a", "WRITE:a.md:old", &[])])
        .await
        .unwrap();
    // Run with an edited task: the edit is what runs.
    f.harness
        .run_plan(
            &plan.id,
            Some(vec![plan_step("a", "WRITE:edited.md:new", &[])]),
        )
        .await
        .unwrap();
    let review = plan_until(&f, &plan.id, |p| p.steps[0].state == StepState::Review).await;
    let worker = f
        .harness
        .worker(review.steps[0].worker_id.as_ref().unwrap())
        .await
        .unwrap();
    assert_eq!(worker.diff.unwrap().files, ["edited.md"]);
    assert!(
        f.harness
            .edit_plan(&plan.id, vec![plan_step("a", "x", &[])])
            .await
            .is_err(),
        "not once running"
    );

    // Stopping a running plan skips what has not started.
    let two = f
        .harness
        .propose_plan(
            "Stop me",
            "",
            vec![
                plan_step("a", "WRITE:c.md:1", &[]),
                plan_step("b", "WRITE:d.md:2", &["a"]),
            ],
        )
        .await
        .unwrap();
    f.harness.run_plan(&two.id, None).await.unwrap();
    plan_until(&f, &two.id, |p| p.steps[1].state == StepState::Waiting).await;
    f.harness.discard_plan(&two.id).await.unwrap();
    let stopped = f
        .harness
        .plans()
        .await
        .into_iter()
        .find(|p| p.id == two.id)
        .unwrap();
    assert_eq!(stopped.status, PlanStatus::Discarded);
    assert_eq!(stopped.steps[1].state, StepState::Skipped);
}

// ---------------------------------------------------------------- night shift

use harness_core::night::{Direction, NightConfig, NightStatus};

fn night(goal: &str, direction: Direction, guard: Option<&str>, max: u32) -> NightConfig {
    NightConfig {
        mode: harness_core::night::NightMode::Metric,
        tasks: vec![],
        max_rounds: 3,
        reviewer: None,
        goal: goal.into(),
        metric: "cat score".into(),
        direction,
        guard: guard.map(str::to_string),
        role: "local_builder".into(),
        max_experiments: max,
        max_hours: 1.0,
        timeout_secs: 30,
    }
}

async fn with_score(f: &Fixture, value: i32) {
    tokio::fs::write(f.root.join("score"), format!("{value}\n"))
        .await
        .unwrap();
    git(&f.root, &["add", "-A"]).await;
    git(&f.root, &["commit", "-qm", "score"]).await;
}

async fn night_until_done(f: &Fixture) -> harness_core::night::NightReport {
    for _ in 0..400 {
        if let Some(report) = f.harness.night_report().await {
            if report.status != NightStatus::Running {
                return report;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!(
        "night shift did not end: {:?}",
        f.harness.night_report().await
    );
}

const INCREMENT: &str = "MOCK-SH: echo $(( $(cat score) + 1 )) > score";
const DECREMENT: &str = "MOCK-SH: echo $(( $(cat score) - 1 )) > score";

/// Two starts at once (a double click) run one night shift, not two on one project.
#[tokio::test]
async fn two_night_starts_at_once_run_one_night() {
    let f = fixture().await;
    with_score(&f, 1).await;
    let config = night("make it bigger", Direction::Higher, None, 1);
    let (first, second) = tokio::join!(
        f.harness.start_night(config.clone()),
        f.harness.start_night(config),
    );
    assert!(
        first.is_ok() != second.is_ok(),
        "exactly one starts: {first:?} / {second:?}"
    );
    night_until_done(&f).await;
    let nights = f
        .harness
        .workspaces()
        .harness_branches()
        .await
        .unwrap()
        .into_iter()
        .filter(|b| b.contains("night-"))
        .count();
    assert_eq!(nights, 1, "one night branch");
}

#[tokio::test]
async fn improvements_accumulate_on_the_night_branch_and_the_checkout_is_untouched() {
    let f = fixture().await;
    with_score(&f, 1).await;
    let report = f
        .harness
        .start_night(night(INCREMENT, Direction::Higher, None, 3))
        .await
        .unwrap();
    let done = night_until_done(&f).await;

    assert_eq!(
        done.status,
        NightStatus::Finished,
        "{:?}",
        done.ended_because
    );
    assert_eq!(done.baseline, Some(1.0));
    assert_eq!(done.best, Some(4.0), "each round built on the one before");
    assert_eq!(done.kept(), 3);
    assert!(done.headline().starts_with("1 → 4"));
    // The person's checkout never moved; the night's work is on its own branch.
    assert_eq!(
        tokio::fs::read_to_string(f.root.join("score"))
            .await
            .unwrap(),
        "1\n"
    );
    let out = Command::new("git")
        .args(["show", &format!("{}:score", report.branch)])
        .current_dir(&f.root)
        .output()
        .await
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "4\n");
    // No experiment branches are left behind.
    let branches = Command::new("git")
        .args(["branch", "--list", "harness/w-night-*"])
        .current_dir(&f.root)
        .output()
        .await
        .unwrap();
    assert!(
        branches.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&branches.stdout)
    );

    // In the morning, the night's work goes through the ordinary merge gate.
    let proposal = f.harness.propose_night().await.unwrap();
    assert!(f.harness.propose_night().await.is_err(), "proposed once");
    f.harness.approve_merge(&proposal).await.unwrap();
    assert_eq!(
        tokio::fs::read_to_string(f.root.join("score"))
            .await
            .unwrap(),
        "4\n"
    );
}

#[tokio::test]
async fn a_change_that_makes_things_worse_is_thrown_away() {
    let f = fixture().await;
    with_score(&f, 5).await;
    let report = f
        .harness
        .start_night(night(DECREMENT, Direction::Higher, None, 2))
        .await
        .unwrap();
    let done = night_until_done(&f).await;
    assert_eq!(done.kept(), 0);
    assert_eq!(done.best, Some(5.0));
    assert!(
        done.experiments[0].reason.contains("not better"),
        "{:?}",
        done.experiments[0]
    );
    let out = Command::new("git")
        .args(["show", &format!("{}:score", report.branch)])
        .current_dir(&f.root)
        .output()
        .await
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "5\n",
        "the night branch never moved"
    );
    assert!(
        f.harness.propose_night().await.is_err(),
        "nothing to propose"
    );
}

#[tokio::test]
async fn a_change_that_breaks_the_guard_is_thrown_away_even_if_it_scores_better() {
    let f = fixture().await;
    with_score(&f, 1).await;
    // Better is higher, but the guard caps the score below 3.
    f.harness
        .start_night(night(
            INCREMENT,
            Direction::Higher,
            Some("test $(cat score) -lt 3"),
            3,
        ))
        .await
        .unwrap();
    let done = night_until_done(&f).await;
    assert_eq!(done.best, Some(2.0));
    assert_eq!(done.kept(), 1);
    assert!(
        done.experiments[1]
            .reason
            .contains("test $(cat score) -lt 3"),
        "{:?}",
        done.experiments[1]
    );
}

#[tokio::test]
async fn a_night_that_cannot_score_its_starting_point_spends_nothing() {
    let f = fixture().await;
    let mut config = night(INCREMENT, Direction::Higher, None, 5);
    config.metric = "echo no numbers here".into();
    f.harness.start_night(config).await.unwrap();
    let done = night_until_done(&f).await;
    assert_eq!(done.status, NightStatus::Stopped);
    assert!(done.ended_because.unwrap().contains("starting point"));
    assert!(done.experiments.is_empty());
    assert!(
        f.harness.workers().await.is_empty(),
        "no worker was started"
    );
}

#[tokio::test]
async fn a_night_shift_can_be_stopped() {
    let f = fixture().await;
    with_score(&f, 1).await;
    f.harness
        .start_night(night("MOCK-SH: sleep 30", Direction::Higher, None, 5))
        .await
        .unwrap();
    assert!(
        f.harness
            .start_night(night(INCREMENT, Direction::Higher, None, 1))
            .await
            .is_err(),
        "one at a time"
    );
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(f.harness.stop_night().await);
    let done = night_until_done(&f).await;
    assert_eq!(done.status, NightStatus::Stopped);
    assert_eq!(done.ended_because.as_deref(), Some("stopped by the person"));
}

async fn checks_settle(harness: &Harness, worker_id: &str) {
    eventually(&format!("checks on {worker_id} finish"), || async {
        matches!(
            harness.verification(worker_id).await,
            Some(harness_core::engine::VerificationState::Done { .. })
        )
    })
    .await;
}

#[tokio::test]
async fn a_change_sent_back_gets_another_pass_on_the_same_branch() {
    let mut f = fixture().await;
    let record = f
        .harness
        .delegate("local_builder", "WRITE:a.txt:one", vec![])
        .await
        .unwrap();
    let branch = record.branch.clone().unwrap();
    f.harness.request_merge(&record.id).await.unwrap();
    checks_settle(&f.harness, &record.id).await;
    drain(&mut f.events);

    // Nothing to say is refused.
    assert!(f.harness.revise(&record.id, "  ", &[]).await.is_err());

    let comments = vec![harness_core::revise::ReviewComment {
        file: "a.txt".into(),
        line: Some(1),
        removed: false,
        excerpt: Some("one".into()),
        text: "also add b. MOCK-SH:echo two > b.txt".into(),
    }];
    let revision = f.harness.revise(&record.id, "", &comments).await.unwrap();
    assert_eq!(revision, 1);
    // The old version can't land while the new pass runs.
    assert!(f.harness.pending_merges().await.is_empty());
    // One pass at a time.
    assert!(f.harness.revise(&record.id, "again", &[]).await.is_err());

    let after = finished(&f, &record.id).await;
    assert_eq!(after.branch.as_deref(), Some(branch.as_str()));
    assert_eq!(
        after.diff.as_ref().unwrap().files,
        vec!["a.txt".to_string(), "b.txt".to_string()],
        "the diff is everything on the branch, not just the last pass"
    );
    let events = drain(&mut f.events);
    assert!(events.iter().any(|e| matches!(
        e,
        HarnessEvent::WorkerRevising { revision: 1, feedback, .. } if feedback.contains("a.txt line 1")
    )));

    // Proposed and checked again, then it lands with both passes.
    checks_settle(&f.harness, &record.id).await;
    assert_eq!(f.harness.pending_merges().await.len(), 1);
    f.harness.approve_merge(&record.id).await.unwrap();
    assert!(f.root.join("a.txt").exists());
    assert_eq!(
        tokio::fs::read_to_string(f.root.join("b.txt"))
            .await
            .unwrap()
            .trim(),
        "two"
    );
    assert!(!f.root.join(".harness/worktrees").join(&record.id).exists());

    // Landed work isn't revised in place.
    assert!(f.harness.revise(&record.id, "more", &[]).await.is_err());
    assert_eq!(f.harness.revision_count(&record.id).await, 1);
}

/// Two sends-back at once (the person's and the head agent's, say) must not start two
/// passes on one worktree: one goes ahead, the other is told it is still working.
#[tokio::test]
async fn two_sends_back_at_once_start_one_pass() {
    let f = fixture().await;
    let record = f
        .harness
        .delegate("local_builder", "WRITE:a.txt:one", vec![])
        .await
        .unwrap();
    f.harness.request_merge(&record.id).await.unwrap();
    checks_settle(&f.harness, &record.id).await;

    let (first, second) = tokio::join!(
        f.harness.revise(&record.id, "MOCK-SH:echo x > x.txt", &[]),
        f.harness.revise(&record.id, "MOCK-SH:echo y > y.txt", &[]),
    );
    assert!(
        first.is_ok() != second.is_ok(),
        "exactly one pass starts: {first:?} / {second:?}"
    );
    assert_eq!(f.harness.revision_count(&record.id).await, 1);
    finished(&f, &record.id).await;
}

/// A click and an automatic landing racing each other land the change once, and the
/// landing recorded is this change's own merge.
#[tokio::test]
async fn landing_twice_at_once_lands_once() {
    let mut f = fixture().await;
    let record = f
        .harness
        .delegate("local_builder", "WRITE:a.txt:one", vec![])
        .await
        .unwrap();
    f.harness.request_merge(&record.id).await.unwrap();
    checks_settle(&f.harness, &record.id).await;
    drain(&mut f.events);

    let (first, second) = tokio::join!(
        f.harness.approve_merge(&record.id),
        f.harness.approve_merge(&record.id),
    );
    assert!(
        first.is_ok() != second.is_ok(),
        "exactly one lands: {first:?} / {second:?}"
    );
    let landed = drain(&mut f.events)
        .into_iter()
        .filter(|e| matches!(e, HarnessEvent::MergeLanded { .. }))
        .count();
    assert_eq!(landed, 1);
    // And it can be undone, once.
    f.harness.undo_merge(&record.id).await.unwrap();
    assert!(!f.root.join("a.txt").exists());
}

/// Undo that can't apply cleanly leaves the person's checkout as it was and the
/// landing still undoable later.
#[tokio::test]
async fn an_undo_that_conflicts_is_refused_and_leaves_the_checkout_clean() {
    let f = fixture().await;
    let record = f
        .harness
        .delegate("local_builder", "WRITE:README.md:worker", vec![])
        .await
        .unwrap();
    f.harness.request_merge(&record.id).await.unwrap();
    checks_settle(&f.harness, &record.id).await;
    f.harness.approve_merge(&record.id).await.unwrap();

    tokio::fs::write(f.root.join("README.md"), "person\n")
        .await
        .unwrap();
    git(&f.root, &["commit", "-q", "-am", "person"]).await;

    assert!(f.harness.undo_merge(&record.id).await.is_err());
    assert_eq!(
        tokio::fs::read_to_string(f.root.join("README.md"))
            .await
            .unwrap(),
        "person\n"
    );
    assert_eq!(f.harness.landed_workers().await, vec![record.id.clone()]);
}

#[tokio::test]
async fn a_pull_request_pushes_the_workers_branch() {
    let mut f = fixture().await;
    let remote = tempfile::tempdir().unwrap();
    git(remote.path(), &["init", "-q", "--bare"]).await;
    git(
        &f.root,
        &[
            "remote",
            "add",
            "origin",
            &remote.path().display().to_string(),
        ],
    )
    .await;

    let record = f
        .harness
        .delegate(
            "local_builder",
            "WRITE:pr.txt:hello\nAdd the greeting file",
            vec![],
        )
        .await
        .unwrap();
    let plan = f.harness.pull_request_plan(&record.id).await.unwrap();
    assert_eq!(plan.suggested.base, "main");
    assert!(plan
        .suggested
        .remote_branch
        .starts_with("meridian/local-builder-"));
    assert!(plan.suggested.body.contains("pr.txt"));
    assert!(plan.remote.as_ref().unwrap().github.is_none());

    let pr = f
        .harness
        .open_pull_request(&record.id, &plan.suggested)
        .await
        .unwrap();
    assert_eq!(pr.via, harness_core::publish::OpenedVia::PushedOnly);
    assert_eq!(f.harness.pull_request(&record.id).await, Some(pr.clone()));
    let pushed = String::from_utf8(
        Command::new("git")
            .args(["branch", "--list"])
            .current_dir(remote.path())
            .output()
            .await
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert!(pushed.contains(&plan.suggested.remote_branch), "{pushed}");
    assert!(drain(&mut f.events)
        .iter()
        .any(|e| matches!(e, HarnessEvent::PullRequestOpened { .. })));
}

#[tokio::test]
async fn the_changes_overview_follows_work_from_review_to_landed() {
    let f = fixture().await;
    let record = f
        .harness
        .delegate("local_builder", "WRITE:feature.txt:one\ntwo\n", vec![])
        .await
        .unwrap();
    f.harness.request_merge(&record.id).await.unwrap();
    tokio::fs::write(f.root.join("scratch.md"), "note\n")
        .await
        .unwrap();

    let groups = f.harness.changes_overview().await;
    let worker = groups
        .iter()
        .find(|g| g.worker_id.as_deref() == Some(record.id.as_str()))
        .unwrap();
    assert_eq!(worker.state, "review");
    assert_eq!(worker.files[0].path, "feature.txt");
    assert!(worker.files[0].added);
    let here = groups.iter().find(|g| g.worker_id.is_none()).unwrap();
    assert_eq!(
        (here.state, here.files[0].path.as_str()),
        ("uncommitted", "scratch.md")
    );

    for _ in 0..200 {
        if !matches!(
            f.harness.verification(&record.id).await,
            Some(harness_core::engine::VerificationState::Running { .. })
        ) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    f.harness.approve_merge(&record.id).await.unwrap();
    let groups = f.harness.changes_overview().await;
    let worker = groups
        .iter()
        .find(|g| g.worker_id.as_deref() == Some(record.id.as_str()))
        .unwrap();
    assert_eq!(worker.state, "landed");
    assert_eq!(worker.files[0].path, "feature.txt");
}

#[tokio::test]
async fn notes_are_refused_while_off_and_every_write_is_shown() {
    let mut f = fixture().await;
    let refused = f
        .harness
        .write_note("topics/x.md", "x", harness_core::notes::WriteMode::Replace)
        .await;
    assert!(
        refused.is_err(),
        "notes are off until the person turns them on"
    );

    let vault = tempfile::tempdir().unwrap();
    f.harness
        .set_notes(Some(harness_core::notes::Notes::new(vault.path())))
        .await;
    assert!(
        vault.path().join("me.md").is_file(),
        "turning notes on sets the folder up"
    );

    f.harness
        .write_note(
            "topics/tauri.md",
            "# Tauri\nDrag regions need data-tauri-drag-region.",
            harness_core::notes::WriteMode::Replace,
        )
        .await
        .unwrap();
    let events = drain(&mut f.events);
    assert!(events.iter().any(|e| matches!(
        e,
        HarnessEvent::NoteWritten { path, created: true } if path == "topics/tauri.md"
    )));
    // The person's own note stays theirs.
    assert!(f
        .harness
        .write_note("me.md", "x", harness_core::notes::WriteMode::Replace)
        .await
        .is_err());
}

#[tokio::test]
async fn the_head_agents_cli_waits_longer_than_five_minutes_on_a_delegation() {
    let fx = fixture().await;
    let server = harness_core::mcp::serve(Arc::clone(&fx.harness))
        .await
        .unwrap();
    let config: serde_json::Value = serde_json::from_str(&server.claude_mcp_config()).unwrap();
    let timeout = config["mcpServers"]["harness"]["timeout"]
        .as_u64()
        .expect("a timeout on the harness server");
    // Claude Code drops an HTTP tool call quiet for five minutes unless the server sets
    // its own timeout; a synchronous `delegate` is quiet until its worker finishes.
    assert!(timeout >= 60 * 60 * 1000, "{timeout}ms");
    server.shutdown().await;
}

/// A second run of the app on the same repository and database: the first one's
/// in-memory state is gone, only its branches and event log remain.
async fn reopen(root: &std::path::Path, db: &std::path::Path, session: &str) -> Arc<Harness> {
    let (tx, _events) = tokio::sync::mpsc::unbounded_channel();
    let store = Store::open(db).unwrap();
    store
        .create_session(session, None, &store_key(root))
        .unwrap();
    Arc::new(Harness::new(
        RoleRegistry::from_toml(ROLES).unwrap(),
        Workspaces::new(root.to_path_buf()),
        store,
        session,
        tx,
    ))
}

#[tokio::test]
async fn work_waiting_for_review_survives_a_restart() {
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

    let (proposed, kept, landed) = {
        let first = reopen(&root, &db, "s1").await;
        let proposed = first
            .delegate("local_builder", "WRITE:proposed.txt:p", vec![])
            .await
            .unwrap();
        first.request_merge(&proposed.id).await.unwrap();
        let kept = first
            .delegate("local_builder", "WRITE:kept.txt:k", vec![])
            .await
            .unwrap();
        let landed = first
            .delegate("local_builder", "WRITE:landed.txt:l", vec![])
            .await
            .unwrap();
        first.request_merge(&landed.id).await.unwrap();
        // Let its checks settle, then land it.
        for _ in 0..100 {
            if first.verifications_running().await == 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        first.approve_merge(&landed.id).await.unwrap();
        (proposed.id, kept.id, landed.id)
    };

    let second = reopen(&root, &db, "s2").await;
    assert!(second.workers().await.is_empty());
    assert_eq!(second.restore().await.unwrap(), 2);

    let back = second.worker(&proposed).await.expect("the proposed worker");
    assert_eq!(back.status, WorkerStatus::Done);
    assert_eq!(back.diff.unwrap().files, ["proposed.txt"]);
    let pending: Vec<String> = second
        .pending_merges()
        .await
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(
        pending,
        std::slice::from_ref(&proposed),
        "still waiting for review"
    );
    assert!(
        second.worker(&kept).await.is_some(),
        "finished, never proposed"
    );
    assert!(
        second.worker(&landed).await.is_none(),
        "already in the checkout"
    );

    // It can be landed from the new session, as if nothing had happened.
    second.approve_merge(&proposed).await.unwrap();
    assert!(root.join("proposed.txt").exists());

    // The window replays the same picture from a snapshot, and a second restore
    // brings back nothing twice.
    let snapshot = second.snapshot_events().await;
    assert!(snapshot.iter().any(
        |e| matches!(e, HarnessEvent::WorkerSpawned { worker_id, number, .. } if worker_id == &kept && *number > 0)
    ));
    assert_eq!(second.restore().await.unwrap(), 0);
}

#[tokio::test]
async fn a_change_that_no_longer_merges_fails_its_checks_and_waits() {
    // Left to the person: automatic rounds would take it back to its worker instead.
    let mut f = fixture_with(&person_fixes_it()).await;
    f.harness.set_autonomy(Autonomy::LandMost).await;
    let record = f
        .harness
        .delegate("local_builder", "WRITE:README.md:from the worker", vec![])
        .await
        .unwrap();
    // The same file changes on the person's branch before the change is proposed.
    std::fs::write(f.root.join("README.md"), "from the person\n").unwrap();
    git(&f.root, &["commit", "-q", "-am", "edit"]).await;

    f.harness.request_merge(&record.id).await.unwrap();
    let (_, report) = verification_of(&mut f, &record.id).await;
    let merge = report
        .checks
        .iter()
        .find(|c| c.name == "Merge")
        .expect("a merge check");
    assert!(merge.summary.contains("README.md"), "{}", merge.summary);
    assert_eq!(report.risk, harness_core::verify::Risk::High);
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(
        f.harness.pending_merges().await.len(),
        1,
        "left for the person, never landed by itself"
    );
}

/// A worker stopped while it waits for a slot never starts: no worktree is built for it
/// (setup can be minutes of `npm ci`), and no empty branch is left behind.
#[tokio::test]
async fn a_worker_stopped_while_queued_never_builds_a_worktree() {
    let f = fixture_with(&format!("{ROLES}\n[limits]\nmax_parallel_workers = 1\n")).await;
    let slow = f
        .harness
        .delegate_async("local_builder", "SLOW:a.txt:a", vec![])
        .await
        .unwrap();
    let written = f.root.join(".harness/worktrees").join(&slow).join("a.txt");
    eventually("the first runs", || {
        let written = written.clone();
        async move { written.exists() }
    })
    .await;
    let queued = f
        .harness
        .delegate_async("local_builder", "WRITE:b.txt:b", vec![])
        .await
        .unwrap();
    // Stopped as soon as it can be: once it is waiting for the slot.
    eventually("the queued worker accepts a stop", || async {
        f.harness.cancel_worker(&queued).await
    })
    .await;
    let record = finished(&f, &queued).await;
    assert_eq!(record.status, WorkerStatus::Cancelled);
    assert!(record.branch.is_none());
    let branches = f.harness.workspaces().harness_branches().await.unwrap();
    assert!(
        !branches.iter().any(|b| b.ends_with(&queued)),
        "no branch for work that never started: {branches:?}"
    );
    assert!(f.harness.cancel_worker(&slow).await);
    finished(&f, &slow).await;
}

#[tokio::test]
async fn workers_past_the_parallel_limit_wait_their_turn() {
    let f = fixture_with(&format!("{ROLES}\n[limits]\nmax_parallel_workers = 1\n")).await;
    let slow = f
        .harness
        .delegate_async("local_builder", "SLOW:a.txt:a", vec![])
        .await
        .unwrap();
    let next = f
        .harness
        .delegate_async("local_builder", "WRITE:b.txt:b", vec![])
        .await
        .unwrap();

    // The first takes the only slot (it is writing in its worktree); the second stays
    // queued behind it.
    let written = f.root.join(".harness/worktrees").join(&slow).join("a.txt");
    eventually("the first runs", || {
        let written = written.clone();
        async move { written.exists() }
    })
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(
        f.harness.worker(&next).await.unwrap().status,
        WorkerStatus::Queued
    );

    // Once the first is done, the second runs.
    assert!(f.harness.cancel_worker(&slow).await);
    let record = finished(&f, &next).await;
    assert_eq!(record.status, WorkerStatus::Done);
}

#[test]
fn limits_must_leave_room_to_work() {
    for bad in [
        "[limits]\nmax_parallel_workers = 0\n",
        "[limits]\nworker_timeout_mins = 0\n",
    ] {
        assert!(
            RoleRegistry::from_toml(&format!("{ROLES}\n{bad}")).is_err(),
            "{bad}"
        );
    }
    let defaults = RoleRegistry::from_toml(ROLES).unwrap().limits;
    assert!(defaults.max_parallel_workers >= 2 && defaults.worker_timeout_mins >= 30);
}

#[tokio::test]
async fn the_head_agent_can_send_a_change_back_twice_and_hears_how_it_went() {
    let f = fixture().await;
    let record = f
        .harness
        .delegate("local_builder", "WRITE:a.txt:one", vec![])
        .await
        .unwrap();
    f.harness.request_merge(&record.id).await.unwrap();
    checks_settle(&f.harness, &record.id).await;

    for n in 1..=2u32 {
        let revision = f
            .harness
            .revise_from_head(&record.id, &format!("MOCK-SH:echo {n} > fix{n}.txt"))
            .await
            .unwrap();
        assert_eq!(revision, n);
        let after = finished(&f, &record.id).await;
        assert!(after
            .diff
            .as_ref()
            .unwrap()
            .files
            .contains(&format!("fix{n}.txt")));
        assert!(
            f.harness.take_reportable(&record.id).await,
            "the head agent is told when its revision finishes"
        );
        checks_settle(&f.harness, &record.id).await;
    }
    let err = f
        .harness
        .revise_from_head(&record.id, "once more")
        .await
        .unwrap_err();
    assert!(err.to_string().contains("sent back 2 times"), "{err}");
}

#[tokio::test]
async fn a_workers_transcript_is_kept_trimmed_and_replayed() {
    let mut f = fixture().await;
    let record = f
        .harness
        .delegate("local_builder", "WRITE:a.txt:one", vec![])
        .await
        .unwrap();
    // The app passes every event through `note_event`; do the same here.
    for event in drain(&mut f.events) {
        f.harness.note_event(&event).await;
    }
    let big = HarnessEvent::ToolCall {
        run_id: record.id.clone(),
        tool_use_id: "t9".into(),
        name: "Write".into(),
        input: serde_json::json!({ "file_path": "big.txt", "content": "x".repeat(20_000) }),
    };
    f.harness.note_event(&big).await;

    let snapshot = f.harness.snapshot_events().await;
    let calls: Vec<&serde_json::Value> = snapshot
        .iter()
        .filter_map(|e| match e {
            HarnessEvent::ToolCall { run_id, input, .. } if run_id == &record.id => Some(input),
            _ => None,
        })
        .collect();
    assert!(!calls.is_empty(), "the worker's tool calls come back");
    let last = calls.last().unwrap();
    assert_eq!(last["file_path"], "big.txt", "what it was for is kept");
    assert!(last.get("content").is_none(), "the file itself is not");
}

#[tokio::test]
async fn a_failed_step_can_be_retried_and_the_next_step_hears_what_it_did() {
    use harness_core::plan::{PlanStatus, StepState};
    let f = fixture_with(&with_verify("commands = [\"true\"]")).await;
    f.harness.set_autonomy(Autonomy::LandSafe).await;
    let plan = f
        .harness
        .propose_plan(
            "Chain",
            "",
            vec![
                // Fails until go.txt is on the branch it starts from.
                plan_step("a", "MOCK-SH:test -f go.txt && echo made > a.md", &[]),
                plan_step("b", "WRITE:b.md:after a", &["a"]),
            ],
        )
        .await
        .unwrap();
    f.harness.run_plan(&plan.id, None).await.unwrap();
    let done = plan_until(&f, &plan.id, |p| p.status == PlanStatus::Finished).await;
    assert_eq!(done.steps[0].state, StepState::Failed);
    assert_eq!(done.steps[1].state, StepState::Skipped);
    // Only a failed step can be retried.
    assert!(f.harness.retry_step(&plan.id, "b").await.is_err());

    // Fix what it needed, then retry: it runs again, and so does what it held up.
    std::fs::write(f.root.join("go.txt"), "go\n").unwrap();
    git(&f.root, &["add", "go.txt"]).await;
    git(&f.root, &["commit", "-q", "-m", "go"]).await;
    let first = done.steps[0].worker_id.clone();
    f.harness.retry_step(&plan.id, "a").await.unwrap();

    let done = plan_until(&f, &plan.id, |p| p.status == PlanStatus::Finished).await;
    assert!(
        done.steps.iter().all(|s| s.state == StepState::Landed),
        "{done:?}"
    );
    assert_ne!(done.steps[0].worker_id, first, "a fresh worker");
    let b = f
        .harness
        .worker(done.steps[1].worker_id.as_ref().unwrap())
        .await
        .unwrap();
    assert!(b.task.contains("builds on earlier steps"), "{}", b.task);
    assert!(
        b.task.contains("a.md"),
        "the files step a changed: {}",
        b.task
    );
}

#[tokio::test]
async fn sending_back_a_change_that_conflicts_resolves_it_against_the_checkout() {
    let mut f = fixture_with(&person_fixes_it()).await;
    let record = f
        .harness
        .delegate("local_builder", "WRITE:README.md:from the worker", vec![])
        .await
        .unwrap();
    std::fs::write(f.root.join("README.md"), "from the person\n").unwrap();
    git(&f.root, &["commit", "-q", "-am", "edit"]).await;
    f.harness.request_merge(&record.id).await.unwrap();
    let (_, report) = verification_of(&mut f, &record.id).await;
    assert!(report.checks.iter().any(|c| c.name == "Merge"));

    // The pass that resolves it: the worker writes both sides into the file.
    f.harness
        .revise(
            &record.id,
            "resolve it MOCK-SH:printf 'from the person and the worker\\n' > README.md",
            &[],
        )
        .await
        .unwrap();
    let after = finished(&f, &record.id).await;
    assert!(!after.is_error, "{}", after.summary);
    let (_, report) = verification_of(&mut f, &record.id).await;
    assert!(
        !report.checks.iter().any(|c| c.name == "Merge"),
        "it merges cleanly now: {report:?}"
    );
    f.harness.approve_merge(&record.id).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(f.root.join("README.md")).unwrap(),
        "from the person and the worker\n"
    );
}

#[tokio::test]
async fn conflict_markers_left_behind_are_backed_out_not_landed() {
    let mut f = fixture_with(&person_fixes_it()).await;
    let record = f
        .harness
        .delegate("local_builder", "WRITE:README.md:from the worker", vec![])
        .await
        .unwrap();
    std::fs::write(f.root.join("README.md"), "from the person\n").unwrap();
    git(&f.root, &["commit", "-q", "-am", "edit"]).await;
    f.harness.request_merge(&record.id).await.unwrap();
    verification_of(&mut f, &record.id).await;

    // A pass that ignores the conflict.
    f.harness
        .revise(&record.id, "MOCK-SH:echo unrelated > other.txt", &[])
        .await
        .unwrap();
    let after = finished(&f, &record.id).await;
    assert!(after.is_error);
    assert!(after.summary.contains("backed out"), "{}", after.summary);
    assert!(
        !f.harness
            .workspaces()
            .merges_cleanly(record.branch.as_deref().unwrap())
            .await
    );
}

#[tokio::test]
async fn new_work_waits_once_the_five_hour_budget_is_spent() {
    let f = fixture_with(&format!("{ROLES}\n[limits]\nbudget_tokens_5h = 10000\n")).await;
    // Under budget: work starts.
    f.harness
        .delegate("local_builder", "WRITE:a.txt:a", vec![])
        .await
        .unwrap();

    f.harness
        .register_orchestrator("orchestrator-s1", Some("sonnet"))
        .await;
    f.harness
        .note_event(&HarnessEvent::RunFinished {
            run_id: "orchestrator-s1".into(),
            text: "planned".into(),
            usage: harness_core::event::Usage {
                input_tokens: 100,
                output_tokens: 900,
                cache_creation_input_tokens: 9_500,
                // Cache reads are cheap and don't count against it.
                cache_read_input_tokens: 5_000_000,
            },
            cost_usd: None,
            is_error: false,
        })
        .await;
    // The head's turn, plus the little the mock worker reports; none of the cache reads.
    let spent = f.harness.fresh_tokens_5h().await;
    assert!((10_500..20_000).contains(&spent), "{spent}");

    let err = f
        .harness
        .delegate("local_builder", "WRITE:b.txt:b", vec![])
        .await
        .unwrap_err();
    assert!(err.to_string().contains("budget is spent"), "{err}");
    assert!(f
        .harness
        .delegate_async("local_builder", "WRITE:c.txt:c", vec![])
        .await
        .is_err());
}

// ---------------------------------------------------------------- review nights

fn review_night(tasks: &[&str], rounds: u32) -> NightConfig {
    NightConfig {
        mode: harness_core::night::NightMode::Review,
        tasks: tasks.iter().map(|t| t.to_string()).collect(),
        max_rounds: rounds,
        reviewer: Some("quick".into()),
        goal: String::new(),
        metric: String::new(),
        direction: Direction::Higher,
        guard: None,
        role: "local_builder".into(),
        max_experiments: 20,
        max_hours: 1.0,
        timeout_secs: 30,
    }
}

fn with_quick_reviewer(url: &str, verify: &str) -> String {
    format!(
        "{ROLES}
[roles.quick]
provider = \"openai_compat\"
base_url = \"{url}\"
model = \"quick\"
isolation = \"none\"

[verify]
{verify}
"
    )
}

#[tokio::test]
async fn a_review_night_sends_a_task_back_until_its_checks_pass() {
    use harness_core::night::TaskState;
    let url = review_server(&[(
        "quick",
        r#"{"risk_level": "low", "summary": "looks right", "findings": []}"#,
    )])
    .await;
    // The project's check needs fixed.txt, which the first pass doesn't write.
    let f = fixture_with(&with_quick_reviewer(
        &url,
        "commands = [\"test -f fixed.txt\"]",
    ))
    .await;
    let task = "MOCK-SH: if [ -f a.txt ]; then echo fixed > fixed.txt; else echo first > a.txt; fi";
    f.harness
        .start_night(review_night(&[task, "MOCK-SH: echo second > b.txt"], 3))
        .await
        .unwrap();
    let report = night_until_done(&f).await;
    assert_eq!(report.status, NightStatus::Finished, "{report:?}");

    let first = &report.tasks[0];
    assert_eq!(first.state, TaskState::Accepted, "{first:?}");
    assert_eq!(first.rounds, 2, "built, sent back once, then passed");
    assert!(first.findings.is_empty());
    assert_eq!(report.tasks[1].state, TaskState::Accepted);
    assert!(
        report.headline().starts_with("2 of 2 tasks passed review"),
        "{}",
        report.headline()
    );

    // Both on the night's branch, the second built on the first; neither on the checkout.
    let files = f
        .harness
        .workspaces()
        .branch_files(&report.branch)
        .await
        .unwrap();
    let paths: Vec<&str> = files.iter().map(|c| c.path.as_str()).collect();
    for expected in ["a.txt", "fixed.txt", "b.txt"] {
        assert!(paths.contains(&expected), "{expected} in {paths:?}");
    }
    assert!(!f.root.join("fixed.txt").exists());
}

#[tokio::test]
async fn a_task_still_failing_review_is_left_for_the_person_with_the_findings() {
    use harness_core::night::TaskState;
    let url = review_server(&[(
        "quick",
        r#"{"risk_level": "medium", "summary": "missing tests", "findings": [{"severity": "medium", "file": "c.txt", "line": 1, "message": "no test covers this"}]}"#,
    )])
    .await;
    let f = fixture_with(&with_quick_reviewer(&url, "commands = []")).await;
    f.harness
        .start_night(review_night(
            &["MOCK-SH: echo never good enough > c.txt"],
            2,
        ))
        .await
        .unwrap();
    let report = night_until_done(&f).await;
    let task = &report.tasks[0];
    assert_eq!(task.state, TaskState::NeedsYou, "{task:?}");
    assert_eq!(task.rounds, 2);
    assert!(
        task.findings
            .iter()
            .any(|f| f.contains("c.txt:1") && f.contains("no test covers this")),
        "{:?}",
        task.findings
    );
    // Left on its own branch, waiting for review like any finished worker.
    let worker = f
        .harness
        .worker(task.worker_id.as_ref().unwrap())
        .await
        .unwrap();
    assert!(worker.branch.is_some());
    assert_eq!(report.kept(), 0);
}

#[tokio::test]
async fn a_review_night_needs_a_tasks_list_and_a_reviewer() {
    let f = fixture().await;
    let mut config = review_night(&[], 3);
    assert!(
        f.harness.start_night(config.clone()).await.is_err(),
        "no tasks"
    );
    config.tasks = vec!["do it".into()];
    config.reviewer = None;
    let err = f.harness.start_night(config.clone()).await.unwrap_err();
    assert!(err.to_string().contains("needs a reviewer"), "{err}");
    config.reviewer = Some("local_builder".into());
    assert!(
        f.harness.start_night(config).await.is_err(),
        "not the worker's own role"
    );
}

/// Edit work on Claude waits while the five-hour window is nearly spent, says why and
/// until when, and can still be stopped while it waits.
#[tokio::test]
async fn edit_work_is_held_while_the_five_hour_window_is_nearly_spent() {
    // No moving work to the fallback early, so it has to wait.
    let mut f = fixture_with(&format!("{ROLES}\n[limits]\nshift_at_window_percent = 0\n")).await;
    let reset = time::OffsetDateTime::now_utc().unix_timestamp() + 3_600;
    f.harness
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

    let id = f
        .harness
        .delegate_async("builder", "WRITE:a.txt:a", vec![])
        .await
        .unwrap();
    eventually("a Claude builder waits for the window", || async {
        f.harness
            .worker(&id)
            .await
            .is_some_and(|r| r.status == WorkerStatus::Held)
    })
    .await;
    let said = drain(&mut f.events).into_iter().find_map(|e| match e {
        HarnessEvent::WorkerHeld {
            worker_id,
            until,
            reason,
            ..
        } if worker_id == id => Some((until, reason)),
        _ => None,
    });
    let (until, reason) = said.expect("the hold is announced");
    assert_eq!(until, reset);
    assert!(reason.contains("94%"), "{reason}");

    assert!(!f.harness.release_hold("w-nobody").await);
    assert!(f.harness.cancel_worker(&id).await);
    let record = finished(&f, &id).await;
    assert_eq!(record.status, WorkerStatus::Cancelled);
}

/// A schedule starts its own work, once, and survives being asked again; one set to ask
/// waits for a Start and then hands its message to the head agent.
#[tokio::test]
async fn watchers_start_scheduled_work_once_and_hold_asks_for_a_start() {
    use harness_core::watch::{FindingState, Mode, Schedule, Target, WatchConfig};
    let f = fixture_with(&ROLES.replace(
        "default_role = \"builder\"",
        "default_role = \"local_builder\"",
    ))
    .await;

    // Pick a time zone where it's 06:00 now, so a 00:00 schedule is due.
    let offset = offset_where_it_is(6);
    let config = WatchConfig {
        ci: Mode::Off,
        reviews: Mode::Off,
        schedules: vec![
            Schedule {
                name: "Build it".into(),
                at: "00:00".into(),
                days: vec![],
                to: Target::Build,
                task: "WRITE:sched.txt:hi".into(),
                mode: Mode::Auto,
            },
            Schedule {
                name: "Write the update".into(),
                at: "00:00".into(),
                days: vec![],
                to: Target::Head,
                task: "Draft the weekly update".into(),
                mode: Mode::Ask,
            },
        ],
        ..WatchConfig::default()
    };
    f.harness.save_watch_config(&config).await.unwrap();

    let deliveries = f.harness.watch_tick(offset, false).await.unwrap();
    assert!(
        deliveries.is_empty(),
        "the head-agent one waits for a Start"
    );
    let status = f.harness.watch_status().await.unwrap();
    assert_eq!(status.findings.len(), 2);
    let built = status
        .findings
        .iter()
        .find(|x| x.title == "Build it")
        .unwrap();
    let FindingState::Started {
        worker_id: Some(worker),
    } = &built.state
    else {
        panic!("an auto schedule starts by itself: {:?}", built.state);
    };
    assert_eq!(finished(&f, worker).await.status, WorkerStatus::Done);

    // Asked again the same day: nothing new.
    f.harness.watch_tick(offset, true).await.unwrap();
    assert_eq!(f.harness.watch_status().await.unwrap().findings.len(), 2);

    let waiting = status
        .findings
        .iter()
        .find(|x| x.title == "Write the update")
        .unwrap();
    assert_eq!(waiting.state, FindingState::Waiting);
    let delivery = f
        .harness
        .start_finding(&waiting.id)
        .await
        .unwrap()
        .expect("goes to the head agent");
    assert!(delivery.text.contains("Draft the weekly update"));
    assert!(
        f.harness.start_finding(&waiting.id).await.is_err(),
        "never started twice"
    );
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

/// A watchers file edited by hand can name two schedules alike. They are one finding,
/// and its work starts once, not twice.
#[tokio::test]
async fn two_schedules_with_one_name_start_one_worker() {
    let f = fixture_with(&ROLES.replace(
        "default_role = \"builder\"",
        "default_role = \"local_builder\"",
    ))
    .await;
    let schedule = serde_json::json!({
        "name": "Twice", "at": "00:00", "to": "build", "task": "WRITE:twice.txt:x", "mode": "auto"
    });
    let config = serde_json::json!({
        "ci": "off", "reviews": "off", "schedules": [schedule.clone(), schedule]
    });
    std::fs::create_dir_all(f.root.join(".harness")).unwrap();
    std::fs::write(
        f.root.join(".harness/watchers.json"),
        serde_json::to_string(&config).unwrap(),
    )
    .unwrap();

    f.harness
        .watch_tick(offset_where_it_is(6), false)
        .await
        .unwrap();
    let status = f.harness.watch_status().await.unwrap();
    assert_eq!(status.findings.len(), 1, "{:?}", status.findings);
    assert_eq!(f.harness.workers().await.len(), 1, "started once");
}

fn one_schedule(
    name: &str,
    to: harness_core::watch::Target,
    task: &str,
) -> harness_core::watch::WatchConfig {
    use harness_core::watch::{Mode, Schedule, WatchConfig};
    WatchConfig {
        ci: Mode::Off,
        reviews: Mode::Off,
        schedules: vec![Schedule {
            name: name.into(),
            at: "00:00".into(),
            days: vec![],
            to,
            task: task.into(),
            mode: Mode::Auto,
        }],
        ..WatchConfig::default()
    }
}

/// With the dial on Ask, even a watcher set to start by itself only puts its finding in
/// the inbox; nothing runs until the person starts it.
#[tokio::test]
async fn under_ask_an_automatic_finding_waits_in_the_inbox() {
    use harness_core::watch::{FindingState, Target};
    let f = fixture_with(&ROLES.replace(
        "default_role = \"builder\"",
        "default_role = \"local_builder\"",
    ))
    .await;
    f.harness
        .set_autonomy(harness_core::autonomy::Autonomy::Ask)
        .await;
    f.harness
        .save_watch_config(&one_schedule("Nightly", Target::Build, "WRITE:n.txt:n"))
        .await
        .unwrap();
    let deliveries = f
        .harness
        .watch_tick(offset_where_it_is(6), false)
        .await
        .unwrap();
    assert!(deliveries.is_empty());
    let status = f.harness.watch_status().await.unwrap();
    assert_eq!(status.findings[0].state, FindingState::Waiting);
    assert!(f.harness.workers().await.is_empty(), "nothing ran");

    // Started by hand, it hands its task to a worker.
    let id = status.findings[0].id.clone();
    assert!(f.harness.start_finding(&id).await.unwrap().is_none());
    let FindingState::Started {
        worker_id: Some(worker),
    } = f.harness.watch_status().await.unwrap().findings[0]
        .state
        .clone()
    else {
        panic!("started on a worker");
    };
    assert_eq!(finished(&f, &worker).await.status, WorkerStatus::Done);
}

/// A finding that should start by itself but can't (no default role to hand it to) is
/// kept waiting with why, not lost and not marked started.
#[tokio::test]
async fn an_automatic_finding_that_cannot_start_waits_with_why() {
    use harness_core::watch::{FindingState, Target};
    let f = fixture_with(&ROLES.replace("default_role = \"builder\"\n", "")).await;
    f.harness
        .save_watch_config(&one_schedule("Nightly", Target::Build, "WRITE:n.txt:n"))
        .await
        .unwrap();
    f.harness
        .watch_tick(offset_where_it_is(6), false)
        .await
        .unwrap();
    let finding = f.harness.watch_status().await.unwrap().findings.remove(0);
    assert_eq!(finding.state, FindingState::Waiting);
    assert!(
        finding.summary.contains("couldn't start") && finding.summary.contains("default role"),
        "{}",
        finding.summary
    );
    // Its moment has passed, but it isn't found again on the next pass.
    f.harness
        .watch_tick(offset_where_it_is(6), true)
        .await
        .unwrap();
    assert_eq!(f.harness.watch_status().await.unwrap().findings.len(), 1);
}

/// A message for the head agent that couldn't be delivered goes back to waiting, and a
/// dismissed finding stays dismissed across a restart (the state is on disk).
#[tokio::test]
async fn findings_can_be_reopened_and_dismissed_and_it_sticks() {
    use harness_core::watch::{FindingState, Target};
    let f = fixture().await;
    f.harness
        .save_watch_config(&one_schedule("Update", Target::Head, "Draft the update"))
        .await
        .unwrap();
    let deliveries = f
        .harness
        .watch_tick(offset_where_it_is(6), false)
        .await
        .unwrap();
    assert_eq!(
        deliveries.len(),
        1,
        "an automatic head message is handed back"
    );
    let id = deliveries[0].finding_id.clone();
    assert!(deliveries[0].text.contains("Draft the update"));

    f.harness
        .reopen_finding(&id, "the head agent was asleep")
        .await
        .unwrap();
    let finding = f.harness.watch_status().await.unwrap().findings.remove(0);
    assert_eq!(finding.state, FindingState::Waiting);
    assert!(finding.summary.contains("the head agent was asleep"));

    // Tried again and refused again: the summary says why once, not once per try.
    let first = finding.summary.clone();
    f.harness.start_finding(&id).await.unwrap();
    f.harness
        .reopen_finding(&id, "the head agent was asleep")
        .await
        .unwrap();
    let finding = f.harness.watch_status().await.unwrap().findings.remove(0);
    assert_eq!(finding.summary, first);
    f.harness.start_finding(&id).await.unwrap();
    f.harness.reopen_finding(&id, "still asleep").await.unwrap();
    let finding = f.harness.watch_status().await.unwrap().findings.remove(0);
    assert!(
        finding.summary.ends_with("still asleep") && !finding.summary.contains("was asleep"),
        "{}",
        finding.summary
    );

    f.harness.dismiss_finding(&id).await.unwrap();
    assert!(
        f.harness.start_finding(&id).await.is_err(),
        "dismissed is final"
    );
    assert!(f.harness.dismiss_finding("no-such").await.is_err());

    // A fresh engine on the same project reads the same inbox.
    let state = harness_core::watch::WatchState::load(&f.root);
    assert_eq!(state.findings[0].state, FindingState::Dismissed);
    assert_eq!(harness_core::watch::waiting(&state), 0);
}

#[tokio::test]
async fn the_one_head_agent_reaches_a_project_by_name_and_its_work_stays_there() {
    let home = fixture().await;
    let shop = fixture().await;
    let directory = harness_core::directory::Directory::new();
    home.harness.set_directory(directory.clone()).await;
    let shop_root = shop.root.join("shop");
    directory
        .insert(shop_root.clone(), Arc::clone(&shop.harness))
        .await;

    let found = home
        .harness
        .directory()
        .await
        .expect("home holds the directory")
        .find("Shop")
        .await
        .expect("found by name, any case");
    assert!(Arc::ptr_eq(&found.harness, &shop.harness));
    assert!(directory
        .find(&shop_root.display().to_string())
        .await
        .is_some());
    assert!(directory.find("elsewhere").await.is_none());

    // Work handed to it runs in that project's engine, not home's.
    let record = found
        .harness
        .delegate("local_builder", "WRITE:hello.txt:hi", vec![])
        .await
        .unwrap();
    assert!(shop.harness.worker(&record.id).await.is_some());
    assert!(home.harness.worker(&record.id).await.is_none());
    assert_eq!(directory.summaries().await[0].name, "shop");

    directory.remove(&shop_root).await;
    assert!(directory.names().await.is_empty());
}

/// From the Mac test run: finished work sat on its branch until the head agent remembered
/// to propose it, and its first try failed for leaving the project out.
#[tokio::test]
async fn background_work_is_proposed_for_review_when_it_finishes() {
    let mut f = fixture().await;
    let id = f
        .harness
        .delegate_async("local_builder", "WRITE:auto.txt:a", vec![])
        .await
        .unwrap();
    finished(&f, &id).await;
    eventually("waiting for review without anyone asking", || async {
        f.harness
            .pending_merges()
            .await
            .iter()
            .any(|(w, _)| w == &id)
    })
    .await;

    // Proposing it again is harmless, and it is put in front of the person once.
    f.harness.request_merge(&id).await.unwrap();
    let requests = drain(&mut f.events)
        .into_iter()
        .filter(|e| matches!(e, HarnessEvent::MergeRequested { worker_id, .. } if worker_id == &id))
        .count();
    assert_eq!(requests, 1);

    // Thrown away, it can't be proposed again.
    f.harness.reject_merge(&id).await.unwrap();
    let err = f.harness.request_merge(&id).await.unwrap_err();
    assert!(err.to_string().contains("discarded"), "{err}");
}

/// From the Mac test run: three short questions on a resumed 150k-token conversation
/// cost about 1.6M tokens. Past the limit the head agent starts fresh, with a recap.
#[tokio::test]
async fn a_head_conversation_too_large_to_carry_starts_fresh_with_a_recap() {
    let f = fixture().await;
    let harness = &f.harness;
    let run = "orchestrator-s1";
    harness.register_orchestrator(run, None).await;
    harness
        .record_head_event(HarnessEvent::UserMessage {
            run_id: run.into(),
            text: "which projects do I have open?".into(),
            attachments: vec![],
        })
        .await;
    for event in [
        HarnessEvent::SessionStarted {
            run_id: run.into(),
            backend_session_id: Some("backend-1".into()),
            provider: None,
            model: None,
            tools: vec![],
            mcp_servers: vec![],
            mcp_failed: vec![],
        },
        HarnessEvent::AssistantText {
            run_id: run.into(),
            text: "You have shop open.".into(),
            partial: false,
        },
        HarnessEvent::ContextSize {
            run_id: run.into(),
            tokens: 20_000,
        },
    ] {
        harness.note_event(&event).await;
    }
    // Mid-turn, nothing is swapped out, whatever the size.
    assert!(!harness.head_needs_fresh_start().await);
    harness
        .note_event(&HarnessEvent::RunFinished {
            run_id: run.into(),
            text: String::new(),
            usage: Default::default(),
            cost_usd: None,
            is_error: false,
        })
        .await;

    // Small: carried on as it is.
    assert!(!harness.head_needs_fresh_start().await);
    let resume = harness.resumable_backend_session().await.unwrap();
    assert_eq!(resume.as_deref(), Some("backend-1"));
    assert_eq!(
        harness.head_start(resume).await,
        (Some("backend-1".into()), None)
    );

    // Large: set aside, and the next start is fresh with what was said.
    harness
        .note_event(&HarnessEvent::ContextSize {
            run_id: run.into(),
            tokens: 150_000,
        })
        .await;
    assert!(harness.head_needs_fresh_start().await);
    let (resume, recap) = harness.head_start(Some("backend-1".into())).await;
    assert_eq!(resume, None);
    let recap = recap.expect("a recap");
    assert!(recap.contains("which projects do I have open?"), "{recap}");
    assert!(recap.contains("You have shop open."), "{recap}");
    assert_eq!(harness.resumable_backend_session().await.unwrap(), None);
    assert!(!harness.head_needs_fresh_start().await);
}

// ------------------------------------------------------------- automatic fix rounds

/// Events until the worker's `n`th verification finishes.
async fn nth_verification(
    f: &mut Fixture,
    worker_id: &str,
    n: usize,
) -> (Vec<HarnessEvent>, VerificationReport) {
    let mut all = Vec::new();
    for _ in 0..n {
        let (seen, report) = verification_of(f, worker_id).await;
        all.extend(seen);
        if all
            .iter()
            .filter(|e| matches!(e, HarnessEvent::VerificationFinished { .. }))
            .count()
            == n
        {
            return (all, report);
        }
    }
    unreachable!()
}

#[tokio::test]
async fn a_failed_check_goes_back_to_the_worker_before_the_person_sees_it() {
    // Fails the first time (only marks that it tried), passes once sent back.
    let mut f = fixture_with(&with_verify("commands = [\"test -f ok.txt\"]")).await;
    let record = f
        .harness
        .delegate(
            "local_builder",
            "MOCK-SH:if [ -f tried ]; then echo ok > ok.txt; else touch tried; fi",
            vec![],
        )
        .await
        .unwrap();
    f.harness.request_merge(&record.id).await.unwrap();

    let (events, report) = nth_verification(&mut f, &record.id, 2).await;
    let revising: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            HarnessEvent::WorkerRevising {
                by,
                feedback,
                revision,
                ..
            } => Some((*by, feedback.clone(), *revision)),
            _ => None,
        })
        .collect();
    assert_eq!(revising.len(), 1, "{revising:?}");
    let (by, feedback, revision) = &revising[0];
    assert_eq!(*by, harness_core::event::RevisedBy::Checks);
    assert_eq!(*revision, 1);
    assert!(feedback.contains("`test -f ok.txt`"), "{feedback}");
    assert!(feedback.contains("round 1 of 2"), "{feedback}");

    assert!(report.verified);
    assert_eq!(report.risk, Risk::Low, "{:?}", report.reasons);
    assert_eq!(f.harness.auto_fix_rounds(&record.id).await, 1);
    assert!(!f.harness.auto_fixing(&record.id).await);
    // Waiting for the person now, fixed.
    f.harness.approve_merge(&record.id).await.unwrap();
    assert!(f.root.join("ok.txt").exists());
}

#[tokio::test]
async fn automatic_rounds_stop_at_the_limit_and_say_so() {
    let mut f = fixture_with(&with_verify("commands = [\"exit 1\"]\nfix_rounds = 1")).await;
    let record = f
        .harness
        .delegate("local_builder", "MOCK-SH:echo x >> a.txt", vec![])
        .await
        .unwrap();
    f.harness.request_merge(&record.id).await.unwrap();

    let (_, report) = nth_verification(&mut f, &record.id, 2).await;
    assert_eq!(report.risk, Risk::High);
    assert!(
        report.reasons[0].contains("sent back 1 time automatically"),
        "{:?}",
        report.reasons
    );
    // No third pass: it waits for the person.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!drain(&mut f.events)
        .iter()
        .any(|e| matches!(e, HarnessEvent::WorkerRevising { .. })));
    assert_eq!(f.harness.auto_fix_rounds(&record.id).await, 1);
    // The head agent may still send it back itself.
    f.harness
        .revise_from_head(&record.id, "try a different approach")
        .await
        .unwrap();
}

#[tokio::test]
async fn with_no_fix_rounds_a_failure_goes_straight_to_the_person() {
    let mut f = fixture_with(&with_verify("commands = [\"exit 1\"]\nfix_rounds = 0")).await;
    let record = f
        .harness
        .delegate("local_builder", "WRITE:a.txt:one", vec![])
        .await
        .unwrap();
    f.harness.request_merge(&record.id).await.unwrap();
    let (_, report) = verification_of(&mut f, &record.id).await;
    assert!(!report.reasons[0].contains("automatically"));
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!drain(&mut f.events)
        .iter()
        .any(|e| matches!(e, HarnessEvent::WorkerRevising { .. })));
    assert!(f
        .harness
        .verification_line(&record.id)
        .await
        .unwrap()
        .starts_with("high risk"));
}

// ------------------------------------------------------------------- supervisor

/// Events until the worker has finished `n` times (its first run, then each pass).
async fn nth_finish(f: &mut Fixture, worker_id: &str, n: usize) -> Vec<HarnessEvent> {
    let mut seen = Vec::new();
    let mut finished = 0;
    while finished < n {
        let event = tokio::time::timeout(std::time::Duration::from_secs(30), f.events.recv())
            .await
            .expect("the worker did not finish in time")
            .expect("event stream closed");
        if matches!(&event, HarnessEvent::WorkerFinished { worker_id: id, .. } if id == worker_id) {
            finished += 1;
        }
        seen.push(event);
    }
    seen
}

fn supervisor_roles(limits: &str) -> String {
    format!("{ROLES}\n[limits]\n{limits}\n")
}

fn revised_by_supervisor(events: &[HarnessEvent]) -> usize {
    events
        .iter()
        .filter(|e| {
            matches!(
                e,
                HarnessEvent::WorkerRevising {
                    by: harness_core::event::RevisedBy::Supervisor,
                    ..
                }
            )
        })
        .count()
}

#[tokio::test]
async fn a_worker_that_goes_quiet_is_stopped_and_given_one_more_go() {
    let mut f = fixture_with(&supervisor_roles("stall_secs = 1")).await;
    let harness = Arc::clone(&f.harness);
    let first = tokio::spawn(async move {
        harness
            .delegate("local_builder", "SLOW:a.txt:partial", vec![])
            .await
            .unwrap()
    });
    let id = first_worker(&mut f).await;
    let events = nth_finish(&mut f, &id, 2).await;
    let record = first.await.unwrap();
    assert!(record.is_error);
    assert!(record.summary.contains("no progress"), "{}", record.summary);
    assert!(record.summary.contains("one more go"), "{}", record.summary);
    assert_eq!(revised_by_supervisor(&events), 1);
    // The second go hung too: stopped again, and left at that.
    let after = f.harness.worker(&record.id).await.unwrap();
    assert!(after.summary.contains("no progress"), "{}", after.summary);
    assert!(!after.summary.contains("one more go"));
    assert!(after.diff.unwrap().files.contains(&"a.txt".to_string()));
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(revised_by_supervisor(&drain(&mut f.events)), 0);
}

/// The id of the next worker to spawn.
async fn first_worker(f: &mut Fixture) -> String {
    loop {
        let event = tokio::time::timeout(std::time::Duration::from_secs(10), f.events.recv())
            .await
            .unwrap()
            .unwrap();
        if let HarnessEvent::WorkerSpawned { worker_id, .. } = event {
            return worker_id;
        }
    }
}

#[tokio::test]
async fn a_provider_failure_is_retried_and_the_retry_can_succeed() {
    let mut f = fixture_with(&supervisor_roles("retry_after_secs = 0")).await;
    let record = f
        .harness
        .delegate(
            "local_builder",
            "MOCK-SH:if [ -f tried ]; then echo ok > ok.txt; else touch tried; exit 1; fi # API Error: 529 overloaded",
            vec![],
        )
        .await
        .unwrap();
    assert!(record.is_error);
    assert!(record.summary.contains("one more go"), "{}", record.summary);
    let events = nth_finish(&mut f, &record.id, 2).await;
    assert_eq!(revised_by_supervisor(&events), 1);
    let after = f.harness.worker(&record.id).await.unwrap();
    assert!(!after.is_error, "{}", after.summary);
    assert!(after.diff.unwrap().files.contains(&"ok.txt".to_string()));
    assert!(
        f.harness.take_reportable(&record.id).await,
        "the head agent hears how the second go ended"
    );
}

#[tokio::test]
async fn a_worker_that_failed_on_its_own_account_is_not_retried() {
    let mut f = fixture_with(&supervisor_roles("retry_after_secs = 0")).await;
    let record = f
        .harness
        .delegate("local_builder", "FAIL:3 tests failed", vec![])
        .await
        .unwrap();
    assert!(record.is_error);
    assert!(!record.summary.contains("one more go"));
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(revised_by_supervisor(&drain(&mut f.events)), 0);
}

// ------------------------------------------------------------------- rigor levels

use harness_core::rigor::Rigor;

#[tokio::test]
async fn a_quick_change_skips_the_review_when_commands_check_it() {
    let url = review_server(&[(
        "quick",
        r#"{"risk_level": "high", "summary": "should never be asked", "findings": []}"#,
    )])
    .await;
    let roles = with_reviewers(&url).replace(
        "[verify]\n",
        "[verify]\ncommands = [\"true\"]\nfix_rounds = 0\n",
    );
    let mut f = fixture_with(&roles).await;
    // Prose only: quick without being asked.
    let record = f
        .harness
        .delegate("local_builder", "WRITE:notes.md:hello", vec![])
        .await
        .unwrap();
    f.harness.request_merge(&record.id).await.unwrap();
    let (_, report) = verification_of(&mut f, &record.id).await;
    assert_eq!(report.rigor, Some(Rigor::Quick));
    assert_eq!(report.rigor_reason.as_deref(), Some("prose only"));
    let review = report
        .checks
        .iter()
        .find(|c| c.kind == CheckKind::Review)
        .unwrap();
    assert_eq!(review.status, CheckStatus::Skipped, "{review:?}");
    assert!(report.verified, "the command still checked it");
    assert_eq!(report.risk, Risk::Low);
}

#[tokio::test]
async fn a_thorough_change_always_gets_the_second_opinion_and_its_worker_is_told() {
    let url = review_server(&[
        (
            "quick",
            r#"{"risk_level": "low", "summary": "trivial", "findings": []}"#,
        ),
        (
            "careful",
            r#"{"risk_level": "low", "summary": "fine on a closer look", "findings": []}"#,
        ),
    ])
    .await;
    let mut f = fixture_with(&with_reviewers(&url)).await;
    let record = f
        .harness
        .delegate_with(
            "local_builder",
            "WRITE:src/lib.rs:fn a() {}",
            vec![],
            Some(Rigor::Thorough),
        )
        .await
        .unwrap();
    assert!(record.task.contains("particular care"), "{}", record.task);
    f.harness.request_merge(&record.id).await.unwrap();
    let (_, report) = verification_of(&mut f, &record.id).await;
    assert_eq!(report.rigor, Some(Rigor::Thorough));
    assert_eq!(
        report
            .checks
            .iter()
            .filter(|c| c.kind == CheckKind::Review)
            .count(),
        2,
        "thorough: the second reviewer looks even after a clean first review"
    );
}

#[tokio::test]
async fn a_sensitive_change_asked_for_as_quick_is_checked_thoroughly() {
    let mut f = fixture_with(&with_verify("commands = [\"true\"]")).await;
    let record = f
        .harness
        .delegate_with(
            "local_builder",
            "WRITE:db/migrations/1.sql:drop table users;",
            vec![],
            Some(Rigor::Quick),
        )
        .await
        .unwrap();
    assert!(record.task.contains("keep it minimal"));
    f.harness.request_merge(&record.id).await.unwrap();
    let (_, report) = verification_of(&mut f, &record.id).await;
    assert_eq!(report.rigor, Some(Rigor::Thorough));
    assert!(
        report
            .rigor_reason
            .as_deref()
            .unwrap()
            .starts_with("raised"),
        "{:?}",
        report.rigor_reason
    );
}

#[tokio::test]
async fn a_thorough_change_gets_more_fix_rounds_and_a_quick_one_fewer() {
    for (rigor, file, rounds) in [
        (Rigor::Thorough, "src/lib.rs", 3),
        (Rigor::Quick, "notes.md", 1),
    ] {
        let mut f = fixture_with(&with_verify("commands = [\"exit 1\"]")).await;
        let record = f
            .harness
            .delegate_with(
                "local_builder",
                &format!("MOCK-SH:mkdir -p src; echo x >> {file}"),
                vec![],
                Some(rigor),
            )
            .await
            .unwrap();
        f.harness.request_merge(&record.id).await.unwrap();
        let (_, report) = nth_verification(&mut f, &record.id, rounds as usize + 1).await;
        assert_eq!(f.harness.auto_fix_rounds(&record.id).await, rounds);
        assert!(
            report.reasons[0].contains(&format!("sent back {rounds} time")),
            "{rigor:?}: {:?}",
            report.reasons
        );
    }
}

#[tokio::test]
async fn fix_rounds_stop_when_the_fixes_balloon_the_change() {
    let mut f = fixture_with(&with_verify("commands = [\"exit 1\"]\nfix_rounds = 3")).await;
    // The first pass writes 100 lines; the fix adds 2000.
    let record = f
        .harness
        .delegate(
            "local_builder",
            "MOCK-SH:if [ -f big.txt ]; then seq 2000 >> big.txt; else seq 100 > big.txt; fi",
            vec![],
        )
        .await
        .unwrap();
    f.harness.request_merge(&record.id).await.unwrap();
    let (_, report) = nth_verification(&mut f, &record.id, 2).await;
    assert!(
        report.reasons[0].contains("grew the change from 100 to 2100 lines"),
        "{:?}",
        report.reasons
    );
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!drain(&mut f.events)
        .iter()
        .any(|e| matches!(e, HarnessEvent::WorkerRevising { .. })));
    assert_eq!(f.harness.auto_fix_rounds(&record.id).await, 1);
}

// ------------------------------------------------------------------- proof

/// A stand-in for Chrome: writes a tiny PNG wherever `--screenshot=` asks.
fn fake_browser(dir: &std::path::Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("fake-chrome");
    std::fs::write(
        &path,
        "#!/bin/sh\nfor a in \"$@\"; do case \"$a\" in --screenshot=*) printf '\\211PNG\\r\\n\\032\\n0000' > \"${a#--screenshot=}\";; esac; done\n",
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[tokio::test]
async fn a_front_end_change_comes_with_screenshots_before_and_after() {
    let browser_dir = tempfile::tempdir().unwrap();
    std::env::set_var("MERIDIAN_CHROME", fake_browser(browser_dir.path()));
    // Not `python3 -m http.server`: it looks up its own host name before it listens, which
    // can take many seconds on a Mac.
    let server = browser_dir.path().join("serve.py");
    std::fs::write(
        &server,
        "import http.server, socketserver, sys\n\
         socketserver.TCPServer.allow_reuse_address = True\n\
         socketserver.TCPServer(('127.0.0.1', int(sys.argv[1])), http.server.SimpleHTTPRequestHandler).serve_forever()\n",
    )
    .unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut f = fixture_with(&format!(
        "{ROLES}\n[verify]\nfix_rounds = 0\n[verify.preview]\nserve = \"python3 {} {{port}}\"\nport = {port}\nready_secs = 20\n",
        server.display()
    ))
    .await;
    let record = f
        .harness
        .delegate("local_builder", "WRITE:index.html:<h1>hi</h1>", vec![])
        .await
        .unwrap();
    f.harness.request_merge(&record.id).await.unwrap();
    let (_, report) = verification_of(&mut f, &record.id).await;
    let proof = report
        .checks
        .iter()
        .find(|c| c.kind == CheckKind::Proof)
        .expect("a screenshots check");
    assert_eq!(proof.status, CheckStatus::Passed, "{proof:?}");
    assert_eq!(proof.summary, "1 page before and after");
    let whens: Vec<&str> = report.shots.iter().map(|s| s.when.as_str()).collect();
    assert_eq!(whens, ["before", "after"]);
    for shot in &report.shots {
        assert!(std::path::Path::new(&shot.path).is_file(), "{shot:?}");
        assert!(shot.path.contains(".harness/screenshots"));
    }
    // Proof is evidence, not a verdict: nothing else ran, so it is still unverified.
    assert!(!report.verified);
    // The before checkout is gone.
    assert!(!f
        .root
        .join(".harness/worktrees")
        .join(format!("{}-before", record.id))
        .exists());
}

#[tokio::test]
async fn an_engine_only_change_takes_no_screenshots() {
    let mut f = fixture_with(&format!(
        "{ROLES}\n[verify]\ncommands = [\"true\"]\nfix_rounds = 0\n[verify.preview]\nserve = \"sleep 30\"\n"
    ))
    .await;
    let record = f
        .harness
        .delegate("local_builder", "WRITE:src/lib.rs:fn a() {}", vec![])
        .await
        .unwrap();
    f.harness.request_merge(&record.id).await.unwrap();
    let (_, report) = verification_of(&mut f, &record.id).await;
    assert!(!report.checks.iter().any(|c| c.kind == CheckKind::Proof));
    assert!(report.shots.is_empty());
}

fn with_vendors(url: &str, verify: &str) -> String {
    format!(
        "{ROLES}
[roles.writer]
provider = \"mock\"
isolation = \"worktree\"
provider_opts = {{ vendor = \"anthropic\" }}

[roles.same]
provider = \"openai_compat\"
base_url = \"{url}\"
model = \"same\"
isolation = \"none\"
provider_opts = {{ vendor = \"anthropic\" }}

[roles.other]
provider = \"openai_compat\"
base_url = \"{url}\"
model = \"other\"
isolation = \"none\"
provider_opts = {{ vendor = \"openai\" }}

[verify]
{verify}
"
    )
}

const VENDOR_REPLIES: &[(&str, &str)] = &[
    (
        "same",
        r#"{"risk_level": "low", "summary": "looks like what I'd write", "findings": []}"#,
    ),
    (
        "other",
        r#"{"risk_level": "low", "summary": "fine, from another vendor", "findings": []}"#,
    ),
];

async fn reviewers_of(f: &mut Fixture, rigor: Option<Rigor>) -> Vec<String> {
    let record = f
        .harness
        .delegate_with("writer", "WRITE:src/lib.rs:fn a() {}", vec![], rigor)
        .await
        .unwrap();
    f.harness.request_merge(&record.id).await.unwrap();
    let (_, report) = verification_of(f, &record.id).await;
    report
        .checks
        .iter()
        .filter(|c| c.kind == CheckKind::Review)
        .map(|c| c.reviewer.clone().unwrap_or_default())
        .collect()
}

#[tokio::test]
async fn work_is_reviewed_by_another_vendor_than_wrote_it() {
    let url = review_server(VENDOR_REPLIES).await;
    let mut f = fixture_with(&with_vendors(&url, "reviewer = \"same\"")).await;
    let reviewers = reviewers_of(&mut f, None).await;
    assert_eq!(reviewers.len(), 1, "{reviewers:?}");
    assert!(reviewers[0].starts_with("other"), "{reviewers:?}");
    assert!(
        reviewers[0].contains("instead of `same`"),
        "the card says why: {reviewers:?}"
    );
}

#[tokio::test]
async fn cross_review_off_keeps_the_configured_reviewer() {
    let url = review_server(VENDOR_REPLIES).await;
    let mut f = fixture_with(&with_vendors(
        &url,
        "reviewer = \"same\"\ncross_review = false",
    ))
    .await;
    let reviewers = reviewers_of(&mut f, None).await;
    assert_eq!(reviewers.len(), 1);
    assert!(reviewers[0].starts_with("same"), "{reviewers:?}");
}

#[tokio::test]
async fn a_thorough_change_with_no_reviewer_gets_another_vendor() {
    let url = review_server(VENDOR_REPLIES).await;
    let mut f = fixture_with(&with_vendors(&url, "commands = [\"true\"]")).await;
    assert!(
        reviewers_of(&mut f, None).await.is_empty(),
        "a standard change with no reviewer is left to the commands"
    );
    let mut f = fixture_with(&with_vendors(&url, "commands = [\"true\"]")).await;
    let reviewers = reviewers_of(&mut f, Some(Rigor::Thorough)).await;
    assert_eq!(reviewers.len(), 1, "{reviewers:?}");
    assert!(reviewers[0].starts_with("other"), "{reviewers:?}");
}

/// A metric watcher reads its number each pass, fires once when it crosses its line, and
/// starts the work by itself when set to.
#[tokio::test]
async fn a_metric_that_crosses_its_line_starts_work_once() {
    use harness_core::metric_watch::MetricWatch;
    use harness_core::watch::{FindingState, Mode, Source, Target, WatchConfig};
    let f = fixture_with(&ROLES.replace(
        "default_role = \"builder\"",
        "default_role = \"local_builder\"",
    ))
    .await;
    let config = WatchConfig {
        ci: Mode::Off,
        reviews: Mode::Off,
        metrics: vec![MetricWatch {
            name: "Bundle".into(),
            command: "echo size: $(cat score.txt)kb".into(),
            every_mins: 60,
            above: Some(150.0),
            below: None,
            regress_pct: None,
            better: harness_core::night::Direction::Lower,
            task: "WRITE:fixed.txt:smaller".into(),
            to: Target::Build,
            mode: Mode::Auto,
            timeout_secs: 30,
        }],
        ..WatchConfig::default()
    };
    f.harness.save_watch_config(&config).await.unwrap();

    std::fs::write(f.root.join("score.txt"), "100").unwrap();
    f.harness.watch_tick(0, true).await.unwrap();
    let status = f.harness.watch_status().await.unwrap();
    assert!(status.findings.is_empty());
    assert_eq!(status.metrics["Bundle"].readings.len(), 1);

    // Not due again for an hour unless forced.
    std::fs::write(f.root.join("score.txt"), "200").unwrap();
    f.harness.watch_tick(0, false).await.unwrap();
    assert_eq!(
        f.harness.watch_status().await.unwrap().metrics["Bundle"]
            .readings
            .len(),
        1
    );

    f.harness.watch_tick(0, true).await.unwrap();
    let status = f.harness.watch_status().await.unwrap();
    assert_eq!(status.findings.len(), 1);
    let finding = &status.findings[0];
    assert_eq!(finding.source, Source::Metric);
    assert!(
        finding.title.contains("200 is above the line of 150"),
        "{}",
        finding.title
    );
    let FindingState::Started {
        worker_id: Some(worker),
    } = &finding.state
    else {
        panic!("an auto metric starts by itself: {:?}", finding.state);
    };
    let done = finished(&f, worker).await;
    assert_eq!(done.status, WorkerStatus::Done);
    assert!(done.task.contains("100 → 200"), "{}", done.task);

    // Still over the line: the same breach, not a new finding.
    std::fs::write(f.root.join("score.txt"), "210").unwrap();
    f.harness.watch_tick(0, true).await.unwrap();
    assert_eq!(f.harness.watch_status().await.unwrap().findings.len(), 1);

    // A command that fails leaves a note, not a finding.
    std::fs::remove_file(f.root.join("score.txt")).unwrap();
    let broken = WatchConfig {
        metrics: vec![MetricWatch {
            command: "cat score.txt".into(),
            ..config.metrics[0].clone()
        }],
        ..config
    };
    f.harness.save_watch_config(&broken).await.unwrap();
    f.harness.watch_tick(0, true).await.unwrap();
    let status = f.harness.watch_status().await.unwrap();
    assert_eq!(status.findings.len(), 1);
    assert!(status.metrics["Bundle"]
        .note
        .as_deref()
        .unwrap()
        .contains("failed"));
}

// ------------------------------------------------------------- allowance routing

async fn claude_at(f: &Fixture, used: f64) {
    f.harness
        .note_event(&HarnessEvent::QuotaReport {
            run_id: "orchestrator-s1".into(),
            provider: "claude".into(),
            status: "allowed".into(),
            windows: vec![harness_core::quota::QuotaWindow {
                label: "5h".into(),
                used_percent: used,
                resets_at: Some(time::OffsetDateTime::now_utc().unix_timestamp() + 3600),
            }],
        })
        .await;
}

#[tokio::test]
async fn a_nearly_spent_subscription_sends_work_to_a_local_fallback_first() {
    let mut f = fixture().await;
    claude_at(&f, 85.0).await;
    // `builder` is Claude, falling back to a local (mock) role.
    let record = f
        .harness
        .delegate("builder", "WRITE:a.txt:hi", vec![])
        .await
        .unwrap();
    assert_eq!(record.role, "local_builder");
    assert!(!record.is_error, "{}", record.summary);
    let routed = drain(&mut f.events).into_iter().find_map(|e| match e {
        HarnessEvent::WorkerRouted {
            from, to, reason, ..
        } => Some((from, to, reason)),
        _ => None,
    });
    let (from, to, reason) = routed.expect("the move is announced");
    assert_eq!((from.as_str(), to.as_str()), ("builder", "local_builder"));
    assert!(reason.contains("85% used"), "{reason}");
}

#[tokio::test]
async fn with_room_left_or_routing_off_work_stays_on_its_role() {
    for (used, roles) in [
        (40.0, ROLES.to_string()),
        (
            95.0,
            format!("{ROLES}\n[limits]\nshift_at_window_percent = 0\n"),
        ),
    ] {
        let mut f = fixture_with(&roles).await;
        claude_at(&f, used).await;
        let record = f
            .harness
            .delegate("builder", "WRITE:a.txt:hi", vec![])
            .await
            .unwrap();
        assert_eq!(record.role, "builder", "at {used}%");
        assert!(!drain(&mut f.events)
            .iter()
            .any(|e| matches!(e, HarnessEvent::WorkerRouted { .. })));
    }
}

/// The store keys a project by its canonical path, as the app and CLI do. A temp dir
/// on macOS sits under /var, a link to /private/var, so the raw path would miss.
fn store_key(root: &std::path::Path) -> String {
    root.canonicalize()
        .unwrap_or_else(|_| root.to_path_buf())
        .display()
        .to_string()
}

// ------------------------------------------------------------------- the "done" list

use harness_core::done::{with_points, DoneStatus};

fn agreed(task: &str, points: &[&str]) -> String {
    let points: Vec<String> = points.iter().map(|p| p.to_string()).collect();
    with_points(task, &points)
}

#[tokio::test]
async fn a_point_the_reviewer_finds_missing_is_sent_back_and_shown_on_the_card() {
    // Low risk and no findings: the code is fine, it just isn't all there.
    const REPLY: &str = r#"{"risk_level": "low", "summary": "clean", "findings": [], "done": [
        {"item": 1, "met": "yes", "evidence": "notes.md says hello"},
        {"item": 2, "met": "no", "evidence": "the README has no link"}]}"#;
    let url = review_server(&[("quick", REPLY), ("careful", REPLY)]).await;
    let roles = with_reviewers(&url).replace("[verify]\n", "[verify]\nfix_rounds = 1\n");
    let mut f = fixture_with(&roles).await;
    let task = agreed(
        "MOCK-SH:echo hello >> notes.md",
        &["notes.md says hello", "the README links to it"],
    );
    let record = f
        .harness
        .delegate("local_builder", &task, vec![])
        .await
        .unwrap();
    f.harness.request_merge(&record.id).await.unwrap();

    let (seen, report) = nth_verification(&mut f, &record.id, 2).await;
    let brief = seen
        .iter()
        .find_map(|e| match e {
            HarnessEvent::WorkerRevising { feedback, .. } => Some(feedback.clone()),
            _ => None,
        })
        .expect("it went back to the worker");
    assert!(
        brief.contains("\"the README links to it\": the README has no link"),
        "{brief}"
    );
    assert!(!brief.contains("notes.md says hello"), "{brief}");

    let statuses: Vec<_> = report.done.iter().map(|d| d.status).collect();
    assert_eq!(statuses, [DoneStatus::Met, DoneStatus::Unmet]);
    assert_eq!(report.risk, Risk::Medium);
    assert!(
        report
            .reasons
            .contains(&"not done: the README links to it".to_string()),
        "{:?}",
        report.reasons
    );
    assert_eq!(
        report
            .checks
            .iter()
            .filter(|c| c.kind == CheckKind::Review)
            .count(),
        2,
        "a point said to be missing gets the second opinion"
    );
    let line = f.harness.verification_line(&record.id).await.unwrap();
    assert!(line.contains("1 of 2 done"), "{line}");
}

#[tokio::test]
async fn a_quick_change_is_reviewed_only_for_points_the_commands_leave_open() {
    const REPLY: &str = r#"{"risk_level": "low", "summary": "ok", "findings": [],
        "done": [{"item": 1, "met": "yes", "evidence": "line 1"}]}"#;
    for (point, reviewed) in [("`true` passes", false), ("it greets the reader", true)] {
        let url = review_server(&[("quick", REPLY)]).await;
        let roles = with_reviewers(&url).replace("[verify]\n", "[verify]\ncommands = [\"true\"]\n");
        let mut f = fixture_with(&roles).await;
        let task = agreed("MOCK-SH:echo hello > notes.md", &[point]);
        let record = f
            .harness
            .delegate("local_builder", &task, vec![])
            .await
            .unwrap();
        f.harness.request_merge(&record.id).await.unwrap();
        let (_, report) = verification_of(&mut f, &record.id).await;
        assert_eq!(report.rigor, Some(Rigor::Quick));
        assert_eq!(report.done.len(), 1);
        assert_eq!(report.done[0].status, DoneStatus::Met, "{point}");
        let ran = report
            .checks
            .iter()
            .any(|c| c.kind == CheckKind::Review && c.status == CheckStatus::Passed);
        assert_eq!(ran, reviewed, "{point}");
    }
}

#[tokio::test]
async fn with_no_reviewer_a_point_is_shown_as_not_checked() {
    let mut f = fixture_with(&with_verify("commands = [\"true\"]")).await;
    let task = agreed("MOCK-SH:echo hi > a.txt", &["it says hi"]);
    let record = f
        .harness
        .delegate("local_builder", &task, vec![])
        .await
        .unwrap();
    f.harness.request_merge(&record.id).await.unwrap();
    let (_, report) = verification_of(&mut f, &record.id).await;
    assert_eq!(report.done[0].status, DoneStatus::Unchecked);
    assert!(
        report
            .reasons
            .contains(&"1 of 1 \"done\" points not confirmed".to_string()),
        "{:?}",
        report.reasons
    );
}

#[tokio::test]
async fn a_plan_step_carries_its_points_to_its_worker() {
    let f = fixture_with(&with_verify("commands = [\"true\"]")).await;
    let mut step = plan_step("a", "MOCK-SH:echo a > a.md", &[]);
    step.done_when = vec!["a.md exists".into()];
    let plan = f
        .harness
        .propose_plan("Notes", "", vec![step])
        .await
        .unwrap();
    f.harness.run_plan(&plan.id, None).await.unwrap();
    let plan = plan_until(&f, &plan.id, |p| p.steps[0].state == StepState::Review).await;
    let worker = plan.steps[0].worker_id.clone().unwrap();
    let task = f.harness.worker(&worker).await.unwrap().task;
    assert!(task.ends_with("Done when:\n- a.md exists"), "{task}");
}

// ------------------------------------------------------- the model for the task

/// `ROLES` with the mock builder naming a model for each difficulty.
fn tiered() -> String {
    ROLES.replace(
        "[roles.local_builder]\nprovider = \"mock\"\n",
        "[roles.local_builder]\nprovider = \"mock\"\nmodel = \"mid\"\neasy_model = \"small\"\n\
         hard_model = \"big\"\n",
    )
}

fn spawned_on(events: &[HarnessEvent]) -> Vec<(Option<String>, Option<String>)> {
    events
        .iter()
        .filter_map(|e| match e {
            HarnessEvent::WorkerSpawned {
                model,
                model_reason,
                ..
            } => Some((model.clone(), model_reason.clone())),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_worker_runs_on_the_model_its_task_calls_for() {
    let mut f = fixture_with(&tiered()).await;
    for (task, expected) in [
        ("WRITE:a.txt:fix the typo in the heading", "small"),
        ("WRITE:b.txt:add an export button", "mid"),
        (
            "WRITE:c.txt:find the root cause of the intermittent sync failure",
            "big",
        ),
        (
            "WRITE:d.txt:add an export button\n\nDifficulty: hard",
            "big",
        ),
    ] {
        f.harness
            .delegate("local_builder", task, vec![])
            .await
            .unwrap();
        let spawned = spawned_on(&drain(&mut f.events));
        let (model, reason) = &spawned[0];
        assert_eq!(model.as_deref(), Some(expected), "{task}");
        assert_eq!(reason.is_some(), expected != "mid", "{task}");
    }
}

#[tokio::test]
async fn thorough_work_never_gets_the_lighter_model_and_off_means_off() {
    use harness_core::rigor::Rigor;
    let task = "WRITE:a.txt:fix the typo in the heading";
    let mut f = fixture_with(&tiered()).await;
    f.harness
        .delegate_with("local_builder", task, vec![], Some(Rigor::Thorough))
        .await
        .unwrap();
    assert_eq!(
        spawned_on(&drain(&mut f.events))[0].0.as_deref(),
        Some("mid")
    );

    let off = format!("{}\n[limits]\nmatch_difficulty = false\n", tiered());
    let mut f = fixture_with(&off).await;
    f.harness
        .delegate("local_builder", task, vec![])
        .await
        .unwrap();
    assert_eq!(
        spawned_on(&drain(&mut f.events))[0],
        (Some("mid".into()), None)
    );
}

#[tokio::test]
async fn work_that_keeps_failing_its_checks_moves_up_a_model() {
    let roles = format!(
        "{}\n[verify]\ncommands = [\"exit 1\"]\nfix_rounds = 2\n",
        tiered()
    );
    let models = |events: &[HarnessEvent]| -> Vec<Option<String>> {
        events
            .iter()
            .filter_map(|e| match e {
                HarnessEvent::WorkerRevising { model, .. } => Some(model.clone()),
                _ => None,
            })
            .collect()
    };
    // Code, not prose: a prose change is checked as quick and gets one round.
    for (task, expected) in [
        // Easy work is only ever tried once on the lighter model.
        ("WRITE:a.rs:fix the typo in the heading", ["mid", "big"]),
        ("WRITE:a.rs:add an export button", ["mid", "big"]),
    ] {
        let mut f = fixture_with(&roles).await;
        let record = f
            .harness
            .delegate("local_builder", task, vec![])
            .await
            .unwrap();
        f.harness.propose_finished(&record).await;
        let mut seen = Vec::new();
        let deadline = std::time::Instant::now() + PATIENCE;
        while models(&seen).len() < 2 {
            assert!(std::time::Instant::now() < deadline, "{:?}", models(&seen));
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            seen.extend(drain(&mut f.events));
        }
        let expected: Vec<_> = expected.iter().map(|m| Some(m.to_string())).collect();
        assert_eq!(models(&seen), expected, "{task}");
    }
}

#[tokio::test]
async fn hard_work_is_not_handed_to_a_local_model_when_the_window_fills() {
    let task = "WRITE:a.txt:find the root cause of the intermittent sync failure";
    // Stopped before it would run the real CLI: only where it goes matters here.
    let mut f = fixture().await;
    claude_at(&f, 85.0).await;
    let id = f
        .harness
        .delegate_async("builder", task, vec![])
        .await
        .unwrap();
    let mut seen = Vec::new();
    let deadline = std::time::Instant::now() + PATIENCE;
    while spawned_on(&seen).is_empty() {
        assert!(std::time::Instant::now() < deadline, "never started");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        seen.extend(drain(&mut f.events));
    }
    f.harness.cancel_worker(&id).await;
    assert!(!seen
        .iter()
        .any(|e| matches!(e, HarnessEvent::WorkerRouted { .. })));
    // Nor on the stronger model, with so little left.
    assert_eq!(spawned_on(&seen)[0].0.as_deref(), Some("sonnet"));
}

#[tokio::test]
async fn a_native_subagent_gets_its_model_from_the_hook_and_its_card_says_so() {
    let mut f = fixture().await;
    std::fs::write(f.root.join("roles.toml"), ROLES).unwrap();
    let call = |id: &str, input: serde_json::Value| {
        serde_json::json!({
            "cwd": f.root, "tool_name": "Agent", "tool_use_id": id, "tool_input": input,
        })
        .to_string()
    };
    let answer = |out: Option<String>| -> serde_json::Value {
        serde_json::from_str::<serde_json::Value>(&out.unwrap()).unwrap()["hookSpecificOutput"]
            .clone()
    };
    let hook = |id: &str, input| harness_core::hooks::pre_tool_use(&call(id, input));

    let easy = serde_json::json!({
        "subagent_type": "builder", "description": "Fix typo",
        "prompt": "Fix the typo in the heading.", "run_in_background": true,
    });
    let out = answer(hook("toolu_easy", easy.clone()));
    // The rest of the call is untouched, and no permission is granted with it.
    let mut expected = easy;
    expected["model"] = "haiku".into();
    assert_eq!(out["updatedInput"], expected);
    assert!(out.get("permissionDecision").is_none());

    let hard = serde_json::json!({
        "subagent_type": "builder", "description": "Sync",
        "prompt": "Find the root cause of the intermittent sync failure.",
    });
    assert_eq!(
        answer(hook("toolu_hard", hard.clone()))["updatedInput"]["model"],
        "opus"
    );
    // With the window nearly spent, which the engine tells the hook, it stays put.
    claude_at(&f, 85.0).await;
    assert_eq!(hook("toolu_spent", hard), None);
    // A model the head agent named itself stands.
    let named = serde_json::json!({
        "subagent_type": "builder", "model": "opus", "prompt": "Fix the typo in the heading.",
    });
    assert_eq!(hook("toolu_named", named), None);

    let mut start = Vec::new();
    for (task, id) in [("t1", "toolu_easy"), ("t2", "toolu_named"), ("t3", "none")] {
        f.harness
            .note_event(&HarnessEvent::SubagentStarted {
                run_id: "orchestrator-s1".into(),
                task_id: task.into(),
                tool_use_id: id.into(),
                subagent_type: "builder".into(),
                description: "Fix typo".into(),
                done_when: vec![],
            })
            .await;
        start.push(spawned_on(&drain(&mut f.events)).remove(0));
    }
    assert_eq!(start[0].0.as_deref(), Some("haiku"));
    assert!(start[0].1.as_deref().unwrap().starts_with("easy"));
    assert_eq!(start[1].0.as_deref(), Some("opus"));
    assert_eq!(start[2], (Some("sonnet".into()), None));
}
