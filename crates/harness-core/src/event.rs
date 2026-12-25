//! The normalized event vocabulary.
//!
//! Every agent backend — the Claude CLI's stream-json, Codex's `exec --json`, a plain
//! OpenAI-compatible HTTP response — is translated into these events. Nothing downstream
//! (the store, the CLI renderer, the Tauri UI) knows which CLI produced what.

use serde::{Deserialize, Serialize};

/// Token accounting for a single run. Fields mirror the Anthropic usage block; backends
/// that report less simply leave the cache fields at zero.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_creation_input_tokens: u64,
    #[serde(default)]
    pub cache_read_input_tokens: u64,
}

impl Usage {
    /// Everything the model had to look at, cached or not.
    pub fn total_input(&self) -> u64 {
        self.input_tokens + self.cache_creation_input_tokens + self.cache_read_input_tokens
    }

    pub fn add(&mut self, other: &Usage) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.cache_creation_input_tokens += other.cache_creation_input_tokens;
        self.cache_read_input_tokens += other.cache_read_input_tokens;
    }
}

/// Who sent a finished change back for another pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevisedBy {
    #[default]
    Person,
    Head,
    /// Its checks failed and Meridian sent it back before anyone saw it.
    Checks,
    /// It stalled, looped, or its provider failed, and Meridian gave it another go.
    Supervisor,
}

/// Lifecycle of a delegated worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerStatus {
    Queued,
    /// Waiting on the shared-isolation advisory lock.
    Blocked,
    /// Building the worktree: copying files in and installing dependencies.
    Preparing,
    /// Proposed by the head agent, waiting for the person to approve it (autonomy `Ask`).
    AwaitingApproval,
    /// Edit work held back because its provider's five-hour window is nearly spent. It
    /// starts on its own when the window resets, or sooner if the person says so.
    Held,
    Running,
    Done,
    Failed,
    Cancelled,
}

impl WorkerStatus {
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Cancelled)
    }
}

