import type {
  InputHTMLAttributes,
  SelectHTMLAttributes,
  TextareaHTMLAttributes,
} from "react";

const FIELD_BASE =
  "rounded-xl border border-border bg-canvas/90 text-sm text-ink placeholder:text-ink-muted outline-none transition-colors duration-150 focus:border-accent-border focus:bg-canvas";

export function Input({
  className = "",
  ...props
}: InputHTMLAttributes<HTMLInputElement>) {
  return (
    <input
      className={`${FIELD_BASE} px-3.5 py-2 ${className}`}
      {...props}
    />
  );
}

export function Textarea({
  className = "",
  ...props
}: TextareaHTMLAttributes<HTMLTextAreaElement>) {
  return (
    <textarea
      className={`${FIELD_BASE} px-3.5 py-2.5 leading-relaxed ${className}`}
      {...props}
    />
  );
}

export function Select({
  className = "",
  children,
  ...props
}: SelectHTMLAttributes<HTMLSelectElement>) {
  return (
    <select
      className={`${FIELD_BASE} px-3 py-2 text-xs text-ink ${className}`}
      {...props}
    >
      {children}
    </select>
  );
}

export interface SwitchProps {
  checked: boolean;
  onChange: (checked: boolean) => void;
  ariaLabel: string;
}

export function Switch({ checked, onChange, ariaLabel }: SwitchProps) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={ariaLabel}
      onClick={() => onChange(!checked)}
      className={`relative inline-flex h-6 w-11 shrink-0 items-center rounded-full border transition-colors duration-150 ${
        checked
          ? "border-accent-border bg-accent"
          : "border-border-strong bg-surface-3"
      }`}
    >
      <span
        className={`pointer-events-none inline-block h-4 w-4 rounded-full shadow-xs transition-transform duration-150 ${
          checked
            ? "translate-x-5.5 bg-accent-ink"
            : "translate-x-1 bg-ink-secondary"
        }`}
      />
    </button>
  );
}
