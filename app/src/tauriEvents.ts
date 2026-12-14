import { useEffect, useRef } from "react";
import { listen, type Event as TauriEvent } from "@tauri-apps/api/event";

/**
 * Listen to a shell event until the returned function is called.
 *
 * `listen()` only resolves after an IPC round trip, so an effect that unmounts first
 * (or re-runs, as React's StrictMode does on purpose) still has a subscription on the
 * way. Here the cleanup is synchronous: from the moment it runs, the handler hears
 * nothing more, and the subscription is dropped as soon as it lands. A subscription
 * that fails is reported to `onError` (silently ignored by default) instead of
 * becoming an unhandled rejection.
 */
export function subscribe<T>(
  event: string,
  handler: (event: TauriEvent<T>) => void,
  onError: (err: unknown) => void = () => {},
): () => void {
  let disposed = false;
  let unlisten: (() => void) | null = null;
  const drop = (off: () => unknown) => {
    try {
      void Promise.resolve(off()).catch(() => {});
    } catch {
      // Already gone; nothing to undo.
    }
  };
  listen<T>(event, (e) => {
    if (!disposed) handler(e);
  }).then(
    (off) => {
      if (disposed) drop(off);
      else unlisten = off;
    },
    (err) => {
      if (!disposed) onError(err);
    },
  );
  return () => {
    if (disposed) return;
    disposed = true;
    if (unlisten) drop(unlisten);
    unlisten = null;
  };
}

/**
 * Hear a shell event while the component is mounted. The latest `handler` always runs,
 * so it may read current props and state without re-subscribing on every change, and
 * events arriving between a re-render and a re-subscribe are never lost.
 */
export function useTauriEvent<T>(event: string, handler: (payload: T) => void, enabled = true): void {
  const latest = useRef(handler);
  latest.current = handler;
  useEffect(() => {
    if (!enabled) return;
    return subscribe<T>(event, (e) => latest.current(e.payload));
  }, [event, enabled]);
}
