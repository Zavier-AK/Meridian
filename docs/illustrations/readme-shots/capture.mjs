// The README's screenshots: the real UI, driven by a stand-in for the Tauri backend.
//
//   cd app && npm run build && npx vite preview --port 5199 --strictPort &
//   node docs/illustrations/readme-shots/capture.mjs /tmp/shots [shot …]
//   python3 docs/illustrations/readme-shots/shrink.py /tmp/shots docs/screenshots
//
// Every command the UI calls is answered from the fixtures below, so a shot shows a
// believable session without running any agents. Name shots after the folder to retake
// only those. PLAYWRIGHT can point at a Playwright install if `playwright` isn't
// resolvable from here.
const { chromium } = await import(process.env.PLAYWRIGHT ?? "playwright");

const out = process.argv[2] ?? "/tmp/shots";
const only = process.argv.slice(3);
const URL = process.env.MERIDIAN_URL ?? "http://localhost:5199/";

// The two palettes, as `PRESETS` in app/src/appSettings.ts stores them.
const THEMES = {
  graphite: { base: null, accent: null, accent_2: null },
  paper: { base: "#f3f1ec", accent: "#c2441f", accent_2: "#2f6fd6" },
};

// ---------------------------------------------------------------- fixtures

const HOME = "/Users/you/Documents/Meridian Home";
const CALENDAR = "/Users/you/Projects/calendar";
const SHOP = "/Users/you/Projects/shop-api";
const SITE = "/Users/you/Projects/website";
const HEAD = "orchestrator-1";

const roles = [
  ["architect", "claude", "opus", "readonly", false],
  ["builder", "claude", "sonnet", "worktree", true],
  ["reviewer", "codex", null, "readonly", false],
  ["local_builder", "codex", "qwen3-coder", "worktree", true],
].map(([name, provider, model, isolation, can_edit_files]) => ({
  name, provider, model, isolation, can_edit_files, brief: null, available: true, unavailable_reason: null,
}));
const backends = [
  { id: "claude", label: "Claude CLI", available: true, message: "", base_url: null,
    models: ["sonnet", "opus", "haiku"].map((id) => ({ id, capability: "chat" })) },
  { id: "codex", label: "Codex CLI", available: true, message: "", base_url: null, models: [] },
];
const sessionFor = (root) => ({ session_id: root, project_root: root, mcp_url: "x", resumed_head_session: true, home: root === HOME, roles, backends });
const projects = [
  [HOME, "Home", 0, 0], [CALENDAR, "calendar", 2, 1], [SHOP, "shop-api", 1, 1], [SITE, "website", 1, 1],
].map(([project_root, name, running_workers, pending_merges]) => ({
  project_root, name, running_workers, pending_merges, active: project_root === HOME, live: project_root === HOME, home: project_root === HOME,
}));
const usage = (i, o) => ({ input_tokens: i, output_tokens: o, cache_creation_input_tokens: 0, cache_read_input_tokens: i * 6 });

const PATCH = `diff --git a/src/views/Week.tsx b/src/views/Week.tsx
--- a/src/views/Week.tsx
+++ b/src/views/Week.tsx
@@ -1,9 +1,11 @@
 import { useState } from "react";
+import { useKeys } from "../keys";
 import { Day } from "./Day";

 export function Week({ start, events }: Props) {
   const [focus, setFocus] = useState(0);
+  useKeys({ ArrowLeft: () => setFocus((d) => Math.max(0, d - 1)), ArrowRight: () => setFocus((d) => Math.min(6, d + 1)), t: () => setFocus(today(start)) });
   return (
     <div className="week" role="grid">
       {days(start).map((day, i) => (
-        <Day key={day.iso} day={day} events={events[day.iso]} />
+        <Day key={day.iso} day={day} events={events[day.iso]} focused={i === focus} />
       ))}
diff --git a/src/keys.ts b/src/keys.ts
new file mode 100644
--- /dev/null
+++ b/src/keys.ts
@@ -0,0 +1,14 @@
+import { useEffect } from "react";
+
+/** Key handlers for a view, ignored while typing in a field. */
+export function useKeys(handlers: Record<string, () => void>) {
+  useEffect(() => {
+    const onKey = (event: KeyboardEvent) => {
+      if ((event.target as HTMLElement).closest("input, textarea")) return;
+      handlers[event.key]?.();
+    };
+    window.addEventListener("keydown", onKey);
+    return () => window.removeEventListener("keydown", onKey);
+  }, [handlers]);
+}
`;

