/**
 * How the shell's events become what the window shows: the chat, the worker table, the
 * flow log. Pure functions of the previous state and one event, so they can be tested
 * without the app around them.
 */
import type {
  Autonomy,
  ChatItem,
  Flow,
  HarnessEvent,
  Verification,
  VerificationReport,
  Worker,
  WorkerActivity,
} from "./types";

/**
 * The chat after one event. `headRun` is the head agent's run id; the first
 * `session_started` sets it.
 */
export function reduceChat(
  prev: ChatItem[],
  event: HarnessEvent,
  headRun: { current: string | null },
): ChatItem[] {
  switch (event.type) {
    case "merge_landed":
      return [
        ...prev,
        {
          kind: "landed",
          workerId: event.worker_id,
          text: event.automatic
            ? `Landed ${event.worker_id} automatically${event.risk ? ` — ${event.risk} risk` : ""}.`
            : `Merged ${event.worker_id} into your branch.`,
          undone: false,
        },
      ];

    case "merge_reverted":
      return prev.map((item) =>
        item.kind === "landed" && item.workerId === event.worker_id ? { ...item, undone: true } : item,
      );

    case "plan_updated": {
      // One line per plan, when it first appears: waiting for the person (the dial is on
      // Ask), or already running. Later updates are the Plan tab's business.
      const plan = event.plan;
      if (plan.status !== "draft" && plan.status !== "running" && plan.status !== "paused") return prev;
      if (prev.some((item) => item.kind === "notice" && item.planId === plan.id)) return prev;
      const steps = `${plan.steps.length} step${plan.steps.length === 1 ? "" : "s"}`;
      return [
        ...prev,
        {
          kind: "notice",
          tone: "info",
          planId: plan.id,
          text:
            plan.status === "draft"
              ? `Proposed a plan — "${plan.title}", ${steps}. Run it from the Plan tab.`
              : plan.status === "paused"
                ? `The plan "${plan.title}" was paused when Meridian closed. Carry on from the Plan tab.`
                : `Started a plan — "${plan.title}", ${steps}. Follow it on the Plan tab.`,
        },
      ];
    }

    case "head_notice":
      if (event.run_id !== headRun.current) return prev;
      return [...prev, { kind: "notice", tone: "info", text: noticeLine(event.text) }];

    case "cache_miss":
      if (event.run_id !== headRun.current) return prev;
      return [...prev, { kind: "notice", tone: "warn", text: cacheMissLine(event.uncached) }];

    case "note_written":
      return [...prev, { kind: "note", path: event.path, created: event.created }];

    case "night_updated": {
      // Only the ending is chat-worthy; the tab carries the progress.
      const report = event.report;
      if (report.status === "running" || report.proposed_as) return prev;
      const kept = report.experiments.filter((e) => e.kept).length;
      return [
        ...prev,
        {
          kind: "notice",
          tone: kept > 0 ? "info" : "warn",
          text: `Night shift ${report.status === "stopped" ? "stopped" : "finished"} (${report.ended_because ?? "done"}): ${kept} of ${report.experiments.length} experiment(s) kept. The report is on the Night tab.`,
        },
      ];
    }

    case "plan_finished":
      return [...prev, { kind: "notice", tone: "info", text: `Plan "${event.title}" finished.` }];

    case "merge_not_landed":
      return [
        ...prev,
        {
          kind: "notice",
          tone: "warn",
          text: `${event.worker_id} would have landed by itself but could not: ${event.reason}. It is waiting for you.`,
        },
      ];

    case "session_started":
      // The first session to appear is the head agent; workers come later.
      if (headRun.current === null && event.run_id.startsWith("orchestrator-")) headRun.current = event.run_id;
      return prev;

    case "assistant_text": {
      if (event.run_id !== headRun.current) return prev;

      // Each text block is its own bubble, as the history shows it. Deltas grow the block
      // still streaming; the settled block closes it with its full text, so nothing is
      // shown twice. A settled block with nothing streamed for it is a bubble of its own,
      // and so is the next block's first delta: blocks never run together.
      const last = prev[prev.length - 1];
      const open = last?.kind === "assistant" && last.streaming ? last : null;
      if (event.partial) {
        if (open) return [...prev.slice(0, -1), { ...open, text: open.text + event.text }];
        return [...prev, { kind: "assistant", text: event.text, streaming: true }];
      }
      if (open) return [...prev.slice(0, -1), { kind: "assistant", text: event.text || open.text }];
      return [...prev, { kind: "assistant", text: event.text }];
    }

    case "tool_call":
      if (event.run_id !== headRun.current) return prev;
      return [...prev, { kind: "tool", name: event.name, toolUseId: event.tool_use_id }];

    case "tool_image":
      return addShot(prev, event.run_id, event.path);

    case "tool_result": {
      // A delegation's result names the worker it started; linking the chip to it is what
      // makes "Delegating to a worker" clickable instead of a dead label.
      if (event.run_id !== headRun.current) return prev;
      const workerId = event.content.match(/w-[0-9a-f]{32}/)?.[0];
      if (!workerId) return prev;
      return prev.map((item) =>
        item.kind === "tool" && item.toolUseId === event.tool_use_id
          ? { ...item, workerId }
          : item,
      );
    }

    case "permission_request":
      if (event.run_id !== headRun.current) return prev;
      return [
        ...prev,
        {
          kind: "permission",
          requestId: event.request_id,
          tool: event.tool,
          description: event.description,
          detail: permissionDetail(event.input, event.description),
          rules: event.rules,
          state: "waiting",
        },
      ];

    case "permission_resolved":
      return prev.map((item) =>
        item.kind === "permission" && item.requestId === event.request_id
          ? { ...item, state: event.allowed ? "allowed" : "denied" }
          : item,
      );

    case "head_exited":
      // Only a head agent that's gone can't still be asking. The end of a turn is not
      // enough: a builder it started in the background keeps working, and asks, after
      // the head agent's own turn is over.
      if (event.run_id !== headRun.current) return prev;
      return prev.map((item) =>
        item.kind === "permission" && (item.state === "waiting" || item.state === "sending")
          ? { ...item, state: "lapsed" }
          : item,
      );

    case "turn_interrupted":
      if (event.run_id !== headRun.current) return prev;
      return [
        ...prev,
        { kind: "notice", tone: "info", text: "Stopped. Send a message to carry on from here." },
      ];

    case "merge_requested":
      return [
        ...prev,
        {
          kind: "notice",
          tone: "warn",
          text: `${event.worker_id} proposes ${event.diff.files_changed} file(s) on ${event.branch}. Review before it lands.`,
        },
      ];

    case "worker_routed":
      return [
        ...prev,
        {
          kind: "notice",
          tone: "info",
          text: `Sent ${event.worker_id} to ${event.to} instead of ${event.from}: ${event.reason}.`,
        },
      ];

    case "worker_revising":
      return [
        ...prev,
        {
          kind: "notice",
          tone: "info",
          text:
            event.by === "checks"
              ? `${event.worker_id}'s checks failed, so it went back to fix them before you look (revision ${event.revision}).`
              : event.by === "supervisor"
                ? `${event.worker_id} stalled or lost its connection, so it's getting one more go on its branch.`
                : `Sent ${event.worker_id} back for another pass (revision ${event.revision}). Its merge will be proposed again when it's done.`,
        },
      ];

    case "pull_request_opened":
      return [
        ...prev,
        {
          kind: "notice",
          tone: "info",
          text: event.number
            ? `Opened pull request #${event.number} for ${event.worker_id} (${event.remote_branch}).`
            : `Pushed ${event.worker_id} as ${event.remote_branch}.`,
        },
      ];

    case "api_retry":
      return [
        ...prev,
        {
          kind: "notice",
          tone: "warn",
          text: `${event.error} — retrying (${event.attempt}/${event.max_retries}).`,
        },
      ];

    case "error":
      return [...prev, { kind: "notice", tone: "error", text: event.message }];

    case "sign_in_problem":
      return [
        ...prev,
        {
          kind: "notice",
          tone: "error",
          text: "Claude's sign-in failed. The sign-in panel can reconnect the head agent or sign you in again.",
        },
      ];

    default:
      return prev;
  }
}

