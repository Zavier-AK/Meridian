import { beforeEach, describe, expect, it, vi } from "vitest";
import { notification } from "./test/tauri";

// `notify` remembers the permission answer, so each test gets a fresh copy.
async function fresh() {
  vi.resetModules();
  return import("./notify");
}

describe("notifyIfAway", () => {
  beforeEach(() => {
    notification.isPermissionGranted.mockReset().mockResolvedValue(true);
    notification.requestPermission.mockReset().mockResolvedValue("granted");
    notification.sendNotification.mockReset();
  });

  it("stays quiet while the window has focus", async () => {
    const { notifyIfAway } = await fresh();
    vi.spyOn(document, "hasFocus").mockReturnValue(true);
    await notifyIfAway("t", "b");
    expect(notification.sendNotification).not.toHaveBeenCalled();
  });

  it("notifies when away, asking permission only once", async () => {
    const { notifyIfAway } = await fresh();
    vi.spyOn(document, "hasFocus").mockReturnValue(false);
    notification.isPermissionGranted.mockResolvedValue(false);
    await notifyIfAway("A worker finished", "Fixed it");
    await notifyIfAway("Again", "x");
    expect(notification.requestPermission).toHaveBeenCalledTimes(1);
    expect(notification.sendNotification).toHaveBeenCalledWith({ title: "A worker finished", body: "Fixed it" });
    expect(notification.sendNotification).toHaveBeenCalledTimes(2);
  });

  it("doesn't notify, or ask, when turned off in Settings", async () => {
    const { notifyIfAway, setNotificationsEnabled } = await fresh();
    vi.spyOn(document, "hasFocus").mockReturnValue(false);
    setNotificationsEnabled(false);
    await notifyIfAway("t", "b");
    expect(notification.isPermissionGranted).not.toHaveBeenCalled();
    expect(notification.sendNotification).not.toHaveBeenCalled();
  });

  it("respects a refusal", async () => {
    const { notifyIfAway } = await fresh();
    vi.spyOn(document, "hasFocus").mockReturnValue(false);
    notification.isPermissionGranted.mockResolvedValue(false);
    notification.requestPermission.mockResolvedValue("denied");
    await notifyIfAway("t", "b");
    expect(notification.sendNotification).not.toHaveBeenCalled();
  });

  it("never throws when the plugin fails", async () => {
    const { notifyIfAway } = await fresh();
    vi.spyOn(document, "hasFocus").mockReturnValue(false);
    notification.isPermissionGranted.mockRejectedValue(new Error("no plugin"));
    await expect(notifyIfAway("t", "b")).resolves.toBeUndefined();
  });
});