const command = (name, summary) => ({ kind: "command", name, status: "passed", summary });
const reports = {
  "w-1": {
    risk: "low", verified: true,
    reasons: ["npm test passed", "the reviewer found nothing blocking"],
    checks: [
      { kind: "signals", name: "Change shape", status: "passed", summary: "2 files, +17 −1" },
      command("npm test", "48 passed"),
      { kind: "review", name: "Review", status: "passed", summary: "Small and focused; keys are ignored while typing.", risk: "low", reviewer: "reviewer (codex)" },
    ],
    shots: [{ page: "/week", when: "before", path: "before.png" }, { page: "/week", when: "after", path: "after.png" }],
  },
  "w-4": {
    risk: "medium", verified: true, rigor: "thorough", rigor_reason: "touches payments",
    reasons: ["touches payments, so it was checked thoroughly", "sent back once automatically, then passed"],
    checks: [
      { kind: "signals", name: "Change shape", status: "passed", summary: "4 files, +96 −22, touches payments" },
      command("cargo test", "212 passed"),
      { kind: "review", name: "Review", status: "passed", summary: "Retries reuse the idempotency key, so no double charge. Check the 3-attempt cap suits you.", risk: "medium", reviewer: "reviewer (codex)" },
    ],
  },
  "w-6": {
    risk: "low", verified: true, reasons: ["npm run build passed"],
    checks: [
      { kind: "signals", name: "Change shape", status: "passed", summary: "3 files, +12 −9" },
      command("npm run build", "built in 6.1 s"),
    ],
  },
};
const spawned = (id, number, role, provider, model, task) => ({
  type: "worker_spawned", worker_id: id, role, provider, model, isolation: "worktree", cwd: "", number, task,
});
const running = (id, number, role, provider, model, task, tool, input) => [
  spawned(id, number, role, provider, model, task),
  { type: "tool_call", run_id: id, tool_use_id: `${id}-t`, name: tool, input },
];
const finished = (id, number, role, provider, model, task, summary, tokens, files, insertions, deletions) => {
  const diff = { files_changed: files.length, insertions, deletions, files };
  return [
    spawned(id, number, role, provider, model, task),
    { type: "worker_finished", worker_id: id, summary, usage: usage(...tokens), diff, is_error: false },
    { type: "merge_requested", worker_id: id, branch: `harness/${id}`, diff },
    ...(reports[id] ? [{ type: "verification_finished", worker_id: id, report: reports[id] }] : []),
  ];
};
const workerEvents = {
  [CALENDAR]: [
    ...finished("w-0", 1, "builder", "claude", "sonnet", "Fix the timezone shift on all-day events",
      "All-day events are stored as dates, not midnight UTC.", [9100, 1300], ["src/date/parse.ts", "src/date/parse.test.ts", "src/store.ts"], 41, 12),
    { type: "merge_landed", worker_id: "w-0", branch: "harness/w-0", commit: "4be91c2", automatic: true, risk: "low" },
    ...finished("w-1", 2, "builder", "claude", "sonnet", "Add keyboard shortcuts to the week view",
      "Arrow keys move between days and t jumps to today; ignored while typing. Added src/keys.ts.", [18200, 2400], ["src/views/Week.tsx", "src/keys.ts"], 17, 1),
    ...running("w-2", 3, "builder", "claude", "sonnet", "Cover the date parser with tests", "Bash", { command: "npm test -- parse" }),
    ...running("w-3", 4, "local_builder", "codex", "qwen3-coder", "Make the settings page work on a phone", "Edit", { file_path: "src/settings/page.css" }),
  ],
  [SHOP]: [
    ...finished("w-4", 5, "builder", "claude", "opus", "Retry failed card payments",
      "Failed charges are retried up to 3 times with backoff, reusing the idempotency key.", [31400, 5200], ["src/pay/charge.rs", "src/pay/retry.rs", "src/pay/mod.rs", "tests/retry.rs"], 96, 22),
    ...running("w-5", 6, "builder", "claude", "sonnet", "Add rate limits to the public API", "Edit", { file_path: "src/http/limit.rs" }),
  ],
  [SITE]: [
    ...finished("w-6", 1, "builder", "claude", "sonnet", "Compress the landing page images",
      "Two images moved to AVIF; the page went from 4.1 MB to 900 KB.", [7300, 900], ["public/hero.avif", "public/team.avif", "src/pages/index.astro"], 12, 9),
    ...running("w-7", 2, "builder", "claude", "sonnet", "Build the pricing page from the draft copy", "Write", { file_path: "src/pages/pricing.astro" }),
  ],
};
const findings = {
  [SHOP]: [{
    id: "ci-1", source: "ci", title: "CI failing: integration on main", summary: "2 of 38 tests failed",
    detail: "tests/webhooks.rs: signature_is_checked … FAILED\ntests/webhooks.rs: replay_is_refused … FAILED",
    url: "https://github.com/you/shop-api/actions/runs/1", auto: false, state: { state: "waiting" }, found_at: 0,
    action: { type: "delegate", role: "builder", task: "Find the root cause of the failing integration run" },
  }],
};
// What the head agent says and does while the window is open.
const ASKED = "Get the calendar ready for the beta: keyboard shortcuts in the week view, tests for the date parser, and settings that work on a phone.";
const said = (text) => ({ type: "assistant_text", run_id: HEAD, partial: false, text });
const delegated = (id) => ({ type: "tool_call", run_id: HEAD, tool_use_id: id, name: "mcp__harness__delegate_async", input: {} });
const started = { type: "session_started", run_id: HEAD, backend_session_id: null, provider: "claude", model: "claude-sonnet-5-6", tools: [], mcp_servers: [], mcp_failed: [] };
const turn = [
  said("Three independent pieces, so they can run at once:\n\n- **#2 builder** takes the keyboard shortcuts (arrow keys between days, `t` for today)\n- **#3 builder** covers the date parser, including the all-day case we fixed yesterday\n- **#4 local builder** takes the settings layout, since it's mostly CSS\n\nEach gets its own worktree; I'll bring you anything that needs a decision."),
  delegated("t1"), delegated("t2"), delegated("t3"),
  { type: "head_notice", run_id: HEAD, text: "builder #2 finished: Arrow keys move between days and t jumps to today. Its change is checked: low risk." },
  said("The shortcuts are done: tests pass and the Codex reviewer called it low risk. It's in your inbox with before and after screenshots. The other two are still running."),
  { type: "run_finished", run_id: HEAD, text: "", usage: usage(1, 1), cost_usd: null, is_error: false },
];
const ask = {
  type: "permission_request", run_id: HEAD, request_id: "p1", tool: "Bash", description: "Draft the v1.4 release on GitHub",
  input: { command: "gh release create v1.4.0 --draft --generate-notes" }, rules: [],
};