export function reduceWorkers(
  prev: Record<string, Worker>,
  event: HarnessEvent,
): Record<string, Worker> {
  switch (event.type) {
    case "worker_spawned":
      return {
        ...prev,
        [event.worker_id]: {
          id: event.worker_id,
          number: event.number || undefined,
          role: event.role,
          provider: event.provider,
          model: event.model ?? undefined,
          modelReason: event.model_reason,
          isolation: event.isolation,
          cwd: event.cwd,
          status: "running",
          summary: "",
          usage: {
            input_tokens: 0,
            output_tokens: 0,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
          },
          diff: null,
          branch: null,
          is_error: false,
          startedAt: Date.now(),
          currentTool: null,
          activity: [],
          verification: null,
          // An approved delegation spawns under the id it waited with; keep its task.
          task: event.task || prev[event.worker_id]?.task,
        },
      };

    case "worker_status_changed": {
      const existing = prev[event.worker_id];
      if (!existing) return prev;
      return {
        ...prev,
        [event.worker_id]: { ...existing, status: event.status, held: event.status === "held" ? existing.held : null },
      };
    }

    case "worker_held": {
      // Held before it spawned, so the worker may not be on the board yet.
      const existing = prev[event.worker_id];
      return {
        ...prev,
        [event.worker_id]: {
          ...(existing ?? {
            id: event.worker_id,
            provider: "",
            isolation: "",
            cwd: "",
            summary: "",
            usage: { input_tokens: 0, output_tokens: 0, cache_creation_input_tokens: 0, cache_read_input_tokens: 0 },
            diff: null,
            branch: null,
            is_error: false,
            startedAt: Date.now(),
            currentTool: null,
            activity: [],
            verification: null,
          }),
          role: event.role,
          task: event.task,
          status: "held",
          held: { reason: event.reason, until: event.until },
        },
      };
    }

    case "prompt_size": {
      // Workers run under their own id; anything else (the head, a reviewer) isn't one.
      const existing = prev[event.run_id];
      if (!existing) return prev;
      return { ...prev, [event.run_id]: { ...existing, promptTokens: event.tokens } };
    }

    case "worker_revising": {
      // Another pass on the same branch: the old result and checks no longer describe it.
      const existing = prev[event.worker_id];
      if (!existing) return prev;
      return {
        ...prev,
        [event.worker_id]: {
          ...existing,
          status: "preparing",
          summary: "",
          is_error: false,
          verification: null,
          currentTool: null,
          revision: event.revision,
          model: event.model ?? existing.model,
          modelReason: event.model_reason,
        },
      };
    }

    case "pull_request_opened": {
      const existing = prev[event.worker_id];
      if (!existing) return prev;
      return {
        ...prev,
        [event.worker_id]: {
          ...existing,
          pullRequest: {
            url: event.url,
            number: event.number,
            remote_branch: event.remote_branch,
            via: existing.pullRequest?.via ?? "gh",
          },
        },
      };
    }

    case "worker_finished": {
      const existing = prev[event.worker_id];
      if (!existing) return prev;
      return {
        ...prev,
        [event.worker_id]: {
          ...existing,
          // A stop arrives as its own status change first; `is_error` alone would call it
          // a failure.
          status: existing.status === "cancelled" ? "cancelled" : event.is_error ? "failed" : "done",
          currentTool: null,
          summary: event.summary,
          usage: event.usage,
          diff: event.diff,
          is_error: event.is_error,
        },
      };
    }

    case "merge_requested": {
      const existing = prev[event.worker_id];
      if (!existing) return prev;
      return {
        ...prev,
        [event.worker_id]: { ...existing, branch: event.branch, diff: event.diff },
      };
    }

    case "delegation_requested":
      return {
        ...prev,
        [event.worker_id]: {
          id: event.worker_id,
          role: event.role,
          provider: "",
          isolation: "",
          cwd: "",
          status: "awaiting_approval",
          summary: "",
          usage: { input_tokens: 0, output_tokens: 0, cache_creation_input_tokens: 0, cache_read_input_tokens: 0 },
          diff: null,
          branch: null,
          is_error: false,
          startedAt: Date.now(),
          currentTool: null,
          activity: [],
          verification: null,
          task: event.task,
        },
      };

    case "delegation_declined": {
      const existing = prev[event.worker_id];
      if (!existing) return prev;
      return {
        ...prev,
        [event.worker_id]: { ...existing, status: "cancelled", summary: `Declined: ${event.reason}` },
      };
    }

    case "merge_landed": {
      const existing = prev[event.worker_id];
      if (!existing) return prev;
      return {
        ...prev,
        [event.worker_id]: {
          ...existing,
          branch: null,
          landed: { commit: event.commit, automatic: event.automatic },
        },
      };
    }

    case "merge_reverted": {
      const existing = prev[event.worker_id];
      if (!existing) return prev;
      return { ...prev, [event.worker_id]: { ...existing, landed: null } };
    }

    case "verification_started":
    case "verification_check":
    case "verification_finished": {
      const existing = prev[event.worker_id];
      if (!existing) return prev;
      return {
        ...prev,
        [event.worker_id]: { ...existing, verification: reduceVerification(existing.verification, event) },
      };
    }

    // A worker's own stream: its run id is its worker id. Kept, rather than dropped, so
    // the rail shows what a worker is doing instead of only that it is running.
    case "tool_call": {
      const existing = prev[event.run_id];
      if (!existing) return prev;
      return {
        ...prev,
        [event.run_id]: {
          ...existing,
          currentTool: event.name,
          activity: pushActivity(existing.activity, {
            kind: "tool",
            name: event.name,
            detail: toolDetail(event.input),
          }),
        },
      };
    }

    case "assistant_text": {
      const existing = prev[event.run_id];
      if (!existing || event.partial || !event.text.trim()) return prev;
      return {
        ...prev,
        [event.run_id]: {
          ...existing,
          activity: pushActivity(existing.activity, { kind: "text", text: event.text.trim() }),
        },
      };
    }

    default:
      return prev;
  }
}

