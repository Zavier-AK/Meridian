/** Mirrors `harness_core::event::HarnessEvent` — serde tags the variant as `type`. */
export type Usage = {
  input_tokens: number;
  output_tokens: number;
  cache_creation_input_tokens: number;
  cache_read_input_tokens: number;
};

export type DiffStat = {
  files_changed: number;
  insertions: number;
  deletions: number;
  files: string[];
};

export type WorkerStatus =
  | "queued"
  | "blocked"
  | "preparing"
  | "awaiting_approval"
  | "held"
  | "running"
  | "done"
  | "failed"
  | "cancelled";

export type HarnessEvent =
  | { type: "session_started"; run_id: string; backend_session_id: string | null; provider: string | null; model: string | null; tools: string[]; mcp_servers: string[]; mcp_failed: string[] }
  | { type: "assistant_text"; run_id: string; text: string; partial: boolean }
  | { type: "thinking"; run_id: string; text: string }
  | { type: "tool_call"; run_id: string; tool_use_id: string; name: string; input: unknown }
  | { type: "tool_result"; run_id: string; tool_use_id: string; content: string; is_error: boolean }
  | { type: "tool_image"; run_id: string; tool_use_id: string; media_type: string; path?: string }
  | { type: "subagent_started"; run_id: string; task_id: string; tool_use_id: string; subagent_type: string; description: string }
  | { type: "worker_spawned"; worker_id: string; role: string; provider: string; model: string | null; isolation: string; cwd: string; number?: number; task?: string; model_reason?: string }
  | { type: "worker_status_changed"; worker_id: string; status: WorkerStatus }
  | { type: "watch_updated"; finding: WatchFinding }
  | { type: "worker_held"; worker_id: string; role: string; task: string; reason: string; until: number }
  | { type: "worker_queued"; worker_id: string; role: string; task: string; context_files?: string[]; plan_id?: string; step_id?: string }
  | { type: "worker_finished"; worker_id: string; summary: string; usage: Usage; diff: DiffStat | null; is_error: boolean }
  | { type: "merge_requested"; worker_id: string; branch: string; diff: DiffStat }
  | { type: "worker_routed"; worker_id: string; from: string; to: string; reason: string }
  | { type: "worker_revising"; worker_id: string; revision: number; feedback: string; by?: "person" | "head" | "checks" | "supervisor"; model?: string; model_reason?: string }
  | { type: "pull_request_opened"; worker_id: string; url: string; number: number | null; remote_branch: string }
  | { type: "delegation_requested"; worker_id: string; role: string; task: string }
  | { type: "delegation_approved"; worker_id: string }
  | { type: "delegation_declined"; worker_id: string; reason: string }
  | { type: "merge_landed"; worker_id: string; branch: string; commit: string; automatic: boolean; risk: Risk | null }
  | { type: "merge_not_landed"; worker_id: string; reason: string }
  | { type: "merge_reverted"; worker_id: string; commit: string }
  | { type: "plan_updated"; plan: Plan }
  | { type: "plan_finished"; plan_id: string; title: string; outcome: string }
  | { type: "night_updated"; report: NightReport }
  | { type: "verification_started"; worker_id: string }
  | { type: "verification_check"; worker_id: string; check: VerifyCheck }
  | { type: "verification_finished"; worker_id: string; report: VerificationReport; fixing?: boolean }
  | { type: "api_retry"; run_id: string; attempt: number; max_retries: number; retry_delay_ms: number; error: string }
  | { type: "run_finished"; run_id: string; text: string; usage: Usage; cost_usd: number | null; is_error: boolean }
  | { type: "error"; run_id: string; message: string }
  | { type: "sign_in_problem"; run_id: string; message: string }
  | { type: "prompt_size"; run_id: string; tokens: number }
  | { type: "note_written"; path: string; created: boolean }
  | { type: "turn_interrupted"; run_id: string }
  | { type: "permission_request"; run_id: string; request_id: string; tool: string; description: string; input: unknown; rules: string[] }
  | { type: "permission_resolved"; run_id: string; request_id: string; allowed: boolean }
  | {
      type: "quota_report";
      run_id: string;
      provider: string;
      status: string;
      windows: QuotaWindow[];
    }
  | { type: "user_message"; run_id: string; text: string; attachments?: string[] }
  /** Something Meridian told the head agent on its own: a worker finished, a plan ended. */
  | { type: "head_notice"; run_id: string; text: string; held?: boolean }
  | { type: "cache_miss"; run_id: string; uncached: number; cached: number }
  /** The head agent's process ended on its own; its turn is over. */
  | { type: "head_exited"; run_id: string }
  /** The person started a new conversation; the chat starts over from here. */
  | { type: "conversation_reset"; run_id: string };

