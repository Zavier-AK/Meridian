import { describe, expect, it } from "vitest";
import {
  ACTIVITY_LIMIT,
  EARLIER,
  NEW_CONVERSATION,
  firstLine,
  historyToChat,
  landsByItself,
  permissionDetail,
  pushActivity,
  reduceChat,
  reduceVerification,
  reduceWorkers,
  toFlow,
  toolDetail,
} from "./harnessReducers";
import type { ChatItem, HarnessEvent, Worker } from "./types";
import { ZERO, ev, report, worker } from "./test/fixtures";

const HEAD = "orchestrator-s1";

function chatOf(events: HarnessEvent[], head: { current: string | null } = { current: HEAD }): ChatItem[] {
  return events.reduce<ChatItem[]>((prev, e) => reduceChat(prev, e, head), []);
}

const started = (run_id: string) =>
  ev("session_started", { run_id, backend_session_id: null, provider: "claude", model: "opus", tools: [], mcp_servers: [], mcp_failed: [] });

describe("reduceChat", () => {
  it("streams deltas into one bubble and doesn't repeat the settled text", () => {
    const chat = chatOf([
      ev("assistant_text", { run_id: HEAD, text: "Hel", partial: true }),
      ev("assistant_text", { run_id: HEAD, text: "lo", partial: true }),
      ev("assistant_text", { run_id: HEAD, text: "Hello", partial: false }),
    ]);
    expect(chat).toEqual([{ kind: "assistant", text: "Hello" }]);
  });

  it("keeps two text blocks in a row apart, streamed or not", () => {
    expect(
      chatOf([
        ev("assistant_text", { run_id: HEAD, text: "First.", partial: false }),
        ev("assistant_text", { run_id: HEAD, text: "Second.", partial: false }),
      ]),
    ).toEqual([
      { kind: "assistant", text: "First." },
      { kind: "assistant", text: "Second." },
    ]);
    const streamed = chatOf([
      ev("assistant_text", { run_id: HEAD, text: "Fir", partial: true }),
      ev("assistant_text", { run_id: HEAD, text: "st.", partial: true }),
      ev("assistant_text", { run_id: HEAD, text: "First.", partial: false }),
      ev("assistant_text", { run_id: HEAD, text: "Sec", partial: true }),
      ev("assistant_text", { run_id: HEAD, text: "ond.", partial: true }),
    ]);
    expect(streamed).toEqual([
      { kind: "assistant", text: "First." },
      { kind: "assistant", text: "Second.", streaming: true },
    ]);
    expect(
      reduceChat(streamed, ev("assistant_text", { run_id: HEAD, text: "Second.", partial: false }), { current: HEAD }),
    ).toEqual([
      { kind: "assistant", text: "First." },
      { kind: "assistant", text: "Second." },
    ]);
  });

  it("shows a settled block when nothing was streamed", () => {
    expect(chatOf([ev("assistant_text", { run_id: HEAD, text: "Done.", partial: false })])).toEqual([
      { kind: "assistant", text: "Done." },
    ]);
  });

  it("ignores another run's text and tools", () => {
    const chat = chatOf([
      ev("assistant_text", { run_id: "w-abc", text: "worker talk", partial: false }),
      ev("tool_call", { run_id: "w-abc", tool_use_id: "t1", name: "Bash", input: {} }),
    ]);
    expect(chat).toEqual([]);
  });

  it("takes the head agent's run from the first orchestrator session", () => {
    const head = { current: null as string | null };
    chatOf([started(HEAD)], head);
    expect(head.current).toBe(HEAD);
  });

  it("does not mistake a worker's session for the head agent's", () => {
    // After a new conversation the head's run is forgotten; a worker in home may start first.
    const head = { current: null as string | null };
    const chat = chatOf(
      [started("w-0123"), started(HEAD), ev("assistant_text", { run_id: HEAD, text: "hi", partial: false })],
      head,
    );
    expect(head.current).toBe(HEAD);
    expect(chat).toEqual([{ kind: "assistant", text: "hi" }]);
  });

  it("links a delegation's chip to the worker it started", () => {
    const id = `w-${"a".repeat(32)}`;
    const chat = chatOf([
      ev("tool_call", { run_id: HEAD, tool_use_id: "t1", name: "mcp__harness__delegate", input: {} }),
      ev("tool_result", { run_id: HEAD, tool_use_id: "t1", content: `started ${id}`, is_error: false }),
    ]);
    expect(chat).toEqual([{ kind: "tool", name: "mcp__harness__delegate", toolUseId: "t1", workerId: id }]);
  });

  it("settles a permission card, and lapses waiting ones when the head exits", () => {
    const ask = (request_id: string) =>
      ev("permission_request", { run_id: HEAD, request_id, tool: "Bash", description: "run ls", input: { command: "ls -la" }, rules: [] });
    let chat = chatOf([ask("r1"), ask("r2"), ev("permission_resolved", { run_id: HEAD, request_id: "r1", allowed: true })]);
    expect(chat.map((c) => (c.kind === "permission" ? c.state : null))).toEqual(["allowed", "waiting"]);
    chat = reduceChat(chat, ev("head_exited", { run_id: HEAD }), { current: HEAD });
    expect(chat.map((c) => (c.kind === "permission" ? c.state : null))).toEqual(["allowed", "lapsed"]);
  });

  it("marks a landed change undone", () => {
    const chat = chatOf([
      ev("merge_landed", { worker_id: "w-1", branch: "b", commit: "c", automatic: true, risk: "low" }),
      ev("merge_reverted", { worker_id: "w-1", commit: "c" }),
    ]);
    expect(chat).toEqual([{ kind: "landed", workerId: "w-1", text: "Landed w-1 automatically — low risk.", undone: true }]);
  });

  it("announces a plan once, and pluralises its steps", () => {
    const plan = { id: "p1", title: "Ship", status: "draft", steps: [{}] } as never;
    const chat = chatOf([ev("plan_updated", { plan }), ev("plan_updated", { plan })]);
    expect(chat).toHaveLength(1);
    expect((chat[0] as { text: string }).text).toContain("1 step.");
  });

  it("says a plan paused by a restart can be carried on", () => {
    const plan = { id: "p2", title: "Ship", status: "paused", steps: [{}, {}] } as never;
    const chat = chatOf([ev("plan_updated", { plan })]);
    expect(chat).toHaveLength(1);
    expect((chat[0] as { text: string }).text).toContain("paused when Meridian closed");
  });

  it("joins consecutive images from one agent", () => {
    const shot = (path?: string) => ev("tool_image", { run_id: HEAD, tool_use_id: "t", media_type: "image/png", path });
    expect(chatOf([shot("a.png"), shot("b.png"), shot(undefined)])).toEqual([
      { kind: "shots", runId: HEAD, paths: ["a.png", "b.png"] },
    ]);
  });

  it("returns the same array for events it doesn't show", () => {
    const prev: ChatItem[] = [{ kind: "notice", tone: "info", text: "x" }];
    expect(reduceChat(prev, ev("thinking", { run_id: HEAD, text: "hmm" }), { current: HEAD })).toBe(prev);
  });
});

