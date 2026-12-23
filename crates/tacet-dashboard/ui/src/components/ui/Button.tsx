import type { ButtonHTMLAttributes, ReactNode } from "react";
import { Loader2 } from "lucide-react";

export type ButtonVariant =
  | "primary"
  | "secondary"
  | "ghost"
  | "danger"
  | "danger-subtle"
  | "success";

export type ButtonSize = "xs" | "sm" | "md" | "icon";

export interface ButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  variant?: ButtonVariant;
  size?: ButtonSize;
  loading?: boolean;
  children?: ReactNode;
}

const VARIANT_CLASSES: Record<ButtonVariant, string> = {
  primary:
    "bg-accent text-accent-ink font-semibold shadow-xs hover:bg-accent-hover active:brightness-95",
  secondary:
    "border border-border bg-surface-2 text-ink hover:border-border-strong hover:bg-surface-3",
  ghost:
    "text-ink-secondary hover:bg-surface-3 hover:text-ink",
  danger:
    "bg-danger-solid text-white font-semibold hover:brightness-110 active:brightness-95",
  "danger-subtle":
    "border border-danger-border bg-danger-soft text-danger hover:bg-danger-solid/20 hover:border-danger/45",
  success:
    "bg-emerald-600 text-white font-semibold hover:bg-emerald-500 active:brightness-95",
};

const SIZE_CLASSES: Record<ButtonSize, string> = {
  xs: "h-7 gap-1.5 rounded-lg px-2.5 text-[11px]",
  sm: "min-h-[34px] gap-1.5 rounded-lg px-3 py-1.5 text-xs",
  md: "min-h-[38px] gap-2 rounded-xl px-4 py-2 text-xs",
  icon: "h-8 w-8 justify-center rounded-lg p-0",
};

export function Button({
  variant = "secondary",
  size = "sm",
  loading = false,
  disabled,
  className = "",
  children,
  type = "button",
  ...rest
}: ButtonProps) {
  return (
    <button
      type={type}
      disabled={disabled || loading}
      className={`inline-flex shrink-0 items-center justify-center font-medium transition-colors duration-150 disabled:opacity-45 ${VARIANT_CLASSES[variant]} ${SIZE_CLASSES[size]} ${className}`}
      {...rest}
    >
      {loading && <Loader2 className="h-3.5 w-3.5 animate-spin" />}
      {children}
    </button>
  );
}
