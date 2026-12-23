import { describe, expect, it } from "vitest";
import { render, waitFor } from "@testing-library/react";
import PreviewPanel from "./PreviewPanel";
import { invokeMock, onInvoke } from "./test/tauri";

describe("PreviewPanel", () => {
  it("hides the native preview when the panel goes away", async () => {
    onInvoke("probe_preview_servers", []);
    onInvoke("create_preview", "http://localhost:3000/");
    onInvoke("set_preview_visible", null);
    onInvoke("set_preview_bounds", null);
    // jsdom lays nothing out; give the viewport a size so the preview gets made.
    const rect = { x: 0, y: 0, width: 800, height: 600, top: 0, left: 0, right: 800, bottom: 600, toJSON: () => ({}) };
    const original = Element.prototype.getBoundingClientRect;
    Element.prototype.getBoundingClientRect = () => rect as DOMRect;
    try {
      const { unmount } = render(<PreviewPanel projectRoot="/p" workerRoots={[]} active obscured={false} />);
      await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("create_preview", expect.anything()));
      await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("set_preview_visible", { visible: true }));
      invokeMock.mockClear();
      unmount();
      expect(invokeMock).toHaveBeenCalledWith("set_preview_visible", { visible: false });
    } finally {
      Element.prototype.getBoundingClientRect = original;
    }
  });
});
