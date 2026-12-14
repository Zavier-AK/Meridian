import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  BACKGROUND_DEFAULTS,
  BACKGROUND_STYLES,
  applyBackground,
  createLoop,
  createRenderer,
  currentBackground,
  noise,
  onBackgroundChange,
  safeGrain,
  type Renderer,
} from "./asciiEngine";
import type { BackgroundSettings } from "./types";

/** A 2D context that records what was drawn. */
function fakeCanvas() {
  const drawn: string[] = [];
  let fill = "#000000";
  const ctx = {
    get fillStyle() {
      return fill;
    },
    set fillStyle(value: string) {
      // Like a real context: plain hex stays, anything else is kept as given.
      fill = value;
    },
    font: "",
    textBaseline: "",
    setTransform: vi.fn(),
    clearRect: vi.fn(),
    fillText: vi.fn((glyph: string) => drawn.push(glyph)),
  };
  const canvas = { width: 0, height: 0, getContext: () => ctx } as unknown as HTMLCanvasElement;
  return { canvas, ctx, drawn };
}

const settings = (patch: Partial<BackgroundSettings> = {}): BackgroundSettings => ({ ...BACKGROUND_DEFAULTS, ...patch });

describe("noise", () => {
  it("stays roughly within 0..1 and is the same for the same point", () => {
    for (let i = 0; i < 500; i++) {
      const x = i * 0.37;
      const y = i * 0.11;
      const v = noise(x, y);
      expect(v).toBeGreaterThan(-0.2);
      expect(v).toBeLessThan(1.2);
      expect(noise(x, y)).toBe(v);
    }
  });
});

describe("the background setting", () => {
  it("tells listeners, and stops when they unsubscribe", () => {
    const heard = vi.fn();
    const off = onBackgroundChange(heard);
    applyBackground(settings({ style: "tide" }));
    expect(currentBackground().style).toBe("tide");
    off();
    applyBackground(undefined);
    expect(heard).toHaveBeenCalledTimes(1);
    expect(currentBackground()).toBe(BACKGROUND_DEFAULTS);
  });

  it("offers each style once, Off among them", () => {
    const ids = BACKGROUND_STYLES.map((s) => s.id);
    expect(new Set(ids).size).toBe(ids.length);
    expect(ids).toContain("off");
  });
});

describe("safeGrain", () => {
  it("keeps sensible sizes and replaces impossible ones", () => {
    expect(safeGrain(14)).toBe(14);
    for (const bad of [0, -3, NaN, Infinity, 2]) expect(safeGrain(bad)).toBe(BACKGROUND_DEFAULTS.grain);
  });
});

describe("createRenderer", () => {
  it("draws nothing until settings arrive, then glyphs for every style", () => {
    const { canvas, drawn } = fakeCanvas();
    const renderer = createRenderer(canvas);
    renderer.resize(300, 200, 2);
    expect(canvas.width).toBe(600);
    renderer.draw(1);
    expect(drawn).toHaveLength(0);
    for (const style of BACKGROUND_STYLES.map((s) => s.id).filter((s) => s !== "off")) {
      drawn.length = 0;
      renderer.setSettings(settings({ style, clear_middle: false, intensity: 1 }), "#ff8a5c", "#7cc4ff");
      renderer.pointer(150, 100, 1);
      for (const t of [0.5, 3, 9]) renderer.draw(t);
      expect(drawn.length, style).toBeGreaterThan(0);
    }
  });

  it("draws nothing for Off", () => {
    const { canvas, drawn } = fakeCanvas();
    const renderer = createRenderer(canvas);
    renderer.resize(300, 200, 1);
    renderer.setSettings(settings({ style: "off" }), "#ff8a5c", "#7cc4ff");
    renderer.draw(2);
    expect(drawn).toHaveLength(0);
  });

  it("survives a zero grain instead of throwing on every frame", () => {
    const { canvas } = fakeCanvas();
    const renderer = createRenderer(canvas);
    renderer.resize(300, 200, 1);
    expect(() => renderer.setSettings(settings({ grain: 0 }), "#ff8a5c", "#7cc4ff")).not.toThrow();
    expect(() => renderer.draw(1)).not.toThrow();
  });

  it("ignores the pointer before the window has a size", () => {
    const { canvas } = fakeCanvas();
    const renderer = createRenderer(canvas);
    renderer.setSettings(settings({ style: "ripple" }), "#ff8a5c", "#7cc4ff");
    expect(() => renderer.pointer(10, 10, 0)).not.toThrow();
    renderer.resize(100, 100, 1);
    expect(() => renderer.draw(1)).not.toThrow();
  });
});

describe("createLoop", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  function fakeRenderer(): Renderer & { draw: ReturnType<typeof vi.fn> } {
    return { draw: vi.fn(), resize: vi.fn(), setSettings: vi.fn(), pointer: vi.fn(), pointerLeft: vi.fn() };
  }

  it("draws at the frame rate while moving, and stops when told", () => {
    const renderer = fakeRenderer();
    const loop = createLoop(renderer);
    loop.mode(10, false);
    loop.settings(settings({ style: "liquid", speed: 1 }), "#fff", "#000");
    const after = renderer.draw.mock.calls.length;
    vi.advanceTimersByTime(1000);
    expect(renderer.draw.mock.calls.length - after).toBeGreaterThanOrEqual(9);
    loop.stop();
    const stopped = renderer.draw.mock.calls.length;
    vi.advanceTimersByTime(1000);
    expect(renderer.draw.mock.calls.length).toBe(stopped);
  });

  it("holds one still frame for Reduce Motion, a hidden window or speed 0", () => {
    for (const [fps, still, speed] of [
      [30, true, 1],
      [0, false, 1],
      [30, false, 0],
    ] as const) {
      const renderer = fakeRenderer();
      const loop = createLoop(renderer);
      loop.mode(fps, still);
      loop.settings(settings({ style: "liquid", speed }), "#fff", "#000");
      const frames = renderer.draw.mock.calls.length;
      vi.advanceTimersByTime(2000);
      expect(renderer.draw.mock.calls.length).toBe(frames);
      loop.stop();
    }
  });

  it("doesn't start a second timer when settings change while running", () => {
    const renderer = fakeRenderer();
    const loop = createLoop(renderer);
    loop.mode(10, false);
    loop.settings(settings({ style: "liquid" }), "#fff", "#000");
    loop.settings(settings({ style: "liquid", intensity: 0.3 }), "#fff", "#000");
    loop.settings(settings({ style: "tide" }), "#fff", "#000");
    const before = renderer.draw.mock.calls.length;
    vi.advanceTimersByTime(1000);
    expect(renderer.draw.mock.calls.length - before).toBeLessThanOrEqual(11);
    loop.stop();
  });
});
