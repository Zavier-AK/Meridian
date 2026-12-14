import { StrictMode, useState } from "react";
import { describe, expect, it, vi } from "vitest";
import { act, render, screen } from "@testing-library/react";
import { subscribe, useTauriEvent } from "./tauriEvents";
import { emit, listenMock, listenerCount } from "./test/tauri";

const flush = () => act(async () => {
  await Promise.resolve();
  await Promise.resolve();
});

describe("subscribe", () => {
  it("delivers events until cleaned up", async () => {
    const heard = vi.fn();
    const off = subscribe<string>("x", (e) => heard(e.payload));
    await flush();
    emit("x", "one");
    off();
    emit("x", "two");
    expect(heard.mock.calls).toEqual([["one"]]);
    expect(listenerCount("x")).toBe(0);
  });

  it("drops a subscription that lands after cleanup, so nothing leaks", async () => {
    const heard = vi.fn();
    const off = subscribe("x", heard);
    off(); // before listen() has resolved
    await flush();
    expect(listenerCount("x")).toBe(0);
    emit("x", 1);
    expect(heard).not.toHaveBeenCalled();
  });

  it("reports a failed subscription instead of leaving an unhandled rejection", async () => {
    listenMock.mockImplementationOnce(async () => {
      throw new Error("no ipc");
    });
    const onError = vi.fn();
    subscribe("x", () => {}, onError);
    await flush();
    expect(onError).toHaveBeenCalledWith(expect.any(Error));
  });

  it("is safe to clean up twice", async () => {
    const off = subscribe("x", () => {});
    await flush();
    off();
    expect(() => off()).not.toThrow();
  });
});

function Counter({ event }: { event: string }) {
  const [count, setCount] = useState(0);
  const [step, setStep] = useState(1);
  // Reads `step` from the latest render: no stale closure, no re-subscribe.
  useTauriEvent<number>(event, (n) => setCount((c) => c + n * step));
  return (
    <button onClick={() => setStep((s) => s + 1)}>
      {count}/{step}
    </button>
  );
}

describe("useTauriEvent", () => {
  it("hears each event once under StrictMode's double mount", async () => {
    render(
      <StrictMode>
        <Counter event="tick" />
      </StrictMode>,
    );
    await flush();
    expect(listenerCount("tick")).toBe(1);
    act(() => emit("tick", 1));
    expect(screen.getByRole("button")).toHaveTextContent("1/1");
  });

  it("uses the latest props and state without subscribing again", async () => {
    render(<Counter event="tick" />);
    await flush();
    const subscriptions = listenMock.mock.calls.length;
    act(() => screen.getByRole("button").click());
    act(() => emit("tick", 1));
    expect(screen.getByRole("button")).toHaveTextContent("2/2");
    expect(listenMock.mock.calls.length).toBe(subscriptions);
  });

  it("stops listening when unmounted, even before the subscription landed", async () => {
    const { unmount } = render(<Counter event="tick" />);
    unmount();
    await flush();
    expect(listenerCount()).toBe(0);
  });
});
