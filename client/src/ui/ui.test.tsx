import { useState } from "react";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { Button, Dialog, IconButton, Menu, Slider, Switch, Tabs, TextField, Tooltip } from "./index";

describe("Button and IconButton", () => {
  it("never submits a form unless asked", () => {
    render(<form><Button>Kaydet</Button></form>);
    expect(screen.getByRole("button", { name: "Kaydet" })).toHaveAttribute("type", "button");
  });

  it("names icon-only buttons and exposes toggle state", () => {
    render(<IconButton label="Mikrofonu kapat" icon={<svg />} pressed />);
    expect(screen.getByRole("button", { name: "Mikrofonu kapat" })).toHaveAttribute("aria-pressed", "true");
  });
});

describe("TextField", () => {
  it("links label, hint and error to the input", () => {
    render(<TextField label="Kullanıcı adı" hint="3-32 karakter" error="Bu ad alınmış" />);
    const input = screen.getByLabelText("Kullanıcı adı");
    expect(input).toHaveAttribute("aria-invalid", "true");
    expect(input).toHaveAccessibleDescription("3-32 karakter Bu ad alınmış");
    expect(screen.getByRole("alert")).toHaveTextContent("Bu ad alınmış");
  });
});

describe("Switch", () => {
  it("toggles with click and keyboard", async () => {
    const user = userEvent.setup();
    function Harness() {
      const [on, setOn] = useState(false);
      return <Switch label="Hareketi azalt" checked={on} onChange={setOn} />;
    }
    render(<Harness />);
    const control = screen.getByRole("switch", { name: "Hareketi azalt" });
    expect(control).toHaveAttribute("aria-checked", "false");
    await user.click(control);
    expect(control).toHaveAttribute("aria-checked", "true");
    await user.keyboard(" ");
    expect(control).toHaveAttribute("aria-checked", "false");
  });
});

describe("Slider", () => {
  it("is a labelled native range with spoken value text", () => {
    const onChange = vi.fn();
    render(<Slider label="Arayüz ölçeği" value={120} min={80} max={150} step={10} onChange={onChange} formatValue={(v) => `%${v}`} />);
    const slider = screen.getByRole("slider", { name: "Arayüz ölçeği" });
    expect(slider).toHaveAttribute("aria-valuetext", "%120");
  });
});

describe("Tabs", () => {
  it("moves selection with arrow keys, Home and End, skipping disabled tabs", async () => {
    const user = userEvent.setup();
    function Harness() {
      const [value, setValue] = useState("a");
      return (
        <Tabs label="Yoğunluk" value={value} onChange={setValue} items={[
          { id: "a", label: "Sıkı", content: "A içerik" },
          { id: "b", label: "Rahat", content: "B içerik", disabled: true },
          { id: "c", label: "Geniş", content: "C içerik" },
        ]} />
      );
    }
    render(<Harness />);
    const first = screen.getByRole("tab", { name: "Sıkı" });
    expect(first).toHaveAttribute("tabindex", "0");
    expect(screen.getByRole("tabpanel")).toHaveTextContent("A içerik");
    first.focus();
    await user.keyboard("{ArrowRight}");
    const third = screen.getByRole("tab", { name: "Geniş" });
    expect(third).toHaveAttribute("aria-selected", "true");
    expect(third).toHaveFocus();
    expect(first).toHaveAttribute("tabindex", "-1");
    expect(screen.getByRole("tabpanel")).toHaveAccessibleName("Geniş");
    await user.keyboard("{Home}");
    expect(first).toHaveAttribute("aria-selected", "true");
    await user.keyboard("{End}");
    expect(third).toHaveAttribute("aria-selected", "true");
  });
});

describe("Tooltip", () => {
  it("shows on focus, describes the trigger, hides on Escape", async () => {
    const user = userEvent.setup();
    render(<Tooltip content="Sabitlenen mesajlar"><button type="button">Sabitle</button></Tooltip>);
    await user.tab();
    const button = screen.getByRole("button", { name: "Sabitle" });
    expect(screen.getByRole("tooltip")).toHaveTextContent("Sabitlenen mesajlar");
    expect(button).toHaveAccessibleDescription("Sabitlenen mesajlar");
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("tooltip")).toBeNull();
    expect(button).not.toHaveAttribute("aria-describedby");
  });
});

