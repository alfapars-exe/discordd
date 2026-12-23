import type { ButtonHTMLAttributes, ReactNode, Ref } from "react";
import "./ui.css";

export type IconButtonProps = Omit<ButtonHTMLAttributes<HTMLButtonElement>, "aria-label" | "children"> & {
  /** Accessible name; icon-only buttons have no visible text. */
  label: string;
  icon: ReactNode;
  /** Toggle state for buttons such as mute; omit for plain actions. */
  pressed?: boolean;
  /** "touch" gives the 44 px target required on mobile. */
  size?: "desktop" | "touch";
  ref?: Ref<HTMLButtonElement>;
};

export function IconButton({ label, icon, pressed, size = "desktop", type = "button", className, ...rest }: IconButtonProps) {
  return (
    <button
      {...rest}
      type={type}
      aria-label={label}
      aria-pressed={pressed}
      data-size={size}
      className={className ? `hc-icon-button ${className}` : "hc-icon-button"}
    >
      <span aria-hidden="true" style={{ display: "inline-flex" }}>{icon}</span>
    </button>
  );
}
