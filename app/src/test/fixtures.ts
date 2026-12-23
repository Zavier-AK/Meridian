import type { HarnessEvent, ProjectView, Usage, VerificationReport, Worker } from "../types";

export const ZERO: Usage = {
  input_tokens: 0,
  output_tokens: 0,
  cache_creation_input_tokens: 0,
  cache_read_input_tokens: 0,
};

export function worker(patch: Partial<Worker> = {}): Worker {
  return {
    id: "w-1",
    role: "builder",
    provider: "claude",
    isolation: "worktree",
    cwd: "/p",
    status: "running",
    summary: "",
    usage: ZERO,
    diff: null,
    branch: null,
    is_error: false,
    startedAt: 1_000,
    currentTool: null,
    activity: [],
    verification: null,
    ...patch,
  };
}

export function project(patch: Partial<ProjectView> = {}): ProjectView {
  return {
    project_root: "/work/alpha",
    name: "alpha",
    active: false,
    live: true,
    running_workers: 0,
    pending_merges: 0,
    home: false,
    ...patch,
  };
}

export function report(patch: Partial<VerificationReport> = {}): VerificationReport {
  return { risk: "low", verified: true, reasons: [], checks: [], ...patch };
}

/** An event, with only the fields a test cares about. */
export function ev<T extends HarnessEvent["type"]>(
  type: T,
  fields: Omit<Extract<HarnessEvent, { type: T }>, "type">,
): Extract<HarnessEvent, { type: T }> {
  return { type, ...fields } as Extract<HarnessEvent, { type: T }>;
}
