//! `harness-cli eval`: score the harness's behaviour on a frozen set of tasks.
//!
//! Each task in `evals/tasks/<id>/` is a tiny seed repository, a prompt, a time limit and
//! a `check.sh` that exits 0 when the result is right. A run copies the seed into a fresh
//! git repository, gives the prompt to the harness exactly as `chat` does (the head agent,
//! the router's hint, delegation, background reports, verification), lands whatever it
//! proposed — standing in for a person who approves everything — and runs the check.
//!
//! Every task runs several times (`--seeds`, 3 by default): a model's run-to-run noise is
//! several points of pass rate, so one run per configuration says little. Results go to
//! `evals/results/<timestamp>/` as JSONL, one line per run, with a summary beside it, and
//! `--compare` prints the change against an earlier results folder.
//!
//! `--worker ROLE` skips the head agent and hands the prompt straight to one role, as
//! `run-worker` does. With the mock fleet that is how the runner itself is tested offline.

use anyhow::{bail, Context, Result};
use harness_core::engine::Harness;
use harness_core::event::HarnessEvent;
use harness_core::orchestrator::Orchestrator;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

/// The tag the seed commit carries in every run's repository; checks diff against it.
pub const SEED_REF: &str = "eval-seed";

/// How long a check may run when its task doesn't say.
const DEFAULT_CHECK_TIMEOUT: u64 = 300;

/// Head turns per run, the first included. Each background report is a turn; a head
/// agent that keeps going past this is stopped and the run scored as it stands.
const DEFAULT_MAX_HEAD_TURNS: u32 = 12;

/// Pass-rate differences smaller than this are within run-to-run noise (published
/// harness evals see about 7 points between identical runs).
const NOISE: f64 = 0.07;

#[derive(clap::Args, Debug, Clone)]
pub struct EvalArgs {
    /// The task folders.
    #[arg(long, default_value = "evals/tasks")]
    pub tasks: PathBuf,

    /// Run only this task (its id); repeat for several.
    #[arg(long = "task")]
    pub only: Vec<String>,

    /// Runs per task. Model output varies run to run, so one is rarely enough.
    #[arg(long, default_value = "3")]
    pub seeds: u32,

    /// Where to write results. Defaults to `results/<timestamp>` beside the tasks folder.
    #[arg(long)]
    pub out: Option<PathBuf>,

    /// An earlier results folder: print how this run differs from it.
    #[arg(long)]
    pub compare: Option<PathBuf>,

    /// Summarize an existing results folder instead of running anything (with
    /// `--compare`, against another one).
    #[arg(long, value_name = "RESULTS_DIR")]
    pub report: Option<PathBuf>,

    /// Check the task set instead of running it: every task is well formed, its check
    /// fails on the untouched seed, and passes with its reference solution.
    #[arg(long)]
    pub validate: bool,

    /// Give the prompt straight to this role instead of the head agent.
    #[arg(long)]
    pub worker: Option<String>,

    /// The head agent's model.
    #[arg(long)]
    pub model: Option<String>,

    /// The head agent's own turn cap (`claude --max-turns`).
    #[arg(long, default_value = "100")]
    pub max_turns: u32,

    /// Head turns per run, counting each report of a background worker as one.
    #[arg(long, default_value_t = DEFAULT_MAX_HEAD_TURNS)]
    pub max_head_turns: u32,

    /// How the message is routed before the head agent sees it: `rules` (offline, the
    /// same every time), `model` (rules, then Haiku, as the app does), or `off`.
    #[arg(long, value_enum, default_value = "rules")]
    pub router: RouterMode,

    /// Leave proposed changes unlanded, so the check sees only what reached the checkout
    /// some other way.
    #[arg(long)]
    pub no_land: bool,

    /// Override every task's time limit, in seconds.
    #[arg(long)]
    pub time_limit: Option<u64>,

    /// Keep each run's scratch repository (its path is in the results).
    #[arg(long)]
    pub keep: bool,
}

#[derive(clap::ValueEnum, Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RouterMode {
    Off,
    Rules,
    Model,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Difficulty {
    Easy,
    Medium,
    Hard,
}

/// A task, as `task.toml` declares it.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Task {
    pub id: String,
    pub title: String,
    pub difficulty: Difficulty,
    pub prompt: String,
    pub time_limit_secs: u64,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub check_timeout_secs: Option<u64>,
    #[serde(skip)]
    pub dir: PathBuf,
}

impl Task {
    fn check_timeout(&self) -> Duration {
        Duration::from_secs(self.check_timeout_secs.unwrap_or(DEFAULT_CHECK_TIMEOUT))
    }
}

/// Every task under `dir`, sorted by id. A folder without a `task.toml` is an error, not
/// skipped: a typo should not quietly shrink the set.
pub fn load_tasks(dir: &Path) -> Result<Vec<Task>> {
    let mut tasks = Vec::new();
    let entries =
        std::fs::read_dir(dir).with_context(|| format!("reading tasks in {}", dir.display()))?;
    for entry in entries {
        let path = entry?.path();
        if !path.is_dir() {
            continue;
        }
        let file = path.join("task.toml");
        let text = std::fs::read_to_string(&file)
            .with_context(|| format!("reading {}", file.display()))?;
        let mut task: Task =
            toml::from_str(&text).with_context(|| format!("parsing {}", file.display()))?;
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if task.id != name {
            bail!(
                "{}: id `{}` does not match its folder",
                file.display(),
                task.id
            );
        }
        if task.prompt.trim().is_empty() {
            bail!("{}: empty prompt", file.display());
        }
        if task.time_limit_secs == 0 {
            bail!("{}: time_limit_secs must be above 0", file.display());
        }
        task.dir = path;
        tasks.push(task);
    }
    tasks.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(tasks)
}

// ------------------------------------------------------------------ results

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Tokens {
    pub input: u64,
    pub output: u64,
    pub cache_creation: u64,
    pub cache_read: u64,
}

impl Tokens {
    pub fn total(&self) -> u64 {
        self.input + self.output + self.cache_creation + self.cache_read
    }
}