describe("reduceWorkers", () => {
  const spawned = ev("worker_spawned", { worker_id: "w-1", role: "builder", provider: "claude", model: null, isolation: "worktree", cwd: "/p", number: 3, task: "Fix it" });

  it("adds a spawned worker as running", () => {
    const next = reduceWorkers({}, spawned);
    expect(next["w-1"]).toMatchObject({ status: "running", role: "builder", number: 3, task: "Fix it" });
  });

  it("shows the model a worker runs on, and the one a later pass moves to", () => {
    let table = reduceWorkers({}, { ...spawned, model: "haiku", model_reason: "easy: a small edit" } as HarnessEvent);
    expect(table["w-1"]).toMatchObject({ model: "haiku", modelReason: "easy: a small edit" });
    table = reduceWorkers(table, ev("worker_revising", { worker_id: "w-1", revision: 1, feedback: "x", by: "checks", model: "sonnet" }));
    expect(table["w-1"].model).toBe("sonnet");
    expect(table["w-1"].modelReason).toBeUndefined();
  });

  it("keeps an approved delegation's task when it spawns without one", () => {
    let table = reduceWorkers({}, ev("delegation_requested", { worker_id: "w-1", role: "builder", task: "Original" }));
    table = reduceWorkers(table, { ...spawned, task: undefined });
    expect(table["w-1"].task).toBe("Original");
  });

  it("calls a stopped worker stopped, not failed", () => {
    let table = reduceWorkers({}, spawned);
    table = reduceWorkers(table, ev("worker_status_changed", { worker_id: "w-1", status: "cancelled" }));
    table = reduceWorkers(table, ev("worker_finished", { worker_id: "w-1", summary: "x", usage: ZERO, diff: null, is_error: true }));
    expect(table["w-1"].status).toBe("cancelled");
  });

  it("ignores events for workers it doesn't know", () => {
    const prev: Record<string, Worker> = {};
    expect(reduceWorkers(prev, ev("worker_finished", { worker_id: "nope", summary: "", usage: ZERO, diff: null, is_error: false }))).toBe(prev);
    expect(reduceWorkers(prev, ev("merge_landed", { worker_id: "nope", branch: "b", commit: "c", automatic: false, risk: null }))).toBe(prev);
  });

  it("keeps a worker held before it spawned", () => {
    const table = reduceWorkers({}, ev("worker_held", { worker_id: "w-9", role: "builder", task: "Later", reason: "window", until: 5 }));
    expect(table["w-9"]).toMatchObject({ status: "held", held: { reason: "window", until: 5 }, task: "Later" });
  });

  it("records a worker's own tool calls and caps its activity", () => {
    let table = reduceWorkers({}, spawned);
    for (let i = 0; i < ACTIVITY_LIMIT + 5; i++) {
      table = reduceWorkers(table, ev("tool_call", { run_id: "w-1", tool_use_id: `t${i}`, name: "Read", input: { file_path: `f${i}.ts` } }));
    }
    expect(table["w-1"].currentTool).toBe("Read");
    expect(table["w-1"].activity).toHaveLength(ACTIVITY_LIMIT);
    expect(table["w-1"].activity[ACTIVITY_LIMIT - 1]).toEqual({ kind: "tool", name: "Read", detail: `f${ACTIVITY_LIMIT + 4}.ts` });
  });

  it("clears the old result when a worker is sent back", () => {
    let table = reduceWorkers({ "w-1": worker({ status: "done", summary: "old", verification: { state: "done", report: report() } }) }, ev("worker_revising", { worker_id: "w-1", revision: 2, feedback: "again" }));
    table = reduceWorkers(table, ev("prompt_size", { run_id: "w-1", tokens: 1234 }));
    expect(table["w-1"]).toMatchObject({ status: "preparing", summary: "", verification: null, revision: 2, promptTokens: 1234 });
  });
});

