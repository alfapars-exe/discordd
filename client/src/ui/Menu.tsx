import { useEffect, useId, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import "./ui.css";

export type MenuItem = {
  id: string;
  label: string;
  icon?: ReactNode;
  danger?: boolean;
  disabled?: boolean;
  onSelect: () => void;
};

export type MenuTriggerProps = {
  "aria-haspopup": "menu";
  "aria-expanded": boolean;
  "aria-controls": string | undefined;
  onClick: () => void;
};

export type MenuProps = {
  /** Accessible name of the menu. */
  label: string;
  items: MenuItem[];
  /** Renders the button that opens the menu; spread the given props onto it. */
  trigger: (props: MenuTriggerProps) => ReactNode;
  align?: "start" | "end";
};

/**
 * Dropdown menu. Opening moves focus to the first item; arrows, Home and End
 * move; Enter or click selects; Escape, Tab or a click outside closes, and
 * focus returns to the trigger.
 */
export function Menu({ label, items, trigger, align = "start" }: MenuProps) {
  const menuId = useId();
  const [open, setOpen] = useState(false);
  const anchorRef = useRef<HTMLSpanElement | null>(null);
  const itemRefs = useRef<(HTMLButtonElement | null)[]>([]);

  const enabledIndexes = items.map((item, index) => (item.disabled ? -1 : index)).filter((index) => index >= 0);

  const close = (returnFocus: boolean) => {
    setOpen(false);
    // The trigger is caller-rendered; find it by the attribute it must carry.
    if (returnFocus) anchorRef.current?.querySelector<HTMLElement>('[aria-haspopup="menu"]')?.focus();
  };

  useEffect(() => {
    if (!open) return;
    itemRefs.current[enabledIndexes[0] ?? 0]?.focus();
    const onPointerDown = (event: PointerEvent) => {
      if (anchorRef.current && !anchorRef.current.contains(event.target as Node)) setOpen(false);
    };
    document.addEventListener("pointerdown", onPointerDown);
    return () => document.removeEventListener("pointerdown", onPointerDown);
    // Focus the first item only when the menu opens.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open]);

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    const current = itemRefs.current.findIndex((node) => node === document.activeElement);
    const position = enabledIndexes.indexOf(current);
    let target: number | undefined;
    if (event.key === "ArrowDown") target = enabledIndexes[(position + 1) % enabledIndexes.length];
    else if (event.key === "ArrowUp") target = enabledIndexes[(position - 1 + enabledIndexes.length) % enabledIndexes.length];
    else if (event.key === "Home") target = enabledIndexes[0];
    else if (event.key === "End") target = enabledIndexes[enabledIndexes.length - 1];
    else if (event.key === "Escape") { event.preventDefault(); event.stopPropagation(); close(true); return; }
    else if (event.key === "Tab") { close(false); return; }
    if (target === undefined) return;
    event.preventDefault();
    itemRefs.current[target]?.focus();
  };

  return (
    <span className="hc-menu-anchor" ref={anchorRef}>
      {trigger({
        "aria-haspopup": "menu",
        "aria-expanded": open,
        "aria-controls": open ? menuId : undefined,
        onClick: () => setOpen((value) => !value),
      })}
      {open && (
        <div id={menuId} role="menu" aria-label={label} tabIndex={-1} className="hc-menu" data-align={align} onKeyDown={onKeyDown}>
          {items.map((item, index) => (
            <button
              key={item.id}
              ref={(node) => { itemRefs.current[index] = node; }}
              type="button"
              role="menuitem"
              tabIndex={-1}
              className="hc-menu-item"
              data-danger={item.danger ? "true" : undefined}
              disabled={item.disabled}
              onClick={() => { close(true); item.onSelect(); }}
            >
              {item.icon && <span aria-hidden="true" style={{ display: "inline-flex" }}>{item.icon}</span>}
              {item.label}
            </button>
          ))}
        </div>
      )}
    </span>
  );
}