/** The engine's landing rule (`Autonomy::lands`), so a change about to land by itself is
 * not first announced as waiting for review. */
export function landsByItself(level: Autonomy, report: VerificationReport): boolean {
  if (level !== "land_safe" && level !== "land_most") return false;
  const ceiling = level === "land_safe" ? ["low"] : ["low", "medium"];
  return (
    report.verified &&
    ceiling.includes(report.risk) &&
    !report.checks.some((check) => check.status === "failed" || check.status === "error") &&
    !(report.done ?? []).some((point) => point.status === "unmet" || point.status === "unsure")
  );
}

export function reduceVerification(prev: Verification | null, event: HarnessEvent): Verification | null {
  switch (event.type) {
    case "verification_started":
      return { state: "running", checks: [] };
    case "verification_check":
      // A check can arrive without its start when the window opened mid-run.
      return prev?.state === "done"
        ? prev
        : { state: "running", checks: [...(prev?.checks ?? []), event.check] };
    case "verification_finished":
      return { state: "done", report: event.report };
    default:
      return prev;
  }
}

/** Recent activity only: a long-running worker would otherwise grow without bound. */
export const ACTIVITY_LIMIT = 40;

export function pushActivity(list: WorkerActivity[], item: WorkerActivity): WorkerActivity[] {
  const next = [...list, item];
  return next.length > ACTIVITY_LIMIT ? next.slice(next.length - ACTIVITY_LIMIT) : next;
}