/// One run of one task, as a line of `results.jsonl`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunRecord {
    pub task: String,
    pub title: String,
    pub difficulty: Difficulty,
    #[serde(default)]
    pub tags: Vec<String>,
    pub seed: u32,
    /// `head`, or `worker:<role>`.
    pub mode: String,
    /// `pass`, `fail`, `timeout` or `error`.
    pub status: String,
    pub passed: bool,
    /// The check's exit code; `None` when it was killed or could not start.
    pub check_exit: Option<i32>,
    pub timed_out: bool,
    pub error: Option<String>,
    pub wall_secs: f64,
    pub check_secs: f64,
    pub time_limit_secs: u64,
    pub head_turns: u32,
    pub workers: u32,
    pub worker_errors: u32,
    /// Claude Code's own subagents the head agent started (a native role is also a worker).
    pub subagents: u32,
    pub merges_proposed: u32,
    pub merges_landed: u32,
    /// The router's lane for the prompt, when it gave one.
    pub route: Option<String>,
    pub tokens: Tokens,
    pub cost_usd: f64,
    pub files_changed: u32,
    pub insertions: u32,
    pub deletions: u32,
    pub started_at: String,
    /// The scratch repository, when kept.
    #[serde(default)]
    pub repo: Option<String>,
}

// ------------------------------------------------------------------ entry

pub async fn run(cli: &crate::Cli, args: &EvalArgs) -> Result<()> {
    if let Some(dir) = &args.report {
        let records = read_results(dir)?;
        print!("{}", summary_markdown(&records));
        if let Some(old) = &args.compare {
            print!("\n{}", compare_markdown(&read_results(old)?, &records));
        }
        return Ok(());
    }

    let mut tasks = load_tasks(&args.tasks)?;
    if !args.only.is_empty() {
        for id in &args.only {
            if !tasks.iter().any(|t| &t.id == id) {
                bail!("no task `{id}` in {}", args.tasks.display());
            }
        }
        tasks.retain(|t| args.only.contains(&t.id));
    }

    if args.validate {
        return validate(&tasks).await;
    }
    if args.seeds == 0 {
        bail!("--seeds must be at least 1");
    }

    let out = match &args.out {
        Some(out) => out.clone(),
        None => args
            .tasks
            .parent()
            .unwrap_or(Path::new("."))
            .join("results")
            .join(stamp()),
    };
    std::fs::create_dir_all(out.join("runs"))
        .with_context(|| format!("creating {}", out.display()))?;
    write_config(cli, args, &tasks, &out)?;

    let total = tasks.len() as u32 * args.seeds;
    println!(
        "{} task(s) × {} seed(s) = {total} run(s) → {}",
        tasks.len(),
        args.seeds,
        out.display()
    );
    let mut jsonl = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(out.join("results.jsonl"))?;
    let mut records = Vec::new();
    let mut n = 0;
    // Seed-major: a run cut short still has every task at least once.
    for seed in 1..=args.seeds {
        for task in &tasks {
            n += 1;
            let record = run_one(cli, args, task, seed, &out).await;
            println!(
                "[{n}/{total}] {} seed {seed}: {} ({:.1}s, {} tokens, {} worker(s)){}",
                task.id,
                record.status,
                record.wall_secs,
                record.tokens.total(),
                record.workers.max(record.subagents),
                record
                    .error
                    .as_ref()
                    .map(|e| format!(" — {}", first_line(e)))
                    .unwrap_or_default()
            );
            use std::io::Write;
            writeln!(jsonl, "{}", serde_json::to_string(&record)?)?;
            jsonl.flush()?;
            records.push(record);
        }
    }

    let summary = summary_markdown(&records);
    std::fs::write(out.join("summary.md"), &summary)?;
    std::fs::write(
        out.join("summary.json"),
        serde_json::to_string_pretty(&summarize(&records))?,
    )?;
    print!("\n{summary}");
    if let Some(old) = &args.compare {
        let text = compare_markdown(&read_results(old)?, &records);
        std::fs::write(out.join("compare.md"), &text)?;
        print!("\n{text}");
    }
    println!("\nresults: {}", out.display());
    Ok(())
}

fn write_config(cli: &crate::Cli, args: &EvalArgs, tasks: &[Task], out: &Path) -> Result<()> {
    let harness_commit = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    let config = serde_json::json!({
        "started_at": now_rfc3339(),
        "roles": cli.roles.display().to_string(),
        "autonomy": format!("{:?}", cli.autonomy),
        "mode": mode(args),
        "model": args.model,
        "router": args.router,
        "seeds": args.seeds,
        "land": !args.no_land,
        "time_limit_override": args.time_limit,
        "tasks": tasks.iter().map(|t| &t.id).collect::<Vec<_>>(),
        "harness_commit": harness_commit,
    });
    std::fs::write(
        out.join("config.json"),
        serde_json::to_string_pretty(&config)?,
    )?;
    // The fleet the numbers belong to, as it was.
    if let Ok(text) = std::fs::read_to_string(&cli.roles) {
        std::fs::write(out.join("roles.toml"), text)?;
    }
    Ok(())
}

fn mode(args: &EvalArgs) -> String {
    match &args.worker {
        Some(role) => format!("worker:{role}"),
        None => "head".into(),
    }
}

// ------------------------------------------------------------------ one run

/// What the event stream told us about a run.
#[derive(Default)]
struct Stats {
    head_turns: u32,
    workers: std::collections::HashSet<String>,
    worker_errors: u32,
    subagents: u32,
    merges_proposed: std::collections::HashSet<String>,
    replies: Vec<String>,
    /// The first head turn that ended in an error: a sign-in problem, an API failure, a
    /// turn cap. The run is an `error`, not a behaviour failure.
    head_failure: Option<String>,
    /// A worker whose sign-in failed: the fleet, not the harness, is broken.
    sign_in_problem: Option<String>,
}

/// What the run loop needs to hear about as it happens.
enum Signal {
    TurnDone,
    Permission(String),
    Notice(String),
    HeadExited,
}