describe("reduceVerification", () => {
  it("collects checks, even without a start, and keeps a finished report", () => {
    const check = { kind: "command", name: "test", status: "passed", summary: "ok" } as const;
    let v = reduceVerification(null, ev("verification_check", { worker_id: "w", check }));
    expect(v).toEqual({ state: "running", checks: [check] });
    v = reduceVerification(v, ev("verification_finished", { worker_id: "w", report: report() }));
    expect(v?.state).toBe("done");
    expect(reduceVerification(v, ev("verification_check", { worker_id: "w", check }))).toBe(v);
  });
});

describe("landsByItself", () => {
  it("follows the engine's rule", () => {
    expect(landsByItself("review", report())).toBe(false);
    expect(landsByItself("land_safe", report({ risk: "low" }))).toBe(true);
    expect(landsByItself("land_safe", report({ risk: "medium" }))).toBe(false);
    expect(landsByItself("land_most", report({ risk: "medium" }))).toBe(true);
    expect(landsByItself("land_most", report({ risk: "high" }))).toBe(false);
    expect(landsByItself("land_most", report({ verified: false }))).toBe(false);
    expect(
      landsByItself("land_safe", report({ checks: [{ kind: "command", name: "t", status: "error", summary: "" }] })),
    ).toBe(false);
  });
});

