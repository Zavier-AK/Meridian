import type { HarnessEvent } from "./types";

/**
 * "While you were away": what Meridian did on its own while the window wasn't in front of
 * you. Autonomy is only comfortable if you can see what it did, so the things that happen
 * without you (a change landing by itself, failed checks fixed, a stuck worker restarted,
 * a watcher starting work) are noted as they happen and summed up when you come back.
 */
export type AwayKind = "landed" | "fixed" | "recovered" | "started" | "found" | "stuck" | "finished";

export type AwayEntry = { at: number; project: string; kind: AwayKind; key: string; text: string };

/** How long the window must be out of focus for a summary to be worth showing. */
export const AWAY_MS = 10 * 60 * 1000;
/** Entries remembered; older ones only matter if you were away for days. */
export const AWAY_LOG_MAX = 300;

const firstLine = (text: string) => text.split("\n").find((line) => line.trim())?.trim() ?? "";

/** The entry an event makes, if it is something Meridian did on its own. */
export function awayEntry(event: HarnessEvent, project: string, name: (workerId: string) => string, at = Date.now()): AwayEntry | null {
  switch (event.type) {
    case "merge_landed":
      return event.automatic
        ? { at, project, kind: "landed", key: event.worker_id, text: `${name(event.worker_id)} landed by itself${event.risk ? ` (${event.risk} risk)` : ""}` }
        : null;
    case "worker_revising":
      if (event.by === "checks") {
        return { at, project, kind: "fixed", key: event.worker_id, text: `${name(event.worker_id)} went back to fix failed checks` };
      }
      if (event.by === "supervisor") {
        return { at, project, kind: "recovered", key: event.worker_id, text: `${name(event.worker_id)} stalled or lost its connection and got another go` };
      }
      return null;
    case "verification_finished":
      return !event.fixing && event.report.reasons.some((r) => r.includes("automatically and still failing") || r.includes("grew the change"))
        ? { at, project, kind: "stuck", key: event.worker_id, text: `${name(event.worker_id)} still fails its checks after automatic fixes: ${firstLine(event.report.reasons[0] ?? "")}` }
        : null;
    case "merge_not_landed":
      return { at, project, kind: "stuck", key: event.worker_id, text: `${name(event.worker_id)} didn't land by itself: ${firstLine(event.reason)}` };
    case "watch_updated": {
      const { finding } = event;
      if (finding.state.state === "started") return { at, project, kind: "started", key: finding.id, text: `A watcher started: ${finding.title}` };
      if (finding.state.state === "waiting") return { at, project, kind: "found", key: finding.id, text: `A watcher found: ${finding.title}` };
      return null;
    }
    case "worker_finished":
      return { at, project, kind: "finished", key: event.worker_id, text: `${name(event.worker_id)} ${event.is_error ? "failed" : "finished"}: ${firstLine(event.summary)}` };
    default:
      return null;
  }
}

const ORDER: AwayKind[] = ["stuck", "landed", "fixed", "recovered", "started", "found", "finished"];

const COUNT_WORDS: Record<AwayKind, (n: number) => string> = {
  landed: (n) => `${n} landed by ${n === 1 ? "itself" : "themselves"}`,
  fixed: (n) => `${n} fixed after failed checks`,
  recovered: (n) => `${n} restarted after stalling`,
  started: (n) => `${n} started by watchers`,
  found: (n) => `${n} found by watchers`,
  stuck: (n) => `${n} still need${n === 1 ? "s" : ""} you`,
  finished: (n) => `${n} finished`,
};

export type AwaySummary = { since: number; headline: string; lines: string[]; count: number };

/**
 * What happened since `since`: one line per thing, the latest word on each (a worker sent
 * back twice is one line), things that need you first. `null` when nothing happened on
 * its own, since a summary of nothing is noise.
 */
export function summarize(log: AwayEntry[], since: number): AwaySummary | null {
  const latest = new Map<string, AwayEntry>();
  for (const entry of log) {
    if (entry.at < since) continue;
    // One line per thing and kind; "finished" is folded into anything more telling.
    latest.set(`${entry.kind}:${entry.key}`, entry);
  }
  const entries = [...latest.values()];
  const telling = new Set(entries.filter((e) => e.kind !== "finished").map((e) => e.key));
  const shown = entries.filter((e) => e.kind !== "finished" || !telling.has(e.key));
  if (!shown.some((e) => e.kind !== "finished")) return null;
  shown.sort((a, b) => ORDER.indexOf(a.kind) - ORDER.indexOf(b.kind) || a.at - b.at);
  const counts = ORDER.map((kind) => [kind, shown.filter((e) => e.kind === kind).length] as const).filter(([, n]) => n > 0);
  return {
    since,
    headline: counts.map(([kind, n]) => COUNT_WORDS[kind](n)).join(" · "),
    lines: shown.map((e) => e.text),
    count: shown.length,
  };
}

/** "2 h 15 min", "40 min". */
export function awayFor(ms: number): string {
  const mins = Math.max(1, Math.round(ms / 60000));
  if (mins < 60) return `${mins} min`;
  const hours = Math.floor(mins / 60);
  const rest = mins % 60;
  return rest ? `${hours} h ${rest} min` : `${hours} h`;
}