/** The one argument that says what a tool call is about — a path, a command, a query. */
export function toolDetail(input: unknown): string | null {
  if (!input || typeof input !== "object") return null;
  const fields = input as Record<string, unknown>;
  for (const key of ["file_path", "path", "command", "pattern", "url", "description"]) {
    const value = fields[key];
    if (typeof value === "string" && value.trim()) {
      const line = value.trim().split("\n")[0];
      return line.length > 120 ? `${line.slice(0, 117)}…` : line;
    }
  }
  return null;
}

/** The command or file behind a permission request, when the description doesn't
 * already say it. */
export function permissionDetail(input: unknown, description: string): string | null {
  if (!input || typeof input !== "object") return null;
  const fields = input as Record<string, unknown>;
  for (const key of ["command", "file_path", "path", "url", "pattern"]) {
    const value = fields[key];
    if (typeof value === "string" && value.trim() && !description.includes(value.trim())) {
      return value.trim();
    }
  }
  return null;
}

/** What an event moved between the parts of the system, for the flow view. */
export function toFlow(
  event: HarnessEvent,
  headRun: string | null,
  workers: Record<string, Worker>,
): Flow | null {
  const at = Date.now();
  const name = (id: string, role?: string, number?: number) => {
    const worker = workers[id];
    const n = number ?? worker?.number;
    return `${n ? `#${n} ` : ""}${role ?? worker?.role ?? "worker"}`;
  };
  const flow = (from: string, fromLabel: string, to: string, toLabel: string, kind: Flow["kind"], text: string, workerId?: string): Flow => ({
    at, from, fromLabel, to, toLabel, kind, text, workerId,
  });
  switch (event.type) {
    case "user_message":
      return flow("you", "You", "head", "Head agent", "message", event.text);
    case "run_finished":
      if (event.run_id !== headRun || event.is_error || !event.text.trim()) return null;
      return flow("head", "Head agent", "you", "You", "reply", event.text);
    case "permission_request":
      if (event.run_id !== headRun) return null;
      return flow("head", "Head agent", "you", "You", "ask", `wants to: ${event.description}`);
    case "delegation_requested":
      return flow("head", "Head agent", "you", "You", "ask", `wants to start ${event.role}: ${event.task}`, event.worker_id);
    case "worker_spawned":
      return flow("head", "Head agent", event.worker_id, name(event.worker_id, event.role, event.number || undefined), "task", event.task ?? "", event.worker_id);
    case "worker_finished":
      return flow(event.worker_id, name(event.worker_id), "head", "Head agent", "result", event.summary, event.worker_id);
    case "merge_requested":
      return flow(event.worker_id, name(event.worker_id), "branch", "Your branch", "review", `${event.diff.files_changed} file(s), +${event.diff.insertions} −${event.diff.deletions}`, event.worker_id);
    case "verification_finished":
      return flow(event.worker_id, name(event.worker_id), "you", "You", "checks", `${event.report.verified ? "" : "unverified, "}${event.report.risk} risk`, event.worker_id);
    case "merge_landed":
      return flow(event.worker_id, name(event.worker_id), "branch", "Your branch", "landed", event.automatic ? "landed by itself" : "merged", event.worker_id);
    case "merge_reverted":
      return flow("branch", "Your branch", event.worker_id, name(event.worker_id), "undone", "the merge was undone", event.worker_id);
    case "worker_revising":
      if (event.by === "supervisor") {
        return flow("supervisor", "Supervisor", event.worker_id, name(event.worker_id), "revision", "stalled · one more go", event.worker_id);
      }
      return event.by === "checks"
        ? flow("checks", "Checks", event.worker_id, name(event.worker_id), "revision", `fixing failed checks · revision ${event.revision}`, event.worker_id)
        : event.by === "head"
          ? flow("head", "Head agent", event.worker_id, name(event.worker_id), "revision", `revision ${event.revision}`, event.worker_id)
          : flow("you", "You", event.worker_id, name(event.worker_id), "revision", `revision ${event.revision}`, event.worker_id);
    case "pull_request_opened":
      return flow(event.worker_id, name(event.worker_id), "github", "GitHub", "pr", event.number ? `#${event.number} · ${event.remote_branch}` : event.remote_branch, event.worker_id);
    default:
      return null;
  }
}