describe("toFlow", () => {
  const workers = { "w-1": worker({ number: 2, role: "builder" }) };

  it("names a worker by its number and role", () => {
    const flow = toFlow(ev("worker_finished", { worker_id: "w-1", summary: "done", usage: ZERO, diff: null, is_error: false }), HEAD, workers);
    expect(flow).toMatchObject({ from: "w-1", fromLabel: "#2 builder", to: "head", kind: "result", workerId: "w-1" });
  });

  it("only shows the head agent's own finished replies", () => {
    const finished = (run_id: string, text: string, is_error = false) =>
      ev("run_finished", { run_id, text, usage: ZERO, cost_usd: null, is_error });
    expect(toFlow(finished(HEAD, "Here you go"), HEAD, {})?.kind).toBe("reply");
    expect(toFlow(finished("w-1", "x"), HEAD, {})).toBeNull();
    expect(toFlow(finished(HEAD, "   "), HEAD, {})).toBeNull();
    expect(toFlow(finished(HEAD, "boom", true), HEAD, {})).toBeNull();
  });

  it("summarises a proposed merge", () => {
    const flow = toFlow(ev("merge_requested", { worker_id: "w-1", branch: "b", diff: { files_changed: 3, insertions: 10, deletions: 2, files: [] } }), HEAD, workers);
    expect(flow?.text).toBe("3 file(s), +10 −2");
  });

  it("has nothing for events that move nothing", () => {
    expect(toFlow(ev("thinking", { run_id: HEAD, text: "" }), HEAD, {})).toBeNull();
  });
});

describe("historyToChat", () => {
  it("rebuilds the conversation, with a divider between conversations", () => {
    const items = historyToChat([
      ev("user_message", { run_id: HEAD, text: "hi", attachments: ["a.png"] }),
      ev("assistant_text", { run_id: HEAD, text: "partial", partial: true }),
      ev("assistant_text", { run_id: HEAD, text: "Hello", partial: false }),
      { type: "conversation_reset" } as HarnessEvent,
      ev("turn_interrupted", { run_id: HEAD }),
    ]);
    expect(items).toEqual([
      { kind: "user", text: "hi", attached: 1 },
      { kind: "assistant", text: "Hello" },
      { kind: "notice", tone: "info", text: NEW_CONVERSATION },
      { kind: "notice", tone: "info", text: "Stopped." },
    ]);
    expect(EARLIER).toMatch(/Earlier/);
  });

  it("puts no divider before the first conversation", () => {
    expect(historyToChat([{ type: "conversation_reset" } as HarnessEvent])).toEqual([]);
  });
});

describe("details", () => {
  it("picks the argument that says what a tool call is about", () => {
    expect(toolDetail({ command: "npm test\nmore" })).toBe("npm test");
    expect(toolDetail({ file_path: "  " , path: "src/a.ts" })).toBe("src/a.ts");
    expect(toolDetail({ other: 1 })).toBeNull();
    expect(toolDetail(null)).toBeNull();
    expect(toolDetail("str")).toBeNull();
    expect(toolDetail({ command: "x".repeat(200) })).toHaveLength(118);
  });

  it("shows a permission's command only when the description doesn't", () => {
    expect(permissionDetail({ command: "rm -rf build" }, "Run a command")).toBe("rm -rf build");
    expect(permissionDetail({ command: "ls" }, "Run ls")).toBeNull();
  });

  it("trims to the first line", () => {
    expect(firstLine("  one\ntwo")).toBe("one");
    expect(firstLine("")).toBe("");
    expect(firstLine("y".repeat(200))).toHaveLength(138);
  });

  it("caps activity without mutating the list", () => {
    const list = Array.from({ length: ACTIVITY_LIMIT }, (_, i) => ({ kind: "text" as const, text: String(i) }));
    const next = pushActivity(list, { kind: "text", text: "new" });
    expect(list).toHaveLength(ACTIVITY_LIMIT);
    expect(next[0]).toEqual({ kind: "text", text: "1" });
  });
});
