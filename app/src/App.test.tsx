import { describe, expect, it, vi } from "vitest";
import { act, render, screen, waitFor } from "@testing-library/react";
import App from "./App";
import { emit, invokeMock, listenMock, listenerCount, onInvoke } from "./test/tauri";
import type { ProjectView, SessionInfo } from "./types";
import { notifyIfAway } from "./notify";

vi.mock("./notify", () => ({ notifyIfAway: vi.fn(async () => {}), setNotificationsEnabled: vi.fn() }));

const HOME = "/Users/me/Meridian Home";
const ALPHA = "/Users/me/code/alpha";

const session = (project_root: string, home: boolean): SessionInfo => ({
  session_id: "s1",
  project_root,
  mcp_url: "http://127.0.0.1:1/mcp",
  roles: [],
  backends: [],
  resumed_head_session: false,
  home,
});

function launch(options: { projects?: ProjectView[]; failed?: { project_root: string; error: string }[] } = {}) {
  const projects: ProjectView[] = options.projects ?? [
    { project_root: HOME, name: "Meridian Home", active: true, live: true, running_workers: 0, pending_merges: 0, home: true },
    { project_root: ALPHA, name: "alpha", active: false, live: true, running_workers: 0, pending_merges: 0, home: false },
  ];
  onInvoke("open_home", session(HOME, true));
  onInvoke("reopen_projects", { active: null, failed: options.failed ?? [] });
  onInvoke("list_projects", () => projects);
  onInvoke("focus_project", (args: Record<string, unknown> | undefined) => session(String(args?.project), args?.project === HOME));
  onInvoke("chat_history", []);
  onInvoke("usage", []);
  onInvoke("get_settings", () => {
    throw "not in a test";
  });
  for (const cmd of ["list_plans", "worker_snapshot"]) onInvoke(cmd, []);
  onInvoke("watch_status", { findings: [] });
  // Everything else rejects, as an unknown command does; the app must shrug that off.
  return render(<App />);
}

const allWork = () => screen.findByRole("button", { name: /^All work/ });

describe("App", () => {
  it("opens home at launch with the projects from last time", async () => {
    launch();
    expect(await allWork()).toBeInTheDocument();
    expect(await screen.findByRole("button", { name: /^alpha,/ })).toBeInTheDocument();
    expect(invokeMock).toHaveBeenCalledWith("open_home", undefined);
  });

  it("says which project couldn't be reopened", async () => {
    launch({ failed: [{ project_root: "/Users/me/code/gone", error: "folder missing" }] });
    await allWork();
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("reopen_projects", undefined));
    // The note goes in the chat; the chat isn't in view, but nothing throws on the way.
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("subscribes to project events once, and keeps that one subscription across a project switch", async () => {
    launch();
    await allWork();
    await waitFor(() => expect(listenerCount("harness://event")).toBe(1));
    const subscriptions = () => listenMock.mock.calls.filter(([event]) => event === "harness://event").length;
    const before = subscriptions();
    await act(async () => screen.getByRole("button", { name: /^alpha,/ }).click());
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("focus_project", { project: ALPHA }));
    expect(listenerCount("harness://event")).toBe(1);
    // Re-subscribing on a switch left a gap in which events were lost.
    expect(subscriptions()).toBe(before);
  });

  it("puts a worker from any project on the board when it starts", async () => {
    launch();
    await allWork();
    await waitFor(() => expect(listenerCount("harness://event")).toBe(1));
    act(() =>
      emit("harness://event", {
        type: "worker_spawned",
        project: ALPHA,
        worker_id: "w-1",
        role: "builder",
        provider: "claude",
        model: null,
        isolation: "worktree",
        cwd: ALPHA,
        number: 1,
        task: "Add a dark mode toggle",
      }),
    );
    expect(await screen.findByText("Add a dark mode toggle")).toBeInTheDocument();
  });

  it("decides whether a checked change lands by itself by its own project's autonomy", async () => {
    launch();
    // Home, in view, is on review; alpha lands most things by itself.
    onInvoke("get_autonomy", (args: Record<string, unknown> | undefined) =>
      args?.project === ALPHA ? "land_most" : "review",
    );
    await allWork();
    await waitFor(() => expect(listenerCount("harness://event")).toBe(1));
    const notify = vi.mocked(notifyIfAway);
    notify.mockClear();
    const checked = (project: string, worker_id: string) =>
      emit("harness://event", {
        type: "verification_finished",
        project,
        worker_id,
        report: { risk: "low", verified: true, reasons: [], checks: [] },
      });

    act(() => checked(ALPHA, "w-alpha"));
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("get_autonomy", { project: ALPHA }));
    act(() => checked(HOME, "w-home"));
    await waitFor(() => expect(notify).toHaveBeenCalledTimes(1));
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 20));
    });
    // Only home's change waits for review; alpha's lands by itself, so nothing to say.
    expect(notify).toHaveBeenCalledTimes(1);
    expect(notify.mock.calls[0][0]).toMatch(/ready to review/);
  });

  it("removes a closed project from the sidebar and goes back to everything", async () => {
    const projects: ProjectView[] = [
      { project_root: HOME, name: "Meridian Home", active: false, live: true, running_workers: 0, pending_merges: 0, home: true },
      { project_root: ALPHA, name: "alpha", active: true, live: true, running_workers: 0, pending_merges: 0, home: false },
    ];
    launch({ projects });
    onInvoke("close_project", () => {
      projects.splice(1, 1);
      projects[0] = { ...projects[0], active: true };
      return null;
    });
    const alpha = await screen.findByRole("button", { name: /^alpha,/ });
    await act(async () => alpha.click());
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("focus_project", { project: ALPHA }));
    await act(async () => screen.getByRole("button", { name: "Remove alpha" }).click());
    await waitFor(() => expect(screen.queryByRole("button", { name: /^alpha,/ })).not.toBeInTheDocument());
    expect(invokeMock).toHaveBeenCalledWith("close_project", { project: ALPHA });
    // The project in view went away, so the view goes back to home.
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("focus_project", { project: HOME }));
  });

  it("drops every subscription when the window goes away", async () => {
    const { unmount } = launch();
    await allWork();
    await waitFor(() => expect(listenerCount()).toBeGreaterThan(0));
    unmount();
    await act(async () => {
      await Promise.resolve();
    });
    expect(listenerCount()).toBe(0);
  });

  it("keeps running when the shell refuses things it only reads", async () => {
    const errors = vi.spyOn(console, "error").mockImplementation(() => {});
    launch();
    await allWork();
    expect(errors.mock.calls.filter((c) => /Uncaught|unhandled/i.test(String(c[0])))).toEqual([]);
  });
});
