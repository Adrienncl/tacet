import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Download,
  FileText,
  FolderOpen,
  RefreshCw,
  Search,
  X,
} from "lucide-react";
import type {
  ArchiveSearchMatch,
  HandoffView,
  MemoryEntry,
  SessionListItemView,
  SessionSummaryView,
  TeamAgent,
} from "../types";
import {
  buildFileLibrary,
  downloadTextFile,
  filterFileItems,
  type FileLibraryItem,
  type FileLibraryKind,
} from "../lib/files";
import { InlineFileCard } from "./chat/InlineFileCard";
import { Button, EmptyState, Input, LoadingState, PageHeader } from "./ui";

interface FilesViewProps {
  sessions: SessionListItemView[];
  memoryEntries: MemoryEntry[];
  agents: TeamAgent[];
  onSearchArchive: (
    query?: string,
    session?: string,
    limit?: number,
  ) => Promise<ArchiveSearchMatch[]>;
  onFetchSessionSummary: (session: string) => Promise<SessionSummaryView | null>;
  onFetchSessionHandoffs: (
    session: string,
    limit?: number,
  ) => Promise<HandoffView[]>;
  onOpenMemory: () => void;
  onLibraryCountChange?: (count: number) => void;
}

type KindFilter = FileLibraryKind | "all";

const KIND_FILTERS: { id: KindFilter; label: string }[] = [
  { id: "all", label: "Tous" },
  { id: "artifact", label: "Artefacts" },
  { id: "summary", label: "Résumés" },
  { id: "note", label: "Notes" },
  { id: "archive", label: "Archives" },
];

const MAX_RECENT_SESSIONS = 8;

