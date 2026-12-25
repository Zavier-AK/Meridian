//! The delegation engine: the supervisor half of the supervisor pattern.
//!
//! Holds the fleet, prepares workspaces, runs workers, records what they cost, and keeps
//! the worker table the UI renders. The MCP layer is a thin adapter over this; nothing
//! here knows what MCP is.

mod delegation;
mod head;
pub use head::HEAD_FRESH_START_TOKENS;
mod landing;
mod night_shift;
mod plans;
mod recovery;
mod revisions;
mod self_fix;
mod verification;
mod watching;
pub use watching::{HeadDelivery, WatchStatus};
mod workers;

use anyhow::{bail, Context, Result};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{Mutex, RwLock};
use uuid::Uuid;

use crate::agents::{self, EventSink, WorkerSpec};
use crate::event::{DiffStat, HarnessEvent, RevisedBy, Usage, WorkerStatus};
use crate::isolation::Workspaces;
use crate::roles::{Provider, RoleRegistry};
use crate::store::Store;

/// What the orchestrator learns about a role when it asks what its fleet can do.
#[derive(Debug, Clone, serde::Serialize)]
pub struct RoleInfo {
    pub name: String,
    pub provider: String,
    pub model: Option<String>,
    pub isolation: String,
    pub can_edit_files: bool,
    pub brief: Option<String>,
    /// Whether this role's backend is installed and reachable. `None` until probed.
    pub available: Option<bool>,
    pub unavailable_reason: Option<String>,
}

/// A worker's state, as the UI and the orchestrator both see it.
#[derive(Debug, Clone, serde::Serialize)]
pub struct WorkerRecord {
    pub id: String,
    pub role: String,
    pub status: WorkerStatus,
    pub task: String,
    pub summary: String,
    pub usage: Usage,
    pub diff: Option<DiffStat>,
    /// Present only for worktree-isolated workers whose changes could be landed.
    pub branch: Option<String>,
    pub is_error: bool,
}