/** Events after which the code may look different. */
/**
 * What a project's engine says that belongs in the chat beside the head agent's own
 * words: its work landing, or not. The rest of a project's events show in the inbox,
 * Flow and the worker rail.
 */
export const PROJECT_CHAT_EVENTS = new Set<HarnessEvent["type"]>(["merge_landed", "merge_reverted", "merge_not_landed", "worker_routed"]);

export const CHANGES_CODE = new Set<HarnessEvent["type"]>([
  "worker_spawned",
  "worker_finished",
  "worker_revising",
  "merge_requested",
  "merge_landed",
  "merge_reverted",
  "run_finished",
  "permission_resolved",
]);

/** The head agent's earlier conversation, rebuilt from its recorded events. */
/** An agent's image joins the row of the one before it, from the same agent. */
export function addShot(prev: ChatItem[], runId: string, path: string | undefined): ChatItem[] {
  if (!path) return prev;
  const last = prev[prev.length - 1];
  if (last?.kind === "shots" && last.runId === runId) {
    return [...prev.slice(0, -1), { ...last, paths: [...last.paths, path] }];
  }
  return [...prev, { kind: "shots", runId, paths: [path] }];
}

/** Where history restored after a restart or a switch ends. */
export const EARLIER = "Earlier conversation above.";

