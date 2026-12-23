import type { AppSettings } from "./types";
import { setNotificationsEnabled } from "./notify";
import { applyFont } from "./fonts";
import { applyBackground } from "./asciiEngine";

/** The default palette's own three colours (Graphite), for the pickers' starting point. */
export const THEME_DEFAULTS = { base: "#131415", accent: "#ff8a5c", accent_2: "#7cc4ff" };

/**
 * The two palettes. Graphite is the default and is stored as no colours at all, so it
 * follows the stylesheet; Paper is stored as its three colours. Anything else is a
 * custom theme made with the pickers.
 */
export const PRESETS: { name: string; about: string; base: string | null; accent: string | null; accent_2: string | null }[] = [
  { name: "Graphite", about: "Dark, coral accent", base: null, accent: null, accent_2: null },
  { name: "Paper", about: "Light, rust accent", base: "#f3f1ec", accent: "#c2441f", accent_2: "#2f6fd6" },
];

/**
 * Apply settings that live in the page rather than the engine.
 *
 * A theme is three colours: the stylesheet derives every surface and border from them.
 * What can't be derived in CSS is which text colour stays legible, so that is chosen
 * here: light text on a dark base, dark on a light one, and the same for what rides on
 * the accent.
 */
export function applySettings(settings: AppSettings): void {
  setNotificationsEnabled(settings.notifications);
  applyFont(settings.font);
  applyTheme(settings);
  rememberTheme(settings);
  applyBackground(settings.background);
}

type Theme = Pick<AppSettings, "base" | "accent" | "accent_2">;
const REMEMBERED_THEME = "meridian.theme";

/**
 * The saved palette, kept in the page too, so the next launch paints in it from the
 * first frame instead of flashing Graphite until the settings arrive from the shell.
 * Only saved settings are remembered: a palette being tried in Settings is not.
 */
export function rememberTheme(theme: Theme): void {
  try {
    const { base, accent, accent_2 } = theme;
    localStorage.setItem(REMEMBERED_THEME, JSON.stringify({ base, accent, accent_2 }));
  } catch {
    // Only a convenience for the first paint.
  }
}

/** The palette remembered by `rememberTheme`, or `null` if there is none or it is unreadable. */
export function rememberedTheme(): Theme | null {
  try {
    const raw = localStorage.getItem(REMEMBERED_THEME);
    if (!raw) return null;
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object") return null;
    const pick = (value: unknown) => (typeof value === "string" && parseHex(value) ? value : null);
    const { base, accent, accent_2 } = parsed as Record<string, unknown>;
    return { base: pick(base), accent: pick(accent), accent_2: pick(accent_2) };
  } catch {
    return null;
  }
}

export function applyTheme(theme: Pick<AppSettings, "base" | "accent" | "accent_2">): void {
  const html = document.documentElement;
  const root = html.style;
  const set = (name: string, value: string | null) =>
    value ? root.setProperty(name, value) : root.removeProperty(name);

  const { accent, accent_2 } = theme;
  const base = theme.base;
  set("--base", base);
  set("--accent", accent);
  set("--accent-2", accent_2);
  set("--on-accent", accent ? (isLight(accent) ? "#1c1b19" : "#ffffff") : null);
  const light = isLight(base ?? THEME_DEFAULTS.base);
  html.dataset.tone = light ? "light" : "dark";
  if (base) {
    // Neutral text, barely tinted by the base, so a palette reads as ink on paper or
    // chalk on graphite rather than a colour wash.
    set("--text", light ? `color-mix(in srgb, ${base} 8%, #1c1b19)` : `color-mix(in srgb, ${base} 8%, #eeeeec)`);
    set("--soft", light ? `color-mix(in srgb, ${base} 14%, #3a3834)` : `color-mix(in srgb, ${base} 14%, #d2d3d0)`);
    set("--muted", light ? `color-mix(in srgb, ${base} 20%, #66635d)` : `color-mix(in srgb, ${base} 20%, #9b9ea4)`);
  } else {
    set("--text", null);
    set("--soft", null);
    set("--muted", null);
  }
}
export const isLightColour = (hex: string): boolean => isLight(hex);

/** `#rgb` or `#rrggbb` as three 0..255 channels; `null` for anything else. */
export function parseHex(colour: string): [number, number, number] | null {
  const hex = colour.trim();
  const short = /^#([0-9a-f])([0-9a-f])([0-9a-f])$/i.exec(hex);
  if (short) return [short[1], short[2], short[3]].map((c) => parseInt(c + c, 16)) as [number, number, number];
  const long = /^#([0-9a-f]{2})([0-9a-f]{2})([0-9a-f]{2})$/i.exec(hex);
  if (long) return [long[1], long[2], long[3]].map((c) => parseInt(c, 16)) as [number, number, number];
  return null;
}

/**
 * Relative luminance above the midpoint — enough to choose between two text colours.
 * A colour that isn't plain hex counts as dark, the default palette's own tone.
 */
function isLight(hex: string): boolean {
  const channels = parseHex(hex);
  if (!channels) return false;
  const [r, g, b] = channels.map((c) => c / 255);
  const linear = (c: number) => (c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4);
  return 0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b) > 0.4;
}