pub struct Harness {
    /// Behind a lock because the fleet is editable while a session runs: swapping what
    /// backs a role takes effect on the next delegation, with no process restarted.
    registry: RwLock<RoleRegistry>,
    workspaces: Workspaces,
    store: Mutex<Store>,
    session_id: String,
    events: EventSink,
    workers: RwLock<HashMap<String, WorkerRecord>>,
    /// Merges the orchestrator has proposed, awaiting a human click.
    pending_merges: RwLock<HashMap<String, String>>,
    /// Providers currently known to be rate-limited, so delegation can shed load.
    rate_limited: RwLock<Vec<String>>,
    /// The head agent's run id, so its usage lands in the meter too.
    orchestrator_run: RwLock<Option<String>>,
    /// One stop switch per live worker, so a person can end a run that has gone wrong
    /// without closing the whole project.
    cancels: RwLock<HashMap<String, tokio::sync::watch::Sender<bool>>>,
    /// One release per worker held for the usage window, so the person can start it now.
    holds: RwLock<HashMap<String, Arc<tokio::sync::Notify>>>,
    /// One watcher pass at a time, so a timer and a click never find the same thing twice.
    watch_pass: Mutex<()>,
    /// The latest subscription quota Claude reported, with when it arrived.
    claude_quota: RwLock<Option<(i64, Vec<crate::quota::QuotaWindow>)>>,
    /// Skills and MCP servers from the Tools & Skills tab. Read per delegation, so a
    /// change reaches the next worker without restarting anything.
    extras: RwLock<crate::extensions::WorkerExtras>,
    /// The notes folder, when the person has notes on.
    notes: RwLock<Option<crate::notes::Notes>>,
    /// Checks on proposed merges, keyed by worker.
    verifications: RwLock<HashMap<String, VerificationState>>,
    /// Verification runs tests and possibly a local model, both heavy; one at a time.
    verify_slots: Arc<tokio::sync::Semaphore>,
    /// Workers running at once, from `limits.max_parallel_workers` when the session
    /// started; the rest wait as queued.
    worker_slots: Arc<tokio::sync::Semaphore>,
    /// How much runs without the person. See [`crate::autonomy`].
    autonomy: RwLock<crate::autonomy::Autonomy>,
    /// Delegations waiting for the person's approval, keyed by worker id.
    approvals: RwLock<HashMap<String, PendingDelegation>>,
    /// Workers whose outcome the head agent is told about when they finish, because it
    /// isn't waiting for them: ones the person approved, and ones started in the
    /// background with `delegate_async`.
    approved: RwLock<std::collections::HashSet<String>>,
    /// Proposed merges being landed right now, so two landings of one can't both merge.
    landing: Mutex<std::collections::HashSet<String>>,
    /// Merges that landed, with their merge commit, so a landing can be undone.
    landed: RwLock<HashMap<String, Landed>>,
    /// Each worker's spoken number, in the order they started. See `WorkerSpawned`.
    worker_numbers: RwLock<HashMap<String, u32>>,
    /// Merges the person discarded — a plan step whose work was thrown away failed.
    discarded: RwLock<std::collections::HashSet<String>>,
    /// Plans proposed in this session, keyed by id.
    plans: RwLock<HashMap<String, crate::plan::Plan>>,
    /// The project's night shift — running, or last night's report.
    night: RwLock<Option<crate::night::NightReport>>,
    night_stop: RwLock<Option<tokio::sync::watch::Sender<bool>>>,
    /// How many times each worker's change was sent back for another pass.
    revisions: RwLock<HashMap<String, u32>>,
    /// Automatic fix rounds each change has had, and whether one is running now.
    /// See [`self_fix`].
    auto_fixes: RwLock<HashMap<String, self_fix::AutoFix>>,
    /// Times each worker was recovered after a stall or a passing failure. See
    /// [`recovery`].
    recoveries: RwLock<HashMap<String, u32>>,
    /// The checking level asked for each worker, when one was. See [`crate::rigor`].
    rigors: RwLock<HashMap<String, crate::rigor::Rigor>>,
    /// How hard each worker's task was taken to be, and the model that gave it. See
    /// [`crate::difficulty`].
    choices: RwLock<HashMap<String, crate::difficulty::Choice>>,
    /// Pull requests opened from workers' branches.
    pull_requests: RwLock<HashMap<String, crate::publish::PullRequest>>,
    /// The other projects, when this is the home folder's engine: the one head agent
    /// reaches them through it. `None` everywhere else.
    directory: RwLock<Option<crate::directory::Directory>>,
    /// How big the head agent's conversation was at the end of its last turn, once known
    /// (from this run, or the last one recorded). See [`HarnessEvent::ContextSize`].
    head_context: RwLock<Option<u64>>,
    /// Whether the head agent is on a turn: something was sent it and its turn hasn't
    /// finished. Its conversation is never swapped out from under a turn.
    head_busy: std::sync::atomic::AtomicBool,
    /// Turns the current head agent process has finished, to tell its first turn (which
    /// writes the cache by design) from later ones (which should read it).
    head_turns: std::sync::atomic::AtomicU64,
    /// Set when the project is closed. Work not yet started stops waiting and is left to
    /// the next open of the project, which queues it again from the event log; work
    /// already running carries on.
    closed: tokio::sync::watch::Sender<bool>,
    /// Holds an earlier run left in place, with their reason and when they end: a held
    /// worker that comes back stays held until then, or until the person releases it.
    restored_holds: RwLock<HashMap<String, (String, i64)>>,
}

#[derive(Debug, Clone)]
struct PendingDelegation {
    role: String,
    task: String,
    context_files: Vec<String>,
    rigor: Option<crate::rigor::Rigor>,
}

#[derive(Debug, Clone)]
struct Landed {
    commit: String,
    automatic: bool,
    risk: Option<crate::verify::Risk>,
    at: std::time::Instant,
}

