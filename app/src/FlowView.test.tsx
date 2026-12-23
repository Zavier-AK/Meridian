import { describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import FlowView, { layout, withKeys } from "./FlowView";
import type { InboxItem } from "./Inbox";
import type { Flow, ProjectView, Worker } from "./types";
import { project, worker } from "./test/fixtures";

const HOME = "/home/me";
const homeProject = project({ project_root: HOME, name: "Home", home: true });

function setup(props: Partial<Parameters<typeof FlowView>[0]> = {}) {
  const onSelectWorker = vi.fn();
  const utils = render(
    <FlowView
      workers={[]}
      flows={[]}
      items={[]}
      projects={[homeProject]}
      homeRoot={HOME}
      headBusy={false}
      headModel={null}
      plan={null}
      onSelectWorker={onSelectWorker}
      {...props}
    />,
  );
  return { onSelectWorker, ...utils };
}

const flow = (patch: Partial<Flow> = {}): Flow => ({
  at: 1_000,
  from: "you",
  fromLabel: "You",
  to: "head",
  toLabel: "Head agent",
  kind: "message",
  text: "hi",
  ...patch,
});

describe("FlowView", () => {
  it("says nothing is moving when empty", () => {
    setup();
    expect(screen.getByText(/Nothing is moving yet/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /What moved/ })).toHaveTextContent("0");
  });

  it("puts each project's workers on its own island, home's under General", () => {
    const projects: ProjectView[] = [homeProject, project({ project_root: "/w/alpha", name: "alpha" })];
    const workers: Worker[] = [
      worker({ id: "w-1", project: "/w/alpha", task: "Build the parser" }),
      worker({ id: "w-2", project: HOME, task: "Answer an email", status: "done" }),
    ];
    setup({ projects, workers });
    expect(screen.getByText("alpha")).toBeInTheDocument();
    expect(screen.getByText("General")).toBeInTheDocument();
    expect(screen.getByText("Build the parser")).toBeInTheDocument();
    expect(screen.queryByText(/Nothing is moving yet/)).not.toBeInTheDocument();
  });

  it("opens a worker from its node", async () => {
    const { onSelectWorker } = setup({ workers: [worker({ id: "w-7", project: HOME, task: "Refactor" })] });
    await userEvent.click(screen.getByRole("button", { name: /Refactor/ }));
    expect(onSelectWorker).toHaveBeenCalledWith("w-7");
  });

  it("pins what waits on the person and opens its card, closed again by Esc", async () => {
    const approve = vi.fn();
    const item: InboxItem = {
      key: "ask-1",
      kind: "ask",
      category: "general",
      title: "Run the migration?",
      sub: "head agent",
      evidence: [],
      actions: [{ label: "Allow", primary: true, run: approve }],
      project: HOME,
    };
    setup({ items: [item] });
    expect(screen.getByText("1 pinned")).toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: /Run the migration\?/ }));
    expect(screen.getByRole("dialog", { name: "Run the migration?" })).toBeInTheDocument();
    fireEvent.keyDown(document.body, { key: "Escape" });
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: /Run the migration\?/ }));
    await userEvent.click(screen.getByRole("button", { name: "Allow" }));
    expect(approve).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("copes with a lot of work: capped islands that say how much more there is", () => {
    const projects = [homeProject, ...Array.from({ length: 12 }, (_, i) => project({ project_root: `/w/p${i}`, name: `p${i}` }))];
    const workers = Array.from({ length: 300 }, (_, i) =>
      worker({ id: `w-${i}`, project: `/w/p${i % 12}`, task: `task ${i}`, startedAt: i, status: i % 3 ? "done" : "running" }),
    );
    const flows = Array.from({ length: 300 }, (_, i) => flow({ at: i, text: `step ${i}` }));
    setup({ projects, workers, flows });
    // 12 islands of at most 10 nodes.
    expect(document.querySelectorAll(".flow-pin-node")).toHaveLength(120);
    expect(screen.getAllByText(/\+15 more/)).toHaveLength(12);
    const world = document.querySelector(".flow-world") as HTMLElement;
    expect(world.style.transform).not.toContain("NaN");
    expect(world.style.width).not.toBe("NaNpx");
  });

  it("lists what moved, newest first, at most 80", async () => {
    const flows = Array.from({ length: 100 }, (_, i) => flow({ at: 100 - i, text: `move ${i}` }));
    setup({ flows });
    await userEvent.click(screen.getByRole("button", { name: /What moved/ }));
    const rows = document.querySelectorAll(".flow-log-row");
    expect(rows).toHaveLength(80);
    expect(rows[0]).toHaveTextContent("move 0");
  });

  it("keeps rows apart that happened in the same millisecond", async () => {
    const twin = flow({ kind: "ask", from: "head", to: "you", text: "first" });
    const errors = vi.spyOn(console, "error").mockImplementation(() => {});
    setup({ flows: [twin, { ...twin, text: "second" }] });
    await userEvent.click(screen.getByRole("button", { name: /What moved/ }));
    expect(screen.getByText("first")).toBeInTheDocument();
    expect(screen.getByText("second")).toBeInTheDocument();
    expect(errors.mock.calls.some((c) => String(c[0]).includes("same key"))).toBe(false);
  });

  it("zooms within bounds and fits again", async () => {
    setup({ workers: [worker({ project: HOME })] });
    const zoomIn = screen.getByRole("button", { name: "Zoom in" });
    for (let i = 0; i < 10; i++) await userEvent.click(zoomIn);
    expect(screen.getByTitle("Fit")).toHaveTextContent("200%");
    const zoomOut = screen.getByRole("button", { name: "Zoom out" });
    for (let i = 0; i < 20; i++) await userEvent.click(zoomOut);
    expect(screen.getByTitle("Fit")).toHaveTextContent("40%");
    await userEvent.click(screen.getByTitle("Fit"));
    expect(screen.getByTitle("Fit")).toHaveTextContent("100%");
  });
});

describe("layout", () => {
  it("is empty for no groups and never narrower than the head", () => {
    const { islands, width } = layout([]);
    expect(islands).toEqual([]);
    expect(width).toBeGreaterThan(0);
  });

  it("puts islands in rows of up to three without overlapping", () => {
    const node = { id: "n", role: "builder", label: "x", state: "live" as const, fresh: false };
    const groups = Array.from({ length: 7 }, (_, i) => ({ key: `g${i}`, name: `g${i}`, colour: "red", nodes: [node, { ...node, id: "m" }] }));
    const { islands } = layout(groups);
    expect(new Set(islands.map((i) => i.y - (i.y % 1))).size).toBeGreaterThan(1);
    for (const a of islands)
      for (const b of islands)
        if (a !== b) {
          const apart = a.x + a.w <= b.x || b.x + b.w <= a.x || a.y + a.h <= b.y || b.y + b.h <= a.y;
          expect(apart, `${a.key} overlaps ${b.key}`).toBe(true);
        }
  });
});

describe("withKeys", () => {
  it("gives twins different keys", () => {
    const keys = withKeys([flow(), flow(), flow({ kind: "reply" })]).map((r) => r.key);
    expect(new Set(keys).size).toBe(3);
  });
});