/** Mirrors `harness_core::isolation::Patch`. */
export type Patch = {
  text: string;
  truncated: boolean;
  total_lines: number;
};

export type Role = {
  name: string;
  provider: string;
  model: string | null;
  isolation: string;
  can_edit_files: boolean;
  brief: string | null;
  available: boolean;
  unavailable_reason: string | null;
};

/** What a candidate project directory offers, checked before starting a session. */
export type ProjectStatus = {
  exists: boolean;
  is_git_repo: boolean;
  /** Workers branch from a commit, so a brand-new repository can't run them yet. */
  has_commits: boolean;
  has_roles_file: boolean;
};

export type SessionInfo = {
  session_id: string;
  project_root: string;
  mcp_url: string;
  roles: Role[];
  backends: DetectedBackend[];
  resumed_head_session: boolean;
  /** Meridian's home folder, opened at launch, rather than one of the person's projects. */
  home: boolean;
};

/** What came back at launch: the project that was in front, and any that would not open. */
export type Reopened = {
  active: string | null;
  failed: { project_root: string; error: string }[];
};

export type DetectedModel = {
  id: string;
  capability: "chat" | "embedding";
};

export type DetectedBackend = {
  id: string;
  label: string;
  available: boolean;
  message: string;
  base_url: string | null;
  models: DetectedModel[];
};

export type ModelOption = {
  /** Codex `-c key=value` overrides this option implies, e.g. model_provider. */
  provider_opts?: Record<string, string>;
  id: string;
  label: string;
  provider: string;
  model: string;
  base_url: string | null;
};

export type ConfigurableRole = {
  name: string;
  provider: string;
  model: string | null;
  base_url: string | null;
  isolation: string;
  options: ModelOption[];
  blocked_reason: string | null;
};

export type FleetInspection = {
  backends: DetectedBackend[];
  roles: ConfigurableRole[];
};

export type RoleModelPatch = {
  /** Move the role onto a different backend. Omitted keeps the current one. */
  provider?: string | null;
  provider_opts?: Record<string, string>;
  role_name: string;
  model: string;
  base_url: string | null;
};

export type Worker = {
  id: string;
  /** The project it works in. Set by the window, which keeps every project's workers. */
  project?: string;
  /** Spoken number — "worker 3" — in the order the session started them. */
  number?: number;
  role: string;
  provider: string;
  /** What it runs on, and why when that isn't its role's own model ("easy: a small edit"). */
  model?: string;
  modelReason?: string;
  isolation: string;
  cwd: string;
  status: WorkerStatus;
  summary: string;
  usage: Usage;
  diff: DiffStat | null;
  branch: string | null;
  is_error: boolean;
  startedAt: number;
  /** The tool the worker is using right now, while it runs. */
  currentTool: string | null;
  /** Recent tool calls and messages, newest last — what the worker is actually doing. */
  activity: WorkerActivity[];
  /** Checks on its proposed merge, once one is proposed. */
  verification: Verification | null;
  /** What it was asked to do — shown while it waits for approval. */
  task?: string;
  /** While held for the usage window: why, and when (unix seconds) it starts on its own. */
  held?: { reason: string; until: number } | null;
  /** Set once its merge landed, so it can be undone. */
  landed?: { commit: string; automatic: boolean } | null;
  /** Set once the person discarded its change, so it isn't offered for review again. */
  discarded?: boolean;
  /** How many times it was sent back for another pass. */
  revision?: number;
  /** Tokens its first request carried: what every request re-reads at least. */
  promptTokens?: number;
  /** The pull request opened from its branch. */
  pullRequest?: PullRequest | null;
};

