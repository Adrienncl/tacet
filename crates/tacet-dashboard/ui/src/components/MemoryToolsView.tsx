import { useState } from "react";
import {
  Brain,
  CheckCircle2,
  Cpu,
  Globe,
  Mail,
  Pencil,
  Plus,
  RefreshCw,
  Search,
  Trash2,
} from "lucide-react";
import type { DriverInfo, MemoryEntry } from "../types";

interface MemoryToolsViewProps {
  entries: MemoryEntry[];
  drivers: DriverInfo[];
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
}

const CATEGORY_LABELS: Record<string, string> = {
  fact: "Préférence / Fait",
  lesson: "Leçon",
  rule: "Règle",
};

export function MemoryToolsView({
  entries,
  drivers,
  onRefresh,
  onSearch,
  onCreateMemory,
  onUpdateMemory,
  onDeleteMemory,
}: MemoryToolsViewProps) {
  const [query, setQuery] = useState("");
  const [filterCat, setFilterCat] = useState("");
  const [editingId, setEditingId] = useState<number | null>(null);
  const [category, setCategory] = useState("fact");
  const [content, setContent] = useState("");
  const [source, setSource] = useState("utilisateur");
  const [saving, setSaving] = useState(false);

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
  };

  return (
    <div className="h-full overflow-y-auto px-6 py-6 sm:px-10">
      <div className="mx-auto max-w-4xl space-y-8">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div>
            <h1 className="text-xl font-semibold text-white">
              Mémoire &amp; Outils
            </h1>
            <p className="mt-1 text-sm text-zinc-400">
              Gérez ce que Tacet retient de vous et consultez vos abonnements et
              connecteurs actifs.
            </p>
          </div>
          <button
            type="button"
            onClick={() => void onRefresh()}
            className="inline-flex items-center gap-1.5 rounded-xl border border-zinc-800 bg-zinc-900 px-3.5 py-2 text-xs font-medium text-zinc-200 transition hover:bg-zinc-800"
          >
            <RefreshCw className="h-3.5 w-3.5" />
            Actualiser
          </button>
        </div>

        {/* Subscriptions / Drivers */}
        <section className="space-y-3">
          <div className="flex items-center gap-2 text-sm font-semibold text-zinc-200">
            <Cpu className="h-4 w-4 text-amber-400" />
            <span>Vos abonnements IA détectés</span>
          </div>
          {drivers.length === 0 ? (
            <div className="rounded-2xl border border-zinc-800 bg-zinc-900/50 p-4 text-sm text-zinc-400">
              Aucun abonnement détecté pour l'instant. Connectez le daemon pour
              voir Claude, Gemini, ChatGPT ou OpenCode.
            </div>
          ) : (
            <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
              {drivers.map((drv, idx) => {
                const name = drv.name || drv.id || `Driver ${idx + 1}`;
                const active = Boolean(drv.authenticated ?? drv.available);
                return (
                  <div
                    key={name}
                    className="rounded-2xl border border-zinc-800 bg-zinc-900/70 p-4"
                  >
                    <div className="flex items-center justify-between gap-2">
                      <span className="font-medium capitalize text-white">
                        {name}
                      </span>
                      <span
                        className={
                          active
                            ? "inline-flex items-center gap-1 rounded-full bg-emerald-500/15 px-2.5 py-0.5 text-xs font-medium text-emerald-300"
                            : "rounded-full bg-zinc-800 px-2.5 py-0.5 text-xs text-zinc-400"
                        }
                      >
                        {active && <CheckCircle2 className="h-3 w-3" />}
                        {active ? "Connecté" : "Non connecté"}
                      </span>
                    </div>
                    {(drv.quota_summary || drv.status || drv.detail) && (
                      <p className="mt-1.5 text-xs text-zinc-400">
                        {drv.quota_summary || drv.status || drv.detail}
                      </p>
                    )}
                  </div>
                );
              })}
            </div>
          )}
        </section>

        {/* Everyday connectors overview */}
        <section className="space-y-3">
          <div className="flex items-center gap-2 text-sm font-semibold text-zinc-200">
            <Globe className="h-4 w-4 text-amber-400" />
            <span>Capacités &amp; Connecteurs du quotidien</span>
          </div>
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
            <div className="rounded-2xl border border-zinc-800 bg-zinc-900/50 p-4">
              <div className="flex items-center justify-between">
                <span className="text-sm font-medium text-zinc-100">
                  Recherche &amp; Web
                </span>
                <span className="rounded-full bg-emerald-500/15 px-2 py-0.5 text-[11px] text-emerald-300">
                  Actif
                </span>
              </div>
              <p className="mt-1.5 text-xs text-zinc-400">
                Lecture de pages web filtrées et résumées localement.
              </p>
            </div>
            <div className="rounded-2xl border border-zinc-800 bg-zinc-900/50 p-4">
              <div className="flex items-center justify-between">
                <span className="text-sm font-medium text-zinc-100">
                  Connecteurs MCP
                </span>
                <span className="rounded-full bg-emerald-500/15 px-2 py-0.5 text-[11px] text-emerald-300">
                  Prêt
                </span>
              </div>
              <p className="mt-1.5 text-xs text-zinc-400">
                Branchez vos outils externes en sandbox sans exposer vos
                données.
              </p>
            </div>
            <div className="rounded-2xl border border-dashed border-zinc-800 bg-zinc-900/30 p-4">
              <div className="flex items-center justify-between">
                <span className="inline-flex items-center gap-1.5 text-sm font-medium text-zinc-200">
                  <Mail className="h-3.5 w-3.5 text-amber-400" />
                  Mail &amp; Agenda
                </span>
                <span className="rounded-full bg-amber-500/15 px-2 py-0.5 text-[11px] text-amber-300">
                  Bientôt
                </span>
              </div>
              <p className="mt-1.5 text-xs text-zinc-400">
                Tri, résumés et réponses préparées avec validation en 1 clic.
              </p>
            </div>
          </div>
        </section>

        {/* Personal Memory */}
        <section className="space-y-4">
          <div className="flex items-center gap-2 text-sm font-semibold text-zinc-200">
            <Brain className="h-4 w-4 text-amber-400" />
            <span>Ma Mémoire personnelle</span>
          </div>

          <form
            onSubmit={(e) => void handleSave(e)}
            className="rounded-2xl border border-zinc-800 bg-zinc-900/70 p-5 space-y-3"
          >
            <div className="flex flex-wrap items-center gap-3">
              <select
                aria-label="Catégorie"
                value={category}
                onChange={(e) => setCategory(e.target.value)}
                className="rounded-xl border border-zinc-800 bg-zinc-950 px-3 py-2 text-xs text-zinc-200 outline-none focus:border-amber-500/50"
              >
                <option value="fact">Préférence / Fait</option>
                <option value="rule">Règle</option>
                <option value="lesson">Leçon</option>
              </select>
              <input
                type="text"
                value={source}
                onChange={(e) => setSource(e.target.value)}
                placeholder="Origine (ex. préférence perso)"
                className="flex-1 rounded-xl border border-zinc-800 bg-zinc-950 px-3 py-2 text-xs text-zinc-200 placeholder-zinc-500 outline-none focus:border-amber-500/50"
              />
            </div>

            <textarea
              rows={2}
              value={content}
              onChange={(e) => setContent(e.target.value)}
              placeholder="Ex. Réponds toujours en français, de manière concise et directe."
              className="w-full resize-none rounded-xl border border-zinc-800 bg-zinc-950 px-3.5 py-2.5 text-sm text-zinc-100 placeholder-zinc-500 outline-none focus:border-amber-500/50"
            />

            <div className="flex items-center justify-end gap-2">
              {editingId !== null && (
                <button
                  type="button"
                  onClick={() => {
                    setEditingId(null);
                    setContent("");
                  }}
                  className="rounded-xl border border-zinc-700 bg-zinc-800 px-3.5 py-2 text-xs font-medium text-zinc-200 hover:bg-zinc-700"
                >
                  Annuler
                </button>
              )}
              <button
                type="submit"
                disabled={!content.trim() || saving}
                className="inline-flex items-center gap-1.5 rounded-xl bg-amber-500 px-4 py-2 text-xs font-semibold text-zinc-950 transition hover:bg-amber-400 disabled:opacity-40"
              >
                <Plus className="h-3.5 w-3.5" />
                {editingId !== null ? "Mettre à jour" : "Mémoriser"}
              </button>
            </div>
          </form>

          {/* Filter bar */}
          <form
            onSubmit={(e) => {
              e.preventDefault();
              void onSearch(query, filterCat);
            }}
            className="flex flex-wrap items-center gap-2"
          >
            <div className="relative flex-1">
              <Search className="pointer-events-none absolute top-2.5 left-3 h-4 w-4 text-zinc-500" />
              <input
                type="text"
                value={query}
                onChange={(e) => setQuery(e.target.value)}
                placeholder="Rechercher dans ma mémoire…"
                className="w-full rounded-xl border border-zinc-800 bg-zinc-900 py-2 pr-3 pl-9 text-sm text-zinc-100 placeholder-zinc-500 outline-none focus:border-amber-500/50"
              />
            </div>
            <select
              aria-label="Filtrer par catégorie"
              value={filterCat}
              onChange={(e) => {
                setFilterCat(e.target.value);
                void onSearch(query, e.target.value);
              }}
              className="rounded-xl border border-zinc-800 bg-zinc-900 px-3 py-2 text-sm text-zinc-200 outline-none"
            >
              <option value="">Toutes</option>
              <option value="fact">Préférences / Faits</option>
              <option value="rule">Règles</option>
              <option value="lesson">Leçons</option>
            </select>
            <button
              type="submit"
              className="rounded-xl border border-zinc-800 bg-zinc-800 px-3.5 py-2 text-xs font-medium text-zinc-200 hover:bg-zinc-700"
            >
              Filtrer
            </button>
          </form>

          {/* Entries list */}
          {entries.length === 0 ? (
            <div className="rounded-2xl border border-zinc-800 bg-zinc-900/40 p-6 text-center text-sm text-zinc-500">
              Aucune information enregistrée pour le moment.
            </div>
          ) : (
            <div className="space-y-2.5">
              {entries.map((entry) => (
                <div
                  key={entry.id}
                  className="flex items-start justify-between gap-4 rounded-2xl border border-zinc-800 bg-zinc-900/60 p-4"
                >
                  <div className="min-w-0 flex-1 space-y-1">
                    <div className="flex items-center gap-2 text-xs">
                      <span className="rounded-full bg-amber-500/15 px-2 py-0.5 font-medium text-amber-300">
                        {CATEGORY_LABELS[entry.category] ?? entry.category}
                      </span>
                      {entry.source && (
                        <span className="text-zinc-500">{entry.source}</span>
                      )}
                    </div>
                    <p className="text-sm text-zinc-100 whitespace-pre-wrap">
                      {entry.content}
                    </p>
                  </div>
                  <div className="flex shrink-0 items-center gap-1">
                    <button
                      type="button"
                      onClick={() => startEdit(entry)}
                      title="Modifier"
                      className="rounded-lg p-2 text-zinc-400 transition hover:bg-zinc-800 hover:text-white"
                    >
                      <Pencil className="h-4 w-4" />
                    </button>
                    <button
                      type="button"
                      onClick={() => void onDeleteMemory(entry.id)}
                      title="Supprimer"
                      className="rounded-lg p-2 text-zinc-400 transition hover:bg-red-500/15 hover:text-red-400"
                    >
                      <Trash2 className="h-4 w-4" />
                    </button>
                  </div>
                </div>
              ))}
            </div>
          )}
        </section>
      </div>
    </div>
  );
}
