import { useState } from "react";
import {
  Archive,
  Brain,
  CheckCircle2,
  Cpu,
  FileText,
  Globe,
  Mail,
  Pencil,
  Plug,
  Plus,
  RefreshCw,
  Search,
  Trash2,
} from "lucide-react";
import type {
  ArchiveSearchMatch,
  DriverInfo,
  MemoryEntry,
  SessionListItemView,
  SessionSummaryView,
} from "../types";
import { formatTimestamp } from "../lib/httpTransport";
import {
  Badge,
  Button,
  Card,
  EmptyState,
  Input,
  PageHeader,
  SectionHeading,
  Select,
  Textarea,
} from "./ui";

interface MemoryToolsViewProps {
  entries: MemoryEntry[];
  drivers: DriverInfo[];
  sessions: SessionListItemView[];
  onRefresh: () => Promise<void>;
  onSearch: (query: string, category: string) => Promise<void>;
  onCreateMemory: (
    category: string,
    content: string,
    source: string,
  ) => Promise<void>;
  onUpdateMemory: (
    id: number,
    category: string,
    content: string,
    source: string,
  ) => Promise<void>;
  onDeleteMemory: (id: number) => Promise<void>;
  onSearchArchive: (
    query?: string,
    session?: string,
    limit?: number,
  ) => Promise<ArchiveSearchMatch[]>;
  onFetchSessionSummary: (session: string) => Promise<SessionSummaryView | null>;
}

const CATEGORY_LABELS: Record<string, string> = {
  fact: "Préférence / Fait",
  lesson: "Leçon",
  rule: "Règle",
};

type SectionTab = "all" | "memory" | "tools" | "archive";