export function FilesView({
  sessions,
  memoryEntries,
  agents,
  onSearchArchive,
  onFetchSessionSummary,
  onFetchSessionHandoffs,
  onOpenMemory,
  onLibraryCountChange,
}: FilesViewProps) {
  const [archiveMatches, setArchiveMatches] = useState<ArchiveSearchMatch[]>([]);
  const [summaries, setSummaries] = useState<SessionSummaryView[]>([]);
  const [handoffs, setHandoffs] = useState<HandoffView[]>([]);
  const [loading, setLoading] = useState(true);
  const [query, setQuery] = useState("");
  const [kind, setKind] = useState<KindFilter>("all");
  const [previewItem, setPreviewItem] = useState<FileLibraryItem | null>(null);
  const requestSeq = useRef(0);

  const loadLibrary = useCallback(async () => {
    const seq = ++requestSeq.current;
    setLoading(true);
    const recentSessions = sessions.slice(0, MAX_RECENT_SESSIONS);
    try {
      const [archiveResult, summaryResults, handoffResults] = await Promise.all([
        onSearchArchive(undefined, undefined, 50).catch(() => []),
        Promise.allSettled(
          recentSessions.map((session) => onFetchSessionSummary(session.id)),
        ),
        Promise.allSettled(
          recentSessions.map((session) =>
            onFetchSessionHandoffs(session.id, 20),
          ),
        ),
      ]);
      if (seq !== requestSeq.current) return;
      setArchiveMatches(Array.isArray(archiveResult) ? archiveResult : []);
      setSummaries(
        summaryResults.flatMap((result) =>
          result.status === "fulfilled" && result.value ? [result.value] : [],
        ),
      );
      setHandoffs(
        handoffResults.flatMap((result) =>
          result.status === "fulfilled" && Array.isArray(result.value)
            ? result.value
            : [],
        ),
      );
    } finally {
      if (seq === requestSeq.current) setLoading(false);
    }
  }, [sessions, onSearchArchive, onFetchSessionSummary, onFetchSessionHandoffs]);

  useEffect(() => {
    void loadLibrary();
    return () => {
      requestSeq.current += 1;
    };
  }, [loadLibrary]);

  const allItems = useMemo(
    () =>
      buildFileLibrary({
        sessions,
        summaries,
        handoffs,
        archiveMatches,
        memoryEntries,
      }),
    [sessions, summaries, handoffs, archiveMatches, memoryEntries],
  );

  useEffect(() => {
    onLibraryCountChange?.(allItems.length);
  }, [allItems.length, onLibraryCountChange]);

  const visibleItems = useMemo(
    () => filterFileItems(allItems, query, kind),
    [allItems, query, kind],
  );

  const kindCounts = useMemo(() => {
    const counts: Record<KindFilter, number> = {
      all: allItems.length,
      artifact: 0,
      summary: 0,
      note: 0,
      archive: 0,
    };
    for (const item of allItems) {
      counts[item.kind] += 1;
    }
    return counts;
  }, [allItems]);

  const handleDownload = (item: FileLibraryItem) => {
    downloadTextFile(item.name, item.preview);
  };

  const connectedBots = agents.length;

  return (
    <div className="h-full overflow-y-auto px-5 py-6 sm:px-8 lg:px-10">
      <div className="mx-auto max-w-4xl space-y-5">
        <PageHeader
          title="Fichiers"
          description="Tous les résumés, artéfacts et notes générés par vos assistants."
          action={
            <>
              <Button variant="secondary" size="sm" onClick={onOpenMemory}>
                Mémoire &amp; outils
              </Button>
              <Button
                variant="secondary"
                size="sm"
                loading={loading}
                onClick={() => void loadLibrary()}
              >
                {!loading && <RefreshCw className="h-3.5 w-3.5" />}
                Actualiser
              </Button>
            </>
          }
        />

        <div className="flex flex-wrap items-center gap-2">
          <div className="relative min-w-[200px] flex-1">
            <Search className="pointer-events-none absolute top-2.5 left-3 h-4 w-4 text-ink-muted" />
            <Input
              type="search"
              value={query}
              onChange={(event) => setQuery(event.target.value)}
              aria-label="Rechercher dans les fichiers"
              placeholder="Rechercher un fichier, un auteur, une note…"
              className="w-full py-2 pl-9 text-xs"
            />
          </div>
          <div
            role="tablist"
            aria-label="Filtrer par type de fichier"
            className="inline-flex flex-wrap gap-1 rounded-xl border border-border bg-surface-1 p-1"
          >
            {KIND_FILTERS.map((filter) => {
              const active = kind === filter.id;
              return (
                <button
                  key={filter.id}
                  type="button"
                  role="tab"
                  aria-selected={active}
                  onClick={() => setKind(filter.id)}
                  className={
                    active
                      ? "tabular-nums rounded-lg bg-surface-3 px-2.5 py-1 text-[11px] font-medium text-ink shadow-xs"
                      : "tabular-nums rounded-lg px-2.5 py-1 text-[11px] font-medium text-ink-secondary transition-colors hover:text-ink"
                  }
                >
                  {filter.label} ({kindCounts[filter.id]})
                </button>
              );
            })}
          </div>
        </div>

        {loading && allItems.length === 0 ? (
          <LoadingState label="Chargement de la bibliothèque…" />
        ) : allItems.length === 0 ? (
          <EmptyState
            icon={<FolderOpen className="h-5 w-5" />}
            title="Aucun fichier pour le moment"
            description={
              connectedBots > 0
                ? "Les résumés de discussion, artéfacts de relais et notes de vos assistants apparaîtront ici."
                : "Ajoutez un assistant et échangez dans une discussion : ses résumés, artéfacts et notes apparaîtront ici."
            }
            action={
              <Button variant="secondary" size="sm" onClick={onOpenMemory}>
                Ouvrir la mémoire &amp; les outils
              </Button>
            }
          />
        ) : visibleItems.length === 0 ? (
          <EmptyState
            compact
            icon={<Search className="h-5 w-5" />}
            title="Aucun fichier correspondant"
            description="Essayez un autre mot-clé ou retirez le filtre de type."
            action={
              <Button
                variant="secondary"
                size="sm"
                onClick={() => {
                  setQuery("");
                  setKind("all");
                }}
              >
                Réinitialiser les filtres
              </Button>
            }
          />
        ) : (
          <ul className="space-y-2">
            {visibleItems.map((item) => (
              <li key={item.id}>
                <InlineFileCard
                  fullWidth
                  name={item.name}
                  meta={`${item.kindLabel} · Créé par ${item.author} · ${item.sizeLabel} · ${item.dateLabel}`}
                  content={item.preview}
                  fileName={item.name}
                  onPreview={() => setPreviewItem(item)}
                  onDownload={() => handleDownload(item)}
                />
              </li>
            ))}
          </ul>
        )}
      </div>

      {previewItem && (
        <div
          className="fixed inset-0 z-50 flex items-center justify-center bg-black/30 p-4 backdrop-blur-[2px]"
          role="dialog"
          aria-modal="true"
          aria-label={`Aperçu de ${previewItem.name}`}
          onClick={(event) => {
            if (event.target === event.currentTarget) setPreviewItem(null);
          }}
        >
          <div className="flex max-h-[82vh] w-full max-w-2xl flex-col rounded-2xl border border-border bg-canvas shadow-2xl">
            <div className="flex items-start justify-between gap-3 border-b border-border-subtle px-4 py-3">
              <div className="flex min-w-0 items-center gap-2.5">
                <span className="flex h-8 w-8 shrink-0 items-center justify-center rounded-[9px] bg-accent-soft text-accent">
                  <FileText className="h-4 w-4" />
                </span>
                <div className="min-w-0">
                  <div className="truncate text-sm font-semibold text-ink">
                    {previewItem.name}
                  </div>
                  <div className="truncate text-[11px] text-ink-secondary">
                    {previewItem.kindLabel} · {previewItem.sourceLabel} ·{" "}
                    {previewItem.sizeLabel} · {previewItem.dateLabel}
                  </div>
                </div>
              </div>
              <button
                type="button"
                onClick={() => setPreviewItem(null)}
                aria-label="Fermer l'aperçu"
                className="rounded-md p-1 text-ink-secondary transition-colors hover:bg-surface-2 hover:text-ink"
              >
                <X className="h-4 w-4" />
              </button>
            </div>
            <div className="flex-1 overflow-y-auto px-4 py-3">
              <pre className="whitespace-pre-wrap break-words font-mono text-xs leading-relaxed text-ink-secondary">
                {previewItem.preview}
              </pre>
            </div>
            <div className="flex items-center justify-end gap-2 border-t border-border-subtle px-4 py-3">
              <Button
                variant="secondary"
                size="sm"
                onClick={() => handleDownload(previewItem)}
              >
                <Download className="h-3.5 w-3.5" />
                Télécharger
              </Button>
              <Button
                variant="primary"
                size="sm"
                onClick={() => setPreviewItem(null)}
              >
                Fermer
              </Button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
