import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { dispatch, hours, limitsLine, replyLine, systemVoice, type VoiceHandlers } from "./voice";
import type { Heard, Interpretation, QuotaReport, VoiceAction } from "./types";

type Mocked = { [K in keyof VoiceHandlers]: ReturnType<typeof vi.fn> };
function handlers(): Mocked {
  const names = [
    "navigate", "switchProject", "openWorker", "askHead", "stopTurn", "stopWorker", "resolveMerge", "undoMerge",
    "decide", "setAutonomy", "runPlan", "discardPlan", "planFeedback", "stopNight", "proposeNight", "nightSetup",
    "openProject", "closeProject", "sendChat", "preview",
  ];
  return Object.fromEntries(names.map((n) => [n, vi.fn(() => `did ${n}`)])) as unknown as Mocked;
}

describe("dispatch", () => {
  it("runs each action through the same handler as its button", async () => {
    const on = handlers();
    const cases: [VoiceAction, keyof Mocked, unknown[]][] = [
      [{ action: "navigate", pane: "plan" }, "navigate", ["plan"]],
      [{ action: "switch_project", project: "/p" }, "switchProject", ["/p"]],
      [{ action: "approve_merge", worker: "w" }, "resolveMerge", ["w", true]],
      [{ action: "reject_merge", worker: "w", reason: null }, "resolveMerge", ["w", false]],
      [{ action: "approve_delegation", worker: "w" }, "decide", ["w", true]],
      [{ action: "decline_delegation", worker: "w", reason: null }, "decide", ["w", false, undefined]],
      [{ action: "decline_delegation", worker: "w", reason: "later" }, "decide", ["w", false, "later"]],
      [{ action: "set_autonomy", level: "land_safe" }, "setAutonomy", ["land_safe"]],
      [{ action: "send_chat", text: null }, "sendChat", [null]],
      [{ action: "preview", url: "http://localhost:3000" }, "preview", ["http://localhost:3000"]],
      [{ action: "close_project", project: null }, "closeProject", [null]],
      [{ action: "night_setup", goal: "speed" }, "nightSetup", ["speed"]],
    ];
    for (const [action, handler, args] of cases) {
      expect(await dispatch(action, on as unknown as VoiceHandlers)).toBe(`did ${handler}`);
      expect(on[handler]).toHaveBeenLastCalledWith(...args);
    }
  });

  it("leaves actions the shell carries out alone", async () => {
    const on = handlers();
    expect(await dispatch({ action: "open_url", url: "x" }, on as unknown as VoiceHandlers)).toBeUndefined();
    expect(Object.values(on).every((fn) => fn.mock.calls.length === 0)).toBe(true);
  });

  it("passes a handler's failure on, so voice can say it", async () => {
    const on = handlers();
    on.stopTurn.mockImplementation(() => {
      throw new Error("nothing running");
    });
    await expect(dispatch({ action: "stop_turn" }, on as unknown as VoiceHandlers)).rejects.toThrow("nothing running");
  });
});

const interpretation = (outcome: Interpretation["outcome"], source: Interpretation["source"] = "matcher"): Interpretation => ({
  transcript: "t",
  outcome,
  source,
  confidence: null,
  laya_ms: null,
  reply: "status reply",
});
const heard = (patch: Partial<Heard> & { interpretation: Interpretation }): Heard => ({
  pending: null,
  done: null,
  error: null,
  speak: true,
  ...patch,
});