/// Summary of what a worktree-isolated worker changed.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffStat {
    pub files_changed: usize,
    pub insertions: usize,
    pub deletions: usize,
    /// Repo-relative paths, for the UI's file list.
    pub files: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HarnessEvent {
    /// A backend session came up. `provider` is the Claude CLI's `firstParty` / `console`
    /// distinction where available — the signal that OAuth, not an API key, is in play.
    SessionStarted {
        run_id: String,
        backend_session_id: Option<String>,
        provider: Option<String>,
        model: Option<String>,
        tools: Vec<String>,
        mcp_servers: Vec<String>,
        /// Servers from `mcp_servers` that did not connect (failed, or waiting on auth).
        #[serde(default)]
        mcp_failed: Vec<String>,
    },
    AssistantText {
        run_id: String,
        text: String,
        /// True for incremental deltas, false for a settled block.
        partial: bool,
    },
    Thinking {
        run_id: String,
        text: String,
    },
    ToolCall {
        run_id: String,
        tool_use_id: String,
        name: String,
        input: serde_json::Value,
    },
    ToolResult {
        run_id: String,
        tool_use_id: String,
        content: String,
        is_error: bool,
    },
    /// An image an agent's tool returned: a screenshot it took, a picture it opened.
    /// Parsed with `data` (base64); the app saves it and sends the UI `path` instead, so
    /// neither the event log nor the UI channel carries the bytes.
    ToolImage {
        run_id: String,
        tool_use_id: String,
        media_type: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        data: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        path: String,
    },
    WorkerSpawned {
        worker_id: String,
        role: String,
        provider: String,
        model: Option<String>,
        isolation: String,
        cwd: String,
        /// The worker's spoken number — "worker 3" — in the order this session started
        /// them. Ids are UUIDs nobody can say; the engine fills this in when it records
        /// the event, so every spawn path gets one.
        #[serde(default)]
        number: u32,
        /// What it was asked to do.
        #[serde(default)]
        task: String,
        /// Why it runs on another model than its role's own, when it does. See
        /// [`crate::difficulty`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model_reason: Option<String>,
    },
    WorkerStatusChanged {
        worker_id: String,
        status: WorkerStatus,
    },
    WorkerFinished {
        worker_id: String,
        summary: String,
        usage: Usage,
        diff: Option<DiffStat>,
        is_error: bool,
    },
    /// The person sent a finished worker's change back with comments; it is making
    /// another pass on the same branch. `WorkerFinished` follows as usual.
    /// A worker was sent to its role's fallback because the role's subscription was
    /// nearly spent and the fallback had more room. See `allowance`.
    WorkerRouted {
        worker_id: String,
        from: String,
        to: String,
        reason: String,
    },
    WorkerRevising {
        worker_id: String,
        /// 1 for the first pass after the original.
        revision: u32,
        /// The message it was given.
        feedback: String,
        /// Who sent it back: the person, the head agent, or Meridian's own checks.
        #[serde(default)]
        by: RevisedBy,
        /// The model this pass runs on.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// Why that isn't the role's own model, when it isn't.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model_reason: Option<String>,
    },
    /// A worker's branch was pushed and a pull request opened (or started in the browser).
    PullRequestOpened {
        worker_id: String,
        url: String,
        number: Option<u64>,
        /// The branch name on the remote.
        remote_branch: String,
    },
    /// A merge the orchestrator proposed. Never acted on without a human click.
    MergeRequested {
        worker_id: String,
        branch: String,
        diff: DiffStat,
    },
    /// A delegation the person must approve before it runs (autonomy `Ask`).
    DelegationRequested {
        worker_id: String,
        role: String,
        task: String,
    },
    DelegationApproved {
        worker_id: String,
    },
    /// A watcher found something, or what it found was started or dismissed.
    WatchUpdated {
        finding: crate::watch::Finding,
    },
    /// Approved work waiting for a free slot (or a usage window) before it starts. Nothing
    /// is on disk for it yet, so this is what brings it back if Meridian closes first:
    /// a queued worker with no later start, finish or stop is queued again on reopening.
    WorkerQueued {
        worker_id: String,
        role: String,
        task: String,
        #[serde(default)]
        context_files: Vec<String>,
        /// The plan and step it runs, when it is a plan's step. A plan's steps come back
        /// with their plan, not as loose workers.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plan_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step_id: Option<String>,
    },
    /// A worker held back until its provider's usage window resets.
    WorkerHeld {
        worker_id: String,
        role: String,
        task: String,
        /// Why, in a sentence the inbox can show as is.
        reason: String,
        /// Unix seconds when it will start on its own.
        until: i64,
    },
    DelegationDeclined {
        worker_id: String,
        reason: String,
    },
    /// A merge landed — by a person's click, or by itself under an autonomy level that
    /// allows it.
    MergeLanded {
        worker_id: String,
        branch: String,
        commit: String,
        automatic: bool,
        /// What verification made of it, when it was checked.
        #[serde(default)]
        risk: Option<crate::verify::Risk>,
    },
    /// A merge the autonomy level would have landed, that could not be (a conflict, most
    /// likely). It stays proposed for the person.
    MergeNotLanded {
        worker_id: String,
        reason: String,
    },
    /// A landed merge, undone.
    MergeReverted {
        worker_id: String,
        commit: String,
    },
    /// A plan was proposed, edited, or moved on — the whole plan, so the board redraws
    /// from one event.
    PlanUpdated {
        plan: crate::plan::Plan,
    },
    /// The night shift moved on: started, scored, tried something, or ended.
    NightUpdated {
        report: Box<crate::night::NightReport>,
    },
    /// Every step of a running plan reached a final state.
    PlanFinished {
        plan_id: String,
        title: String,
        outcome: String,
    },
    /// Checks began on a proposed merge's branch.
    VerificationStarted {
        worker_id: String,
    },
    /// One check finished; the card fills in as they do.
    VerificationCheck {
        worker_id: String,
        check: crate::verify::Check,
    },
    /// Every check is done and the change has a risk level.
    VerificationFinished {
        worker_id: String,
        report: crate::verify::VerificationReport,
        /// It failed in a way its worker can fix, and is going straight back to it (see
        /// `WorkerRevising` with `by: checks`): nobody needs to act on this report.
        #[serde(default)]
        fixing: bool,
    },
    /// The subscription's own account of how much of each limit window is used.
    ///
    /// Claude's stream-json output carries a `rate_limit_event` with every turn —
    /// server-reported utilization and reset times for the five-hour and weekly windows.
    /// A real figure, not an estimate from token counts.
    QuotaReport {
        run_id: String,
        provider: String,
        /// `allowed`, `allowed_warning`, or `rejected` once a limit is hit.
        status: String,
        windows: Vec<crate::quota::QuotaWindow>,
    },

    /// The head agent started one of Claude Code's own subagents (`system/task_started`).
    SubagentStarted {
        run_id: String,
        task_id: String,
        tool_use_id: String,
        /// The agent definition it runs — for a native role, the role's name.
        subagent_type: String,
        description: String,
        /// The points under `Done when:` in its prompt. See [`crate::done`].
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        done_when: Vec<String>,
    },

    /// A running subagent's progress (`system/task_progress`): the tool it last used and
    /// what it is doing, in the CLI's own words.
    SubagentProgress {
        run_id: String,
        task_id: String,
        description: String,
        last_tool: Option<String>,
        total_tokens: u64,
    },

    /// A subagent finished (`system/task_notification`).
    SubagentFinished {
        run_id: String,
        task_id: String,
        status: String,
        summary: String,
        /// Every token the subagent spent across all its requests. The head agent's own
        /// `result` usage does not include these.
        total_tokens: u64,
    },

    /// Claude wants to use a tool it may not use without asking (a shell command, an
    /// edit); its turn waits until the person answers with `answer_permission`.
    PermissionRequest {
        run_id: String,
        request_id: String,
        tool: String,
        /// What it would do, in its own words: "Create file notes.txt".
        description: String,
        /// The tool's input, e.g. `{"command": "git add roles.toml"}`.
        input: serde_json::Value,
        /// What "always allow" would add, e.g. `Bash(git add roles.toml)`.
        rules: Vec<String>,
    },
    /// The person answered a `PermissionRequest`, or it lapsed (the turn was stopped).
    PermissionResolved {
        run_id: String,
        request_id: String,
        allowed: bool,
    },

    /// The person stopped the head agent's turn. The turn's own `RunFinished` still
    /// follows, with `is_error` set — this is what lets a UI show it as stopped rather
    /// than failed.
    TurnInterrupted {
        run_id: String,
    },

    /// What the person typed to the head agent. Recorded so a conversation can be
    /// shown again after a restart; the CLI's own transcript is not ours to read.
    UserMessage {
        run_id: String,
        text: String,
        /// Images attached to it, as the paths they were saved to.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<String>,
    },

    /// A long-lived agent process (the head agent) ended without being asked to: it
    /// crashed, was killed, or its CLI quit. Whatever turn it was on is over.
    HeadExited {
        run_id: String,
    },

    /// The person started a new conversation with the head agent: what came before is
    /// no longer its context, and the chat starts over from here.
    ConversationReset {
        run_id: String,
    },

    /// Something the harness told the head agent on its own: a background worker
    /// finished, a plan ended, checks failed. Kept apart from [`HarnessEvent::UserMessage`]
    /// so it is never shown, or replayed, as words the person typed.
    HeadNotice {
        run_id: String,
        text: String,
        /// Kept for the head agent's next turn rather than starting one, so the window
        /// should not show it as thinking.
        #[serde(default)]
        held: bool,
    },

    /// Emitted from the Claude CLI's `system/api_retry`. `error` carries the category,
    /// e.g. `rate_limit` — the hook for backpressure.
    ApiRetry {
        run_id: String,
        attempt: u32,
        max_retries: u32,
        retry_delay_ms: u64,
        error: String,
    },
    RunFinished {
        run_id: String,
        text: String,
        usage: Usage,
        /// Client-side estimate, and notional under subscription auth. A burn signal, not a bill.
        cost_usd: Option<f64>,
        is_error: bool,
    },
    Error {
        run_id: String,
        message: String,
    },
    /// How many tokens a run's first request carried: system prompt, tool definitions and
    /// context, before any work. Every later request re-reads at least this much, so it is
    /// the number that shows whether a run is carrying more than it needs.
    PromptSize {
        run_id: String,
        tokens: u64,
    },
    /// How much a long-lived conversation (the head agent's) carries at the end of a turn:
    /// the size of the turn's last request. The next turn reads at least this much again.
    ContextSize {
        run_id: String,
        tokens: u64,
    },
    /// A head agent turn, past its first, read most of its conversation without the
    /// cache: every token of it was billed again at full weight. One now and then is the
    /// cache expiring after a quiet hour; a run of them means something keeps changing
    /// the prompt's prefix.
    CacheMiss {
        run_id: String,
        /// Tokens the turn read without the cache (written to it, or not cached at all).
        uncached: u64,
        /// Tokens it read from the cache.
        cached: u64,
    },
    /// An agent wrote to the notes folder: what it learned, for the person to see.
    NoteWritten {
        path: String,
        created: bool,
    },
    /// A Claude run failed because its sign-in did (expired, revoked, refresh refused).
    /// Follows that run's `RunFinished`.
    SignInProblem {
        run_id: String,
        message: String,
    },
}