/// One source of changes to the code, for the changes sidebar: a worker's branch (still
/// working, waiting for review, or landed) or the checkout's own uncommitted edits.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ChangeGroup {
    /// `None` for the checkout's uncommitted edits.
    pub worker_id: Option<String>,
    pub role: Option<String>,
    /// `working`, `review`, `landed`, `kept` (finished, not proposed) or `uncommitted`.
    pub state: &'static str,
    pub files: Vec<crate::isolation::FileChange>,
}

/// Where a proposed merge's checks stand.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum VerificationState {
    Running {
        checks: Vec<crate::verify::Check>,
    },
    Done {
        report: crate::verify::VerificationReport,
    },
}

impl Harness {
    pub fn new(
        registry: RoleRegistry,
        workspaces: Workspaces,
        store: Store,
        session_id: impl Into<String>,
        events: EventSink,
    ) -> Self {
        let worker_slots = Arc::new(tokio::sync::Semaphore::new(
            registry.limits.max_parallel_workers,
        ));
        // The level the person saved for this project, which the worktree hook also reads:
        // an engine opened without being told starts where they left it, not at the default.
        let autonomy = crate::autonomy::load(workspaces.project_root());
        Self {
            worker_slots,
            registry: RwLock::new(registry),
            workspaces,
            store: Mutex::new(store),
            session_id: session_id.into(),
            events,
            workers: RwLock::new(HashMap::new()),
            pending_merges: RwLock::new(HashMap::new()),
            rate_limited: RwLock::new(Vec::new()),
            orchestrator_run: RwLock::new(None),
            cancels: RwLock::new(HashMap::new()),
            holds: RwLock::new(HashMap::new()),
            watch_pass: Mutex::new(()),
            claude_quota: RwLock::new(None),
            extras: RwLock::new(Default::default()),
            notes: RwLock::new(None),
            verifications: RwLock::new(HashMap::new()),
            verify_slots: Arc::new(tokio::sync::Semaphore::new(1)),
            autonomy: RwLock::new(autonomy),
            approvals: RwLock::new(HashMap::new()),
            approved: RwLock::new(Default::default()),
            landing: Mutex::new(Default::default()),
            landed: RwLock::new(HashMap::new()),
            worker_numbers: RwLock::new(HashMap::new()),
            discarded: RwLock::new(Default::default()),
            plans: RwLock::new(HashMap::new()),
            night: RwLock::new(None),
            night_stop: RwLock::new(None),
            revisions: RwLock::new(HashMap::new()),
            auto_fixes: RwLock::new(HashMap::new()),
            recoveries: RwLock::new(HashMap::new()),
            rigors: RwLock::new(HashMap::new()),
            choices: RwLock::new(HashMap::new()),
            pull_requests: RwLock::new(HashMap::new()),
            directory: RwLock::new(None),
            head_context: RwLock::new(None),
            head_busy: std::sync::atomic::AtomicBool::new(false),
            head_turns: std::sync::atomic::AtomicU64::new(0),
            closed: tokio::sync::watch::channel(false).0,
            restored_holds: RwLock::new(HashMap::new()),
        }
    }

    /// The project is being closed. Queued and held work stops waiting without being
    /// marked as anything — the next open queues it again — and plans stop moving;
    /// workers already running carry on to the end.
    pub fn close(&self) {
        self.closed.send_replace(true);
    }

    pub fn is_closed(&self) -> bool {
        *self.closed.borrow()
    }

    /// Give this engine's head agent the other projects to work in.
    pub async fn set_directory(&self, directory: crate::directory::Directory) {
        *self.directory.write().await = Some(directory);
    }

    /// The projects this engine's head agent can work in, if it is the home folder's.
    pub async fn directory(&self) -> Option<crate::directory::Directory> {
        self.directory.read().await.clone()
    }

    /// Replace the skills and MCP servers workers get from their next delegation on.
    pub async fn set_extras(&self, extras: crate::extensions::WorkerExtras) {
        *self.extras.write().await = extras;
    }

    /// Turn notes on (with their folder) or off. Takes effect for the head agent when it
    /// next starts; the tools answer straight away.
    pub async fn set_notes(&self, notes: Option<crate::notes::Notes>) {
        if let Some(notes) = &notes {
            if let Err(error) = notes.ensure() {
                tracing::warn!("notes folder not ready: {error:#}");
            }
        }
        *self.notes.write().await = notes;
    }

