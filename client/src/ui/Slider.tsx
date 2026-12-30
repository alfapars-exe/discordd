import { useId } from "react";
import "./ui.css";

export type SliderProps = {
  label: string;
  value: number;
  onChange: (value: number) => void;
  min?: number;
  max?: number;
  step?: number;
  disabled?: boolean;
  /** Visible and spoken value text, e.g. "120%". */
  formatValue?: (value: number) => string;
};

/** Native range input, so keyboard and screen readers work without extra code. */
export function Slider({ label, value, onChange, min = 0, max = 100, step = 1, disabled, formatValue }: SliderProps) {
  const id = useId();
  const text = formatValue ? formatValue(value) : String(value);
  return (
    <div className="hc-slider">
      <div className="hc-slider-head">
        <label htmlFor={id}>{label}</label>
        <span className="hc-slider-value" aria-hidden="true">{text}</span>
      </div>
      <input
        id={id}
        className="hc-slider-input"
        type="range"
        min={min}
        max={max}
        step={step}
        value={value}
        disabled={disabled}
        aria-valuetext={text}
        onChange={(e) => onChange(Number(e.target.value))}
      />
    </div>
  );
}
