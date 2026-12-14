//! `harness-cli eval`, offline: the task set's own soundness, and the runner's mechanics
//! (seeding, the head agent's loop, landing, time limits, checks, scoring, results and
//! comparison) against the mock fleet and a stand-in `claude`. Nothing here reaches a
//! model or the network; the mock never solves a real task, and that is expected.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const ROLES: &str = r#"
default_role = "builder"

[roles.builder]
provider = "mock"
isolation = "worktree"
tools = ["Read", "Write"]
"#;

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

/// A scratch home, fleet and task folder, so nothing touches the real ones.
struct Scratch {
    dir: tempfile::TempDir,
}

impl Scratch {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("home")).unwrap();
        std::fs::write(dir.path().join("roles.toml"), ROLES).unwrap();
        Self { dir }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn tasks(&self) -> PathBuf {
        self.path().join("tasks")
    }

    /// A task whose seed is one README, with this prompt, time limit and check body.
    fn task(&self, id: &str, prompt: &str, limit: u64, check: &str) {
        let dir = self.tasks().join(id);
        std::fs::create_dir_all(dir.join("repo")).unwrap();
        std::fs::write(dir.join("repo/README.md"), "seed\n").unwrap();
        std::fs::write(
            dir.join("task.toml"),
            format!(
                "id = \"{id}\"\ntitle = \"{id}\"\ndifficulty = \"easy\"\ntags = [\"test\"]\n\
                 time_limit_secs = {limit}\nprompt = {prompt:?}\n"
            ),
        )
        .unwrap();
        let script = dir.join("check.sh");
        std::fs::write(&script, format!("#!/usr/bin/env bash\n{check}\n")).unwrap();
        make_executable(&script);
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_harness-cli"));
        command
            .current_dir(self.path())
            .env("HOME", self.path().join("home"))
            .env("XDG_DATA_HOME", self.path().join("home/data"))
            .env("RUST_LOG", "off")
            .env_remove("ANTHROPIC_API_KEY")
            .arg("--roles")
            .arg(self.path().join("roles.toml"))
            .arg("--extensions")
            .arg(self.path().join("home/extensions"));
        command
    }

    /// The same, with the stand-in `claude` first on PATH.
    fn command_with_fake_claude(&self) -> Command {
        let fake = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-claude-bin");
        make_executable(&fake.join("claude"));
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut paths = vec![fake];
        paths.extend(std::env::split_paths(&path));
        let mut command = self.command();
        command.env("PATH", std::env::join_paths(paths).unwrap());
        command
    }
}

fn make_executable(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(path, perms).unwrap();
    }
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn results(dir: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(dir.join("results.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn run_of<'a>(rows: &'a [serde_json::Value], task: &str, seed: u64) -> &'a serde_json::Value {
    rows.iter()
        .find(|r| r["task"] == task && r["seed"] == seed)
        .unwrap_or_else(|| panic!("no run of {task} seed {seed} in {rows:#?}"))
}

#[test]
fn every_task_is_well_formed_and_only_its_solution_passes_its_check() {
    let tasks = workspace().join("evals/tasks");
    let ids: Vec<_> = std::fs::read_dir(&tasks)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_dir())
        .collect();
    assert!(
        (12..=20).contains(&ids.len()),
        "{} tasks; keep the set between 12 and 20",
        ids.len()
    );
    for dir in &ids {
        for needed in ["task.toml", "repo", "check.sh", "solution"] {
            assert!(
                dir.join(needed).exists(),
                "{} has no {needed}",
                dir.display()
            );
        }
    }
    // Seeds each task into a git repository and runs its check twice: on the untouched
    // seed it must fail (a no-op can't pass), with the reference solution it must pass.
    let scratch = Scratch::new();
    let out = scratch
        .command()
        .args(["eval", "--validate", "--tasks"])
        .arg(&tasks)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        text(&out).contains(&format!("{} task(s) valid", ids.len())),
        "{}",
        text(&out)
    );
}

#[test]
fn validation_catches_a_check_that_passes_on_the_seed() {
    let scratch = Scratch::new();
    scratch.task("lazy", "anything", 5, "exit 0");
    let out = scratch
        .command()
        .args(["eval", "--validate", "--tasks"])
        .arg(scratch.tasks())
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        text(&out).contains("passes on the untouched seed"),
        "{}",
        text(&out)
    );
}