    pub async fn notes(&self) -> Option<crate::notes::Notes> {
        self.notes.read().await.clone()
    }

    /// An agent's write to the notes, recorded so the person sees what was learned.
    pub async fn write_note(
        &self,
        path: &str,
        content: &str,
        mode: crate::notes::WriteMode,
    ) -> Result<crate::notes::Written> {
        let notes = self
            .notes()
            .await
            .context("notes are turned off in Settings")?;
        let written = notes.write_as_agent(path, content, mode)?;
        self.record(HarnessEvent::NoteWritten {
            path: written.path.clone(),
            created: written.created,
        })
        .await;
        Ok(written)
    }

    pub async fn extras_snapshot(&self) -> crate::extensions::WorkerExtras {
        self.extras.read().await.clone()
    }

    pub async fn autonomy(&self) -> crate::autonomy::Autonomy {
        *self.autonomy.read().await
    }

    /// Takes effect from the next delegation and the next finished verification. Saving
    /// it to the project is the caller's business; this is the live setting.
    pub async fn set_autonomy(&self, level: crate::autonomy::Autonomy) {
        *self.autonomy.write().await = level;
    }

    /// The latest Claude quota this session has seen, as `(observed_at, windows)`.
    pub async fn claude_quota_snapshot(&self) -> Option<(i64, Vec<crate::quota::QuotaWindow>)> {
        self.claude_quota.read().await.clone()
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// The fleet as it stands, cloned out of its lock.
    pub async fn registry_snapshot(&self) -> RoleRegistry {
        self.registry.read().await.clone()
    }

    /// Replace the fleet for every delegation from here on.
    ///
    /// Workers are spawned per delegation, so a swap needs no process to be restarted —
    /// the next `delegate` resolves against the new registry. The head agent's brief is
    /// argv-baked into its long-lived process and cannot be rewritten, so callers should
    /// tell it what changed; its `list_roles` tool reads through to this, so it can
    /// always re-check.
    pub async fn swap_registry(&self, registry: RoleRegistry) {
        *self.registry.write().await = registry;
    }

    pub fn workspaces(&self) -> &Workspaces {
        &self.workspaces
    }

    fn emit(&self, event: HarnessEvent) {
        let _ = self.events.send(event);
    }

    /// Persist an event as well as broadcasting it, so a session can be replayed.
    async fn record(&self, mut event: HarnessEvent) {
        if let HarnessEvent::WorkerSpawned {
            worker_id, number, ..
        } = &mut event
        {
            let mut numbers = self.worker_numbers.write().await;
            let next = numbers.len() as u32 + 1;
            *number = *numbers.entry(worker_id.clone()).or_insert(next);
        }
        if let Err(err) = self
            .store
            .lock()
            .await
            .append_event(&self.session_id, &event)
        {
            tracing::warn!("failed to persist event: {err}");
        }
        self.emit(event);
    }

    pub async fn list_roles(&self) -> Vec<RoleInfo> {
        self.registry
            .read()
            .await
            .roles
            .iter()
            .map(|(name, role)| RoleInfo {
                name: name.clone(),
                provider: role.provider.as_str().to_string(),
                model: role.model.clone(),
                isolation: role.isolation.as_str().to_string(),
                can_edit_files: role
                    .effective_tools()
                    .iter()
                    .any(|t| t == "Edit" || t == "Write"),
                brief: role.brief.clone(),
                available: None,
                unavailable_reason: None,
            })
            .collect()
    }

    /// The fleet, with each backend probed for whether it can actually run.
    ///
    /// Probed concurrently: a fleet with several unreachable local servers would
    /// otherwise stall session startup by the timeout, once per role.
    pub async fn list_roles_probed(&self) -> Vec<RoleInfo> {
        // Cloned rather than probed under the lock: a probe waits on a network timeout,
        // and holding the registry for that long would stall every delegation.
        let snapshot: Vec<(String, crate::roles::Role)> = self
            .registry
            .read()
            .await
            .roles
            .iter()
            .map(|(name, role)| (name.clone(), role.clone()))
            .collect();

        let probes = snapshot.iter().map(|(name, role)| async move {
            (name.clone(), crate::availability::probe(role).await)
        });
        let results: Vec<_> = futures::future::join_all(probes).await;

        let mut roles = self.list_roles().await;
        for info in &mut roles {
            if let Some((_, probe)) = results.iter().find(|(name, _)| *name == info.name) {
                info.available = Some(probe.available);
                info.unavailable_reason = probe.reason.clone();
            }
        }
        roles
    }

    /// Note that a provider is rate-limited. Delegation to it sheds to fallbacks until
    /// [`Harness::clear_rate_limit`] is called.
    pub async fn mark_rate_limited(&self, provider: &str) {
        let mut limited = self.rate_limited.write().await;
        if !limited.iter().any(|p| p == provider) {
            tracing::warn!("{provider} is rate-limited; shedding to fallback roles");
            limited.push(provider.to_string());
        }
    }

    pub async fn clear_rate_limit(&self, provider: &str) {
        self.rate_limited.write().await.retain(|p| p != provider);
    }

    /// Providers currently shedding to fallbacks, for the limits panel.
    ///
    /// This is the only limit information Claude actually gives us: not how much room is
    /// left, but that we have already run out. Worth showing plainly for that reason.
    pub async fn rate_limited_providers(&self) -> Vec<String> {
        self.rate_limited.read().await.clone()
    }

    pub async fn is_rate_limited(&self, provider: &str) -> bool {
        self.rate_limited.read().await.iter().any(|p| p == provider)
    }

    async fn upsert(&self, record: WorkerRecord) {
        self.workers.write().await.insert(record.id.clone(), record);
    }

    async fn set_status(&self, worker_id: &str, status: WorkerStatus) {
        if let Some(record) = self.workers.write().await.get_mut(worker_id) {
            record.status = status;
        }
        self.record(HarnessEvent::WorkerStatusChanged {
            worker_id: worker_id.to_string(),
            status,
        })
        .await;
    }

    /// Token totals for the rolling window that actually governs a subscription.
    pub async fn usage_window(&self, seconds: i64) -> Result<Vec<crate::store::ProviderUsage>> {
        self.store.lock().await.usage_window(seconds)
    }

    /// [`crate::store::Store::usage_by_role`].
    pub async fn usage_by_role(&self, seconds: i64) -> Result<Vec<crate::store::ProviderUsage>> {
        self.store.lock().await.usage_by_role(seconds)
    }

    pub async fn session_usage(&self) -> Result<crate::store::ProviderUsage> {
        self.store.lock().await.session_usage(&self.session_id)
    }
}

/// How much of an earlier step's report a dependent step's brief carries.
const HANDOVER_CHARS: usize = 1_500;

/// A worker's latest transcript lines a snapshot replays onto its card.
const SNAPSHOT_TRANSCRIPT_LINES: usize = 40;

/// How many times the head agent may send one change back by itself. Past this, what is
/// still wrong is the person's call.
const MAX_HEAD_REVISIONS: u32 = 2;

/// How many times checks on one proposed merge are run again because the person's branch
/// moved while they ran, before it is left for the person instead of landing by itself.
const MAX_REVERIFY: u32 = 2;

/// A worker from an earlier run of the app, put back together from its recorded events.
/// `None` when nothing records it starting.
fn restored_record(
    worker_id: &str,
    branch: &str,
    history: &[HarnessEvent],
) -> Option<WorkerRecord> {
    let (role, task) = history.iter().rev().find_map(|e| match e {
        HarnessEvent::WorkerSpawned { role, task, .. } => Some((role.clone(), task.clone())),
        _ => None,
    })?;
    let finished = history.iter().rev().find_map(|e| match e {
        HarnessEvent::WorkerFinished {
            summary,
            usage,
            is_error,
            ..
        } => Some((summary.clone(), *usage, *is_error)),
        _ => None,
    });
    let cancelled = history.iter().rev().find_map(|e| match e {
        HarnessEvent::WorkerStatusChanged { status, .. } => Some(*status),
        _ => None,
    }) == Some(WorkerStatus::Cancelled);
    let (summary, usage, is_error, status) = match finished {
        Some((summary, usage, is_error)) => {
            let status = if cancelled {
                WorkerStatus::Cancelled
            } else if is_error {
                WorkerStatus::Failed
            } else {
                WorkerStatus::Done
            };
            (summary, usage, is_error, status)
        }
        None => (
            "Meridian closed before this worker finished; what it had committed is on its \
             branch."
                .to_string(),
            Usage::default(),
            true,
            WorkerStatus::Failed,
        ),
    };
    Some(WorkerRecord {
        id: worker_id.to_string(),
        role,
        status,
        task,
        summary,
        usage,
        diff: None,
        branch: Some(branch.to_string()),
        is_error,
    })
}

/// An event as a worker's saved transcript keeps it: a tool call's input cut down to the
/// fields that say what it was for (the file, the command, the pattern), and long text
/// cut short.
fn trim_for_transcript(event: &HarnessEvent) -> HarnessEvent {
    const KEEP: &[&str] = &[
        "file_path",
        "path",
        "command",
        "pattern",
        "url",
        "description",
    ];
    const TEXT_CHARS: usize = 4_000;
    match event {
        HarnessEvent::ToolCall {
            run_id,
            tool_use_id,
            name,
            input,
        } => {
            let mut kept = serde_json::Map::new();
            if let Some(fields) = input.as_object() {
                for key in KEEP {
                    if let Some(serde_json::Value::String(value)) = fields.get(*key) {
                        let value: String = value.chars().take(300).collect();
                        kept.insert((*key).to_string(), serde_json::Value::String(value));
                    }
                }
            }
            HarnessEvent::ToolCall {
                run_id: run_id.clone(),
                tool_use_id: tool_use_id.clone(),
                name: name.clone(),
                input: serde_json::Value::Object(kept),
            }
        }
        HarnessEvent::AssistantText {
            run_id,
            text,
            partial,
        } if text.chars().count() > TEXT_CHARS => HarnessEvent::AssistantText {
            run_id: run_id.clone(),
            text: format!("{}…", text.chars().take(TEXT_CHARS).collect::<String>()),
            partial: *partial,
        },
        other => other.clone(),
    }
}

/// What a worker stopped by its time limit reports.
fn timed_out_outcome(minutes: u64) -> agents::RunOutcome {
    agents::RunOutcome {
        text: format!(
            "Stopped after {minutes} minutes, the time limit for a worker \
             (limits.worker_timeout_mins in roles.toml). Anything written so far was kept on \
             its branch."
        ),
        is_error: true,
        ..Default::default()
    }
}

/// What a stopped worker reports. Worded for the head agent as much as the person: it
/// should not retry work someone deliberately stopped.
fn stopped_outcome() -> agents::RunOutcome {
    agents::RunOutcome {
        text: "Stopped by the user before finishing. Anything written so far was kept on \
               the branch; do not retry this task unless asked."
            .into(),
        is_error: true,
        cancelled: true,
        ..Default::default()
    }
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spawned(id: &str) -> HarnessEvent {
        HarnessEvent::WorkerSpawned {
            worker_id: id.into(),
            role: "builder".into(),
            provider: "mock".into(),
            model: None,
            isolation: "worktree".into(),
            cwd: String::new(),
            number: 1,
            task: "Add export".into(),
            model_reason: None,
        }
    }

    fn finished(id: &str, is_error: bool) -> HarnessEvent {
        HarnessEvent::WorkerFinished {
            worker_id: id.into(),
            summary: "did it".into(),
            usage: Usage::default(),
            diff: None,
            is_error,
        }
    }

    fn status(id: &str, status: WorkerStatus) -> HarnessEvent {
        HarnessEvent::WorkerStatusChanged {
            worker_id: id.into(),
            status,
        }
    }

    #[test]
    fn a_worker_with_no_story_is_not_restored() {
        assert!(restored_record("w-1", "harness/w-1", &[]).is_none());
        assert!(restored_record("w-1", "harness/w-1", &[finished("w-1", false)]).is_none());
    }

    #[test]
    fn a_restored_worker_ends_as_its_story_did() {
        let done = restored_record(
            "w-1",
            "harness/w-1",
            &[
                spawned("w-1"),
                status("w-1", WorkerStatus::Running),
                finished("w-1", false),
            ],
        )
        .unwrap();
        assert_eq!(done.status, WorkerStatus::Done);
        assert_eq!(
            (done.role.as_str(), done.task.as_str()),
            ("builder", "Add export")
        );
        assert_eq!(done.branch.as_deref(), Some("harness/w-1"));
        assert!(!done.is_error);

        let failed = restored_record(
            "w-1",
            "harness/w-1",
            &[spawned("w-1"), finished("w-1", true)],
        )
        .unwrap();
        assert_eq!(failed.status, WorkerStatus::Failed);

        let stopped = restored_record(
            "w-1",
            "harness/w-1",
            &[
                spawned("w-1"),
                status("w-1", WorkerStatus::Cancelled),
                finished("w-1", true),
            ],
        )
        .unwrap();
        assert_eq!(stopped.status, WorkerStatus::Cancelled);
    }

    #[test]
    fn a_worker_cut_off_by_the_app_closing_is_restored_as_failed_with_why() {
        let record = restored_record(
            "w-1",
            "harness/w-1",
            &[spawned("w-1"), status("w-1", WorkerStatus::Running)],
        )
        .unwrap();
        assert_eq!(record.status, WorkerStatus::Failed);
        assert!(record.is_error);
        assert!(
            record.summary.contains("closed before"),
            "{}",
            record.summary
        );
    }

    #[test]
    fn a_worker_sent_back_after_a_stop_is_restored_by_how_its_last_pass_ended() {
        // Stopped, then revised: the revision's pass finished cleanly.
        let record = restored_record(
            "w-1",
            "harness/w-1",
            &[
                spawned("w-1"),
                status("w-1", WorkerStatus::Cancelled),
                finished("w-1", true),
                status("w-1", WorkerStatus::Preparing),
                status("w-1", WorkerStatus::Running),
                finished("w-1", false),
            ],
        )
        .unwrap();
        assert_eq!(record.status, WorkerStatus::Done);
    }

    #[test]
    fn a_transcript_keeps_what_a_tool_call_was_for_and_cuts_long_text() {
        let call = HarnessEvent::ToolCall {
            run_id: "r".into(),
            tool_use_id: "t".into(),
            name: "Write".into(),
            input: serde_json::json!({
                "file_path": "src/lib.rs",
                "content": "x".repeat(10_000),
                "command": "é".repeat(500),
                "count": 3,
            }),
        };
        let HarnessEvent::ToolCall { input, .. } = trim_for_transcript(&call) else {
            panic!("still a tool call");
        };
        let fields = input.as_object().unwrap();
        assert_eq!(fields["file_path"], "src/lib.rs");
        assert!(
            !fields.contains_key("content"),
            "the file's body isn't kept"
        );
        assert!(
            !fields.contains_key("count"),
            "only text fields that say what it was for"
        );
        assert_eq!(fields["command"].as_str().unwrap().chars().count(), 300);

        // Cut by characters, never inside one.
        let long = HarnessEvent::AssistantText {
            run_id: "r".into(),
            text: "ü".repeat(5_000),
            partial: false,
        };
        let HarnessEvent::AssistantText { text, .. } = trim_for_transcript(&long) else {
            panic!("still text");
        };
        assert_eq!(text.chars().count(), 4_001);
        assert!(text.ends_with('…'));

        let short = HarnessEvent::AssistantText {
            run_id: "r".into(),
            text: "fine".into(),
            partial: true,
        };
        assert_eq!(trim_for_transcript(&short), short);
    }
}
