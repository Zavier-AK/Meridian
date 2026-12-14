import { describe, expect, it } from "vitest";
import {
  PRESETS,
  THEME_DEFAULTS,
  applySettings,
  applyTheme,
  isLightColour,
  parseHex,
  rememberTheme,
  rememberedTheme,
} from "./appSettings";
import { BACKGROUND_DEFAULTS, currentBackground } from "./asciiEngine";
import type { AppSettings } from "./types";

const root = () => document.documentElement;
const prop = (name: string) => root().style.getPropertyValue(name);

function settings(patch: Partial<AppSettings> = {}): AppSettings {
  return {
    default_model: null,
    max_turns: 40,
    notifications: true,
    base: null,
    accent: null,
    accent_2: null,
    font: "geist",
    voice: {} as AppSettings["voice"],
    openrouter_models: [],
    notes: { enabled: true, folder: null },
    ...patch,
  };
}

describe("parseHex", () => {
  it("reads long and short hex in either case", () => {
    expect(parseHex("#ff8a5c")).toEqual([255, 138, 92]);
    expect(parseHex("#FFF")).toEqual([255, 255, 255]);
    expect(parseHex(" #000000 ")).toEqual([0, 0, 0]);
  });
  it("refuses what isn't plain hex", () => {
    for (const bad of ["", "#", "#12", "#12345", "#1234567", "rgb(1,2,3)", "red", "#ggg"]) {
      expect(parseHex(bad)).toBeNull();
    }
  });
});

describe("isLightColour", () => {
  it("tells the palettes apart", () => {
    expect(isLightColour(THEME_DEFAULTS.base)).toBe(false);
    expect(isLightColour(PRESETS[1].base!)).toBe(true);
    expect(isLightColour("#ffffff")).toBe(true);
    expect(isLightColour("#000000")).toBe(false);
  });
  it("reads shorthand hex instead of falling through NaN to dark", () => {
    expect(isLightColour("#fff")).toBe(true);
  });
  it("treats unreadable colours as dark rather than throwing", () => {
    expect(isLightColour("not a colour")).toBe(false);
  });
});

describe("applyTheme", () => {
  it("leaves Graphite to the stylesheet", () => {
    applyTheme({ base: null, accent: null, accent_2: null });
    expect(prop("--base")).toBe("");
    expect(prop("--accent")).toBe("");
    expect(prop("--text")).toBe("");
    expect(root().dataset.tone).toBe("dark");
  });

  it("sets Paper's colours, a light tone and dark text", () => {
    const paper = PRESETS.find((p) => p.name === "Paper")!;
    applyTheme(paper);
    expect(prop("--base")).toBe(paper.base);
    expect(prop("--accent")).toBe(paper.accent);
    expect(prop("--accent-2")).toBe(paper.accent_2);
    expect(prop("--on-accent")).toBe("#ffffff");
    expect(root().dataset.tone).toBe("light");
    expect(prop("--text")).toContain("#1c1b19");
  });

  it("goes back to Graphite cleanly after Paper", () => {
    applyTheme(PRESETS[1]);
    applyTheme(PRESETS[0]);
    expect(prop("--base")).toBe("");
    expect(prop("--text")).toBe("");
    expect(prop("--on-accent")).toBe("");
    expect(root().dataset.tone).toBe("dark");
  });

  it("picks dark text on a light accent", () => {
    applyTheme({ base: null, accent: "#ffee88", accent_2: null });
    expect(prop("--on-accent")).toBe("#1c1b19");
  });
});

describe("remembered theme", () => {
  it("round-trips the saved palette", () => {
    rememberTheme(PRESETS[1]);
    expect(rememberedTheme()).toEqual({ base: PRESETS[1].base, accent: PRESETS[1].accent, accent_2: PRESETS[1].accent_2 });
  });

  it("is null when nothing was saved", () => {
    expect(rememberedTheme()).toBeNull();
  });

  it("survives a corrupted entry instead of throwing at launch", () => {
    localStorage.setItem("meridian.theme", "{not json");
    expect(rememberedTheme()).toBeNull();
    localStorage.setItem("meridian.theme", "42");
    expect(rememberedTheme()).toBeNull();
  });

  it("drops colours that aren't hex, so nothing odd reaches the stylesheet", () => {
    localStorage.setItem("meridian.theme", JSON.stringify({ base: "url(evil)", accent: "#c2441f", accent_2: 7 }));
    expect(rememberedTheme()).toEqual({ base: null, accent: "#c2441f", accent_2: null });
  });

  it("is written when saved settings are applied", () => {
    applySettings(settings({ base: "#f3f1ec", accent: "#c2441f", accent_2: "#2f6fd6" }));
    expect(rememberedTheme()?.base).toBe("#f3f1ec");
    expect(root().dataset.tone).toBe("light");
  });

  it("is not written by a palette only being previewed", () => {
    applyTheme(PRESETS[1]);
    expect(rememberedTheme()).toBeNull();
  });
});

describe("applySettings", () => {
  it("applies the font and background too", () => {
    applySettings(settings({ font: "plex", background: { ...BACKGROUND_DEFAULTS, style: "tide" } }));
    expect(prop("--font-body")).toContain("IBM Plex Sans");
    expect(currentBackground().style).toBe("tide");
  });

  it("falls back to the default background when none is stored", () => {
    applySettings(settings({ background: undefined }));
    expect(currentBackground()).toBe(BACKGROUND_DEFAULTS);
  });
});