impl HarnessEvent {
    /// The run or worker this event belongs to, for routing in the UI.
    pub fn stream_key(&self) -> &str {
        match self {
            Self::SessionStarted { run_id, .. }
            | Self::AssistantText { run_id, .. }
            | Self::Thinking { run_id, .. }
            | Self::ToolCall { run_id, .. }
            | Self::ToolResult { run_id, .. }
            | Self::ToolImage { run_id, .. }
            | Self::ApiRetry { run_id, .. }
            | Self::TurnInterrupted { run_id }
            | Self::PermissionRequest { run_id, .. }
            | Self::PermissionResolved { run_id, .. }
            | Self::QuotaReport { run_id, .. }
            | Self::SubagentStarted { run_id, .. }
            | Self::SubagentProgress { run_id, .. }
            | Self::SubagentFinished { run_id, .. }
            | Self::UserMessage { run_id, .. }
            | Self::HeadNotice { run_id, .. }
            | Self::HeadExited { run_id }
            | Self::ConversationReset { run_id }
            | Self::RunFinished { run_id, .. }
            | Self::Error { run_id, .. }
            | Self::PromptSize { run_id, .. }
            | Self::ContextSize { run_id, .. }
            | Self::CacheMiss { run_id, .. }
            | Self::SignInProblem { run_id, .. } => run_id,
            Self::WorkerSpawned { worker_id, .. }
            | Self::WorkerStatusChanged { worker_id, .. }
            | Self::WorkerFinished { worker_id, .. }
            | Self::WorkerRevising { worker_id, .. }
            | Self::WorkerRouted { worker_id, .. }
            | Self::PullRequestOpened { worker_id, .. }
            | Self::MergeRequested { worker_id, .. }
            | Self::DelegationRequested { worker_id, .. }
            | Self::DelegationApproved { worker_id }
            | Self::WorkerQueued { worker_id, .. }
            | Self::WorkerHeld { worker_id, .. }
            | Self::DelegationDeclined { worker_id, .. }
            | Self::MergeLanded { worker_id, .. }
            | Self::MergeNotLanded { worker_id, .. }
            | Self::MergeReverted { worker_id, .. }
            | Self::VerificationStarted { worker_id }
            | Self::VerificationCheck { worker_id, .. }
            | Self::VerificationFinished { worker_id, .. } => worker_id,
            Self::PlanUpdated { plan } => &plan.id,
            Self::WatchUpdated { finding } => &finding.id,
            Self::PlanFinished { plan_id, .. } => plan_id,
            Self::NightUpdated { report } => &report.id,
            Self::NoteWritten { path, .. } => path,
        }
    }
}