/** A comment on one line of a worker's diff. Mirrors `revise::ReviewComment`. */
export type ReviewComment = {
  file: string;
  line: number | null;
  removed: boolean;
  excerpt: string | null;
  text: string;
};

/** Mirrors `publish::PrDraft`. */
export type PrDraft = {
  title: string;
  body: string;
  remote_branch: string;
  base: string;
  draft: boolean;
};

export type GhState = "missing" | "signed_out" | "ready";

/** Mirrors `publish::PrPlan`. */
export type PrPlan = {
  suggested: PrDraft;
  remote: GitRemote | null;
  gh: GhState;
};

/** Mirrors `publish::PullRequest`. */
export type PullRequest = {
  url: string;
  number: number | null;
  remote_branch: string;
  via: "gh" | "browser" | "pushed_only";
};

/** Mirrors `publish::PrStatus`. */
export type PrStatus = {
  state: string;
  draft: boolean;
  passed: number;
  failed: number;
  pending: number;
  failing: string[];
};

// ---------- GitHub view ----------

export type GitRemote = { name: string; url: string; github: { owner: string; repo: string } | null };

/** Mirrors `github::RepoSummary`. */
export type RepoSummary = {
  /** Relative to the project; "" for the project folder itself. */
  path: string;
  name: string;
  kind: "project" | "submodule" | "nested";
  branch: string | null;
  upstream: string | null;
  ahead: number;
  behind: number;
  changed: number;
  has_commits: boolean;
  remote: GitRemote | null;
};

/** Mirrors `github::BranchInfo`. */
export type BranchInfo = {
  name: string;
  current: boolean;
  upstream: string | null;
  ahead: number;
  behind: number;
  gone: boolean;
  updated: number;
  subject: string;
  merged: boolean;
  worker: string | null;
};

/** Mirrors `github::PullRequestSummary`. */
export type PullRequestSummary = {
  number: number;
  title: string;
  url: string;
  head: string;
  base: string;
  author: string;
  draft: boolean;
  review: string | null;
  checks: PrStatus;
  updated_at: string;
};

export type PullRequestsView = {
  gh: GhState;
  items: PullRequestSummary[];
  /** Pull requests this session opened, by worker. */
  opened: { worker_id: string; url: string }[];
};

/** How much runs without the person. Mirrors `Autonomy` in the engine. */
export type Autonomy = "ask" | "review" | "land_safe" | "land_most";

// ---------- Verification before merge ----------

export type Risk = "low" | "medium" | "high";

export type VerifyFinding = {
  severity: string;
  file?: string | null;
  line?: number | null;
  message: string;
};

export type VerifyCheck = {
  kind: "signals" | "command" | "review" | "proof";
  name: string;
  status: "passed" | "failed" | "skipped" | "error";
  summary: string;
  output?: string;
  risk?: Risk;
  findings?: VerifyFinding[];
  reviewer?: string;
};

export type VerificationReport = {
  risk: Risk;
  /** False when nothing actually checked the change. */
  verified: boolean;
  reasons: string[];
  checks: VerifyCheck[];
  /** How hard it was checked, and why that level. */
  rigor?: "quick" | "standard" | "thorough";
  rigor_reason?: string;
  /** Screenshots of the running app, before and after the change. */
  shots?: ProofShot[];
  /** What was agreed "done" means before the work began, and how the change measured up. */
  done?: DonePoint[];
};

