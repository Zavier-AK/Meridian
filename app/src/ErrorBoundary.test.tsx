import { useState } from "react";
import { describe, expect, it, vi } from "vitest";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import ErrorBoundary from "./ErrorBoundary";

let broken = true;
function Fragile() {
  if (broken) throw new Error("cannot read 'roles' of undefined");
  return <p>All good</p>;
}

describe("ErrorBoundary", () => {
  it("keeps the window up after a rendering error, and can try again", async () => {
    vi.spyOn(console, "error").mockImplementation(() => {});
    broken = true;
    render(
      <ErrorBoundary>
        <Fragile />
      </ErrorBoundary>,
    );
    expect(screen.getByRole("alert")).toHaveTextContent("Meridian hit a problem");
    expect(screen.getByText("cannot read 'roles' of undefined")).toBeInTheDocument();
    broken = false;
    await userEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(screen.getByText("All good")).toBeInTheDocument();
  });

  it("passes children through untouched", () => {
    function Ok() {
      const [n] = useState(1);
      return <span>n={n}</span>;
    }
    render(
      <ErrorBoundary name="The voice bar">
        <Ok />
      </ErrorBoundary>,
    );
    expect(screen.getByText("n=1")).toBeInTheDocument();
  });
});