/** The divider between conversations in the chat. */
export const NEW_CONVERSATION =
  "New conversation from here. The head agent doesn't remember anything above this line; workers and reviews carry on as before.";

export function historyToChat(events: HarnessEvent[]): ChatItem[] {
  let items: ChatItem[] = [];
  for (const event of events) {
    switch (event.type) {
      case "tool_image":
        items = addShot(items, event.run_id, event.path);
        break;
      case "user_message":
        items.push({ kind: "user", text: event.text, attached: event.attachments?.length });
        break;
      case "head_notice":
        items.push({ kind: "notice", tone: "info", text: noticeLine(event.text) });
        break;
      case "cache_miss":
        items.push({ kind: "notice", tone: "warn", text: cacheMissLine(event.uncached) });
        break;
      case "conversation_reset":
        // Earlier conversations stay readable above a divider; the head agent only
        // remembers what comes after the last one.
        if (items.length > 0) items.push({ kind: "notice", tone: "info", text: NEW_CONVERSATION });
        break;
      case "assistant_text":
        if (!event.partial) items.push({ kind: "assistant", text: event.text });
        break;
      case "tool_call":
        items.push({ kind: "tool", name: event.name, toolUseId: event.tool_use_id });
        break;
      case "turn_interrupted":
        items.push({ kind: "notice", tone: "info", text: "Stopped." });
        break;
      case "error":
        items.push({ kind: "notice", tone: "error", text: event.message });
        break;
      default:
        break;
    }
  }
  return items;
}

/** A head agent turn that paid full price for its conversation. */
function cacheMissLine(uncached: number): string {
  const k = Math.round(uncached / 1000);
  return `That turn read ${k}k tokens without the cache. Once after a quiet hour is normal; if it keeps happening, something is changing the head agent's prompt.`;
}

/** A harness notice to the head agent, as the chat shows it: Meridian's, not yours. */
export function noticeLine(text: string): string {
  return `Meridian told the head agent: ${text}`;
}

export function firstLine(text: string): string {
  const line = text.trim().split("\n")[0] ?? "";
  return line.length > 140 ? `${line.slice(0, 137)}…` : line;
}