async fn run_one(
    cli: &crate::Cli,
    args: &EvalArgs,
    task: &Task,
    seed: u32,
    out: &Path,
) -> RunRecord {
    let limit = args.time_limit.unwrap_or(task.time_limit_secs);
    let mut record = RunRecord {
        task: task.id.clone(),
        title: task.title.clone(),
        difficulty: task.difficulty,
        tags: task.tags.clone(),
        seed,
        mode: mode(args),
        status: "error".into(),
        passed: false,
        check_exit: None,
        timed_out: false,
        error: None,
        wall_secs: 0.0,
        check_secs: 0.0,
        time_limit_secs: limit,
        head_turns: 0,
        workers: 0,
        worker_errors: 0,
        subagents: 0,
        merges_proposed: 0,
        merges_landed: 0,
        route: None,
        tokens: Tokens::default(),
        cost_usd: 0.0,
        files_changed: 0,
        insertions: 0,
        deletions: 0,
        started_at: now_rfc3339(),
        repo: None,
    };
    let run_dir = out.join("runs").join(format!("{}-s{seed}", task.id));
    if let Err(err) = std::fs::create_dir_all(&run_dir) {
        record.error = Some(format!("creating {}: {err}", run_dir.display()));
        return record;
    }
    let scratch = match tempfile::Builder::new()
        .prefix(&format!("meridian-eval-{}-", task.id))
        .tempdir()
    {
        Ok(dir) => dir,
        Err(err) => {
            record.error = Some(format!("making a scratch folder: {err}"));
            return record;
        }
    };
    let repo = scratch.path().join("repo");
    if let Err(err) = seed_repo(&task.dir.join("repo"), &repo).await {
        record.error = Some(format!("seeding the repository: {err:#}"));
        return record;
    }

    let started = Instant::now();
    let deadline = started + Duration::from_secs(limit);
    let outcome = drive(cli, args, task, &repo, &run_dir, deadline, &mut record).await;
    record.wall_secs = started.elapsed().as_secs_f64();
    if let Err(err) = outcome {
        record.error = Some(format!("{err:#}"));
    }

    // What changed, for the record and for reading later.
    if let Ok(stat) = git(&repo, &["diff", "--shortstat", SEED_REF]).await {
        (record.files_changed, record.insertions, record.deletions) = parse_shortstat(&stat);
    }
    if let Ok(patch) = git(&repo, &["diff", SEED_REF]).await {
        let _ = std::fs::write(run_dir.join("diff.patch"), patch);
    }

    let reply_path = run_dir.join("reply.txt");
    let check_started = Instant::now();
    match run_check(
        task,
        &repo,
        &reply_path,
        record.workers.max(record.subagents),
    )
    .await
    {
        Ok((code, log)) => {
            record.check_exit = code;
            let _ = std::fs::write(run_dir.join("check.log"), log);
        }
        Err(err) => {
            if record.error.is_none() {
                record.error = Some(format!("running the check: {err:#}"));
            }
        }
    }
    record.check_secs = check_started.elapsed().as_secs_f64();

    let check_passed = record.check_exit == Some(0);
    record.passed = check_passed && !record.timed_out && record.error.is_none();
    record.status = if record.passed {
        "pass"
    } else if record.timed_out {
        "timeout"
    } else if record.error.is_some() {
        "error"
    } else {
        "fail"
    }
    .into();

    if args.keep {
        let kept = scratch.keep();
        record.repo = Some(kept.join("repo").display().to_string());
    }
    record
}

/// Run the harness on the task's prompt in `repo` until it is done or `deadline` passes.
async fn drive(
    cli: &crate::Cli,
    args: &EvalArgs,
    task: &Task,
    repo: &Path,
    run_dir: &Path,
    deadline: Instant,
    record: &mut RunRecord,
) -> Result<()> {
    let (tx, worker_rx) = tokio::sync::mpsc::unbounded_channel();
    let harness = crate::build_harness_in(cli, repo, None, tx).await?;
    let stats = Arc::new(Mutex::new(Stats::default()));
    let (signal_tx, mut signals) = tokio::sync::mpsc::unbounded_channel();
    let events_log = std::fs::File::create(run_dir.join("events.jsonl"))?;
    let events_log = Arc::new(Mutex::new(std::io::BufWriter::new(events_log)));
    let head_run = format!("orchestrator-{}", harness.session_id());

    let mut collectors = vec![collect(
        worker_rx,
        Arc::downgrade(&harness),
        head_run.clone(),
        Arc::clone(&stats),
        Arc::clone(&events_log),
        signal_tx.clone(),
    )];

    let result: Result<()> = async {
        match &args.worker {
            Some(role) => {
                let delegated = tokio::time::timeout(
                    remaining(deadline),
                    harness.delegate(role, &task.prompt, Vec::new()),
                )
                .await;
                match delegated {
                    Ok(worker) => {
                        let worker = worker?;
                        stats.lock().unwrap().replies.push(worker.summary.clone());
                        // `run-worker` leaves this to the person; the head agent's path
                        // proposes by itself, and the eval scores what would land.
                        harness.propose_finished(&worker).await;
                    }
                    Err(_) => record.timed_out = true,
                }
            }
            None => {
                let route = route(&harness, args, &task.prompt, repo).await;
                record.route = route.as_ref().map(|r| {
                    serde_json::to_value(r.lane)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_string))
                        .unwrap_or_default()
                });
                let started = tokio::time::timeout(
                    remaining(deadline),
                    Orchestrator::start(
                        Arc::clone(&harness),
                        repo,
                        args.model.clone(),
                        Some(args.max_turns),
                        None,
                        std::env::current_exe()
                            .ok()
                            .map(|exe| vec![exe.display().to_string(), "hook".to_string()]),
                    ),
                )
                .await;
                let (orchestrator, head_rx) = match started {
                    Ok(started) => started?,
                    Err(_) => {
                        record.timed_out = true;
                        return Ok(());
                    }
                };
                collectors.push(collect(
                    head_rx,
                    Arc::downgrade(&harness),
                    head_run.clone(),
                    Arc::clone(&stats),
                    Arc::clone(&events_log),
                    signal_tx.clone(),
                ));
                let finished = converse(
                    orchestrator,
                    &harness,
                    &task.prompt,
                    route.as_ref(),
                    &mut signals,
                    deadline,
                    args.max_head_turns,
                )
                .await?;
                let failure = stats.lock().unwrap().head_failure.clone();
                if let Some(failure) = failure {
                    bail!("the head agent's turn failed: {}", first_line(&failure));
                }
                match finished {
                    Conversation::Finished => {}
                    Conversation::TimedOut => record.timed_out = true,
                    Conversation::HeadExited => {
                        bail!("the head agent's process exited before the work was done")
                    }
                }
            }
        }
        if !record.timed_out && !settle(&harness, deadline).await {
            record.timed_out = true;
        }
        Ok(())
    }
    .await;

    if record.timed_out {
        for worker in harness.workers().await {
            if !worker.status.is_terminal() {
                harness.cancel_worker(&worker.id).await;
            }
        }
    } else if result.is_ok() && !args.no_land {
        record.merges_landed = land_all(&harness).await;
    }

    if let Ok(usage) = harness.session_usage().await {
        record.tokens = Tokens {
            input: usage.usage.input_tokens,
            output: usage.usage.output_tokens,
            cache_creation: usage.usage.cache_creation_input_tokens,
            cache_read: usage.usage.cache_read_input_tokens,
        };
        record.cost_usd = usage.cost_usd;
    }

    drop(signal_tx);
    drop(harness);
    for collector in collectors {
        let _ = tokio::time::timeout(Duration::from_secs(5), collector).await;
    }
    if let Ok(mut log) = events_log.lock() {
        use std::io::Write;
        let _ = log.flush();
    }

    let stats = std::mem::take(&mut *stats.lock().unwrap());
    record.head_turns = stats.head_turns;
    record.workers = stats.workers.len() as u32;
    record.worker_errors = stats.worker_errors;
    record.subagents = stats.subagents;
    record.merges_proposed = stats.merges_proposed.len() as u32;
    std::fs::write(run_dir.join("reply.txt"), stats.replies.join("\n\n"))?;
    if let (Ok(()), Some(problem)) = (&result, &stats.sign_in_problem) {
        bail!("an agent could not sign in: {}", first_line(problem));
    }
    result
}

