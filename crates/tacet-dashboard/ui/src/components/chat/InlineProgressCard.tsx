export interface InlineProgressCardProps {
  title: string;
  percent: number;
  status?: string;
  detail?: string;
  className?: string;
}

export function InlineProgressCard({
  title,
  percent,
  status = "En cours",
  detail,
  className = "",
}: InlineProgressCardProps) {
  const clamped = Math.max(0, Math.min(100, Math.round(percent)));
  const done = clamped >= 100 || status.toLowerCase().includes("termin");
  return (
    <div
      className={`flex w-full max-w-[360px] flex-col gap-1.5 rounded-xl border border-border bg-canvas px-3 py-2.5 ${className}`}
      role="status"
      aria-live="polite"
    >
      <div className="flex items-center justify-between gap-2">
        <span className="min-w-0 truncate text-[11.5px] font-medium text-ink">
          {title}
        </span>
        <span
          className={`tabular-nums shrink-0 rounded-full px-2 py-0.5 text-[10px] font-medium ${
            done
              ? "bg-success-soft text-success"
              : "bg-accent-soft text-accent"
          }`}
        >
          {clamped}% · {status}
        </span>
      </div>
      <div
        className="h-[5px] overflow-hidden rounded-full bg-surface-2"
        role="progressbar"
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={clamped}
        aria-label={title}
      >
        <div
          className={`h-full rounded-full transition-[width] duration-500 ease-out ${
            done ? "bg-success" : "bg-accent"
          }`}
          style={{ width: `${clamped}%` }}
        />
      </div>
      {detail && (
        <p className="truncate text-[10px] text-ink-secondary">{detail}</p>
      )}
    </div>
  );
}