/** Mirrors `done::DoneItem`. `unsure`: a reviewer couldn't tell; `unchecked`: nothing looked. */
export type DonePoint = { text: string; status: "met" | "unmet" | "unsure" | "unchecked"; evidence?: string };

export type ProofShot = { page: string; when: "before" | "after"; path: string; note?: string };

export type Verification =
  | { state: "running"; checks: VerifyCheck[] }
  | { state: "done"; report: VerificationReport };

export type UsageRow = {
  provider: string;
  input_tokens: number;
  output_tokens: number;
  cache_creation_tokens: number;
  cache_read_tokens: number;
  cost_usd: number;
  runs: number;
};

/** One rendered item in the head transcript. */
export type ChatItem =
  | { kind: "user"; text: string; images?: string[]; attached?: number; route?: Route }
  /** Images an agent's tools returned, in a row: screenshots it took, pictures it opened. */
  | { kind: "shots"; runId: string; paths: string[] }
  /** `streaming` while deltas are still arriving for this block; gone once it settles. */
  | { kind: "assistant"; text: string; streaming?: true }
  | { kind: "tool"; name: string; toolUseId?: string; workerId?: string }
  | { kind: "notice"; text: string; tone: "info" | "warn" | "error"; planId?: string }
  /** An agent saved something to the notes. */
  | { kind: "note"; path: string; created: boolean }
  /** What a plugin command printed. */
  | { kind: "output"; title: string; ok: boolean; text: string }
  /** A merge that landed, with the way back. */
  | { kind: "landed"; workerId: string; text: string; undone: boolean }
  /** Something the head agent asked to do, waiting for the person's yes or no. */
  | {
      kind: "permission";
      requestId: string;
      tool: string;
      description: string;
      detail: string | null;
      rules: string[];
      state: "waiting" | "sending" | "allowed" | "denied" | "lapsed";
    };

export type PermissionDecision = "allow" | "always" | "deny";
/** What a permission card can answer: a decision, or "trust" (stop asking in this project). */
export type PermissionAnswer = PermissionDecision | "trust";

export const totalInput = (u: Usage) =>
  u.input_tokens + u.cache_creation_input_tokens + u.cache_read_input_tokens;

/** One open project, as the switcher sees it. Mirrors `ProjectView` in the Tauri shell. */
export type ProjectView = {
  project_root: string;
  name: string;
  active: boolean;
  /** Whether its head agent is up. A suspended project costs no subscription quota. */
  live: boolean;
  running_workers: number;
  pending_merges: number;
  home: boolean;
};

/**
 * Engine events are tagged with their project.
 *
 * Every open project emits on one Tauri channel, and `HarnessEvent` carries only run and
 * worker ids, so without this tag two projects' streams could not be told apart.
 */
export type ProjectHarnessEvent = HarnessEvent & { project: string };

export type QuotaState = "available" | "stale" | "missing";

export type QuotaWindow = {
  label: string;
  used_percent: number;
  /** Unix seconds when the window resets, when the vendor says. */
  resets_at: number | null;
};

/**
 * What a provider says is left.
 *
 * `missing` is rendered as unknown, never as zero — Claude exposes no readable quota, so
 * a percentage for it would be invented rather than measured.
 */
export type ProviderQuota = {
  provider: string;
  state: QuotaState;
  observed_at: number | null;
  windows: QuotaWindow[];
  note: string | null;
};

export type QuotaReport = {
  providers: ProviderQuota[];
  rate_limited: string[];
};

/** One line of a worker's live activity. */
export type WorkerActivity =
  | { kind: "tool"; name: string; detail: string | null }
  | { kind: "text"; text: string };

// ---------- Tools & Skills, Settings ----------

export type SkillInfo = {
  name: string;
  description: string;
  source: "bundled" | "library";
  enabled: boolean;
  origin: string | null;
  path: string | null;
};

export type ImportReport = {
  imported: string[];
  skipped: [string, string][];
};