const file = (path, insertions, deletions, added = false) => ({ path, insertions, deletions, binary: false, added });
const changes = [
  { worker_id: "w-3", role: "local_builder", state: "working", files: [file("src/settings/Page.tsx", 18, 9), file("src/settings/page.css", 34, 6)] },
  { worker_id: "w-1", role: "builder", state: "review", files: [file("src/views/Week.tsx", 3, 1), file("src/keys.ts", 14, 0, true)] },
  { worker_id: "w-0", role: "builder", state: "landed", files: [file("src/date/parse.ts", 12, 8), file("src/date/parse.test.ts", 26, 0, true), file("src/store.ts", 3, 4)] },
];
const remote = { name: "origin", url: "git@github.com:you/calendar.git", github: { owner: "you", repo: "calendar" } };
const repos = [
  { path: "", name: "calendar", kind: "project", branch: "main", upstream: "origin/main", ahead: 1, behind: 0, changed: 1, has_commits: true, remote },
  { path: "packages/ui", name: "ui", kind: "submodule", branch: "main", upstream: "origin/main", ahead: 0, behind: 2, changed: 0, has_commits: true,
    remote: { name: "origin", url: "git@github.com:you/calendar-ui.git", github: { owner: "you", repo: "calendar-ui" } } },
];
const now = Math.floor(Date.now() / 1000);
const branches = [
  { name: "main", current: true, upstream: "origin/main", ahead: 1, behind: 0, gone: false, updated: now - 600 },
  { name: "harness/w-1", current: false, upstream: null, ahead: 1, behind: 0, gone: false, updated: now - 900 },
  { name: "harness/w-3", current: false, upstream: null, ahead: 2, behind: 0, gone: false, updated: now - 300 },
  { name: "beta-polish", current: false, upstream: "origin/beta-polish", ahead: 0, behind: 0, gone: false, updated: now - 86400 },
  { name: "old-month-view", current: false, upstream: "origin/old-month-view", ahead: 0, behind: 0, gone: true, updated: now - 86400 * 12 },
];
const prStatus = (state, passed, failed = 0, pending = 0) => ({ state, draft: false, passed, failed, pending });
const pulls = {
  gh: "ready",
  items: [
    { number: 42, title: "Keyboard shortcuts for the week view", url: "https://github.com/you/calendar/pull/42", head: "harness/w-1", base: "main", author: "you", draft: false, review: "REVIEW_REQUIRED", checks: prStatus("pending", 3, 0, 1), updated_at: new Date(Date.now() - 600e3).toISOString() },
    { number: 39, title: "Store all-day events as dates", url: "https://github.com/you/calendar/pull/39", head: "beta-polish", base: "main", author: "you", draft: false, review: "APPROVED", checks: prStatus("success", 4), updated_at: new Date(Date.now() - 86400e3).toISOString() },
  ],
  opened: [{ worker_id: "w-1", url: "https://github.com/you/calendar/pull/42" }],
};

