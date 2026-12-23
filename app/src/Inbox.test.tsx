import { describe, expect, it, vi } from "vitest";
import { act, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import Inbox, { type InboxItem } from "./Inbox";

function item(patch: Partial<InboxItem> & Pick<InboxItem, "key">): InboxItem {
  return {
    kind: "review",
    category: "build",
    title: patch.key,
    sub: "",
    evidence: [],
    actions: [],
    ...patch,
  };
}

const titles = () => screen.getAllByRole("listitem").map((li) => li.querySelector(".inbox-title")?.textContent).filter(Boolean);

describe("Inbox", () => {
  it("says when nothing needs you", () => {
    render(<Inbox items={[]} running={[]} onSelectWorker={() => {}} />);
    expect(screen.getByRole("heading", { name: "Nothing needs you" })).toBeInTheDocument();
    expect(screen.getByText("nothing running")).toBeInTheDocument();
    expect(screen.queryByRole("group", { name: "Show" })).not.toBeInTheDocument();
  });

  it("puts asks first, then approvals, reviews by rank, then held work", () => {
    const items = [
      item({ key: "held", kind: "held" }),
      item({ key: "review-b", kind: "review", rank: 2 }),
      item({ key: "ask", kind: "ask", category: "general" }),
      item({ key: "review-a", kind: "review", rank: 1 }),
      item({ key: "approve", kind: "approve" }),
    ];
    render(<Inbox items={items} running={[]} onSelectWorker={() => {}} />);
    expect(titles()).toEqual(["ask", "approve", "review-a", "review-b", "held"]);
  });

  it("counts what needs you apart from held work", () => {
    render(
      <Inbox items={[item({ key: "a" }), item({ key: "h", kind: "held" })]} running={[]} onSelectWorker={() => {}} />,
    );
    expect(screen.getByRole("heading")).toHaveTextContent("1 thing needs you");
    expect(screen.getByText(/1 held for the window/)).toBeInTheDocument();
  });

  it("filters by Build and General, and says when a filter is empty", async () => {
    render(<Inbox items={[item({ key: "build one" })]} running={[]} onSelectWorker={() => {}} />);
    await userEvent.click(screen.getByRole("button", { name: /General/ }));
    expect(screen.getByText("Nothing in General.")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /General/ })).toHaveAttribute("aria-pressed", "true");
    await userEvent.click(screen.getByRole("button", { name: /Build/ }));
    expect(titles()).toEqual(["build one"]);
  });

  it("opens the most urgent item and shows its evidence and files", async () => {
    const items = [
      item({
        key: "r",
        title: "Fix login",
        evidence: [{ label: "tests", value: "passed", tone: "ok" }],
        files: ["src/login.ts"],
        body: "It works now.",
      }),
    ];
    render(<Inbox items={items} running={[]} onSelectWorker={() => {}} />);
    expect(screen.getByRole("button", { name: /Fix login/ })).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByText("passed")).toBeInTheDocument();
    expect(screen.getByText("It works now.")).toBeInTheDocument();
    await userEvent.click(screen.getByRole("tab", { name: /Changes/ }));
    expect(screen.getByText("src/login.ts")).toBeInTheDocument();
    // Collapsing it shows the quick actions instead.
    await userEvent.click(screen.getByRole("button", { name: /Fix login/ }));
    expect(screen.getByRole("button", { name: /Fix login/ })).toHaveAttribute("aria-expanded", "false");
  });

  it("runs an item's actions from the row and from the open card", async () => {
    const merge = vi.fn();
    const discard = vi.fn();
    const items = [
      item({ key: "a", kind: "ask", title: "first" }),
      item({ key: "b", title: "second", actions: [{ label: "Merge", primary: true, run: merge }, { label: "Discard", run: discard }] }),
    ];
    render(<Inbox items={items} running={[]} onSelectWorker={() => {}} />);
    // The second is closed: its first two actions sit on the row.
    const row = screen.getAllByRole("listitem")[1];
    await userEvent.click(within(row).getByRole("button", { name: "Merge" }));
    expect(merge).toHaveBeenCalledTimes(1);
    await userEvent.click(screen.getByRole("button", { name: /second/ }));
    await userEvent.click(within(screen.getAllByRole("listitem")[1]).getByRole("button", { name: "Discard" }));
    expect(discard).toHaveBeenCalledTimes(1);
  });

  it("lists what's running and opens a worker", async () => {
    const onSelectWorker = vi.fn();
    render(
      <Inbox items={[]} running={[{ id: "w-1", role: "builder", doing: "Editing", task: "\nAdd dark mode\nmore" }]} onSelectWorker={onSelectWorker} />,
    );
    expect(screen.getByText("1 running")).toBeInTheDocument();
    expect(screen.getByText("Add dark mode")).toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: /Add dark mode/ }));
    expect(onSelectWorker).toHaveBeenCalledWith("w-1");
  });

  it("merges every safe change one after another", async () => {
    const order: string[] = [];
    const safe = (key: string) =>
      item({
        key,
        safeMerge: async () => {
          order.push(key);
        },
      });
    render(<Inbox items={[safe("a"), safe("b"), item({ key: "c" })]} running={[]} onSelectWorker={() => {}} />);
    expect(screen.getByText("2 low-risk changes passed every check.")).toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "Merge all 2" }));
    expect(order).toEqual(["a", "b"]);
  });

  it("doesn't offer Merge all for a single safe change", () => {
    render(<Inbox items={[item({ key: "a", safeMerge: async () => {} })]} running={[]} onSelectWorker={() => {}} />);
    expect(screen.queryByRole("button", { name: /Merge all/ })).not.toBeInTheDocument();
  });

  it("stops at a merge that fails, says why, and gives the button back", async () => {
    const third = vi.fn(async () => {});
    const items = [
      item({ key: "a", safeMerge: async () => {} }),
      item({
        key: "b",
        title: "Risky one",
        safeMerge: async () => {
          throw new Error("conflict in main.rs");
        },
      }),
      item({ key: "c", safeMerge: third }),
    ];
    render(<Inbox items={items} running={[]} onSelectWorker={() => {}} />);
    await userEvent.click(screen.getByRole("button", { name: "Merge all 3" }));
    expect(await screen.findByRole("alert")).toHaveTextContent('Stopped at "Risky one": conflict in main.rs');
    expect(third).not.toHaveBeenCalled();
    expect(screen.getByRole("button", { name: "Merge all 3" })).toBeEnabled();
  });

  it("shows progress while merging", async () => {
    let finish!: () => void;
    const items = [
      item({ key: "a", safeMerge: () => new Promise<void>((resolve) => (finish = resolve)) }),
      item({ key: "b", safeMerge: async () => {} }),
    ];
    render(<Inbox items={items} running={[]} onSelectWorker={() => {}} />);
    await userEvent.click(screen.getByRole("button", { name: "Merge all 2" }));
    expect(screen.getByText("Merging 1 of 2…")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Merge all 2" })).toBeDisabled();
    await act(async () => finish());
    expect(screen.queryByText(/Merging/)).not.toBeInTheDocument();
  });
});
