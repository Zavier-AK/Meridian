import { describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import HeadChat from "./HeadChat";
import type { ChatItem } from "./types";

function setup(props: Partial<Parameters<typeof HeadChat>[0]> = {}) {
  const handlers = {
    onSend: vi.fn(),
    onStop: vi.fn(),
    onSelectWorker: vi.fn(),
    onUndo: vi.fn(),
    onPermission: vi.fn(),
  };
  const utils = render(<HeadChat items={[]} busy={false} {...handlers} {...props} />);
  const box = () => screen.getByRole("textbox") as HTMLTextAreaElement;
  return { ...handlers, ...utils, box };
}

describe("HeadChat", () => {
  it("welcomes an empty chat, home or project", () => {
    const { rerender, onSend, onStop, onSelectWorker, onUndo, onPermission } = setup({ home: true });
    expect(screen.getByText("Ready when you are.")).toBeInTheDocument();
    expect(screen.getByText(/open its folder from the sidebar/)).toBeInTheDocument();
    rerender(<HeadChat items={[{ kind: "user", text: "hi" }]} busy={false} {...{ onSend, onStop, onSelectWorker, onUndo, onPermission }} />);
    expect(screen.queryByText("Ready when you are.")).not.toBeInTheDocument();
  });

  it("sends the trimmed draft with Enter and clears the box", async () => {
    const { onSend, box } = setup();
    await userEvent.type(box(), "  build the thing  {Enter}");
    expect(onSend).toHaveBeenCalledWith("build the thing", []);
    expect(box()).toHaveValue("");
  });

  it("keeps Shift+Enter as a newline", async () => {
    const { onSend, box } = setup();
    await userEvent.type(box(), "one{Shift>}{Enter}{/Shift}two");
    expect(onSend).not.toHaveBeenCalled();
    expect(box()).toHaveValue("one\ntwo");
  });

  it("doesn't send an Enter that confirms an input method's word", () => {
    const { onSend, box } = setup();
    fireEvent.change(box(), { target: { value: "かんじ" } });
    fireEvent.keyDown(box(), { key: "Enter", keyCode: 229 });
    fireEvent.keyDown(box(), { key: "Enter", isComposing: true });
    expect(onSend).not.toHaveBeenCalled();
    fireEvent.keyDown(box(), { key: "Enter" });
    expect(onSend).toHaveBeenCalledWith("かんじ", []);
  });

  it("disables Send with nothing to send", () => {
    setup();
    expect(screen.getByRole("button", { name: "Send" })).toBeDisabled();
  });

  it("turns Send into Stop while the head agent works, and still takes messages to queue", async () => {
    const { onStop, onSend, box } = setup({ busy: true });
    expect(screen.queryByRole("button", { name: "Send" })).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "Stop" }));
    expect(onStop).toHaveBeenCalledTimes(1);
    await userEvent.type(box(), "next{Enter}");
    expect(onSend).toHaveBeenCalledWith("next", []);
  });

  it("stops with Esc while busy, and marks the key handled so the app doesn't stop it twice", () => {
    const { onStop, box } = setup({ busy: true });
    const app = vi.fn((e: KeyboardEvent) => e.defaultPrevented);
    window.addEventListener("keydown", app);
    fireEvent.keyDown(box(), { key: "Escape" });
    window.removeEventListener("keydown", app);
    expect(onStop).toHaveBeenCalledTimes(1);
    expect(app).toHaveReturnedWith(true);
  });

  it("doesn't stop anything with Esc when idle", () => {
    const { onStop, box } = setup();
    fireEvent.keyDown(box(), { key: "Escape" });
    expect(onStop).not.toHaveBeenCalled();
  });

  it("lists queued messages and lets one be taken back", async () => {
    const onUnqueue = vi.fn();
    setup({ busy: true, queued: ["first", "second"], onUnqueue });
    expect(screen.getByText("second")).toBeInTheDocument();
    await userEvent.click(screen.getAllByRole("button", { name: "Remove this queued message" })[1]);
    expect(onUnqueue).toHaveBeenCalledWith(1);
  });

  it("renders the head agent's markdown, never raw HTML", () => {
    setup({ items: [{ kind: "assistant", text: "**bold** <img src=x onerror=alert(1)>" }] });
    expect(screen.getByText("bold").tagName).toBe("STRONG");
    expect(document.querySelector("img[src=x]")).toBeNull();
  });

  it("opens the worker behind a delegation chip, and leaves other chips inert", async () => {
    const items: ChatItem[] = [
      { kind: "tool", name: "mcp__harness__delegate", toolUseId: "t1", workerId: "w-1" },
      { kind: "tool", name: "Read", toolUseId: "t2" },
    ];
    const { onSelectWorker } = setup({ items });
    await userEvent.click(screen.getByRole("button", { name: "Delegating to a worker" }));
    expect(onSelectWorker).toHaveBeenCalledWith("w-1");
    expect(screen.getByRole("button", { name: "Read" })).toBeDisabled();
  });

  it("answers a permission request, and only offers Always allow with rules", async () => {
    const ask = (rules: string[]): ChatItem => ({
      kind: "permission",
      requestId: "r1",
      tool: "Bash",
      description: "Run tests",
      detail: "npm test",
      rules,
      state: "waiting",
    });
    const { onPermission, rerender, onSend, onStop, onSelectWorker, onUndo } = setup({ items: [ask([])] });
    expect(screen.queryByRole("button", { name: "Always allow" })).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "Deny" }));
    expect(onPermission).toHaveBeenCalledWith("r1", "deny");
    rerender(<HeadChat items={[ask(["Bash(npm test)"])]} busy={false} {...{ onSend, onStop, onSelectWorker, onUndo, onPermission }} />);
    await userEvent.click(screen.getByRole("button", { name: "Always allow" }));
    expect(onPermission).toHaveBeenLastCalledWith("r1", "always");
  });

  it("shows a settled permission's outcome instead of buttons", () => {
    setup({
      items: [{ kind: "permission", requestId: "r", tool: "Bash", description: "x", detail: null, rules: [], state: "lapsed" }],
    });
    expect(screen.getByText("No longer asked")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Allow" })).not.toBeInTheDocument();
  });

  it("offers Undo next to a landed change until it is undone", async () => {
    const { onUndo, rerender, onSend, onStop, onSelectWorker, onPermission } = setup({
      items: [{ kind: "landed", workerId: "w-1", text: "Merged w-1.", undone: false }],
    });
    await userEvent.click(screen.getByRole("button", { name: "Undo" }));
    expect(onUndo).toHaveBeenCalledWith("w-1");
    rerender(
      <HeadChat items={[{ kind: "landed", workerId: "w-1", text: "Merged w-1.", undone: true }]} busy={false} {...{ onSend, onStop, onSelectWorker, onUndo, onPermission }} />,
    );
    expect(screen.getByText("Merged w-1. Undone.")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Undo" })).not.toBeInTheDocument();
  });

  it("adds dictated words after what is typed", async () => {
    const { box, rerender, onSend, onStop, onSelectWorker, onUndo, onPermission } = setup();
    await userEvent.type(box(), "fix ");
    rerender(<HeadChat items={[]} busy={false} dictated={{ text: "the login page", at: 1 }} {...{ onSend, onStop, onSelectWorker, onUndo, onPermission }} />);
    expect(box()).toHaveValue("fix the login page");
  });

  it("hands the draft over when voice says send it", async () => {
    const onDraftForVoice = vi.fn();
    const { box, rerender, onSend, onStop, onSelectWorker, onUndo, onPermission } = setup({ onDraftForVoice });
    await userEvent.type(box(), "ship it");
    rerender(<HeadChat items={[]} busy={false} sendDraft={1} onDraftForVoice={onDraftForVoice} {...{ onSend, onStop, onSelectWorker, onUndo, onPermission }} />);
    expect(onDraftForVoice).toHaveBeenCalledWith("ship it");
    expect(box()).toHaveValue("");
  });

  it("shows the model and a compact prompt size", () => {
    setup({ model: "opus", promptTokens: 18_400 });
    expect(screen.getByText(/opus/)).toBeInTheDocument();
    expect(screen.getByText("· 18k")).toBeInTheDocument();
  });
});