const row = (provider, input_tokens, output_tokens, cache_creation_tokens, cache_read_tokens, runs) =>
  ({ provider, input_tokens, output_tokens, cache_creation_tokens, cache_read_tokens, cost_usd: 0, runs });
const quotas = {
  rate_limited: [],
  providers: [
    { provider: "claude", state: "available", observed_at: now, note: null, windows: [
      { label: "5-hour window", used_percent: 46, resets_at: now + 7500 }, { label: "Weekly", used_percent: 31, resets_at: now + 86400 * 4 }] },
    { provider: "codex", state: "available", observed_at: now, note: null, windows: [
      { label: "5-hour window", used_percent: 12, resets_at: now + 11000 }] },
  ],
};
const sideChat = { sessionId: "s", messages: [
  { from: "you", text: "Where do we decide which day the week starts on?" },
  { from: "side", text: "In src/date/week.ts, weekStart(locale). It reads the locale's first day and falls back to Monday. Settings can override it through prefs.weekStart." },
] };

// The "app" in the before and after pictures: a small week view, drawn here.
function weekPage(after) {
  const days = ["Mon 4", "Tue 5", "Wed 6", "Thu 7", "Fri 8", "Sat 9", "Sun 10"];
  const events = { 0: [["Standup", 60, 40]], 1: [["Design review", 130, 90]], 2: [["Standup", 60, 40], ["Lunch, Ana", 240, 70]], 3: [["Beta planning", 160, 120]], 4: [["Demo", 300, 60]] };
  return `<style>body{margin:0;font:22px system-ui,sans-serif;background:#fff;color:#223}h1{font-size:34px;margin:28px 32px}
    .w{display:grid;grid-template-columns:repeat(7,1fr);gap:10px;padding:0 32px}.d{position:relative;height:580px;border-radius:12px;background:#f3f5f9;padding:14px}
    .e{position:absolute;left:10px;right:10px;border-radius:8px;background:#cfe0ff;padding:8px;font-size:18px}.f{outline:5px solid #2f6fd6}
    .k{padding:18px 32px;color:#667}kbd{border:2px solid #bbc;border-radius:6px;padding:2px 9px}</style><h1>4 – 10 January</h1><div class=w>${days
      .map((d, i) => `<div class="d ${after && i === 2 ? "f" : ""}">${d}${(events[i] ?? []).map(([t, y, h]) => `<div class=e style="top:${y}px;height:${h}px">${t}</div>`).join("")}</div>`)
      .join("")}</div>${after ? "<div class=k><kbd>←</kbd> <kbd>→</kbd> move between days &nbsp; <kbd>t</kbd> today</div>" : ""}`;
}

// ---------------------------------------------------------------- the stand-in backend

