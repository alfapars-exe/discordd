import { useEffect, useId, useRef, type KeyboardEvent, type ReactNode } from "react";
import { createPortal } from "react-dom";
import "./ui.css";

const FOCUSABLE =
  'a[href],button:not([disabled]),input:not([disabled]),select:not([disabled]),textarea:not([disabled]),[tabindex]:not([tabindex="-1"])';

export type DialogProps = {
  open: boolean;
  onClose: () => void;
  title: string;
  /** Accessible name of the close button, e.g. t("close"). */
  closeLabel: string;
  children: ReactNode;
  footer?: ReactNode;
  size?: "md" | "lg";
  /** Set false for dialogs that must not close on a backdrop click. */
  closeOnBackdrop?: boolean;
};

/**
 * Modal dialog. Keeps what the old Modal did (portal, Escape, backdrop click,
 * scroll lock) and adds aria-modal, a labelled title and close button, a
 * focus trap, and focus returned to the opener on close. Escape is handled on
 * the dialog itself, so a nested dialog closes only itself.
 */
export function Dialog({ open, onClose, title, closeLabel, children, footer, size = "md", closeOnBackdrop = true }: DialogProps) {
  const titleId = useId();
  const panelRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    if (!open) return;
    const opener = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    const previousOverflow = document.body.style.overflow;
    document.body.style.overflow = "hidden";
    const panel = panelRef.current;
    // Start in the content, not on the close button; FOCUSABLE is a list, so
    // scope each part of it.
    const scoped = FOCUSABLE.split(",").flatMap((part) => [`.hc-dialog-body ${part}`, `.hc-dialog-footer ${part}`]).join(",");
    const first = panel?.querySelector<HTMLElement>(scoped);
    (first ?? panel)?.focus();
    return () => {
      document.body.style.overflow = previousOverflow;
      if (opener && opener.isConnected) opener.focus();
    };
  }, [open]);

  if (!open) return null;

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.key === "Escape") {
      event.stopPropagation();
      onClose();
      return;
    }
    if (event.key !== "Tab" || !panelRef.current) return;
    const nodes = Array.from(panelRef.current.querySelectorAll<HTMLElement>(FOCUSABLE));
    if (nodes.length === 0) { event.preventDefault(); return; }
    const first = nodes[0];
    const last = nodes[nodes.length - 1];
    if (event.shiftKey && (document.activeElement === first || document.activeElement === panelRef.current)) {
      event.preventDefault();
      last.focus();
    } else if (!event.shiftKey && document.activeElement === last) {
      event.preventDefault();
      first.focus();
    }
  };

  return createPortal(
    <div
      className="hc-dialog-backdrop"
      // Pointer convenience only: keyboard users close with Escape or the close button.
      role="presentation"
      onMouseDown={(event) => { if (closeOnBackdrop && event.target === event.currentTarget) onClose(); }}
    >
      <div
        ref={panelRef}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        tabIndex={-1}
        className="hc-dialog"
        data-size={size}
        onKeyDown={onKeyDown}
      >
        <div className="hc-dialog-header">
          <h2 id={titleId} className="hc-dialog-title">{title}</h2>
          <button type="button" className="hc-icon-button" aria-label={closeLabel} onClick={onClose}>
            <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" aria-hidden="true">
              <path d="M6 6l12 12M18 6L6 18" />
            </svg>
          </button>
        </div>
        <div className="hc-dialog-body">{children}</div>
        {footer && <div className="hc-dialog-footer">{footer}</div>}
      </div>
    </div>,
    document.body,
  );
}
