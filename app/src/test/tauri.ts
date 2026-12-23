/**
 * An in-memory stand-in for the Tauri bridge, so components render in jsdom.
 *
 * `invoke` answers from handlers a test registers with `onInvoke`; anything else
 * rejects, the way a missing command does in the app. `listen` resolves a tick later,
 * like the real IPC round trip, so tests can unmount before a subscription lands.
 */
import { vi } from "vitest";

type Handler = (args: Record<string, unknown> | undefined) => unknown;
type Listener = { id: number; handler: (event: { event: string; id: number; payload: unknown }) => void };

const handlers = new Map<string, Handler>();
const listeners = new Map<string, Listener[]>();
let nextId = 1;

export const invokeMock = vi.fn(async (cmd: string, args?: Record<string, unknown>) => {
  const handler = handlers.get(cmd);
  if (!handler) throw `command ${cmd} not found`;
  return handler(args);
});

/** Answer a command. A handler that throws rejects the call with what it threw. */
export function onInvoke(cmd: string, handler: Handler | unknown): void {
  handlers.set(cmd, typeof handler === "function" ? (handler as Handler) : () => handler);
}

export const listenMock = vi.fn(
  async (event: string, handler: Listener["handler"]): Promise<() => Promise<void>> => {
    await Promise.resolve();
    const id = nextId++;
    const list = listeners.get(event) ?? [];
    list.push({ id, handler });
    listeners.set(event, list);
    return async () => {
      listeners.set(
        event,
        (listeners.get(event) ?? []).filter((l) => l.id !== id),
      );
    };
  },
);

/** Deliver an event to everything listening, as the shell would. */
export function emit(event: string, payload: unknown): void {
  for (const l of [...(listeners.get(event) ?? [])]) l.handler({ event, id: l.id, payload });
}

/** How many handlers are subscribed to an event right now. */
export function listenerCount(event?: string): number {
  if (event) return listeners.get(event)?.length ?? 0;
  let n = 0;
  for (const list of listeners.values()) n += list.length;
  return n;
}

export function resetTauri(): void {
  handlers.clear();
  listeners.clear();
  invokeMock.mockClear();
  listenMock.mockClear();
}

export const dialogOpen = vi.fn(async (_options?: unknown): Promise<string | string[] | null> => null);
export const notification = {
  isPermissionGranted: vi.fn(async () => true),
  requestPermission: vi.fn(async () => "granted" as NotificationPermission),
  sendNotification: vi.fn(),
};
