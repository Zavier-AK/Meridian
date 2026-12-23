import { describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen } from "@testing-library/react";
import FloatComposer from "./FloatComposer";

function setup() {
  const onSend = vi.fn();
  render(<FloatComposer lastReply={null} busy={false} onSend={onSend} onOpenChat={() => {}} mic={null} />);
  return { onSend, box: screen.getByLabelText("Message the head agent") };
}

describe("FloatComposer", () => {
  it("doesn't send an Enter that confirms an input method's word", () => {
    const { onSend, box } = setup();
    fireEvent.change(box, { target: { value: "かんじ" } });
    fireEvent.keyDown(box, { key: "Enter", keyCode: 229 });
    fireEvent.keyDown(box, { key: "Enter", isComposing: true });
    expect(onSend).not.toHaveBeenCalled();
    fireEvent.keyDown(box, { key: "Enter" });
    expect(onSend).toHaveBeenCalledWith("かんじ");
    expect(box).toHaveValue("");
  });

  it("sends with the button too, and never sends nothing", () => {
    const { onSend, box } = setup();
    fireEvent.keyDown(box, { key: "Enter" });
    expect(onSend).not.toHaveBeenCalled();
    fireEvent.change(box, { target: { value: "ship it" } });
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    expect(onSend).toHaveBeenCalledWith("ship it");
  });
});
