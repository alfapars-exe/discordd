import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";

const toast = vi.hoisted(() => vi.fn());
vi.mock("react-i18next", () => ({ useTranslation: () => ({ t: (key: string) => key }) }));
vi.mock("../../stores/toastStore", () => ({
  useToastStore: (select: (value: { addToast: typeof toast }) => unknown) => select({ addToast: toast }),
}));
vi.mock("react-easy-crop", () => ({
  default: ({ onCropComplete }: { onCropComplete: (a: object, b: object) => void }) => (
    <button onClick={() => onCropComplete({}, { x: 0, y: 0, width: 1, height: 1 })}>choose area</button>
  ),
}));
import AvatarUpload from "./AvatarUpload";

beforeEach(() => {
  toast.mockClear();
  // An image that cannot be decoded.
  vi.stubGlobal("Image", class {
    listeners: Record<string, (event: unknown) => void> = {};
    onerror?: (event: unknown) => void;
    addEventListener(name: string, run: (event: unknown) => void) { this.listeners[name] = run; }
    setAttribute() {}
    set src(_value: string) {
      queueMicrotask(() => { this.onerror?.(new Event("error")); this.listeners.error?.(new Event("error")); });
    }
  });
});
afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

it("tells the user when the chosen image cannot be cropped", async () => {
  const onUpload = vi.fn();
  const { container } = render(<AvatarUpload currentUrl={null} fallbackText="A" onUpload={onUpload} />);
  const file = new File(["not an image"], "a.png", { type: "image/png" });
  fireEvent.change(container.querySelector('input[type="file"]')!, { target: { files: [file] } });
  fireEvent.click(await screen.findByText("choose area"));
  fireEvent.click(screen.getByText("cropModalApply"));
  await waitFor(() => expect(toast).toHaveBeenCalledWith("error", "avatarUploadError"));
  expect(onUpload).not.toHaveBeenCalled();
  expect(screen.queryByText("cropModalApply")).toBeNull();
});