describe("Menu", () => {
  function setup() {
    const onCopy = vi.fn();
    const onDelete = vi.fn();
    render(
      <div>
        <Menu
          label="Mesaj işlemleri"
          trigger={(props) => <button type="button" {...props}>Daha fazla</button>}
          items={[
            { id: "copy", label: "Kopyala", onSelect: onCopy },
            { id: "pin", label: "Sabitle", disabled: true, onSelect: vi.fn() },
            { id: "delete", label: "Sil", danger: true, onSelect: onDelete },
          ]}
        />
        <button type="button">Dışarıda</button>
      </div>,
    );
    return { onCopy, onDelete, trigger: screen.getByRole("button", { name: "Daha fazla" }) };
  }

  it("focuses the first item, skips disabled ones and returns focus on Escape", async () => {
    const user = userEvent.setup();
    const { trigger } = setup();
    await user.click(trigger);
    expect(trigger).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByRole("menuitem", { name: "Kopyala" })).toHaveFocus();
    await user.keyboard("{ArrowDown}");
    expect(screen.getByRole("menuitem", { name: "Sil" })).toHaveFocus();
    await user.keyboard("{ArrowDown}");
    expect(screen.getByRole("menuitem", { name: "Kopyala" })).toHaveFocus();
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("menu")).toBeNull();
    expect(trigger).toHaveFocus();
  });

  it("runs the chosen item and closes on an outside click", async () => {
    const user = userEvent.setup();
    const { trigger, onDelete } = setup();
    await user.click(trigger);
    await user.click(screen.getByRole("menuitem", { name: "Sil" }));
    expect(onDelete).toHaveBeenCalledOnce();
    expect(screen.queryByRole("menu")).toBeNull();
    await user.click(trigger);
    await user.click(screen.getByRole("button", { name: "Dışarıda" }));
    expect(screen.queryByRole("menu")).toBeNull();
  });
});

describe("Dialog", () => {
  function Harness({ onClose }: { onClose?: () => void }) {
    const [open, setOpen] = useState(false);
    return (
      <>
        <button type="button" onClick={() => setOpen(true)}>Aç</button>
        <Dialog
          open={open}
          onClose={() => { onClose?.(); setOpen(false); }}
          title="Kanalı sil"
          closeLabel="Kapat"
          footer={<><Button variant="secondary">Vazgeç</Button><Button variant="danger">Sil</Button></>}
        >
          <p>Bu işlem geri alınamaz.</p>
        </Dialog>
      </>
    );
  }

  it("is a labelled modal that traps focus and restores it on close", async () => {
    const user = userEvent.setup();
    render(<Harness />);
    const opener = screen.getByRole("button", { name: "Aç" });
    await user.click(opener);
    const dialog = screen.getByRole("dialog", { name: "Kanalı sil" });
    expect(dialog).toHaveAttribute("aria-modal", "true");
    expect(document.body.style.overflow).toBe("hidden");
    expect(screen.getByRole("button", { name: "Vazgeç" })).toHaveFocus();
    await user.tab();
    expect(screen.getByRole("button", { name: "Sil" })).toHaveFocus();
    await user.tab();
    expect(screen.getByRole("button", { name: "Kapat" })).toHaveFocus();
    await user.tab({ shift: true });
    expect(screen.getByRole("button", { name: "Sil" })).toHaveFocus();
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(document.body.style.overflow).toBe("");
    expect(opener).toHaveFocus();
  });

  it("closes on a backdrop click but not on a click inside", async () => {
    const user = userEvent.setup();
    const onClose = vi.fn();
    render(<Harness onClose={onClose} />);
    await user.click(screen.getByRole("button", { name: "Aç" }));
    await user.click(screen.getByText("Bu işlem geri alınamaz."));
    expect(onClose).not.toHaveBeenCalled();
    await user.click(document.querySelector(".hc-dialog-backdrop")!);
    expect(onClose).toHaveBeenCalledOnce();
  });
});
