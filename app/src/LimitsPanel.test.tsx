import { describe, expect, it, vi } from "vitest";
import { render, screen } from "@testing-library/react";
import LimitsPanel, { relative } from "./LimitsPanel";
import type { QuotaReport } from "./types";

describe("relative", () => {
  const NOW = 1_700_000_000;
  it("says when a window resets", () => {
    expect(relative(NOW - 5, NOW)).toBe("now");
    expect(relative(NOW + 20, NOW)).toBe("in 1m");
    expect(relative(NOW + 25 * 60, NOW)).toBe("in 25m");
    expect(relative(NOW + 2 * 3600 + 5 * 60, NOW)).toBe("in 2h 5m");
    expect(relative(NOW + 3 * 86_400, NOW)).toBe("in 3d");
  });
  it("never says 60 minutes", () => {
    // 1h 59m 50s used to read "in 1h 60m".
    expect(relative(NOW + 3600 + 59 * 60 + 50, NOW)).toBe("in 2h 0m");
    expect(relative(NOW + 59 * 60 + 50, NOW)).toBe("in 1h 0m");
  });
});

describe("LimitsPanel", () => {
  const quotas = (used_percent: number): QuotaReport => ({
    rate_limited: [],
    providers: [
      { provider: "codex", state: "fresh" as never, observed_at: null, note: null, windows: [{ label: "5h", used_percent, resets_at: null }] },
    ],
  });

  it("shows how much of a window is used", () => {
    render(<LimitsPanel quotas={quotas(83.4)} usage={[]} onClose={vi.fn()} />);
    expect(screen.getByText("83% used")).toBeInTheDocument();
    expect(screen.getByText("nothing spent yet in this window")).toBeInTheDocument();
  });

  it("shows an unreadable number as unknown instead of crashing the window", () => {
    render(<LimitsPanel quotas={quotas(null as unknown as number)} usage={[]} onClose={vi.fn()} />);
    expect(screen.getByText("unknown")).toBeInTheDocument();
    expect(document.body.textContent).not.toContain("NaN");
  });
});