describe("replyLine", () => {
  it("says an error first", () => {
    expect(replyLine(heard({ interpretation: interpretation({ outcome: "nothing" }), error: "mic busy" }))).toBe("mic busy");
  });
  it("asks for a yes when something waits", () => {
    const pending = { action: { action: "stop_turn" } as VoiceAction, describe: "Stop the turn" };
    expect(replyLine(heard({ interpretation: interpretation({ outcome: "nothing" }), pending }))).toBe("Stop the turn? Say yes to go ahead.");
    expect(
      replyLine(heard({ interpretation: interpretation({ outcome: "reply", text: "Found 2 PRs." }, "agent"), pending })),
    ).toBe("Found 2 PRs.");
  });
  it("says what was done, or the status reply", () => {
    const act = (action: VoiceAction) => interpretation({ outcome: "act", action, describe: "Opening Flow" } as never);
    expect(replyLine(heard({ interpretation: act({ action: "navigate", pane: "plan" }), done: "Opened Flow" }))).toBe("Opened Flow");
    expect(replyLine(heard({ interpretation: act({ action: "navigate", pane: "plan" }) }))).toBe("Opening Flow");
    expect(replyLine(heard({ interpretation: act({ action: "status", topic: "limits" } as VoiceAction) }))).toBe("status reply");
  });
  it("has nothing to say for nothing", () => {
    expect(replyLine(heard({ interpretation: interpretation({ outcome: "nothing" }) }))).toBeNull();
  });
});

describe("limitsLine", () => {
  const NOW = 1_700_000_000;
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(NOW * 1000);
  });
  afterEach(() => vi.useRealTimers());

  const report = (patch: Partial<QuotaReport> = {}): QuotaReport => ({ providers: [], rate_limited: [], ...patch });

  it("can't read nothing", () => {
    expect(limitsLine(null)).toBe("I can't read your limits right now.");
    expect(limitsLine(report())).toBe("No provider has reported its limits yet.");
  });

  it("says each window's use and reset, skipping unknown ones", () => {
    const line = limitsLine(
      report({
        providers: [
          {
            provider: "codex",
            state: "ok" as never,
            observed_at: null,
            note: null,
            windows: [
              { label: "5h", used_percent: 42.4, resets_at: NOW + 2 * 3600 },
              { label: "week", used_percent: NaN, resets_at: null },
              { label: "day", used_percent: 10, resets_at: null },
            ],
          },
        ],
      }),
    );
    expect(line).toBe("codex: 5h 42% used, resets in 2 hours; day 10% used.");
    expect(line).not.toContain("NaN");
  });

  it("names who is at the limit, in the right number", () => {
    expect(limitsLine(report({ rate_limited: ["claude"] }))).toBe("claude is at its limit.");
    expect(limitsLine(report({ rate_limited: ["claude", "codex"] }))).toBe("claude, codex are at their limits.");
  });
});

describe("hours", () => {
  it("rounds the way a person would say it", () => {
    expect(hours(0)).toBe("within the hour");
    expect(hours(59 * 60)).toBe("within the hour");
    // 1h 20m used to be "within the hour".
    expect(hours(80 * 60)).toBe("in about an hour");
    expect(hours(100 * 60)).toBe("in 2 hours");
    expect(hours(5 * 3600)).toBe("in 5 hours");
  });
});

describe("systemVoice", () => {
  const voice = (name: string, lang = "en-GB") => ({ name, lang }) as SpeechSynthesisVoice;
  afterEach(() => {
    delete (window as { speechSynthesis?: unknown }).speechSynthesis;
  });

  it("is null without speech synthesis", () => {
    expect(systemVoice("Daniel")).toBeNull();
  });

  it("prefers the voice named, then the best British one, then any en-GB", () => {
    const voices = [voice("Samantha", "en-US"), voice("Arthur"), voice("Daniel (Enhanced)"), voice("Kate")];
    Object.defineProperty(window, "speechSynthesis", { value: { getVoices: () => voices }, configurable: true });
    expect(systemVoice("Samantha")?.name).toBe("Samantha");
    expect(systemVoice("")?.name).toBe("Daniel (Enhanced)");
    expect(systemVoice("Gone")?.name).toBe("Daniel (Enhanced)");
    voices.splice(1, 2);
    expect(systemVoice("")?.name).toBe("Kate");
  });
});
