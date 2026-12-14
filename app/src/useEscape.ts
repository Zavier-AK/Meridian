import { useEffect, useRef } from "react";

/**
 * Close something on Escape, and only that: the key is taken in the capture phase and
 * marked handled, so the app-wide Escape (leave Settings, stop the head agent's turn)
 * doesn't also fire. Without this, closing the side chat or a Flow card with Esc while
 * the head agent worked also stopped its turn.
 */
export function useEscape(onEscape: () => void, active = true): void {
  const latest = useRef(onEscape);
  latest.current = onEscape;
  useEffect(() => {
    if (!active) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.preventDefault();
      latest.current();
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [active]);
}
