import { describe, expect, it } from "vitest";
import { elapsed, formatScore, gain } from "./NightView";
import type { NightReport } from "./types";

describe("formatScore", () => {
  it("shows up to three places without trailing zeros or a stray point", () => {
    expect(formatScore(2)).toBe("2");
    expect(formatScore(1.5)).toBe("1.5");
    expect(formatScore(0.125)).toBe("0.125");
    // Used to read "2." — the zeros went and the point stayed.
    expect(formatScore(2.0001)).toBe("2");
    expect(formatScore(-0.5)).toBe("-0.5");
  });
  it("has a dash for no score", () => {
    expect(formatScore(null)).toBe("—");
    expect(formatScore(NaN)).toBe("—");
  });
});

describe("elapsed", () => {
  it("counts hours and minutes", () => {
    expect(elapsed(0, 59)).toBe("0m");
    expect(elapsed(0, 3 * 3600 + 7 * 60)).toBe("3h 7m");
    expect(elapsed(100, 50)).toBe("0m");
  });
});

describe("gain", () => {
  const report = (baseline: number | null, best: number | null) => ({ baseline, best }) as NightReport;
  it("is a percentage of the starting score", () => {
    expect(gain(report(100, 112.5))).toBe("+12.5%");
    expect(gain(report(-10, -5))).toBe("+50.0%");
    expect(gain(report(10, 8))).toBe("-20.0%");
  });
  it("shows the change itself from a zero start, and nothing for no change", () => {
    expect(gain(report(0, 3))).toBe("0 → 3");
    expect(gain(report(5, 5))).toBeNull();
    expect(gain(report(null, 5))).toBeNull();
  });
});