/** Claude Code's own `mcpServers` entry shape. */
export type McpServerConfig = {
  command?: string;
  args?: string[];
  env?: Record<string, string>;
  type?: string;
  url?: string;
  headers?: Record<string, string>;
};

export type RoleTools = {
  name: string;
  provider: string;
  isolation: string;
  tools: string[];
  native: boolean;
};

/** The router's decision on a message. Mirrors `harness_core::router::Route`. */
export type Route = {
  lane: "question" | "general" | "build";
  role: string | null;
  risk: "low" | "medium" | "high";
  reason: string;
  source: "rules" | "model";
  millis: number;
};

export type RouterSettings = {
  enabled: boolean;
  use_model: boolean;
  questions_to_side_chat: boolean;
};

export type AppSettings = {
  default_model: string | null;
  max_turns: number;
  notifications: boolean;
  base: string | null;
  accent: string | null;
  accent_2: string | null;
  /** A pairing from `fonts.ts`. */
  font: string;
  voice: VoiceSettings;
  /** OpenRouter models offered in the fleet editor, e.g. `qwen/qwen3-coder`. */
  openrouter_models: string[];
  notes: { enabled: boolean; folder: string | null };
  /** The folder the app opens at launch; `null` is `~/Documents/Meridian Home`. */
  home_folder?: string | null;
  /** The moving ASCII layer behind the window. Mirrors `settings::BackgroundSettings`. */
  background?: BackgroundSettings;
  router?: RouterSettings;
};

export type BackgroundSettings = {
  style: "off" | "liquid" | "tide" | "current" | "ripple" | "leaves" | "sakura";
  /** 0.1 to 1. */
  intensity: number;
  /** 0 (still) to 2. */
  speed: number;
  /** Character cell height in pixels, 8 to 18. */
  grain: number;
  /** Its own colours; `null` follows the theme's accents. */
  accent: string | null;
  accent_2: string | null;
  /** Fade it out across the middle of the window, so it frames the reading area. */
  clear_middle?: boolean;
};

export type NoteInfo = { path: string; title: string; modified: number; bytes: number };
export type NotesListing = { folder: string; notes: NoteInfo[] };

export type OpenRouterStatus = {
  source: "saved" | "environment" | null;
  /** The key's last few characters. */
  hint: string | null;
};

export type OpenRouterKeyInfo = {
  label: string | null;
  usage: number | null;
  limit: number | null;
  free_tier: boolean;
};

export type OpenRouterCatalogModel = {
  id: string;
  name: string;
  context_length: number | null;
  prompt_per_million: number | null;
  completion_per_million: number | null;
  tools: boolean;
};

/** What the head agent's CLI reported about MCP servers when it last started. */
export type McpStatus = { connected: string[]; failed: string[] };

// ---------- Plan board ----------

export type StepInput = {
  id: string;
  title: string;
  role: string;
  task: string;
  context_files: string[];
  depends_on: string[];
  rigor?: "quick" | "standard" | "thorough";
  /** What must be true for the step to be finished; each point is checked. */
  done_when?: string[];
  /** Set only when the head agent judged the step itself; Meridian judges it otherwise. */
  difficulty?: "easy" | "normal" | "hard";
};

export type StepState =
  | "planned"
  | "waiting"
  | "running"
  | "checking"
  | "review"
  | "landed"
  | "failed"
  | "skipped";

export type PlanStep = StepInput & {
  state: StepState;
  worker_id: string | null;
  note: string | null;
};

export type Plan = {
  id: string;
  title: string;
  summary: string;
  /** `paused`: was running when Meridian closed; nothing moves until it is run again. */
  status: "draft" | "running" | "paused" | "finished" | "discarded";
  steps: PlanStep[];
};

// ---------- Night shift ----------