function stub({ HOME, sessions, projects, settings, workerEvents, findings, changes, repos, branches, pulls, patch, reports, usageRows, roleRows, quotas, sideChat, images }) {
  const listeners = {};
  let front = HOME;
  window.__emit = (event, payload) => (listeners[event] ?? []).forEach((id) => window[`_${id}`]?.({ event, id, payload }));
  window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener: () => {} };
  const answers = {
    open_home: () => sessions[HOME],
    focus_project: ({ project }) => sessions[(front = project)],
    reopen_projects: () => ({ active: null, failed: [] }),
    list_projects: () => projects,
    get_settings: () => settings,
    get_autonomy: () => "review",
    head_trust: () => false,
    voice_status: () => ({ built: false, settings: { enabled: false }, listening: false, pending: null }),
    inspect_project: () => ({ exists: true, is_git_repo: true, has_commits: true, has_roles_file: true }),
    chat_history: () => [],
    worker_snapshot: ({ project }) => workerEvents[project] ?? [],
    watch_status: ({ project }) => ({ config: null, findings: findings[project] ?? [], last_poll: 0, note: null, agent_runs: {}, agent_notes: {} }),
    changes_overview: () => changes,
    github_overview: () => ({ repos: front === HOME ? [] : repos }),
    github_branches: () => branches,
    github_pull_requests: () => pulls,
    worker_patch: () => ({ text: patch, truncated: false, total_lines: patch.split("\n").length }),
    worker_verification: ({ workerId }) => (reports[workerId] ? { state: "done", report: reports[workerId] } : null),
    session_roles: () => sessions[front].roles,
    route_message: () => ({ route: { lane: "build", role: "builder", risk: "low", reason: "mentions tests and a page", source: "rules", millis: 1 }, toSideChat: false }),
    side_chat_history: () => sideChat,
    usage: () => usageRows,
    usage_by_role: () => roleRows,
    quotas: () => quotas,
    read_image: ({ path }) => images[path],
  };
  const lists = ["plugins_list", "list_skills", "list_plans", "probe_preview_servers"];
  window.__TAURI_INTERNALS__ = {
    metadata: { currentWindow: { label: "main" } },
    invoke: async (cmd, args) => {
      if (cmd === "plugin:event|listen") { (listeners[args.event] ||= []).push(args.handler); return args.handler; }
      if (cmd in answers) return answers[cmd](args ?? {});
      return lists.includes(cmd) ? [] : null;
    },
    transformCallback: (cb) => { const id = Math.floor(Math.random() * 1e9); window[`_${id}`] = cb; return id; },
  };
}

// ---------------------------------------------------------------- shots

const browser = await chromium.launch();

const images = {};
for (const when of ["before", "after"]) {
  const page = await browser.newPage({ viewport: { width: 1280, height: 800 } });
  await page.setContent(weekPage(when === "after"));
  images[`${when}.png`] = `data:image/png;base64,${(await page.screenshot()).toString("base64")}`;
  await page.close();
}

async function open(theme, background, viewport = { width: 1440, height: 900 }) {
  const page = await browser.newPage({ viewport, deviceScaleFactor: 2 });
  page.on("pageerror", (e) => console.log("page error:", e.message));
  const settings = {
    default_model: null, max_turns: 200, notifications: true, font: "grotesk",
    voice: { enabled: false }, openrouter_models: [], notes: { enabled: true, folder: null }, home_folder: null,
    ...THEMES[theme],
    background: { style: "liquid", intensity: 0.6, speed: 1, grain: 12, accent: null, accent_2: null, ...background },
  };
  const sessions = Object.fromEntries(projects.map((p) => [p.project_root, sessionFor(p.project_root)]));
  await page.addInitScript(stub, {
    HOME, sessions, projects, settings, workerEvents, findings, changes, repos, branches, pulls, patch: PATCH, reports, quotas, sideChat, images,
    usageRows: [row("claude", 41000, 26200, 58000, 1465000, 19), row("codex", 22000, 5100, 0, 96000, 5)],
    roleRows: [row("orchestrator", 9000, 7200, 21000, 640000, 6), row("builder", 27000, 17100, 33000, 790000, 8), row("reviewer", 22000, 5100, 0, 96000, 5), row("side chat", 3000, 1200, 3000, 26000, 3), row("router", 2000, 700, 1000, 9000, 2)],
  });
  // In the app the window sits on the desktop's vibrancy; here it needs a floor.
  await page.addInitScript(() => {
    document.addEventListener("DOMContentLoaded", () => {
      const style = document.createElement("style");
      style.textContent = "html { background: var(--base); }";
      document.head.appendChild(style);
    });
  });
  await page.goto(URL);
  await page.waitForTimeout(1500);
  await emit(page, HOME, [started]);
  return page;
}
/** Deliver engine events, as the shell would. */
async function emit(page, project, events) {
  await page.evaluate(([project, events]) => events.forEach((e) => window.__emit("harness://event", { ...e, project })), [project, events]);
  await page.waitForTimeout(300);
}
const tab = (page, name) => page.getByRole("tab", { name }).first().click();
const project = (page, name) => page.locator(".rail, .project-rail, nav, aside").getByText(name, { exact: true }).first().click();
/** Send the opening request from the chat box and play out the head agent's turn. */
async function converse(page) {
  await tab(page, "Chat");
  const box = page.locator(".chat-panel textarea").first();
  await box.fill(ASKED);
  await box.press("Enter");
  await page.waitForTimeout(400);
  await emit(page, HOME, turn);
}
async function shot(name, theme, background, steps, options = {}) {
  if (only.length && !only.includes(name)) return;
  const page = await open(theme, background, options.viewport);
  const clip = await steps(page);
  await page.waitForTimeout(700);
  await page.screenshot({ path: `${out}/${name}.png`, ...(clip ? { clip } : {}) });
  console.log("wrote", name);
  await page.close();
}