#[test]
fn a_worker_run_is_seeded_landed_checked_timed_and_scored() {
    let scratch = Scratch::new();
    // The mock writes the file in its worktree; it reaches the checkout only by landing.
    scratch.task(
        "writes",
        "WRITE:answer.txt:42",
        60,
        "git diff --quiet \"$EVAL_SEED_REF\" -- README.md && [ \"$(cat answer.txt)\" = 42 ]",
    );
    // Never finishes: the time limit has to stop it.
    scratch.task("slow", "SLOW:partial.txt:x", 2, "exit 0");
    // Does nothing useful, so its check fails.
    scratch.task("noop", "just think about it", 60, "[ -f done.txt ]");
    let out_dir = scratch.path().join("out");
    let out = scratch
        .command()
        .args(["eval", "--worker", "builder", "--seeds", "2", "--tasks"])
        .arg(scratch.tasks())
        .arg("--out")
        .arg(&out_dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));

    let rows = results(&out_dir);
    assert_eq!(rows.len(), 6, "{rows:#?}");
    for seed in [1, 2] {
        let writes = run_of(&rows, "writes", seed);
        assert_eq!(writes["status"], "pass", "{writes:#}");
        assert_eq!(writes["passed"], true);
        assert_eq!(writes["check_exit"], 0);
        assert_eq!(writes["mode"], "worker:builder");
        assert_eq!(writes["workers"], 1);
        assert_eq!(writes["merges_proposed"], 1);
        assert_eq!(writes["merges_landed"], 1);
        assert_eq!(writes["files_changed"], 1);
        assert_eq!(writes["tags"], serde_json::json!(["test"]));
        assert!(
            writes["tokens"]["output"].as_u64().unwrap() > 0,
            "{writes:#}"
        );

        let slow = run_of(&rows, "slow", seed);
        assert_eq!(slow["status"], "timeout", "{slow:#}");
        assert_eq!(slow["timed_out"], true);
        // The check ran and passed, but a run over its time limit never counts.
        assert_eq!(slow["check_exit"], 0);
        assert_eq!(slow["passed"], false);
        assert!(slow["wall_secs"].as_f64().unwrap() < 30.0, "{slow:#}");

        let noop = run_of(&rows, "noop", seed);
        assert_eq!(noop["status"], "fail", "{noop:#}");
        assert_eq!(noop["check_exit"], 1);
    }

    for file in [
        "summary.md",
        "summary.json",
        "config.json",
        "roles.toml",
        "runs/writes-s1/events.jsonl",
        "runs/writes-s1/diff.patch",
        "runs/writes-s1/check.log",
        "runs/writes-s1/reply.txt",
    ] {
        assert!(out_dir.join(file).is_file(), "no {file}");
    }
    let patch = std::fs::read_to_string(out_dir.join("runs/writes-s1/diff.patch")).unwrap();
    assert!(patch.contains("+42"), "{patch}");
    let summary = std::fs::read_to_string(out_dir.join("summary.md")).unwrap();
    assert!(
        summary.contains("| writes | easy | 2/2 | 100% |"),
        "{summary}"
    );
    assert!(
        summary.contains("| slow | easy | 0/2 (2 timed out) | 0% |"),
        "{summary}"
    );
    assert!(summary.contains("**2/6**"), "{summary}");
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(out_dir.join("summary.json")).unwrap())
            .unwrap();
    assert_eq!(json["runs"], 6);
    assert_eq!(json["passes"], 2);

    // Scratch repositories are cleaned up unless --keep.
    assert!(run_of(&rows, "writes", 1)["repo"].is_null());
}

#[test]
fn a_real_task_runs_against_the_mock_and_fails_its_check() {
    let scratch = Scratch::new();
    let out_dir = scratch.path().join("out");
    let out = scratch
        .command()
        .args([
            "eval",
            "--worker",
            "builder",
            "--seeds",
            "1",
            "--task",
            "py-median-even",
            "--tasks",
        ])
        .arg(workspace().join("evals/tasks"))
        .arg("--out")
        .arg(&out_dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    let rows = results(&out_dir);
    assert_eq!(rows.len(), 1);
    let run = &rows[0];
    assert_eq!(run["task"], "py-median-even");
    assert_eq!(run["difficulty"], "easy");
    assert_eq!(run["status"], "fail", "{run:#}");
    assert_ne!(run["check_exit"], 0);
    let log = std::fs::read_to_string(out_dir.join("runs/py-median-even-s1/check.log")).unwrap();
    assert!(log.contains("FAILED"), "{log}");

    let out = scratch
        .command()
        .args(["eval", "--task", "no-such-task", "--tasks"])
        .arg(workspace().join("evals/tasks"))
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        text(&out).contains("no task `no-such-task`"),
        "{}",
        text(&out)
    );
}

