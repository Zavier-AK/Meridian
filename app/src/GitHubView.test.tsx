import { describe, expect, it, vi } from "vitest";
import { act, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import GitHubView from "./GitHubView";
import { onInvoke } from "./test/tauri";
import type { BranchInfo, RepoSummary } from "./types";

const repo = (path: string, name: string): RepoSummary => ({
  path,
  name,
  kind: path ? "submodule" : "project",
  branch: "main",
  upstream: null,
  ahead: 0,
  behind: 0,
  changed: 0,
  has_commits: true,
  remote: null,
});
const branch = (name: string): BranchInfo => ({
  name,
  current: false,
  upstream: null,
  ahead: 0,
  behind: 0,
  gone: false,
  updated: 0,
  subject: "",
  merged: true,
  worker: null,
});

describe("GitHubView", () => {
  it("doesn't show one repository's branches under another after a quick switch", async () => {
    let finishApp!: (value: BranchInfo[]) => void;
    onInvoke("github_branches", (args: Record<string, unknown> | undefined) =>
      args?.repo === "" ? new Promise<BranchInfo[]>((resolve) => (finishApp = resolve)) : [branch("lib-feature")],
    );
    onInvoke("github_pull_requests", { gh: { state: "missing" }, items: [], opened: [] });
    render(
      <GitHubView
        repos={[repo("", "app"), repo("vendor/lib", "lib")]}
        initialRepo=""
        workers={{}}
        onRefresh={vi.fn()}
        onSelectWorker={vi.fn()}
        onReview={vi.fn()}
        onClose={vi.fn()}
      />,
    );
    await userEvent.click(screen.getByRole("tab", { name: /lib/ }));
    expect(await screen.findByText("lib-feature")).toBeInTheDocument();
    await act(async () => finishApp([branch("app-only-branch")]));
    expect(screen.queryByText("app-only-branch")).not.toBeInTheDocument();
    expect(screen.getByText("lib-feature")).toBeInTheDocument();
  });
});
