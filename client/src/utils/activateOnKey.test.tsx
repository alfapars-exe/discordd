import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, createEvent, fireEvent, render, screen } from "@testing-library/react";
import { activateOnKey, dropPointerFocus } from "./activateOnKey";

afterEach(cleanup);

function setup() {
  const activate = vi.fn();
  render(
    <div role="button" tabIndex={0} aria-label="row" onKeyDown={(event) => activateOnKey(event, activate)}>
      <button type="button">delete</button>
    </div>,
  );
  return { activate, row: screen.getByRole("button", { name: "row" }) };
}

describe("activateOnKey", () => {
  it.each(["Enter", " "])("activates on %j and stops the default action", (key) => {
    const { activate, row } = setup();
    const event = createEvent.keyDown(row, { key });
    fireEvent(row, event);
    expect(activate).toHaveBeenCalledTimes(1);
    expect(event.defaultPrevented).toBe(true);
  });

  it("ignores other keys and key repeat", () => {
    const { activate, row } = setup();
    fireEvent.keyDown(row, { key: "a" });
    fireEvent.keyDown(row, { key: "Enter", repeat: true });
    expect(activate).not.toHaveBeenCalled();
  });

  it("leaves keys pressed on a nested button to that button", () => {
    const { activate } = setup();
    const nested = screen.getByText("delete");
    const event = createEvent.keyDown(nested, { key: "Enter" });
    fireEvent(nested, event);
    expect(activate).not.toHaveBeenCalled();
    expect(event.defaultPrevented).toBe(false);
  });
});

describe("dropPointerFocus", () => {
  it.each([[true, "keeps focus that came from the keyboard"], [false, "releases focus that came from the mouse"]])(
    "focus-visible %s: %s", (visible) => {
      render(<div role="button" tabIndex={0} aria-label="row" onFocus={dropPointerFocus} />);
      const row = screen.getByRole("button");
      row.matches = () => visible;
      row.focus();
      expect(document.activeElement).toBe(visible ? row : document.body);
    },
  );
});