/** Mirrors `harness_core::night::NightConfig`. */
export type NightConfig = {
  mode: "review" | "metric";
  goal: string;
  /** Review: the tasks, done in order. */
  tasks: string[];
  /** Review: builds and reviews per task, the first included. */
  max_rounds: number;
  /** Review: who reviews; `null` uses the project's reviewer. */
  reviewer: string | null;
  metric: string;
  direction: "higher" | "lower";
  guard: string | null;
  role: string;
  max_experiments: number;
  max_hours: number;
  timeout_secs: number;
};

export type Experiment = {
  n: number;
  worker_id: string;
  summary: string;
  score: number | null;
  kept: boolean;
  reason: string;
};

export type NightReport = {
  id: string;
  config: NightConfig;
  status: "running" | "finished" | "stopped";
  branch: string;
  baseline: number | null;
  best: number | null;
  experiments: Experiment[];
  started_at: number;
  finished_at: number | null;
  ended_because: string | null;
  proposed_as: string | null;
  tasks: NightTask[];
};

/** Mirrors `harness_core::night::NightTask`. */
export type NightTask = {
  n: number;
  task: string;
  state: "waiting" | "building" | "reviewing" | "revising" | "accepted" | "needs_you" | "failed";
  worker_id: string | null;
  rounds: number;
  findings: string[];
  summary: string;
  files: string[];
};

// ---------- Voice ----------

export type WhisperSize = "tiny.en" | "base.en" | "small.en";

/** Mirrors `voice::VoiceSettings` in the app shell. */
export type VoiceSettings = {
  enabled: boolean;
  hotkey: string;
  stt_model: WhisperSize;
  confidence: number;
  laya_idle_minutes: number;
  speak_replies: boolean;
  pause_ms: number;
  agent: boolean;
  agent_model: string;
  browser: boolean;
  browser_model: string;
  about_me: string;
  speech_engine: "natural" | "system";
  speech_voice: string;
  system_voice: string;
  speech_rate: number;
  handsfree_idle_secs: number;
  laya_first: boolean;
};

export type Pane = "chat" | "plan" | "night" | "preview" | "tools" | "settings" | "fleet" | "limits" | "projects";
export type StatusTopic = "overview" | "workers" | "waiting" | "plan" | "night" | "limits";

/** Mirrors `harness_core::voice::VoiceAction`. */
export type VoiceAction =
  | { action: "navigate"; pane: Pane }
  | { action: "switch_project"; project: string }
  | { action: "open_worker"; worker: string }
  | { action: "status"; topic: StatusTopic }
  | { action: "ask_head"; text: string }
  | { action: "stop_turn" }
  | { action: "stop_worker"; worker: string }
  | { action: "approve_merge"; worker: string }
  | { action: "reject_merge"; worker: string; reason: string | null }
  | { action: "undo_merge"; worker: string }
  | { action: "approve_delegation"; worker: string }
  | { action: "decline_delegation"; worker: string; reason: string | null }
  | { action: "set_autonomy"; level: Autonomy }
  | { action: "run_plan" }
  | { action: "discard_plan" }
  | { action: "plan_feedback"; note: string }
  | { action: "stop_night" }
  | { action: "propose_night" }
  | { action: "night_setup"; goal: string | null }
  | { action: "open_app"; name: string }
  | { action: "open_url"; url: string }
  | { action: "open_folder"; path: string }
  | { action: "reveal_project" }
  | { action: "open_project_in_editor" }
  | { action: "search"; query: string; site: string; browser: string | null }
  | { action: "media"; app: "spotify" | "music" | null; control: "play" | "pause" | "next" | "previous" }
  | { action: "play_playlist"; app: "spotify" | "music" | null; name: string }
  | { action: "play_query"; app: "spotify" | "music" | null; query: string }
  | { action: "new_note"; text: string }
  | { action: "remind"; text: string; when: unknown }
  | { action: "draft_email"; to: string; subject: string; body: string }
  | { action: "browser_do"; step: unknown; describe: string }
  | { action: "stop_browsing" }
  | { action: "open_project"; path: string }
  | { action: "new_project"; name: string; parent: string | null }
  | { action: "close_project"; project: string | null }
  | { action: "send_chat"; text: string | null }
  | { action: "set_role_model"; role: string; model: string; provider: string | null }
  | { action: "preview"; url: string | null }
  | { action: "extension"; kind: "skill" | "mcp"; name: string; change: "enable" | "disable" | "remove" }
  | { action: "import_skills"; url: string }
  | { action: "new_skill"; name: string; description: string }
  | { action: "add_mcp_server"; name: string; command: string | null; args: string[]; url: string | null }
  | { action: "set_setting"; key: string; value: string }
  | { action: "start_night"; goal: string; metric: string; higher_is_better: boolean; guard: string | null; role: string | null }
  | { action: "system"; control: { control: string; percent?: number } }
  | { action: "confirm" }
  | { action: "cancel" };

