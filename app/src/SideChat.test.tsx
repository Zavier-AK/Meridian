import { describe, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import SideChat from "./SideChat";
import { invokeMock, onInvoke } from "./test/tauri";

type Msg = { from: "you" | "side"; text: string; isError?: boolean };
const state = (messages: Msg[]) => ({ sessionId: "s", messages });

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (err: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function setup(props: Partial<Parameters<typeof SideChat>[0]> = {}) {
  const onClose = vi.fn();
  const onHandOff = vi.fn();
  const utils = render(<SideChat projectRoot="/a" onClose={onClose} onHandOff={onHandOff} {...props} />);
  return { onClose, onHandOff, ...utils };
}

describe("SideChat", () => {
  it("shows the project's history", async () => {
    onInvoke("side_chat_history", state([{ from: "you", text: "what is x?" }, { from: "side", text: "x is y" }]));
    setup();
    expect(await screen.findByText("x is y")).toBeInTheDocument();
    expect(invokeMock).toHaveBeenCalledWith("side_chat_history", { projectRoot: "/a" });
  });

  it("asks with Enter, shows the question at once and the answer when it comes", async () => {
    onInvoke("side_chat_history", state([]));
    const answer = deferred<ReturnType<typeof state>>();
    onInvoke("side_chat_ask", () => answer.promise);
    setup();
    const box = screen.getByLabelText("Ask the side chat");
    await userEvent.type(box, "how does routing work?{Enter}");
    expect(screen.getByText("how does routing work?")).toBeInTheDocument();
    expect(screen.getByText("Looking…")).toBeInTheDocument();
    expect(box).toHaveValue("");
    await act(async () =>
      answer.resolve(state([{ from: "you", text: "how does routing work?" }, { from: "side", text: "Rules, then Haiku." }])),
    );
    expect(screen.getByText("Rules, then Haiku.")).toBeInTheDocument();
    expect(screen.queryByText("Looking…")).not.toBeInTheDocument();
  });

  it("keeps a newline with Shift+Enter and doesn't send an empty question", async () => {
    onInvoke("side_chat_history", state([]));
    setup();
    const box = screen.getByLabelText("Ask the side chat");
    await userEvent.type(box, "   {Enter}");
    expect(invokeMock).not.toHaveBeenCalledWith("side_chat_ask", expect.anything());
    expect(screen.getByRole("button", { name: "Ask" })).toBeDisabled();
  });

  it("doesn't send while an input method is still composing a word", async () => {
    onInvoke("side_chat_history", state([]));
    onInvoke("side_chat_ask", state([]));
    setup();
    const box = screen.getByLabelText("Ask the side chat");
    fireEvent.change(box, { target: { value: "にほんご" } });
    fireEvent.keyDown(box, { key: "Enter", keyCode: 229 });
    fireEvent.keyDown(box, { key: "Enter", isComposing: true });
    expect(invokeMock).not.toHaveBeenCalledWith("side_chat_ask", expect.anything());
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("side_chat_ask", { projectRoot: "/a", text: "にほんご" }));
  });

  it("shows why a question failed", async () => {
    onInvoke("side_chat_history", state([]));
    onInvoke("side_chat_ask", () => {
      throw "rate limited";
    });
    setup();
    await userEvent.type(screen.getByLabelText("Ask the side chat"), "hi{Enter}");
    expect(await screen.findByText("rate limited")).toBeInTheDocument();
  });

  it("asks a question routed to it once, not again on re-render", async () => {
    onInvoke("side_chat_history", state([]));
    onInvoke("side_chat_ask", (args: Record<string, unknown> | undefined) => state([{ from: "you", text: String(args?.text) }, { from: "side", text: "ok" }]));
    const ask = { text: "quick one", at: 1 };
    const { rerender, onClose, onHandOff } = setup({ ask });
    await screen.findByText("ok");
    rerender(<SideChat projectRoot="/a" onClose={onClose} onHandOff={onHandOff} ask={ask} />);
    expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "side_chat_ask")).toHaveLength(1);
  });

  it("asks a question routed to it while another is being answered once that one is done", async () => {
    onInvoke("side_chat_history", state([]));
    const first = deferred<ReturnType<typeof state>>();
    const asked: string[] = [];
    onInvoke("side_chat_ask", (args: Record<string, unknown> | undefined) => {
      asked.push(String(args?.text));
      return asked.length === 1
        ? first.promise
        : state([{ from: "you", text: "one" }, { from: "side", text: "first" }, { from: "you", text: "two" }, { from: "side", text: "second" }]);
    });
    const { rerender, onClose, onHandOff } = setup({ ask: { text: "one", at: 1 } });
    await waitFor(() => expect(asked).toEqual(["one"]));
    rerender(<SideChat projectRoot="/a" onClose={onClose} onHandOff={onHandOff} ask={{ text: "two", at: 2 }} />);
    expect(asked).toEqual(["one"]);
    await act(async () => first.resolve(state([{ from: "you", text: "one" }, { from: "side", text: "first" }])));
    await waitFor(() => expect(asked).toEqual(["one", "two"]));
    expect(await screen.findByText("second")).toBeInTheDocument();
  });

  it("hands the last question and answer to the head agent", async () => {
    onInvoke("side_chat_history", state([{ from: "you", text: "Q" }, { from: "side", text: "A" }]));
    const { onHandOff } = setup();
    await userEvent.click(await screen.findByRole("button", { name: "Hand this to the head agent" }));
    expect(onHandOff).toHaveBeenCalledWith(expect.stringContaining('I asked: "Q"'));
    expect(onHandOff.mock.calls[0][0]).toContain("It answered: A");
  });

  it("doesn't show one project's history in another after a quick switch", async () => {
    const slow = deferred<ReturnType<typeof state>>();
    onInvoke("side_chat_history", (args: Record<string, unknown> | undefined) =>
      args?.projectRoot === "/a" ? slow.promise : state([{ from: "side", text: "about b" }]),
    );
    const { rerender, onClose, onHandOff } = setup();
    rerender(<SideChat projectRoot="/b" onClose={onClose} onHandOff={onHandOff} />);
    expect(await screen.findByText("about b")).toBeInTheDocument();
    await act(async () => slow.resolve(state([{ from: "side", text: "about a" }])));
    expect(screen.queryByText("about a")).not.toBeInTheDocument();
    expect(screen.getByText("about b")).toBeInTheDocument();
  });

  it("doesn't put an answer from the last project into this one", async () => {
    onInvoke("side_chat_history", state([]));
    const answer = deferred<ReturnType<typeof state>>();
    onInvoke("side_chat_ask", () => answer.promise);
    const { rerender, onClose, onHandOff } = setup();
    await userEvent.type(screen.getByLabelText("Ask the side chat"), "in a{Enter}");
    rerender(<SideChat projectRoot="/b" onClose={onClose} onHandOff={onHandOff} />);
    await act(async () => answer.resolve(state([{ from: "side", text: "answer for a" }])));
    expect(screen.queryByText("answer for a")).not.toBeInTheDocument();
  });

  it("closes on Escape without letting the app stop the head agent's turn too", () => {
    onInvoke("side_chat_history", state([]));
    const { onClose } = setup();
    const app = vi.fn((e: KeyboardEvent) => e.defaultPrevented);
    window.addEventListener("keydown", app);
    fireEvent.keyDown(document.body, { key: "Escape" });
    window.removeEventListener("keydown", app);
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(app).toHaveReturnedWith(true);
  });

  it("forgets the conversation on Clear", async () => {
    onInvoke("side_chat_history", state([{ from: "side", text: "old" }]));
    onInvoke("side_chat_clear", null);
    setup();
    await userEvent.click(await screen.findByRole("button", { name: "Clear" }));
    expect(screen.queryByText("old")).not.toBeInTheDocument();
    expect(invokeMock).toHaveBeenCalledWith("side_chat_clear", { projectRoot: "/a" });
  });
});
