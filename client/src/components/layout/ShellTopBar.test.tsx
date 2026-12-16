import { act, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import ShellTopBar from "./ShellTopBar";
import { useUIStore } from "../../stores/uiStore";
import { setTitleBarSlot } from "../../utils/titleBarSlot";

vi.mock("react-i18next", async (importOriginal) => ({
  ...(await importOriginal<typeof import("react-i18next")>()),
  useTranslation: () => ({ t: (key: string) => key }),
}));

let toggleQuickSwitcher: ReturnType<typeof vi.fn>;
let navigate: ReturnType<typeof vi.fn>;
beforeEach(() => {
  toggleQuickSwitcher = vi.fn();
  navigate = vi.fn();
  useUIStore.setState({ toggleQuickSwitcher, navigate } as never);
});
afterEach(() => { act(() => setTitleBarSlot(null)); });

it("draws its own top bar on the web and wires search, inbox and saved to existing actions", async () => {
  const user = userEvent.setup();
  render(<ShellTopBar />);
  expect(document.querySelector("header.shell-topbar")).not.toBeNull();
  await user.click(screen.getByRole("button", { name: /quickSwitcherPlaceholder/ }));
  expect(toggleQuickSwitcher).toHaveBeenCalledOnce();
  await user.click(screen.getByRole("button", { name: "shellInbox" }));
  expect(navigate).toHaveBeenCalledWith({ type: "inbox", channelId: "inbox", label: "shellInbox" });
  await user.click(screen.getByRole("button", { name: "shellSaved" }));
  expect(navigate).toHaveBeenCalledWith({ type: "saved", channelId: "saved", label: "shellSaved" });
});

it("moves into the Electron title bar slot when one exists, leaving no second bar", () => {
  const slot = document.createElement("div");
  document.body.appendChild(slot);
  act(() => setTitleBarSlot(slot));
  render(<ShellTopBar />);
  expect(document.querySelector("header.shell-topbar")).toBeNull();
  expect(slot.querySelector(".shell-topbar-search")).not.toBeNull();
  slot.remove();
});

it("marks the open destination as the current page", () => {
  useUIStore.setState({ destination: { type: "inbox", channelId: "inbox", label: "shellInbox" } } as never);
  render(<ShellTopBar />);
  expect(screen.getByRole("button", { name: "shellInbox" })).toHaveAttribute("aria-current", "page");
  expect(screen.getByRole("button", { name: "shellSaved" })).not.toHaveAttribute("aria-current");
});