export type VoiceOutcome =
  | { outcome: "act"; action: VoiceAction; confirm: boolean; describe: string }
  | { outcome: "clarify"; question: string }
  | { outcome: "reply"; text: string }
  | { outcome: "to_head"; text: string }
  | { outcome: "nothing" };

export type Interpretation = {
  transcript: string;
  outcome: VoiceOutcome;
  source: "matcher" | "laya" | "fallback" | "agent";
  confidence: number | null;
  laya_ms: number | null;
  reply: string | null;
};

export type VoicePending = { action: VoiceAction; describe: string };

/** `voice://heard`: what was said, what it came to, and what was done about it. */
export type Heard = {
  interpretation: Interpretation;
  pending: VoicePending | null;
  done: string | null;
  error: string | null;
  speak: boolean;
};

export type VoicePhase = "idle" | "listening" | "transcribing" | "thinking" | "error";

export type LayaState =
  | { state: "not_installed"; hint: string }
  | { state: "stopped"; downloaded: boolean | null }
  | { state: "loading"; file: string | null; received: number; total: number | null }
  | { state: "ready" }
  | { state: "failed"; error: string };

export type VoiceStatus = {
  built: boolean;
  settings: VoiceSettings;
  whisper_downloaded: boolean;
  whisper_megabytes: number;
  laya: LayaState;
  speech_ready: boolean;
  speech_downloaded: boolean;
  speech_hint: string | null;
  listening: boolean;
  pending: VoicePending | null;
};

/** How to say a reply, from `voice_say`. */
export type Spoken = {
  wav: string | null;
  system_voice: string;
  rate: number;
  fallback: string | null;
};

export type VoiceProgress = {
  what: "whisper" | "laya" | "speech";
  file: string | null;
  received: number;
  total: number | null;
};

/** Mirrors `isolation::FileChange`. */
export type FileChange = {
  path: string;
  insertions: number;
  deletions: number;
  binary: boolean;
  added: boolean;
};

/** Mirrors `engine::ChangeGroup`: one worker's changes, or the checkout's uncommitted ones. */
export type ChangeGroup = {
  worker_id: string | null;
  role: string | null;
  state: "working" | "review" | "kept" | "landed" | "uncommitted";
  files: FileChange[];
};

/** Mirrors `account::ClaudeAccount`. */
export type ClaudeAccount = {
  path: string | null;
  version: string | null;
  logged_in: boolean;
  method: string | null;
  problem: string | null;
};

/** Something that moved between two parts of the system, for the flow view. */
export type Flow = {
  at: number;
  /** Node ids: "you", "head", "branch", "github", or a worker id. */
  from: string;
  to: string;
  fromLabel: string;
  toLabel: string;
  kind: "message" | "reply" | "task" | "result" | "review" | "checks" | "landed" | "undone" | "revision" | "pr" | "ask";
  text: string;
  workerId?: string;
  /** The project it happened in, so Flow can narrow to one. */
  project?: string;
};