/// The router's suggestion for the prompt, as the app would make it.
async fn route(
    harness: &Arc<Harness>,
    args: &EvalArgs,
    prompt: &str,
    repo: &Path,
) -> Option<harness_core::router::Route> {
    use harness_core::router::{self, Haiku, RoleBrief};
    if args.router == RouterMode::Off {
        return None;
    }
    let roles: Vec<RoleBrief> = harness
        .list_roles()
        .await
        .into_iter()
        .map(|r| RoleBrief {
            name: r.name,
            brief: r.brief,
        })
        .collect();
    let decider = (args.router == RouterMode::Model).then_some(&Haiku);
    router::route(prompt, &roles, repo, decider, Duration::from_secs(8)).await
}

/// How a conversation ended.
enum Conversation {
    Finished,
    TimedOut,
    HeadExited,
}

/// The conversation: the prompt, then a turn for each worker that reports back, until
/// the head agent has nothing left to wait for.
async fn converse(
    mut orchestrator: Orchestrator,
    harness: &Arc<Harness>,
    prompt: &str,
    route: Option<&harness_core::router::Route>,
    signals: &mut UnboundedReceiver<Signal>,
    deadline: Instant,
    max_turns: u32,
) -> Result<Conversation> {
    use harness_core::agents::claude::PermissionDecision;

    orchestrator.send_routed(prompt, &[], route).await?;
    let mut turns = 1;
    let mut in_turn = true;
    let mut notices: Vec<String> = Vec::new();
    let mut exited = false;
    let ended = loop {
        if Instant::now() >= deadline {
            break Conversation::TimedOut;
        }
        let tick = tokio::time::sleep(remaining(deadline).min(Duration::from_millis(500)));
        tokio::select! {
            signal = signals.recv() => match signal {
                Some(Signal::TurnDone) => in_turn = false,
                // Headless: the head agent is a planner, and there is nobody to ask. Its
                // requests for anything beyond that are refused, as an unanswered card
                // would be.
                Some(Signal::Permission(id)) => {
                    let _ = orchestrator.answer_permission(&id, PermissionDecision::Deny).await;
                }
                Some(Signal::Notice(text)) => notices.push(text),
                Some(Signal::HeadExited) | None => {
                    exited = true;
                    in_turn = false;
                }
            },
            _ = tick => {}
        }
        if exited {
            break Conversation::HeadExited;
        }
        if in_turn {
            continue;
        }
        if !notices.is_empty() && turns < max_turns {
            let text = std::mem::take(&mut notices).join("\n\n");
            orchestrator.notify(&text).await?;
            turns += 1;
            in_turn = true;
            continue;
        }
        if busy(harness).await {
            continue;
        }
        // Nothing running, nothing to report: give a just-finished worker's report a
        // moment to arrive before calling it done.
        tokio::time::sleep(Duration::from_millis(300)).await;
        while let Ok(signal) = signals.try_recv() {
            if let Signal::Notice(text) = signal {
                notices.push(text);
            }
        }
        if notices.is_empty() || turns >= max_turns {
            break Conversation::Finished;
        }
    };
    if matches!(ended, Conversation::TimedOut) {
        let _ = orchestrator.interrupt().await;
    }
    let _ = tokio::time::timeout(Duration::from_secs(10), orchestrator.shutdown()).await;
    Ok(ended)
}

/// Workers, plans or checks still going.
async fn busy(harness: &Arc<Harness>) -> bool {
    harness
        .workers()
        .await
        .iter()
        .any(|w| !w.status.is_terminal())
        || harness.plans_running().await
        || harness.verifications_running().await > 0
}

