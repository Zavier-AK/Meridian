import { describe, expect, it, vi } from "vitest";
import { FONTS, applyFont, fontChoice, rememberedFont } from "./fonts";

describe("fonts", () => {
  it("offers unique ids, the first being the default", () => {
    const ids = FONTS.map((f) => f.id);
    expect(new Set(ids).size).toBe(ids.length);
    expect(fontChoice(undefined)).toBe(FONTS[0]);
    expect(fontChoice(null)).toBe(FONTS[0]);
    expect(fontChoice("no-such-font")).toBe(FONTS[0]);
    expect(fontChoice("plex").label).toBe("IBM Plex");
  });

  it("points the CSS variables at the pairing and remembers it", () => {
    applyFont("editorial");
    const style = document.documentElement.style;
    expect(style.getPropertyValue("--font-display")).toContain("Fraunces");
    expect(style.getPropertyValue("--font-body")).toContain("Inter");
    expect(style.getPropertyValue("--mono")).toContain("JetBrains Mono");
    expect(rememberedFont()).toBe("editorial");
  });

  it("remembers the default for an unknown pairing, not the unknown id", () => {
    applyFont("gone");
    expect(rememberedFont()).toBe(FONTS[0].id);
  });

  it("keeps working when storage is unavailable", () => {
    vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new Error("denied");
    });
    vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
      throw new Error("denied");
    });
    expect(() => applyFont("geist")).not.toThrow();
    expect(rememberedFont()).toBeNull();
    expect(document.documentElement.style.getPropertyValue("--font-body")).toContain("Geist");
  });
});
