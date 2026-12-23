import { useState } from "react";
import { Download, Eye, FileText, X } from "lucide-react";
import { downloadTextFile } from "../../lib/files";

export interface InlineFileCardProps {
  name: string;
  meta?: string;
  content?: string;
  fileName?: string;
  onPreview?: () => void;
  onDownload?: () => void;
  fullWidth?: boolean;
  className?: string;
}

function extensionLabel(name: string): string {
  const dot = name.lastIndexOf(".");
  if (dot < 0) return "FICHIER";
  return name.slice(dot + 1).toUpperCase();
}

export function InlineFileCard({
  name,
  meta,
  content,
  fileName,
  onPreview,
  onDownload,
  fullWidth = false,
  className = "",
}: InlineFileCardProps) {
  const [previewOpen, setPreviewOpen] = useState(false);
  const downloadable = Boolean(onDownload || content);
  const previewable = Boolean(onPreview || content);

  const handlePreview = () => {
    if (onPreview) {
      onPreview();
      return;
    }
    setPreviewOpen(true);
  };

  const handleDownload = () => {
    if (onDownload) {
      onDownload();
      return;
    }
    if (content) {
      downloadTextFile(fileName ?? name, content);
    }
  };

  return (
    <>
      <div
        className={`flex w-full items-center justify-between gap-2.5 rounded-xl border border-border bg-canvas px-2.5 py-2 ${fullWidth ? "" : "max-w-[320px]"} ${className}`}
      >
        <div className="flex min-w-0 items-center gap-2">
          <div className="flex h-7 w-7 shrink-0 items-center justify-center rounded-[7px] bg-accent-soft text-accent">
            <FileText className="h-3.5 w-3.5" />
          </div>
          <div className="min-w-0">
            <div className="truncate text-xs font-semibold text-ink">
              {name}
            </div>
            <div className="truncate text-[10px] text-ink-secondary">
              {meta ?? extensionLabel(name)}
            </div>
          </div>
        </div>
        <div className="flex shrink-0 items-center gap-1">
          {previewable && (
            <button
              type="button"
              onClick={handlePreview}
              aria-label={`Aperçu de ${name}`}
              title="Aperçu"
              className="inline-flex h-6 w-6 items-center justify-center rounded-full border border-border bg-canvas text-ink-secondary transition-colors hover:bg-surface-2 hover:text-ink"
            >
              <Eye className="h-3 w-3" />
            </button>
          )}
          {downloadable && (
            <button
              type="button"
              onClick={handleDownload}
              aria-label={`Télécharger ${name}`}
              title="Télécharger"
              className="inline-flex h-6 w-6 items-center justify-center rounded-full border border-border bg-canvas text-ink-secondary transition-colors hover:bg-surface-2 hover:text-ink"
            >
              <Download className="h-3 w-3" />
            </button>
          )}
        </div>
      </div>

      {previewOpen && (
        <div
          className="fixed inset-0 z-50 flex items-center justify-center bg-black/30 p-4 backdrop-blur-[2px]"
          role="dialog"
          aria-modal="true"
          aria-label={`Aperçu de ${name}`}
          onClick={(event) => {
            if (event.target === event.currentTarget) setPreviewOpen(false);
          }}
        >
          <div className="flex max-h-[80vh] w-full max-w-xl flex-col rounded-2xl border border-border bg-canvas shadow-2xl">
            <div className="flex items-center justify-between gap-3 border-b border-border-subtle px-4 py-3">
              <div className="flex min-w-0 items-center gap-2">
                <FileText className="h-4 w-4 shrink-0 text-accent" />
                <span className="truncate text-sm font-semibold text-ink">
                  {name}
                </span>
              </div>
              <button
                type="button"
                onClick={() => setPreviewOpen(false)}
                aria-label="Fermer l'aperçu"
                className="rounded-md p-1 text-ink-secondary transition-colors hover:bg-surface-2 hover:text-ink"
              >
                <X className="h-4 w-4" />
              </button>
            </div>
            <div className="flex-1 overflow-y-auto px-4 py-3">
              <pre className="whitespace-pre-wrap break-words font-mono text-xs leading-relaxed text-ink-secondary">
                {content ?? "(Aucun aperçu disponible)"}
              </pre>
            </div>
          </div>
        </div>
      )}
    </>
  );
}