/// Wait for anything still running to finish. `false` if the deadline came first.
async fn settle(harness: &Arc<Harness>, deadline: Instant) -> bool {
    loop {
        if !busy(harness).await {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Land every proposed change, oldest worker first — what a person approving
/// everything would do. Returns how many landed.
async fn land_all(harness: &Arc<Harness>) -> u32 {
    let numbers = harness.worker_numbers().await;
    let mut pending = harness.pending_merges().await;
    pending.sort_by_key(|(worker, _)| numbers.get(worker).copied().unwrap_or(u32::MAX));
    let mut landed = 0;
    for (worker, _) in pending {
        match harness.approve_merge(&worker).await {
            Ok(_) => landed += 1,
            Err(err) => tracing::warn!("eval: could not land {worker}: {err:#}"),
        }
    }
    landed
}

/// Read one event stream: keep it as the CLI's renderer does (images, the store), log
/// it, count what matters, and tell the run loop what it needs to act on.
fn collect(
    mut events: UnboundedReceiver<HarnessEvent>,
    harness: Weak<Harness>,
    head_run: String,
    stats: Arc<Mutex<Stats>>,
    log: Arc<Mutex<std::io::BufWriter<std::fs::File>>>,
    signals: UnboundedSender<Signal>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(mut event) = events.recv().await {
            if let Some(harness) = harness.upgrade() {
                event = harness.keep_image(event);
                harness.note_event(&event).await;
                if let HarnessEvent::DelegationRequested { worker_id, .. } = &event {
                    let _ = harness
                        .decline_delegation(
                            worker_id,
                            "the eval runner cannot approve delegations; run with --autonomy review",
                        )
                        .await;
                }
                if let HarnessEvent::WorkerFinished {
                    worker_id,
                    summary,
                    diff,
                    is_error,
                    ..
                } = &event
                {
                    if harness.take_reportable(worker_id).await {
                        let role = harness
                            .worker(worker_id)
                            .await
                            .map(|w| w.role)
                            .unwrap_or_else(|| "worker".into());
                        let _ = signals.send(Signal::Notice(worker_notice(
                            worker_id,
                            &role,
                            summary,
                            diff.as_ref(),
                            *is_error,
                        )));
                    }
                }
            }

            // Streaming deltas would swamp the log; the settled text follows anyway.
            if !matches!(event, HarnessEvent::AssistantText { partial: true, .. }) {
                if let (Ok(line), Ok(mut log)) = (serde_json::to_string(&event), log.lock()) {
                    use std::io::Write;
                    let _ = writeln!(log, "{line}");
                }
            }

            let mut s = stats.lock().unwrap();
            match &event {
                HarnessEvent::RunFinished {
                    run_id,
                    text,
                    is_error,
                    ..
                } if *run_id == head_run => {
                    s.head_turns += 1;
                    if *is_error && s.head_failure.is_none() {
                        s.head_failure = Some(text.clone());
                    }
                    if !text.trim().is_empty() {
                        s.replies.push(text.clone());
                    }
                    let _ = signals.send(Signal::TurnDone);
                }
                HarnessEvent::HeadExited { run_id } if *run_id == head_run => {
                    let _ = signals.send(Signal::HeadExited);
                }
                HarnessEvent::PermissionRequest {
                    run_id, request_id, ..
                } if *run_id == head_run => {
                    let _ = signals.send(Signal::Permission(request_id.clone()));
                }
                HarnessEvent::SignInProblem { message, .. } if s.sign_in_problem.is_none() => {
                    s.sign_in_problem = Some(message.clone());
                }
                HarnessEvent::WorkerSpawned { worker_id, .. } => {
                    s.workers.insert(worker_id.clone());
                }
                HarnessEvent::WorkerFinished { is_error: true, .. } => s.worker_errors += 1,
                HarnessEvent::SubagentStarted { run_id, .. } if *run_id == head_run => {
                    s.subagents += 1
                }
                HarnessEvent::MergeRequested { worker_id, .. } => {
                    s.merges_proposed.insert(worker_id.clone());
                }
                HarnessEvent::PlanFinished { title, outcome, .. } => {
                    let _ = signals.send(Signal::Notice(format!(
                        "The plan \"{title}\" has finished. Step by step: {outcome}. Tell the \
                         person where that leaves the work, and what, if anything, is still to do."
                    )));
                }
                _ => {}
            }
        }
    })
}

/// What the head agent hears when a background worker ends — the app's wording.
fn worker_notice(
    worker_id: &str,
    role: &str,
    summary: &str,
    diff: Option<&harness_core::event::DiffStat>,
    is_error: bool,
) -> String {
    let outcome = if is_error { "failed" } else { "finished" };
    let merge = match diff {
        Some(d) if d.files_changed > 0 && !is_error => format!(
            " It changed {} file(s) on its own branch, now waiting for the person's review \
             (Meridian proposed it; no `request_merge` needed).",
            d.files_changed
        ),
        Some(d) if d.files_changed > 0 => format!(
            " It left {} file(s) changed on its own branch, not proposed; call \
             `request_merge` only if that partial change is worth the person's review.",
            d.files_changed
        ),
        _ => String::new(),
    };
    format!(
        "Worker {worker_id} ({role}) has {outcome}: {}.{merge} Read its full result with \
         `collect` if you need more than this line.",
        first_line(summary)
    )
}

// ------------------------------------------------------------------ repos and checks

/// Copy `seed` into a new git repository at `repo`, committed and tagged [`SEED_REF`].
async fn seed_repo(seed: &Path, repo: &Path) -> Result<()> {
    copy_dir(seed, repo)?;
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.email", "eval@meridian.invalid"],
        &["config", "user.name", "Meridian eval"],
        &["config", "commit.gpgsign", "false"],
        &["add", "-A"],
        &["commit", "-qm", "seed"],
        &["tag", SEED_REF],
    ] {
        git(repo, args).await?;
    }
    Ok(())
}

fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from).with_context(|| format!("reading {}", from.display()))? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else if kind.is_file() {
            // Keeps the permission bits, so scripts stay executable.
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

async fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = tokio::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .await
        .context("running git")?;
    if !out.status.success() {
        bail!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `3 files changed, 10 insertions(+), 2 deletions(-)` → (3, 10, 2).
fn parse_shortstat(text: &str) -> (u32, u32, u32) {
    let mut out = (0, 0, 0);
    for part in text.trim().split(',') {
        let mut words = part.split_whitespace();
        let (Some(n), Some(what)) = (words.next(), words.next()) else {
            continue;
        };
        let n: u32 = n.parse().unwrap_or(0);
        if what.starts_with("file") {
            out.0 = n;
        } else if what.starts_with("insertion") {
            out.1 = n;
        } else if what.starts_with("deletion") {
            out.2 = n;
        }
    }
    out
}

/// Run the task's `check.sh` in `repo`. Returns its exit code (`None` if it was killed
/// for running too long) and its output.
async fn run_check(
    task: &Task,
    repo: &Path,
    reply: &Path,
    workers: u32,
) -> Result<(Option<i32>, String)> {
    let script = task.dir.join("check.sh").canonicalize()?;
    let task_dir = task.dir.canonicalize()?;
    if !reply.exists() {
        std::fs::write(reply, "")?;
    }
    let reply = reply.canonicalize()?;
    let mut command = tokio::process::Command::new("bash");
    command
        .arg(&script)
        .current_dir(repo)
        .env("EVAL_REPLY", &reply)
        .env("EVAL_WORKERS", workers.to_string())
        .env("EVAL_SEED_REF", SEED_REF)
        .env("EVAL_TASK_DIR", &task_dir)
        .env("EVAL_TASK_ID", &task.id)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    let child = command.spawn().context("starting bash")?;
    let pid = child.id();
    match tokio::time::timeout(task.check_timeout(), child.wait_with_output()).await {
        Ok(output) => {
            let output = output?;
            let mut log = String::from_utf8_lossy(&output.stdout).into_owned();
            log.push_str(&String::from_utf8_lossy(&output.stderr));
            Ok((output.status.code(), log))
        }
        Err(_) => {
            // The whole group, so a test runner it started doesn't outlive it.
            if let Some(pid) = pid {
                let _ = std::process::Command::new("kill")
                    .args(["-KILL", &format!("-{pid}")])
                    .status();
            }
            Ok((
                None,
                format!("check.sh ran longer than {:?}", task.check_timeout()),
            ))
        }
    }
}

/// `--validate`: every task is well formed, its check fails on the untouched seed (so
/// doing nothing can't pass), and passes with the reference solution where there is one.
async fn validate(tasks: &[Task]) -> Result<()> {
    let mut problems = Vec::new();
    for task in tasks {
        match validate_one(task).await {
            Ok(note) => println!("ok    {}{note}", task.id),
            Err(err) => {
                println!("FAIL  {}: {err:#}", task.id);
                problems.push(task.id.clone());
            }
        }
    }
    if !problems.is_empty() {
        bail!(
            "{} task(s) failed validation: {}",
            problems.len(),
            problems.join(", ")
        );
    }
    println!("{} task(s) valid", tasks.len());
    Ok(())
}

async fn validate_one(task: &Task) -> Result<String> {
    let seed = task.dir.join("repo");
    if !seed.is_dir() || std::fs::read_dir(&seed)?.next().is_none() {
        bail!("no repo/ seed");
    }
    let check = task.dir.join("check.sh");
    let meta = std::fs::metadata(&check).context("no check.sh")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            bail!("check.sh is not executable");
        }
    }
    #[cfg(not(unix))]
    let _ = meta;

    let scratch = tempfile::tempdir()?;
    let repo = scratch.path().join("repo");
    seed_repo(&seed, &repo).await?;
    let reply = scratch.path().join("reply.txt");
    std::fs::write(&reply, "")?;
    let (code, log) = run_check(task, &repo, &reply, 0).await?;
    if code == Some(0) {
        bail!("check.sh passes on the untouched seed, so doing nothing would score");
    }

    let solution = task.dir.join("solution");
    if !solution.is_dir() {
        return Ok(" (no reference solution)".into());
    }
    let scratch = tempfile::tempdir()?;
    let repo = scratch.path().join("repo");
    seed_repo(&seed, &repo).await?;
    copy_dir(&solution, &repo)?;
    let reply = scratch.path().join("reply.txt");
    let given = repo.join(".eval-reply");
    if given.exists() {
        std::fs::rename(&given, &reply)?;
    } else {
        std::fs::write(&reply, "")?;
    }
    let (code, solved_log) = run_check(task, &repo, &reply, 0).await?;
    if code != Some(0) {
        bail!(
            "check.sh fails with the reference solution (exit {code:?}):\n{}",
            tail(&solved_log, 15)
        );
    }
    let _ = log;
    Ok(String::new())
}

// ------------------------------------------------------------------ summaries

