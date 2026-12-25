import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import DoneList, { allDone, doneEvidence } from "./DoneList";
import { landsByItself } from "./harnessReducers";
import { report } from "./test/fixtures";
import type { DonePoint } from "./types";

afterEach(cleanup);

const points: DonePoint[] = [
  { text: "it saves a CSV", status: "met", evidence: "src/export.ts" },
  { text: "the README mentions it", status: "unmet", evidence: "no mention" },
  { text: "it looks right on a phone", status: "unsure" },
];

describe("DoneList", () => {
  it("shows each point with how it came out", () => {
    render(<DoneList points={points} />);
    expect(screen.getByText("1 of 3")).toBeTruthy();
    expect(screen.getByRole("img", { name: "met" })).toBeTruthy();
    expect(screen.getByRole("img", { name: "not met" })).toBeTruthy();
    expect(screen.getByRole("img", { name: "couldn't be confirmed" })).toBeTruthy();
    expect(screen.getByText("no mention")).toBeTruthy();
  });

  it("shows nothing when nothing was agreed", () => {
    const { container } = render(<DoneList points={[]} />);
    expect(container.innerHTML).toBe("");
    expect(doneEvidence(report())).toEqual([]);
    expect(allDone(report())).toBe(true);
  });
});

describe("what the list decides", () => {
  it("names the point that isn't met in the inbox", () => {
    expect(doneEvidence(report({ done: points }))).toEqual([
      { label: "Agreed as done", value: "1 of 3 met; not met: the README mentions it", tone: "bad" },
    ]);
    expect(doneEvidence(report({ done: [points[0]] }))[0].tone).toBe("ok");
    expect(doneEvidence(report({ done: [points[2]] }))[0].tone).toBe("warn");
  });

  it("keeps a change that isn't confirmed done from landing by itself", () => {
    expect(landsByItself("land_most", report({ done: [points[0]] }))).toBe(true);
    expect(landsByItself("land_most", report({ done: [points[1]] }))).toBe(false);
    expect(landsByItself("land_most", report({ done: [points[2]] }))).toBe(false);
    expect(landsByItself("land_most", report({ done: [{ text: "x", status: "unchecked" }] }))).toBe(true);
  });
});