#[test]
fn the_head_agent_path_runs_end_to_end_against_a_stand_in_claude() {
    let scratch = Scratch::new();
    // The head delegates and waits; the change lands; the check sees it.
    scratch.task(
        "sync",
        "Please FAKE-DELEGATE:builder:WRITE:answer.txt:42",
        60,
        "[ \"$(cat answer.txt)\" = 42 ]",
    );
    // The head starts a worker in the background and ends its turn; the worker's report
    // is a second turn.
    scratch.task(
        "background",
        "FAKE-ASYNC:builder:WRITE:answer.txt:7",
        60,
        "[ \"$(cat answer.txt)\" = 7 ]",
    );
    // A question: answered, no worker. The check reads the reply and the worker count.
    scratch.task(
        "question",
        "What is in README.md?",
        60,
        "grep -q 'fake head heard' \"$EVAL_REPLY\" && [ \"$EVAL_WORKERS\" = 0 ]",
    );
    // A head agent that never answers is stopped at the time limit.
    scratch.task("hang", "FAKE-HANG", 2, "exit 0");
    // A head agent that can't work at all is an error, not a behaviour failure.
    scratch.task("signed-out", "FAKE-SIGNED-OUT", 60, "exit 0");
    let out_dir = scratch.path().join("out");
    let out = scratch
        .command_with_fake_claude()
        .args(["eval", "--seeds", "1", "--tasks"])
        .arg(scratch.tasks())
        .arg("--out")
        .arg(&out_dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    let rows = results(&out_dir);

    let sync = run_of(&rows, "sync", 1);
    assert_eq!(sync["status"], "pass", "{sync:#}");
    assert_eq!(sync["mode"], "head");
    assert_eq!(sync["head_turns"], 1);
    assert_eq!(sync["workers"], 1);
    assert_eq!(sync["merges_landed"], 1);
    // The head's usage is counted with the worker's.
    assert!(sync["cost_usd"].as_f64().unwrap() > 0.0, "{sync:#}");

    let background = run_of(&rows, "background", 1);
    assert_eq!(background["status"], "pass", "{background:#}");
    assert_eq!(background["head_turns"], 2, "{background:#}");
    let reply = std::fs::read_to_string(out_dir.join("runs/background-s1/reply.txt")).unwrap();
    assert!(reply.contains("has finished"), "{reply}");

    let question = run_of(&rows, "question", 1);
    assert_eq!(question["status"], "pass", "{question:#}");
    assert_eq!(question["workers"], 0);
    assert_eq!(question["route"], "question");

    let hang = run_of(&rows, "hang", 1);
    assert_eq!(hang["status"], "timeout", "{hang:#}");
    assert_eq!(hang["passed"], false);

    let signed_out = run_of(&rows, "signed-out", 1);
    assert_eq!(signed_out["status"], "error", "{signed_out:#}");
    assert_eq!(signed_out["passed"], false);
    assert!(
        signed_out["error"]
            .as_str()
            .unwrap()
            .contains("Please run /login"),
        "{signed_out:#}"
    );
    let summary = std::fs::read_to_string(out_dir.join("summary.md")).unwrap();
    assert!(summary.contains("1 run(s) errored"), "{summary}");
}

#[test]
fn a_report_compares_two_result_folders() {
    let scratch = Scratch::new();
    let row = |task: &str, seed: u32, passed: bool, secs: f64| {
        serde_json::json!({
            "task": task, "title": task, "difficulty": "medium", "tags": [], "seed": seed,
            "mode": "head", "status": if passed { "pass" } else { "fail" }, "passed": passed,
            "check_exit": if passed { 0 } else { 1 }, "timed_out": false, "error": null,
            "wall_secs": secs, "check_secs": 0.1, "time_limit_secs": 600, "head_turns": 1,
            "workers": 1, "worker_errors": 0, "subagents": 0, "merges_proposed": 1,
            "merges_landed": 1, "route": "build",
            "tokens": {"input": 1000, "output": 100, "cache_creation": 0, "cache_read": 0},
            "cost_usd": 0.01, "files_changed": 1, "insertions": 1, "deletions": 0,
            "started_at": "2026-12-14T00:00:00Z"
        })
        .to_string()
    };
    let old = scratch.path().join("old");
    let new = scratch.path().join("new");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::create_dir_all(&new).unwrap();
    std::fs::write(
        old.join("results.jsonl"),
        [
            row("a", 1, false, 50.0),
            row("a", 2, false, 50.0),
            row("b", 1, true, 10.0),
        ]
        .join("\n"),
    )
    .unwrap();
    std::fs::write(
        new.join("results.jsonl"),
        [
            row("a", 1, true, 40.0),
            row("a", 2, true, 40.0),
            row("b", 1, true, 10.0),
        ]
        .join("\n"),
    )
    .unwrap();
    let out = scratch
        .command()
        .args(["eval", "--report"])
        .arg(&new)
        .arg("--compare")
        .arg(&old)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    let shown = text(&out);
    assert!(shown.contains("| a | medium | 2/2 | 100% |"), "{shown}");
    assert!(
        shown.contains("| a | 0/2 (0%) | 2/2 (100%) | +100 pts | -10.0s |"),
        "{shown}"
    );
    assert!(shown.contains("33% → 100% (+67 pts)"), "{shown}");
}
