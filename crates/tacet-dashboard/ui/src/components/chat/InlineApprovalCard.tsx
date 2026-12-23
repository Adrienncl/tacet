import { useEffect, useState } from "react";
import { Check, ChevronDown, Clock, Loader2, X } from "lucide-react";

export interface InlineApprovalCardProps {
  id: string;
  title: string;
  description?: string;
  details?: string;
  agent?: string;
  expiresAt?: number;
  deciding?: boolean;
  onApprove: () => void;
  onReject: () => void;
}

function formatRemaining(seconds: number): string {
  const bounded = Math.max(0, Math.floor(seconds));
  const minutes = Math.floor(bounded / 60);
  const rest = bounded % 60;
  return `${String(minutes).padStart(2, "0")}:${String(rest).padStart(2, "0")}`;
}

export function InlineApprovalCard({
  id,
  title,
  description,
  details,
  agent,
  expiresAt,
  deciding = false,
  onApprove,
  onReject,
}: InlineApprovalCardProps) {
  const [now, setNow] = useState(() => Date.now());
  const [detailsOpen, setDetailsOpen] = useState(false);

  useEffect(() => {
    if (!expiresAt) return;
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [expiresAt]);

  const remaining =
    typeof expiresAt === "number" ? Math.floor(expiresAt - now / 1000) : null;
  const expired = remaining !== null && remaining <= 0;

  return (
    <div
      className="flex w-full max-w-[360px] flex-col gap-1.5 rounded-[13px] border border-border bg-canvas px-3 py-2.5 shadow-[0_3px_12px_rgba(0,0,0,0.04)]"
      data-approval-id={id}
    >
      <div className="flex items-start justify-between gap-2">
        <div className="min-w-0">
          <div className="text-[12.5px] font-semibold text-ink">{title}</div>
          {agent && (
            <div className="mt-0.5 text-[10px] text-ink-muted">
              Demandé par {agent}
            </div>
          )}
        </div>
        {remaining !== null && (
          <span
            className={`tabular-nums inline-flex shrink-0 items-center gap-1 rounded-full px-2 py-0.5 text-[10px] font-medium ${
              expired
                ? "bg-surface-2 text-ink-secondary"
                : "bg-warning-soft text-warning"
            }`}
            title={expired ? "Délai expiré" : "Temps restant avant expiration"}
          >
            <Clock className="h-2.5 w-2.5" />
            {expired ? "Délai expiré" : formatRemaining(remaining)}
          </span>
        )}
      </div>

      {description && (
        <p className="whitespace-pre-wrap break-words text-[11.5px] leading-relaxed text-ink-secondary">
          {description}
        </p>
      )}

      {details && (
        <div>
          <button
            type="button"
            onClick={() => setDetailsOpen((open) => !open)}
            aria-expanded={detailsOpen}
            className="inline-flex items-center gap-1 text-[10.5px] font-medium text-ink-secondary transition-colors hover:text-ink"
          >
            <ChevronDown
              className={
                detailsOpen
                  ? "h-3 w-3 rotate-180 transition-transform"
                  : "h-3 w-3 transition-transform"
              }
            />
            {detailsOpen ? "Masquer les détails" : "Revoir les détails"}
          </button>
          {detailsOpen && (
            <pre className="mt-1.5 max-h-40 overflow-y-auto rounded-lg border border-border-subtle bg-surface-1/70 px-2.5 py-1.5 font-mono text-[10.5px] break-words whitespace-pre-wrap text-ink-secondary">
              {details}
            </pre>
          )}
        </div>
      )}

      {expired && (
        <p className="text-[10px] leading-relaxed text-ink-muted">
          Décision humaine toujours requise — rien n'est approuvé automatiquement.
        </p>
      )}

      <div className="mt-0.5 flex items-center gap-2">
        <button
          type="button"
          onClick={onApprove}
          disabled={deciding}
          className="inline-flex items-center gap-1.5 rounded-full bg-accent px-3 py-1.5 text-[11.5px] font-medium text-accent-ink transition-colors hover:bg-accent-hover disabled:opacity-45"
        >
          {deciding ? (
            <Loader2 className="h-3 w-3 animate-spin" />
          ) : (
            <Check className="h-3 w-3" />
          )}
          Approuver
        </button>
        <button
          type="button"
          onClick={onReject}
          disabled={deciding}
          className="inline-flex items-center gap-1.5 rounded-full bg-surface-2 px-3 py-1.5 text-[11.5px] font-medium text-ink transition-colors hover:bg-surface-3 disabled:opacity-45"
        >
          <X className="h-3 w-3" />
          Refuser
        </button>
      </div>
    </div>
  );
}
