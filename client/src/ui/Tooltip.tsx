import { cloneElement, isValidElement, useId, useState, type ReactElement, type ReactNode } from "react";
import "./ui.css";

export type TooltipProps = {
  content: ReactNode;
  /** One focusable element, such as an IconButton. */
  children: ReactElement<{ "aria-describedby"?: string }>;
  side?: "top" | "bottom";
};

/** Shows on hover and on keyboard focus; Escape hides it. Linked with aria-describedby. */
export function Tooltip({ content, children, side = "top" }: TooltipProps) {
  const id = useId();
  const [open, setOpen] = useState(false);
  const child = isValidElement(children)
    ? cloneElement(children, {
        "aria-describedby": [children.props["aria-describedby"], open ? id : undefined].filter(Boolean).join(" ") || undefined,
      })
    : children;
  return (
    <span
      className="hc-tooltip-anchor"
      // Listens for events bubbling from the focusable child; not itself interactive.
      role="presentation"
      onMouseEnter={() => setOpen(true)}
      onMouseLeave={() => setOpen(false)}
      onFocus={() => setOpen(true)}
      onBlur={() => setOpen(false)}
      onKeyDown={(e) => { if (e.key === "Escape" && open) { e.stopPropagation(); setOpen(false); } }}
    >
      {child}
      {open && <span role="tooltip" id={id} className="hc-tooltip" data-side={side}>{content}</span>}
    </span>
  );
}