#[derive(Debug, Clone, Default, Serialize)]
pub struct TaskSummary {
    pub task: String,
    pub difficulty: Option<Difficulty>,
    pub runs: u32,
    pub passes: u32,
    pub pass_rate: f64,
    pub timeouts: u32,
    pub errors: u32,
    pub mean_wall_secs: f64,
    pub mean_tokens: f64,
    pub mean_cost_usd: f64,
    pub mean_workers: f64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Summary {
    pub runs: u32,
    pub passes: u32,
    pub pass_rate: f64,
    /// Pass rate of each seed's sweep through the tasks: the spread is the noise.
    pub pass_rate_by_seed: BTreeMap<u32, f64>,
    pub mean_wall_secs: f64,
    pub mean_tokens: f64,
    pub mean_cost_usd: f64,
    /// Total cost over passes: what one solved task costs.
    pub cost_per_pass_usd: Option<f64>,
    pub tokens_per_pass: Option<f64>,
    pub tasks: Vec<TaskSummary>,
}

fn mean(values: impl Iterator<Item = f64>) -> f64 {
    let (sum, n) = values.fold((0.0, 0usize), |(s, n), v| (s + v, n + 1));
    if n == 0 {
        0.0
    } else {
        sum / n as f64
    }
}

pub fn summarize(records: &[RunRecord]) -> Summary {
    let mut by_task: BTreeMap<&str, Vec<&RunRecord>> = BTreeMap::new();
    for r in records {
        by_task.entry(&r.task).or_default().push(r);
    }
    let tasks = by_task
        .into_iter()
        .map(|(task, runs)| {
            let passes = runs.iter().filter(|r| r.passed).count() as u32;
            TaskSummary {
                task: task.to_string(),
                difficulty: runs.first().map(|r| r.difficulty),
                runs: runs.len() as u32,
                passes,
                pass_rate: passes as f64 / runs.len() as f64,
                timeouts: runs.iter().filter(|r| r.status == "timeout").count() as u32,
                errors: runs.iter().filter(|r| r.status == "error").count() as u32,
                mean_wall_secs: mean(runs.iter().map(|r| r.wall_secs)),
                mean_tokens: mean(runs.iter().map(|r| r.tokens.total() as f64)),
                mean_cost_usd: mean(runs.iter().map(|r| r.cost_usd)),
                mean_workers: mean(runs.iter().map(|r| r.workers.max(r.subagents) as f64)),
            }
        })
        .collect();

    let mut by_seed: BTreeMap<u32, (u32, u32)> = BTreeMap::new();
    for r in records {
        let entry = by_seed.entry(r.seed).or_default();
        entry.0 += 1;
        entry.1 += r.passed as u32;
    }
    let passes = records.iter().filter(|r| r.passed).count() as u32;
    let total_cost: f64 = records.iter().map(|r| r.cost_usd).sum();
    let total_tokens: f64 = records.iter().map(|r| r.tokens.total() as f64).sum();
    Summary {
        runs: records.len() as u32,
        passes,
        pass_rate: if records.is_empty() {
            0.0
        } else {
            passes as f64 / records.len() as f64
        },
        pass_rate_by_seed: by_seed
            .into_iter()
            .map(|(seed, (runs, passes))| (seed, passes as f64 / runs as f64))
            .collect(),
        mean_wall_secs: mean(records.iter().map(|r| r.wall_secs)),
        mean_tokens: mean(records.iter().map(|r| r.tokens.total() as f64)),
        mean_cost_usd: mean(records.iter().map(|r| r.cost_usd)),
        cost_per_pass_usd: (passes > 0).then(|| total_cost / passes as f64),
        tokens_per_pass: (passes > 0).then(|| total_tokens / passes as f64),
        tasks,
    }
}

fn pct(rate: f64) -> String {
    format!("{:.0}%", rate * 100.0)
}

fn tokens_short(n: f64) -> String {
    if n >= 1_000_000.0 {
        format!("{:.1}M", n / 1_000_000.0)
    } else if n >= 1_000.0 {
        format!("{:.1}k", n / 1_000.0)
    } else {
        format!("{n:.0}")
    }
}

pub fn summary_markdown(records: &[RunRecord]) -> String {
    let s = summarize(records);
    let mut out = String::new();
    out.push_str(
        "| task | difficulty | passed | rate | mean time | mean tokens | mean cost | workers |\n",
    );
    out.push_str("|---|---|---|---|---|---|---|---|\n");
    for t in &s.tasks {
        let notes = match (t.timeouts, t.errors) {
            (0, 0) => String::new(),
            (to, 0) => format!(" ({to} timed out)"),
            (0, e) => format!(" ({e} errored)"),
            (to, e) => format!(" ({to} timed out, {e} errored)"),
        };
        out.push_str(&format!(
            "| {} | {} | {}/{}{notes} | {} | {:.1}s | {} | ${:.4} | {:.1} |\n",
            t.task,
            t.difficulty
                .map(|d| format!("{d:?}").to_lowercase())
                .unwrap_or_default(),
            t.passes,
            t.runs,
            pct(t.pass_rate),
            t.mean_wall_secs,
            tokens_short(t.mean_tokens),
            t.mean_cost_usd,
            t.mean_workers,
        ));
    }
    out.push_str(&format!(
        "| **overall** | | **{}/{}** | **{}** | {:.1}s | {} | ${:.4} | |\n",
        s.passes,
        s.runs,
        pct(s.pass_rate),
        s.mean_wall_secs,
        tokens_short(s.mean_tokens),
        s.mean_cost_usd,
    ));
    if s.pass_rate_by_seed.len() > 1 {
        let rates: Vec<String> = s
            .pass_rate_by_seed
            .iter()
            .map(|(seed, rate)| format!("seed {seed} {}", pct(*rate)))
            .collect();
        out.push_str(&format!("\nBy seed: {}.\n", rates.join(", ")));
    }
    let errored = records.iter().filter(|r| r.status == "error").count();
    if errored > 0 {
        out.push_str(&format!(
            "\n{errored} run(s) errored (sign-in, a crash, a failed API call): the harness \
             never got to try, so those count against the pass rate without saying anything \
             about its behaviour. Fix the cause and re-run them.\n"
        ));
    }
    match (s.cost_per_pass_usd, s.tokens_per_pass) {
        (Some(cost), Some(tokens)) => out.push_str(&format!(
            "Per solved task: ${cost:.4}, {} tokens.\n",
            tokens_short(tokens)
        )),
        _ => out.push_str("Nothing passed.\n"),
    }
    out
}

pub fn compare_markdown(old: &[RunRecord], new: &[RunRecord]) -> String {
    let (a, b) = (summarize(old), summarize(new));
    let mut out = String::from(
        "| task | before | after | Δ rate | Δ mean time | Δ mean tokens |\n|---|---|---|---|---|---|\n",
    );
    let mut ids: Vec<&str> = a
        .tasks
        .iter()
        .chain(&b.tasks)
        .map(|t| t.task.as_str())
        .collect();
    ids.sort();
    ids.dedup();
    for id in ids {
        let before = a.tasks.iter().find(|t| t.task == id);
        let after = b.tasks.iter().find(|t| t.task == id);
        let cell = |t: Option<&TaskSummary>| {
            t.map(|t| format!("{}/{} ({})", t.passes, t.runs, pct(t.pass_rate)))
                .unwrap_or_else(|| "—".into())
        };
        let delta = match (before, after) {
            (Some(x), Some(y)) => format!(
                "{} | {} | {}",
                signed_pct(y.pass_rate - x.pass_rate),
                signed(y.mean_wall_secs - x.mean_wall_secs, "s"),
                signed_tokens(y.mean_tokens - x.mean_tokens)
            ),
            _ => "— | — | —".into(),
        };
        out.push_str(&format!(
            "| {id} | {} | {} | {delta} |\n",
            cell(before),
            cell(after)
        ));
    }
    let change = b.pass_rate - a.pass_rate;
    out.push_str(&format!(
        "| **overall** | {} | {} | **{}** | {} | {} |\n",
        pct(a.pass_rate),
        pct(b.pass_rate),
        signed_pct(change),
        signed(b.mean_wall_secs - a.mean_wall_secs, "s"),
        signed_tokens(b.mean_tokens - a.mean_tokens),
    ));
    out.push_str(&format!(
        "\nOverall pass rate {} → {} ({}); mean cost ${:.4} → ${:.4}.\n",
        pct(a.pass_rate),
        pct(b.pass_rate),
        signed_pct(change),
        a.mean_cost_usd,
        b.mean_cost_usd
    ));
    if change.abs() < NOISE {
        out.push_str(&format!(
            "A change under {} points is within run-to-run noise; run more seeds before \
             reading anything into it.\n",
            (NOISE * 100.0).round()
        ));
    }
    out
}

fn signed_pct(d: f64) -> String {
    format!("{:+.0} pts", d * 100.0)
}

fn signed(d: f64, unit: &str) -> String {
    format!("{d:+.1}{unit}")
}

fn signed_tokens(d: f64) -> String {
    if d < 0.0 {
        format!("-{}", tokens_short(-d))
    } else {
        format!("+{}", tokens_short(d))
    }
}

pub fn read_results(dir: &Path) -> Result<Vec<RunRecord>> {
    let path = if dir.is_file() {
        dir.to_path_buf()
    } else {
        dir.join("results.jsonl")
    };
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .enumerate()
        .map(|(n, line)| {
            serde_json::from_str(line).with_context(|| format!("{} line {}", path.display(), n + 1))
        })
        .collect()
}

// ------------------------------------------------------------------ small things

fn remaining(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}

fn first_line(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default().trim();
    if line.chars().count() > 200 {
        format!("{}…", line.chars().take(200).collect::<String>())
    } else {
        line.to_string()
    }
}

fn tail(text: &str, lines: usize) -> String {
    let all: Vec<&str> = text.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

fn now_rfc3339() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

/// `20261214-153012`, in UTC: sorts by time, and is safe in a path.
fn stamp() -> String {
    let t = time::OffsetDateTime::now_utc();
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute(),
        t.second()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(task: &str, seed: u32, passed: bool, cost: f64) -> RunRecord {
        RunRecord {
            task: task.into(),
            title: String::new(),
            difficulty: Difficulty::Easy,
            tags: Vec::new(),
            seed,
            mode: "head".into(),
            status: if passed { "pass" } else { "fail" }.into(),
            passed,
            check_exit: Some(if passed { 0 } else { 1 }),
            timed_out: false,
            error: None,
            wall_secs: 10.0,
            check_secs: 0.1,
            time_limit_secs: 60,
            head_turns: 1,
            workers: 1,
            worker_errors: 0,
            subagents: 0,
            merges_proposed: 0,
            merges_landed: 0,
            route: None,
            tokens: Tokens {
                input: 100,
                output: 50,
                ..Default::default()
            },
            cost_usd: cost,
            files_changed: 0,
            insertions: 0,
            deletions: 0,
            started_at: String::new(),
            repo: None,
        }
    }

    #[test]
    fn shortstat_is_read_in_any_combination() {
        assert_eq!(
            parse_shortstat(" 3 files changed, 10 insertions(+), 2 deletions(-)\n"),
            (3, 10, 2)
        );
        assert_eq!(parse_shortstat(" 1 file changed, 1 deletion(-)"), (1, 0, 1));
        assert_eq!(parse_shortstat(""), (0, 0, 0));
    }

    #[test]
    fn the_summary_counts_passes_per_task_and_per_seed() {
        let records = vec![
            record("a", 1, true, 0.5),
            record("a", 2, false, 0.5),
            record("b", 1, true, 1.0),
            record("b", 2, true, 1.0),
        ];
        let s = summarize(&records);
        assert_eq!((s.runs, s.passes), (4, 3));
        assert!((s.pass_rate - 0.75).abs() < 1e-9);
        assert_eq!(s.pass_rate_by_seed[&1], 1.0);
        assert_eq!(s.pass_rate_by_seed[&2], 0.5);
        assert_eq!(s.tasks[0].passes, 1);
        assert!((s.cost_per_pass_usd.unwrap() - 1.0).abs() < 1e-9);
        assert_eq!(s.tokens_per_pass, Some(200.0));
        let md = summary_markdown(&records);
        assert!(md.contains("| a | easy | 1/2 | 50% |"), "{md}");
        assert!(md.contains("**3/4**"), "{md}");
    }

    #[test]
    fn a_comparison_shows_deltas_and_flags_noise() {
        let old = vec![record("a", 1, false, 0.1), record("b", 1, true, 0.1)];
        let new = vec![record("a", 1, true, 0.1), record("b", 1, true, 0.1)];
        let md = compare_markdown(&old, &new);
        assert!(
            md.contains("| a | 0/1 (0%) | 1/1 (100%) | +100 pts |"),
            "{md}"
        );
        assert!(md.contains("50% → 100% (+50 pts)"), "{md}");
        assert!(!md.contains("within run-to-run noise"), "{md}");
        let same = compare_markdown(&new, &new);
        assert!(same.contains("within run-to-run noise"), "{same}");
    }

    #[test]
    fn a_task_whose_id_does_not_match_its_folder_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let task = dir.path().join("one");
        std::fs::create_dir_all(&task).unwrap();
        std::fs::write(
            task.join("task.toml"),
            "id = \"two\"\ntitle = \"t\"\ndifficulty = \"easy\"\nprompt = \"p\"\ntime_limit_secs = 5\n",
        )
        .unwrap();
        let err = load_tasks(dir.path()).unwrap_err();
        assert!(format!("{err:#}").contains("does not match"), "{err:#}");
    }
}
