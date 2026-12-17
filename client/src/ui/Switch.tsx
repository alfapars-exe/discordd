import type { Ref } from "react";
import "./ui.css";

export type SwitchProps = {
  checked: boolean;
  onChange: (next: boolean) => void;
  /** Accessible name. Use labelledBy instead when a visible label exists. */
  label?: string;
  labelledBy?: string;
  describedBy?: string;
  disabled?: boolean;
  id?: string;
  ref?: Ref<HTMLButtonElement>;
};

/** On/off control: a button with role="switch", operated by click, Space or Enter. */
export function Switch({ checked, onChange, label, labelledBy, describedBy, disabled, id, ref }: SwitchProps) {
  return (
    <button
      ref={ref}
      id={id}
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={labelledBy ? undefined : label}
      aria-labelledby={labelledBy}
      aria-describedby={describedBy}
      disabled={disabled}
      className="hc-switch"
      onClick={() => onChange(!checked)}
    >
      <span className="hc-switch-thumb" aria-hidden="true" />
    </button>
  );
}
