import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import PlanBoard from "./PlanBoard";
import type { Plan } from "./types";

afterEach(cleanup);

const plan = (status: Plan["status"]): Plan => ({
  id: "p-1",
  title: "Export",
  summary: "",
  status,
  steps: [
    {
      id: "a", title: "Button", role: "builder", task: "Add it", context_files: [], depends_on: [],
      rigor: "thorough", done_when: ["it saves a CSV"], difficulty: "hard", state: "planned", worker_id: null, note: null,
    },
  ],
});

const board = (status: Plan["status"], onRun: (steps: unknown) => void) =>
  render(
    <PlanBoard plan={plan(status)} roles={[]} workers={{}} onRun={onRun} onFeedback={() => {}} onDiscard={() => {}} onSelectWorker={() => {}} />,
  );

it("lets the person edit what done means before the plan runs", () => {
  const onRun = vi.fn();
  board("draft", onRun);
  fireEvent.change(screen.getByLabelText("Done when, for step a"), { target: { value: "it saves a CSV\nit has a test" } });
  fireEvent.click(screen.getByText("Run plan"));
  expect(onRun.mock.calls[0][0][0].done_when).toEqual(["it saves a CSV", "it has a test"]);
});

it("resumes a paused plan with its steps exactly as they were", () => {
  const onRun = vi.fn();
  board("paused", onRun);
  fireEvent.click(screen.getByText("Resume plan"));
  // The engine refuses to resume a plan whose steps differ in anything.
  expect(onRun.mock.calls[0][0][0]).toMatchObject({ rigor: "thorough", done_when: ["it saves a CSV"], difficulty: "hard" });
});