const inbox = async (page) => {
  await emit(page, HOME, [said("Three pieces are running on the calendar. The shortcuts are ready for you."), ask]);
};
// Hero: everything waiting on you, across projects.
await shot("home", "graphite", { style: "liquid", intensity: 0.6 }, inbox, { viewport: { width: 1600, height: 1240 } });
// Back after two hours: what Meridian did on its own.
await shot("away", "graphite", { style: "tide", intensity: 0.5 }, async (page) => {
  await page.evaluate(() => {
    const real = Date.now;
    window.dispatchEvent(new Event("blur"));
    Date.now = () => real() + 135 * 60e3;
  });
  await emit(page, CALENDAR, [
    { type: "merge_landed", worker_id: "w-0", branch: "harness/w-0", commit: "4be91c2", automatic: true, risk: "low" },
    { type: "worker_revising", worker_id: "w-2", revision: 1, feedback: "", by: "supervisor" },
    { type: "worker_status_changed", worker_id: "w-2", status: "running" },
  ]);
  await emit(page, SHOP, [
    { type: "worker_revising", worker_id: "w-4", revision: 1, feedback: "", by: "checks" },
    ...workerEvents[SHOP].filter((e) => e.worker_id === "w-4" && e.type !== "worker_spawned"),
    { type: "watch_updated", finding: findings[SHOP][0] },
  ]);
  await page.evaluate(() => {
    document.hasFocus = () => true;
    window.dispatchEvent(new Event("focus"));
  });
  await page.waitForTimeout(300);
  const column = await page.locator(".inbox-column").boundingBox();
  const card = await page.locator(".inbox-item").first().boundingBox();
  return { x: column.x - 24, y: 60, width: column.width + 48, height: card.y + card.height + 24 - 60 };
});
await shot("flow", "graphite", { style: "current", intensity: 0.4 }, async (page) => {
  await inbox(page);
  await tab(page, "Flow");
});
await shot("chat", "graphite", { style: "leaves", intensity: 0.55 }, async (page) => {
  await converse(page);
});
await shot("review", "graphite", { style: "ripple", intensity: 0.4 }, async (page) => {
  await project(page, "calendar");
  await page.locator(".project-workers button", { hasText: "keyboard shortcuts" }).first().click();
});
await shot("project", "paper", { style: "tide", intensity: 0.45 }, (page) => project(page, "calendar"));
await shot("github", "graphite", { style: "liquid", intensity: 0.45 }, async (page) => {
  await project(page, "calendar");
  await page.locator(".repo-chip").first().click();
});
await shot("limits", "graphite", { style: "liquid", intensity: 0.45 }, async (page) => {
  await page.locator(".meter").click();
  await page.waitForTimeout(500);
  const panel = await page.locator(".limits-panel").boundingBox();
  const note = await page.locator(".limits-footnote").boundingBox();
  return { ...panel, height: note.y + note.height + 24 - panel.y };
});
await shot("slider", "graphite", { style: "sakura", intensity: 0.6 }, async (page) => {
  await tab(page, "Chat");
  await page.locator(".autonomy-pill").click();
  await page.waitForTimeout(300);
  const bar = await page.locator(".composer").first().boundingBox();
  const pop = await page.locator(".autonomy-pop").boundingBox();
  const top = Math.min(bar.y, pop?.y ?? bar.y) - 20;
  return { x: bar.x - 20, y: top, width: Math.min(bar.width, 640) + 40, height: bar.y + bar.height + 20 - top };
}, { viewport: { width: 1100, height: 760 } });
// The backgrounds themselves, three to a row, behind a quiet chat.
for (const [style, theme] of [["liquid", "graphite"], ["leaves", "graphite"], ["sakura", "paper"]]) {
  await shot(`background-${style}`, theme, { style, intensity: 0.7 }, (page) => tab(page, "Chat"), { viewport: { width: 1200, height: 760 } });
}

await browser.close();