/** 8,412 → "8.4k", 1,250,000 → "1.3M": prompt sizes, where the exact count is noise. */
export function compactTokens(tokens: number): string {
  if (!Number.isFinite(tokens)) return "—";
  const n = Math.max(0, Math.round(tokens));
  if (n < 1000) return String(n);
  // Rounded first, so 9,960 reads "10k" rather than "10.0k" and 999,800 "1M" not "1000k".
  const k = n / 1000;
  if (Number(k.toFixed(1)) < 10) return `${k.toFixed(1)}k`;
  if (Math.round(k) < 1000) return `${Math.round(k)}k`;
  const m = n / 1_000_000;
  return Number(m.toFixed(1)) < 10 ? `${m.toFixed(1).replace(/\.0$/, "")}M` : `${Math.round(m)}M`;
}

// ---------- Plugins ----------

export type PluginCommandSpec = {
  id: string;
  title: string;
  run: string | null;
  prompt: string | null;
  timeout_secs: number | null;
};

export type PluginManifest = {
  name: string;
  title: string | null;
  version: string | null;
  description: string | null;
  commands: PluginCommandSpec[];
  hooks: { on: string[]; run: string; timeout_secs: number | null }[];
  panels: { id: string; title: string; entry: string }[];
  mcp_servers: Record<string, McpServerConfig>;
};

/** Mirrors `plugins::Plugin`. */
export type Plugin = {
  key: string;
  scope: "installed" | "project";
  dir: string;
  manifest: PluginManifest | null;
  error: string | null;
  skills: string[];
  digest: string;
  state: "off" | "on" | "changed" | "broken";
  data_dir: string;
};

/** Mirrors `plugins::CommandOutput`. */
export type PluginCommandOutput = {
  exit_code: number | null;
  output: string;
  truncated: boolean;
  timed_out: boolean;
};

export function pluginTitle(plugin: Plugin): string {
  return plugin.manifest?.title || plugin.manifest?.name || plugin.key.split(":")[1] || plugin.key;
}

/** Mirrors `harness_core::watch`. */
export type WatchMode = "off" | "ask" | "auto";

export type WatchSchedule = {
  name: string;
  /** Local time, HH:MM. */
  at: string;
  /** mon … sun; empty is every day. */
  days: string[];
  to: "head" | "build";
  task: string;
  mode: WatchMode;
};

export type AgentWatch = {
  name: string;
  every_mins: number;
  look: string;
  rule: string;
  act: string;
  tools: string[];
  mode: WatchMode;
  model: string;
};

/** Mirrors `harness_core::metric_watch::MetricWatch`. */
export type MetricWatch = {
  name: string;
  command: string;
  every_mins: number;
  above: number | null;
  below: number | null;
  regress_pct: number | null;
  better: "higher" | "lower";
  task: string;
  to: "head" | "build";
  mode: WatchMode;
  timeout_secs: number;
};

export type MetricState = {
  last_run: number;
  readings: { at: number; value: number; wrong: boolean }[];
  breached_at: number | null;
  note: string | null;
};

export type WatchConfig = {
  enabled: boolean;
  interval_mins: number;
  ci: WatchMode;
  issues: WatchMode;
  issue_label: string;
  reviews: WatchMode;
  schedules: WatchSchedule[];
  agents: AgentWatch[];
  metrics?: MetricWatch[];
};

export type WatchFinding = {
  id: string;
  source: "ci" | "issue" | "review" | "schedule" | "agent" | "metric";
  title: string;
  summary: string;
  detail: string;
  url: string | null;
  action: { type: "delegate"; role: string | null; task: string } | { type: "head"; text: string };
  auto: boolean;
  state: { state: "waiting" } | { state: "started"; worker_id: string | null } | { state: "dismissed" };
  found_at: number;
};

export type WatchStatus = {
  config: WatchConfig;
  findings: WatchFinding[];
  last_poll: number;
  note: string | null;
  agent_runs: Record<string, number>;
  agent_notes: Record<string, string>;
  metrics?: Record<string, MetricState>;
};
