import { StrictMode } from "react";
import { describe, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import SettingsView from "./SettingsView";
import { PRESETS, applySettings } from "./appSettings";
import { rememberedFont } from "./fonts";
import { emit, invokeMock, onInvoke } from "./test/tauri";
import type { AppSettings } from "./types";

const PAPER = PRESETS.find((p) => p.name === "Paper")!;

function stored(patch: Partial<AppSettings> = {}): AppSettings {
  return {
    default_model: null,
    max_turns: 40,
    notifications: true,
    base: null,
    accent: null,
    accent_2: null,
    font: "geist",
    voice: {
      enabled: false,
      hotkey: "F5",
      stt_model: "base" as never,
      confidence: 0.7,
      laya_idle_minutes: 10,
      speak_replies: false,
      pause_ms: 700,
      agent: false,
      agent_model: "haiku",
      browser: false,
      browser_model: "haiku",
      about_me: "",
      speech_engine: "system",
      speech_voice: "",
      system_voice: "",
      speech_rate: 1,
      handsfree_idle_secs: 30,
      laya_first: false,
    },
    openrouter_models: [],
    notes: { enabled: true, folder: null },
    ...patch,
  };
}

function setup(initial = stored()) {
  let current = initial;
  onInvoke("get_settings", () => current);
  onInvoke("save_settings", (args: Record<string, unknown> | undefined) => {
    current = args?.settings as AppSettings;
    return current;
  });
  const onSaved = vi.fn((saved: AppSettings) => applySettings(saved));
  const onClose = vi.fn();
  const utils = render(<SettingsView onSaved={onSaved} onClose={onClose} />);
  return { onSaved, onClose, ...utils, setStored: (s: AppSettings) => (current = s) };
}

const tone = () => document.documentElement.dataset.tone;
const base = () => document.documentElement.style.getPropertyValue("--base");

describe("SettingsView", () => {
  it("loads the saved settings", async () => {
    setup();
    expect(await screen.findByRole("heading", { name: "Settings" })).toBeInTheDocument();
    expect(screen.getByRole("radio", { name: /Graphite/ })).toHaveAttribute("aria-checked", "true");
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
  });

  it("never saves an emptied or out-of-range turn limit", async () => {
    setup();
    const turns = await screen.findByRole("spinbutton", { name: "Turn limit" });
    fireEvent.change(turns, { target: { value: "" } });
    expect(turns).toHaveValue(null);
    // Nothing typed yet: the limit is still what was saved.
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
    fireEvent.blur(turns);
    expect(turns).toHaveValue(40);

    fireEvent.change(turns, { target: { value: "0" } });
    fireEvent.blur(turns);
    expect(turns).toHaveValue(1);
    fireEvent.change(turns, { target: { value: "5000" } });
    fireEvent.blur(turns);
    expect(turns).toHaveValue(1000);
    fireEvent.change(turns, { target: { value: "12.6" } });
    await act(async () => screen.getByRole("button", { name: "Save" }).click());
    expect(invokeMock).toHaveBeenCalledWith("save_settings", {
      settings: expect.objectContaining({ max_turns: 13 }),
    });
  });

  it("says why it couldn't load", async () => {
    onInvoke("get_settings", () => {
      throw "settings file is unreadable";
    });
    render(<SettingsView onSaved={() => {}} onClose={() => {}} />);
    expect(await screen.findByText("settings file is unreadable")).toBeInTheDocument();
  });

  it("previews Paper at once, and saves it so it sticks", async () => {
    const { onSaved } = setup();
    await userEvent.click(await screen.findByRole("radio", { name: /Paper/ }));
    expect(screen.getByRole("radio", { name: /Paper/ })).toHaveAttribute("aria-checked", "true");
    expect(tone()).toBe("light");
    expect(base()).toBe(PAPER.base);

    await userEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(onSaved).toHaveBeenCalled());
    expect(invokeMock).toHaveBeenCalledWith("save_settings", {
      settings: expect.objectContaining({ base: PAPER.base, accent: PAPER.accent, accent_2: PAPER.accent_2 }),
    });
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
    // Remembered for the next launch's first paint.
    expect(JSON.parse(localStorage.getItem("meridian.theme")!)).toMatchObject({ base: PAPER.base });
  });

  it("puts the saved palette back when closed without saving", async () => {
    const { unmount } = setup();
    await userEvent.click(await screen.findByRole("radio", { name: /Paper/ }));
    expect(tone()).toBe("light");
    unmount();
    expect(tone()).toBe("dark");
    expect(base()).toBe("");
    expect(localStorage.getItem("meridian.theme")).toBeNull();
  });

  it("reverts to the saved palette and font", async () => {
    setup(stored({ ...PAPER }));
    await userEvent.click(await screen.findByRole("radio", { name: /Graphite/ }));
    expect(tone()).toBe("dark");
    await userEvent.click(screen.getByRole("button", { name: "Revert" }));
    expect(tone()).toBe("light");
    expect(screen.getByRole("radio", { name: /Paper/ })).toHaveAttribute("aria-checked", "true");
  });

  it("previews a typeface and puts the saved one back on close", async () => {
    const { unmount } = setup();
    await userEvent.click(await screen.findByRole("radio", { name: /IBM Plex/ }));
    expect(document.documentElement.style.getPropertyValue("--font-body")).toContain("IBM Plex");
    unmount();
    expect(document.documentElement.style.getPropertyValue("--font-body")).toContain("Geist");
    expect(rememberedFont()).toBe("geist");
  });

  it("leaves the remembered typeface alone when closed before loading (StrictMode)", async () => {
    localStorage.setItem("meridian.font", "plex");
    onInvoke("get_settings", () => new Promise(() => {}));
    const { unmount } = render(
      <StrictMode>
        <SettingsView onSaved={() => {}} onClose={() => {}} />
      </StrictMode>,
    );
    unmount();
    expect(rememberedFont()).toBe("plex");
  });

  it("keeps both of two changes made in one go", async () => {
    setup();
    const model = await screen.findByPlaceholderText("sonnet (the newest)");
    const notifications = screen.getByRole("checkbox", { name: /worker finishes/ });
    // Two changes before React re-renders: neither may undo the other.
    act(() => {
      fireEvent.change(model, { target: { value: "opus" } });
      fireEvent.click(notifications);
    });
    await userEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("save_settings", {
        settings: expect.objectContaining({ default_model: "opus", notifications: false }),
      }),
    );
  });

  it("shows what voice saved while it is open", async () => {
    const { setStored } = setup();
    await screen.findByRole("radio", { name: /Graphite/ });
    setStored(stored({ ...PAPER }));
    await act(async () => {
      await Promise.resolve();
      emit("harness://changed", "settings");
    });
    await waitFor(() => expect(screen.getByRole("radio", { name: /Paper/ })).toHaveAttribute("aria-checked", "true"));
  });

  it("goes back to the session with Done", async () => {
    const { onClose } = setup();
    await userEvent.click(await screen.findByRole("button", { name: "Done" }));
    expect(onClose).toHaveBeenCalled();
  });
});
