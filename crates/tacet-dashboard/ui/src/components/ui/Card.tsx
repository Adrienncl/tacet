import type { ReactNode } from "react";

export type CardTone = "default" | "subtle" | "dashed" | "danger" | "accent";

export interface CardProps {
  tone?: CardTone;
  padding?: "none" | "sm" | "md" | "lg";
  className?: string;
  children: ReactNode;
}

const TONE_CLASSES: Record<CardTone, string> = {
  default: "border-border bg-surface-2/85",
  subtle: "border-border-subtle bg-surface-1/80",
  dashed: "border-dashed border-border bg-surface-1/40",
  danger: "border-danger-border bg-danger-soft/50",
  accent: "border-accent-border bg-accent-soft/60",
};

const PADDING_CLASSES: Record<NonNullable<CardProps["padding"]>, string> = {
  none: "",
  sm: "p-3.5",
  md: "p-5",
  lg: "p-6",
};

export function Card({
  tone = "default",
  padding = "md",
  className = "",
  children,
}: CardProps) {
  return (
    <section
      className={`rounded-2xl border ${TONE_CLASSES[tone]} ${PADDING_CLASSES[padding]} ${className}`}
    >
      {children}
    </section>
  );
}

export interface SectionHeadingProps {
  icon?: ReactNode;
  title: string;
  description?: string;
  action?: ReactNode;
  className?: string;
}

export function SectionHeading({
  icon,
  title,
  description,
  action,
  className = "",
}: SectionHeadingProps) {
  return (
    <div
      className={`flex flex-wrap items-center justify-between gap-3 ${className}`}
    >
      <div className="min-w-0">
        <div className="flex items-center gap-2">
          {icon && <span className="shrink-0 text-accent">{icon}</span>}
          <h2 className="text-sm font-semibold tracking-tight text-ink">
            {title}
          </h2>
        </div>
        {description && (
          <p className="mt-1 text-xs leading-relaxed text-ink-secondary">
            {description}
          </p>
        )}
      </div>
      {action && <div className="flex shrink-0 items-center gap-2">{action}</div>}
    </div>
  );
}
