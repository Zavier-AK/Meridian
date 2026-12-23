import { describe, expect, it, vi } from "vitest";
import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import NotesView from "./NotesView";
import { emit, invokeMock, listenerCount, onInvoke } from "./test/tauri";
import type { NotesListing } from "./types";

const listing: NotesListing = {
  folder: "/notes",
  notes: [
    { path: "me.md", title: "About me", modified: 0, bytes: 1 },
    { path: "projects/alpha.md", title: "alpha", modified: 0, bytes: 1 },
  ],
};

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((res) => (resolve = res));
  return { promise, resolve };
}

describe("NotesView", () => {
  it("opens me.md first and renders it", async () => {
    onInvoke("notes_list", () => ({ ...listing }));
    onInvoke("note_read", (args: Record<string, unknown> | undefined) => `# ${String(args?.path)}`);
    render(<NotesView initialPath={null} onClose={vi.fn()} />);
    expect(await screen.findByRole("heading", { name: "me.md" })).toBeInTheDocument();
  });

  it("never shows one note's text under another's name", async () => {
    onInvoke("notes_list", () => ({ ...listing }));
    const slow = deferred<string>();
    onInvoke("note_read", (args: Record<string, unknown> | undefined) =>
      args?.path === "me.md" ? slow.promise : "alpha's own text",
    );
    render(<NotesView initialPath="me.md" onClose={vi.fn()} />);
    await userEvent.click(await screen.findByRole("button", { name: /alpha/ }));
    expect(await screen.findByText("alpha's own text")).toBeInTheDocument();
    await act(async () => slow.resolve("ME TEXT"));
    expect(screen.queryByText("ME TEXT")).not.toBeInTheDocument();
    // And so Edit + Save writes alpha's own text back to alpha.
    onInvoke("note_save", null);
    await userEvent.click(screen.getByRole("button", { name: "Edit" }));
    expect(screen.getByLabelText("Edit projects/alpha.md")).toHaveValue("alpha's own text");
  });

  it("keeps an edit in progress when an agent writes a note meanwhile", async () => {
    onInvoke("notes_list", () => ({ ...listing }));
    onInvoke("note_read", "original");
    render(<NotesView initialPath="me.md" onClose={vi.fn()} />);
    await screen.findByText("original");
    await waitFor(() => expect(listenerCount("harness://event")).toBe(1));
    await userEvent.click(screen.getByRole("button", { name: "Edit" }));
    const editor = screen.getByLabelText("Edit me.md");
    await userEvent.type(editor, " plus my words");
    await act(async () => emit("harness://event", { type: "note_written" }));
    await waitFor(() => expect(invokeMock.mock.calls.filter(([c]) => c === "notes_list").length).toBeGreaterThan(1));
    expect(screen.getByLabelText("Edit me.md")).toHaveValue("original plus my words");
  });

  it("doesn't offer to edit a note it couldn't read, so the error can't be saved into it", async () => {
    onInvoke("notes_list", () => ({ ...listing }));
    onInvoke("note_read", () => {
      throw "permission denied";
    });
    render(<NotesView initialPath="me.md" onClose={vi.fn()} />);
    expect(await screen.findByText("Couldn't read it: permission denied")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Edit" })).toBeDisabled();
  });

  it("saves an edit to the note being edited", async () => {
    onInvoke("notes_list", () => ({ ...listing }));
    onInvoke("note_read", "hello");
    onInvoke("note_save", null);
    render(<NotesView initialPath="me.md" onClose={vi.fn()} />);
    await screen.findByText("hello");
    await userEvent.click(screen.getByRole("button", { name: "Edit" }));
    await userEvent.type(screen.getByLabelText("Edit me.md"), "!");
    await userEvent.click(screen.getByRole("button", { name: "Save" }));
    expect(invokeMock).toHaveBeenCalledWith("note_save", { path: "me.md", content: "hello!" });
  });
});