export function MemoryToolsView({
  entries,
  drivers,
  sessions,
  onRefresh,
  onSearch,
  onCreateMemory,
  onUpdateMemory,
  onDeleteMemory,
  onSearchArchive,
  onFetchSessionSummary,
}: MemoryToolsViewProps) {
  const [activeTab, setActiveTab] = useState<SectionTab>("all");
  const [query, setQuery] = useState("");
  const [filterCat, setFilterCat] = useState("");
  const [editingId, setEditingId] = useState<number | null>(null);
  const [category, setCategory] = useState("fact");
  const [content, setContent] = useState("");
  const [source, setSource] = useState("utilisateur");
  const [saving, setSaving] = useState(false);

  const [archiveQuery, setArchiveQuery] = useState("");
  const [archiveSession, setArchiveSession] = useState("");
  const [archiveMatches, setArchiveMatches] = useState<ArchiveSearchMatch[]>(
    [],
  );
  const [archiveSearched, setArchiveSearched] = useState(false);
  const [searchingArchive, setSearchingArchive] = useState(false);

  const [summarySessionId, setSummarySessionId] = useState("");
  const [sessionSummary, setSessionSummary] =
    useState<SessionSummaryView | null>(null);
  const [loadingSummary, setLoadingSummary] = useState(false);

  const handleArchiveSearch = async (e: React.FormEvent) => {
    e.preventDefault();
    if (searchingArchive) return;
    setSearchingArchive(true);
    try {
      const hits = await onSearchArchive(
        archiveQuery.trim() || undefined,
        archiveSession.trim() || undefined,
        20,
      );
      setArchiveMatches(hits);
      setArchiveSearched(true);
    } finally {
      setSearchingArchive(false);
    }
  };

  const inspectSummary = async (sessionId: string) => {
    const trimmed = sessionId.trim();
    if (!trimmed || loadingSummary) return;
    setSummarySessionId(trimmed);
    setLoadingSummary(true);
    try {
      const res = await onFetchSessionSummary(trimmed);
      setSessionSummary(res);
    } finally {
      setLoadingSummary(false);
    }
  };

  const handleSave = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!content.trim() || saving) return;
    setSaving(true);
    try {
      if (editingId !== null) {
        await onUpdateMemory(
          editingId,
          category,
          content.trim(),
          source.trim() || "utilisateur",
        );
      } else {
        await onCreateMemory(
          category,
          content.trim(),
          source.trim() || "utilisateur",
        );
      }
      setEditingId(null);
      setContent("");
      setSource("utilisateur");
    } finally {
      setSaving(false);
    }
  };

  const startEdit = (entry: MemoryEntry) => {
    setEditingId(entry.id);
    setCategory(entry.category);
    setContent(entry.content);
    setSource(entry.source || "utilisateur");
    if (activeTab !== "all" && activeTab !== "memory") {
      setActiveTab("memory");
    }
  };

  const showTools = activeTab === "all" || activeTab === "tools";
  const showMemory = activeTab === "all" || activeTab === "memory";
  const showArchive = activeTab === "all" || activeTab === "archive";

  return (
    <div className="h-full overflow-y-auto px-5 py-6 sm:px-8 lg:px-10">
      <div className="mx-auto max-w-4xl space-y-7">
        <PageHeader
          title="Mémoire & Outils"
          description="Gérez ce que Tacet retient de vous, vos abonnements IA connectés, vos connecteurs et vos archives."
          action={
            <Button
              variant="secondary"
              size="sm"
              onClick={() => void onRefresh()}
            >
              <RefreshCw className="h-3.5 w-3.5" />
              Actualiser
            </Button>
          }
        />

        {/* Section filter tabs */}
        <div
          role="tablist"
          aria-label="Sections Mémoire et Outils"
          className="inline-flex flex-wrap gap-1 rounded-xl border border-border bg-surface-1 p-1"
        >
          {(
            [
              { id: "all", label: "Vue d'ensemble" },
              { id: "memory", label: `Mémoire (${entries.length})` },
              { id: "tools", label: "Abonnements & Outils" },
              { id: "archive", label: "Archives" },
            ] as const
          ).map((tab) => {
            const active = activeTab === tab.id;
            return (
              <button
                key={tab.id}
                type="button"
                role="tab"
                aria-selected={active}
                onClick={() => setActiveTab(tab.id)}
                className={
                  active
                    ? "rounded-lg bg-surface-3 px-3 py-1.5 text-xs font-medium text-ink shadow-xs transition-colors"
                    : "rounded-lg px-3 py-1.5 text-xs font-medium text-ink-secondary transition-colors hover:text-ink"
                }
              >
                {tab.label}
              </button>
            );
          })}
        </div>

        {/* Subscriptions / Drivers & Connectors */}
        {showTools && (
          <>
            <section className="space-y-3.5">
              <SectionHeading
                icon={<Cpu className="h-4 w-4" />}
                title="Vos abonnements IA détectés"
                description="Tacet réutilise vos abonnements existants sans clé API supplémentaire."
              />
              {drivers.length === 0 ? (
                <EmptyState
                  compact
                  icon={<Cpu className="h-5 w-5" />}
                  title="Aucun abonnement détecté"
                  description="Connectez le daemon pour afficher vos abonnements disponibles et leurs quotas."
                />
              ) : (
                <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                  {drivers.map((drv, idx) => {
                    const name = drv.name || drv.id || `Driver ${idx + 1}`;
                    const active = Boolean(drv.authenticated ?? drv.available);
                    return (
                      <Card key={name} padding="sm">
                        <div className="flex items-center justify-between gap-2">
                          <div className="min-w-0">
                            <span className="text-sm font-medium capitalize text-ink">
                              {name}
                            </span>
                            {drv.model && (
                              <span className="ml-2 font-mono text-[11px] text-ink-muted">
                                {drv.model}
                              </span>
                            )}
                          </div>
                          <Badge tone={active ? "success" : "neutral"} dot>
                            {active && <CheckCircle2 className="h-3 w-3" />}
                            {active ? "Connecté" : "Non connecté"}
                          </Badge>
                        </div>
                        {(drv.quota_summary || drv.status || drv.detail) && (
                          <p className="mt-2 text-xs leading-relaxed text-ink-secondary">
                            {drv.quota_summary || drv.status || drv.detail}
                          </p>
                        )}
                        {drv.reset_at && (
                          <p className="tabular-nums mt-1 text-[11px] text-ink-muted">
                            Renouvellement : {drv.reset_at}
                          </p>
                        )}
                      </Card>
                    );
                  })}
                </div>
              )}
            </section>

            <section className="space-y-3.5">
              <SectionHeading
                icon={<Globe className="h-4 w-4" />}
                title="Capacités & Connecteurs du quotidien"
                description="Outils locaux et connecteurs isolés disponibles pour votre assistant."
              />
              <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
                <Card padding="sm">
                  <div className="flex items-center justify-between gap-2">
                    <span className="inline-flex items-center gap-2 text-sm font-medium text-ink">
                      <Globe className="h-4 w-4 text-ink-secondary" />
                      Recherche &amp; Web
                    </span>
                    <Badge tone="success">Actif</Badge>
                  </div>
                  <p className="mt-2 text-xs leading-relaxed text-ink-secondary">
                    Lecture de pages web filtrées et résumées localement.
                  </p>
                </Card>

                <Card padding="sm">
                  <div className="flex items-center justify-between gap-2">
                    <span className="inline-flex items-center gap-2 text-sm font-medium text-ink">
                      <Plug className="h-4 w-4 text-ink-secondary" />
                      Connecteurs MCP
                    </span>
                    <Badge tone="success">Prêt</Badge>
                  </div>
                  <p className="mt-2 text-xs leading-relaxed text-ink-secondary">
                    Branchez vos outils externes en sandbox sans exposer vos
                    données.
                  </p>
                </Card>

                <Card tone="dashed" padding="sm">
                  <div className="flex items-center justify-between gap-2">
                    <span className="inline-flex items-center gap-2 text-sm font-medium text-ink">
                      <Mail className="h-4 w-4 text-accent" />
                      Mail &amp; Agenda
                    </span>
                    <Badge tone="accent">Bientôt</Badge>
                  </div>
                  <p className="mt-2 text-xs leading-relaxed text-ink-secondary">
                    Tri, résumés et réponses préparées avec validation en 1
                    clic.
                  </p>
                </Card>
              </div>
            </section>
          </>
        )}

        {/* Personal Memory */}
        {showMemory && (
          <section className="space-y-4">
            <SectionHeading
              icon={<Brain className="h-4 w-4" />}
              title="Ma Mémoire personnelle"
              description="Préférences, règles et leçons que Tacet garde en tête d'une discussion à l'autre."
            />

            <Card tone={editingId !== null ? "accent" : "default"}>
              <form
                onSubmit={(e) => void handleSave(e)}
                className="space-y-3"
              >
                {editingId !== null && (
                  <div className="flex items-center justify-between text-xs text-accent">
                    <span className="font-medium">
                      Modification de l'entrée #{editingId}
                    </span>
                  </div>
                )}

                <div className="flex flex-wrap items-center gap-2.5">
                  <Select
                    aria-label="Catégorie"
                    value={category}
                    onChange={(e) => setCategory(e.target.value)}
                  >
                    <option value="fact">Préférence / Fait</option>
                    <option value="rule">Règle</option>
                    <option value="lesson">Leçon</option>
                  </Select>
                  <Input
                    type="text"
                    value={source}
                    onChange={(e) => setSource(e.target.value)}
                    placeholder="Origine (ex. préférence perso)"
                    className="min-w-[180px] flex-1 py-1.5 text-xs"
                  />
                </div>

                <Textarea
                  rows={2}
                  value={content}
                  onChange={(e) => setContent(e.target.value)}
                  placeholder="Ex. Réponds toujours en français, de manière concise et directe."
                  className="w-full resize-none"
                />

                <div className="flex items-center justify-end gap-2">
                  {editingId !== null && (
                    <Button
                      variant="secondary"
                      size="sm"
                      onClick={() => {
                        setEditingId(null);
                        setContent("");
                        setSource("utilisateur");
                      }}
                    >
                      Annuler
                    </Button>
                  )}
                  <Button
                    type="submit"
                    variant="primary"
                    size="sm"
                    loading={saving}
                    disabled={!content.trim()}
                  >
                    {!saving && <Plus className="h-3.5 w-3.5" />}
                    {editingId !== null ? "Mettre à jour" : "Mémoriser"}
                  </Button>
                </div>
              </form>
            </Card>

            {/* Filter bar */}
            <form
              onSubmit={(e) => {
                e.preventDefault();
                void onSearch(query, filterCat);
              }}
              className="flex flex-wrap items-center gap-2"
            >
              <div className="relative min-w-[200px] flex-1">
                <Search className="pointer-events-none absolute top-2.5 left-3 h-4 w-4 text-ink-muted" />
                <Input
                  type="text"
                  value={query}
                  onChange={(e) => setQuery(e.target.value)}
                  placeholder="Rechercher dans ma mémoire…"
                  className="w-full pl-9"
                />
              </div>
              <Select
                aria-label="Filtrer par catégorie"
                value={filterCat}
                onChange={(e) => {
                  setFilterCat(e.target.value);
                  void onSearch(query, e.target.value);
                }}
                className="h-[38px]"
              >
                <option value="">Toutes les catégories</option>
                <option value="fact">Préférences / Faits</option>
                <option value="rule">Règles</option>
                <option value="lesson">Leçons</option>
              </Select>
              <Button type="submit" variant="secondary" size="md">
                Filtrer
              </Button>
            </form>

            {/* Entries list */}
            {entries.length === 0 ? (
              <EmptyState
                compact
                icon={<Brain className="h-5 w-5" />}
                title="Aucune information enregistrée"
                description="Ajoutez une préférence ou une règle ci-dessus pour personnaliser le comportement de Tacet."
              />
            ) : (
              <div className="space-y-2">
                {entries.map((entry) => (
                  <div
                    key={entry.id}
                    className="group flex items-start justify-between gap-4 rounded-2xl border border-border bg-surface-2/75 p-4 transition-colors hover:border-border-strong"
                  >
                    <div className="min-w-0 flex-1 space-y-1.5">
                      <div className="flex flex-wrap items-center gap-2 text-xs">
                        <Badge tone="accent">
                          {CATEGORY_LABELS[entry.category] ?? entry.category}
                        </Badge>
                        {entry.source && (
                          <span className="text-[11px] text-ink-muted">
                            {entry.source}
                          </span>
                        )}
                      </div>
                      <p className="whitespace-pre-wrap text-sm leading-relaxed text-ink">
                        {entry.content}
                      </p>
                    </div>
                    <div className="flex shrink-0 items-center gap-1">
                      <Button
                        variant="ghost"
                        size="icon"
                        onClick={() => startEdit(entry)}
                        title="Modifier"
                        aria-label="Modifier l'entrée"
                      >
                        <Pencil className="h-3.5 w-3.5" />
                      </Button>
                      <Button
                        variant="ghost"
                        size="icon"
                        onClick={() => void onDeleteMemory(entry.id)}
                        title="Supprimer"
                        aria-label="Supprimer l'entrée"
                        className="hover:bg-danger-soft hover:text-danger"
                      >
                        <Trash2 className="h-3.5 w-3.5" />
                      </Button>
                    </div>
                  </div>
                ))}
              </div>
            )}
          </section>
        )}

        {/* Archive Search & Session Summary */}
        {showArchive && (
          <section className="space-y-4">
            <SectionHeading
              icon={<Archive className="h-4 w-4" />}
              title="Archives & Résumé de session"
              description="Retrouvez un résultat d'outil archivé hors contexte ou inspectez le résumé déterministe d'une session."
            />

            <Card className="space-y-5">
              <form
                onSubmit={(e) => void handleArchiveSearch(e)}
                className="flex flex-wrap items-center gap-2"
              >
                <div className="relative min-w-[200px] flex-1">
                  <Search className="pointer-events-none absolute top-2.5 left-3 h-4 w-4 text-ink-muted" />
                  <Input
                    type="text"
                    value={archiveQuery}
                    onChange={(e) => setArchiveQuery(e.target.value)}
                    placeholder="Rechercher dans les archives d'outils…"
                    className="w-full pl-9"
                  />
                </div>
                <Input
                  type="text"
                  value={archiveSession}
                  onChange={(e) => setArchiveSession(e.target.value)}
                  list="tacet-archive-sessions"
                  placeholder="Session (optionnel)"
                  className="w-52"
                />
                <datalist id="tacet-archive-sessions">
                  {sessions.map((s) => (
                    <option key={s.id} value={s.id} />
                  ))}
                </datalist>
                <Button
                  type="submit"
                  variant="primary"
                  size="md"
                  loading={searchingArchive}
                >
                  {searchingArchive ? "Recherche…" : "Rechercher"}
                </Button>
              </form>

              {archiveSearched &&
                (archiveMatches.length === 0 ? (
                  <p className="text-xs text-ink-muted">
                    Aucun résultat trouvé dans les archives.
                  </p>
                ) : (
                  <div className="max-h-64 space-y-2 overflow-y-auto pr-1">
                    {archiveMatches.map((hit, idx) => (
                      <div
                        key={`${hit.session_id}-${hit.turn_index}-${idx}`}
                        className="space-y-1.5 rounded-xl border border-border-subtle bg-canvas/80 p-3"
                      >
                        <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
                          <div className="flex flex-wrap items-center gap-2">
                            <span className="font-mono text-accent">
                              {hit.session_id}
                            </span>
                            <Badge tone="neutral" className="tabular-nums">
                              Tour #{hit.turn_index}
                            </Badge>
                            <span className="tabular-nums text-[11px] text-ink-muted">
                              {formatTimestamp(hit.created_at)}
                            </span>
                          </div>
                          <Button
                            variant="secondary"
                            size="xs"
                            onClick={() => void inspectSummary(hit.session_id)}
                          >
                            <FileText className="h-3 w-3" />
                            Résumer
                          </Button>
                        </div>
                        <p className="break-words whitespace-pre-wrap font-mono text-xs leading-relaxed text-ink-secondary">
                          {hit.snippet}
                        </p>
                      </div>
                    ))}
                  </div>
                ))}

              <div className="space-y-3 border-t border-border-subtle pt-4">
                <div className="flex items-center gap-2 text-xs font-semibold text-ink">
                  <FileText className="h-3.5 w-3.5 text-accent" />
                  <span>Résumé déterministe de session</span>
                </div>
                <form
                  onSubmit={(e) => {
                    e.preventDefault();
                    void inspectSummary(summarySessionId);
                  }}
                  className="flex flex-wrap items-center gap-2"
                >
                  <Input
                    type="text"
                    value={summarySessionId}
                    onChange={(e) => setSummarySessionId(e.target.value)}
                    list="tacet-archive-sessions"
                    placeholder="Identifiant de session à résumer…"
                    className="min-w-[220px] flex-1"
                  />
                  <Button
                    type="submit"
                    variant="secondary"
                    size="md"
                    loading={loadingSummary}
                    disabled={!summarySessionId.trim()}
                  >
                    {loadingSummary ? "Chargement…" : "Inspecter le résumé"}
                  </Button>
                </form>

                {sessionSummary && (
                  <div className="space-y-2.5 rounded-xl border border-border-subtle bg-canvas/85 p-3.5">
                    <div className="flex flex-wrap items-center gap-2 text-[11px] text-ink-secondary">
                      <span className="font-mono text-accent">
                        {sessionSummary.session_id}
                      </span>
                      <span className="tabular-nums">
                        {sessionSummary.message_count ?? 0} message(s) (
                        {sessionSummary.user_messages ?? 0} utilisateur /{" "}
                        {sessionSummary.assistant_messages ?? 0} assistant)
                      </span>
                      {sessionSummary.truncated && (
                        <Badge tone="warning" className="tabular-nums">
                          Tronqué ({sessionSummary.omitted_messages ?? 0} omis)
                        </Badge>
                      )}
                    </div>
                    <pre className="max-h-60 overflow-y-auto break-words whitespace-pre-wrap font-mono text-xs leading-relaxed text-ink">
                      {sessionSummary.text || "(Résumé vide)"}
                    </pre>
                  </div>
                )}
              </div>
            </Card>
          </section>
        )}
      </div>
    </div>
  );
}
