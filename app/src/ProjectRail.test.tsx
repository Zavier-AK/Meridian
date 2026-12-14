import { describe, expect, it, vi } from "vitest";
import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import ProjectRail, { monogram, projectColour, type AppView } from "./ProjectRail";
import { project } from "./test/fixtures";

const projects = [
  project({ project_root: "/home/me", name: "Home", home: true, active: true }),
  project({ project_root: "/w/alpha", name: "alpha", running_workers: 2, pending_merges: 1 }),
  project({ project_root: "/w/beta-api", name: "beta-api" }),
];

function setup(view: AppView = "session", list = projects) {
  const props = {
    onFocus: vi.fn(),
    onClose: vi.fn(),
    onAdd: vi.fn(),
    onView: vi.fn(),
    onToggleExpanded: vi.fn(),
  };
  render(<ProjectRail projects={list} view={view} expanded githubDot={false} {...props} />);
  return props;
}

describe("ProjectRail", () => {
  it("lists All work first, then each project with what it's doing", () => {
    setup();
    const list = screen.getByRole("complementary", { name: "Projects and places" });
    expect(within(list).getByRole("button", { name: "All work, idle" })).toHaveAttribute("aria-current", "page");
    expect(within(list).getByRole("button", { name: "alpha, 2 running · 1 to review" })).toHaveTextContent("3");
    expect(within(list).getByRole("button", { name: "beta-api, idle" })).toBeInTheDocument();
  });

  it("narrows to a project, back in the session view", async () => {
    const { onFocus, onView } = setup("settings");
    await userEvent.click(screen.getByRole("button", { name: /^alpha,/ }));
    expect(onView).toHaveBeenCalledWith("session");
    expect(onFocus).toHaveBeenCalledWith("/w/alpha");
  });

  it("closes a project, but never All work", async () => {
    const { onClose, onFocus } = setup();
    expect(screen.queryByRole("button", { name: "Remove Home" })).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "Remove beta-api" }));
    expect(onClose).toHaveBeenCalledWith("/w/beta-api");
    // Closing isn't also focusing it.
    expect(onFocus).not.toHaveBeenCalled();
  });

  it("toggles a place and comes back to the session from it", async () => {
    const first = setup("session");
    await userEvent.click(screen.getByRole("button", { name: /Settings/ }));
    expect(first.onView).toHaveBeenCalledWith("settings");
  });

  it("goes back to the session when the open place is clicked again", async () => {
    const { onView } = setup("notes");
    expect(screen.getByRole("button", { name: /Notes/ })).toHaveAttribute("aria-pressed", "true");
    await userEvent.click(screen.getByRole("button", { name: /Notes/ }));
    expect(onView).toHaveBeenCalledWith("session");
  });

  it("adds a project", async () => {
    const { onAdd } = setup();
    await userEvent.click(screen.getByRole("button", { name: "Add a project" }));
    expect(onAdd).toHaveBeenCalled();
  });

  it("renders with no projects at all", () => {
    setup("session", []);
    expect(screen.getByRole("button", { name: "Add a project" })).toBeInTheDocument();
  });
});

describe("monogram", () => {
  it("takes the first letter of the first two words, or the first two letters", () => {
    expect(monogram("beta-api")).toBe("BA");
    expect(monogram("my_cool project")).toBe("MC");
    expect(monogram("meridian")).toBe("ME");
    expect(monogram("x")).toBe("X");
    expect(monogram("--")).toBe("--");
    expect(monogram("")).toBe("");
  });
});

describe("projectColour", () => {
  it("uses the palette for the first three, then a stable hue", () => {
    expect(projectColour("a", 0)).toBe("var(--accent)");
    expect(projectColour("b", 2)).toBe("var(--dot-3)");
    expect(projectColour("zeta", 5)).toBe(projectColour("zeta", 9));
    expect(projectColour("zeta", 5)).toMatch(/^hsl\(\d+ 55% 62%\)$/);
    expect(projectColour("zeta", -1)).toMatch(/^hsl/);
  });
});
