import { useId, useRef, type KeyboardEvent, type ReactNode } from "react";
import "./ui.css";

export type TabItem = { id: string; label: string; content?: ReactNode; disabled?: boolean };

export type TabsProps = {
  /** Accessible name of the tab list. */
  label: string;
  items: TabItem[];
  value: string;
  onChange: (id: string) => void;
};

/**
 * Tabs with roving tabindex: Tab enters the selected tab, arrow keys, Home
 * and End move between tabs and select them. Without content it works as a
 * segmented control.
 */
export function Tabs({ label, items, value, onChange }: TabsProps) {
  const baseId = useId();
  const refs = useRef(new Map<string, HTMLButtonElement>());
  const enabled = items.filter((item) => !item.disabled);
  const active = items.find((item) => item.id === value);

  const move = (event: KeyboardEvent<HTMLDivElement>) => {
    const index = enabled.findIndex((item) => item.id === value);
    let next: TabItem | undefined;
    if (event.key === "ArrowRight" || event.key === "ArrowDown") next = enabled[(index + 1) % enabled.length];
    else if (event.key === "ArrowLeft" || event.key === "ArrowUp") next = enabled[(index - 1 + enabled.length) % enabled.length];
    else if (event.key === "Home") next = enabled[0];
    else if (event.key === "End") next = enabled[enabled.length - 1];
    if (!next) return;
    event.preventDefault();
    onChange(next.id);
    refs.current.get(next.id)?.focus();
  };

  return (
    <div className="hc-tabs">
      <div role="tablist" aria-label={label} tabIndex={-1} className="hc-tablist" onKeyDown={move}>
        {items.map((item) => {
          const selected = item.id === value;
          return (
            <button
              key={item.id}
              ref={(node) => { if (node) refs.current.set(item.id, node); else refs.current.delete(item.id); }}
              id={`${baseId}-tab-${item.id}`}
              type="button"
              role="tab"
              className="hc-tab"
              aria-selected={selected}
              aria-controls={item.content !== undefined ? `${baseId}-panel-${item.id}` : undefined}
              tabIndex={selected ? 0 : -1}
              disabled={item.disabled}
              onClick={() => onChange(item.id)}
            >
              {item.label}
            </button>
          );
        })}
      </div>
      {active && active.content !== undefined && (
        <div role="tabpanel" id={`${baseId}-panel-${active.id}`} aria-labelledby={`${baseId}-tab-${active.id}`} tabIndex={0}>
          {active.content}
        </div>
      )}
    </div>
  );
}
