import { useId, type InputHTMLAttributes, type Ref } from "react";
import "./ui.css";

export type TextFieldProps = Omit<InputHTMLAttributes<HTMLInputElement>, "id"> & {
  label: string;
  hint?: string;
  /** Shown under the field and announced; marks the input invalid. */
  error?: string;
  id?: string;
  ref?: Ref<HTMLInputElement>;
};

export function TextField({ label, hint, error, id, className, ...rest }: TextFieldProps) {
  const autoId = useId();
  const inputId = id ?? `hc-field-${autoId}`;
  const hintId = hint ? `${inputId}-hint` : undefined;
  const errorId = error ? `${inputId}-error` : undefined;
  const describedBy = [rest["aria-describedby"], hintId, errorId].filter(Boolean).join(" ") || undefined;
  return (
    <div className={className ? `hc-field ${className}` : "hc-field"}>
      <label className="hc-field-label" htmlFor={inputId}>{label}</label>
      <input
        {...rest}
        id={inputId}
        className="hc-field-input"
        aria-invalid={error ? true : rest["aria-invalid"]}
        aria-describedby={describedBy}
      />
      {hint && <span id={hintId} className="hc-field-hint">{hint}</span>}
      {error && <span id={errorId} className="hc-field-error" role="alert">{error}</span>}
    </div>
  );
}
