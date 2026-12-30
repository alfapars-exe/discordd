import { afterEach, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import ChoiceCard from "./ChoiceCard";

afterEach(cleanup);

it("announces its state and is chosen by mouse, Enter and Space", () => {
  const onSelect = vi.fn();
  const view = render(<ChoiceCard selected={false} onSelect={onSelect} title="Hosted" description="Runs here" />);
  const card = screen.getByRole("button", { name: /Hosted/ });
  expect(card).toHaveAttribute("aria-pressed", "false");
  expect(card).toHaveAttribute("tabindex", "0");
  fireEvent.click(card);
  fireEvent.keyDown(card, { key: "Enter" });
  fireEvent.keyDown(card, { key: " " });
  expect(onSelect).toHaveBeenCalledTimes(3);
  view.rerender(<ChoiceCard selected onSelect={onSelect} title="Hosted" description="Runs here" />);
  expect(card).toHaveAttribute("aria-pressed", "true");
  expect(card).toHaveClass("selected");
});
