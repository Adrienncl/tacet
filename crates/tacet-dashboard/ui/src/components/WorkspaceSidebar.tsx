import { useEffect, useRef, useState } from "react";
import { Brain, CheckCircle2, Files, Plus, Search } from "lucide-react";
import type {
  PrimaryNavTarget,
  SessionListItemView,
  TeamAgent,
} from "../types";
import { agentGradient, agentInitials, agentRoleLabel } from "../lib/agents";

type SidebarTarget = Exclude<PrimaryNavTarget, "agents">;

interface WorkspaceSidebarProps {
  section: PrimaryNavTarget;
  sessions: SessionListItemView[];
  selectedSessionId: string | null;
  selectedAgent: string;
  agents: TeamAgent[];
  openTasksCount: number;
  memoryCount: number;
  filesCount: number;
  connected: boolean;
  emergencyStopped: boolean;
  onNavigate: (target: SidebarTarget) => void;
  onSelectSession: (id: string) => void;
  onSelectAgent: (name: string) => void;
  onAddAgent: () => void;
  onCreateSession: () => void;
}

export function WorkspaceSidebar({
  section,
  sessions,
  selectedSessionId,
  selectedAgent,
  agents,
  openTasksCount,
  memoryCount,
  filesCount,
  connected,
  emergencyStopped,
  onNavigate,
  onSelectSession,
  onSelectAgent,
  onAddAgent,
  onCreateSession,
}: WorkspaceSidebarProps) {
  const [query, setQuery] = useState("");
  const searchRef = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (
        (event.metaKey || event.ctrlKey) &&
        event.key.toLowerCase() === "k"
      ) {
        event.preventDefault();
        searchRef.current?.focus();
        searchRef.current?.select();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

  const normalized = query.trim().toLowerCase();
  const filteredAgents = agents.filter((agent) => {
    if (!normalized) return true;
    return (
      agent.name.toLowerCase().includes(normalized) ||
      (agent.role ?? "").toLowerCase().includes(normalized) ||
      (agent.description ?? "").toLowerCase().includes(normalized) ||
      agentRoleLabel(agent.role).toLowerCase().includes(normalized)
    );
  });
  const filteredSessions = sessions.filter((session) => {
    if (!normalized) return true;
    return session.id.toLowerCase().includes(normalized);
  });

  const statusDot = emergencyStopped
    ? "bg-danger"
    : connected
      ? "bg-success"
      : "bg-warning";
  const statusLabel = emergencyStopped
    ? "Arrêt d'urgence actif"
    : connected
      ? "Privé · Sur cet appareil"
      : "Hors ligne · Privé";

  return (
    <aside
      aria-label="Espace de travail"
      className="hidden w-[212px] shrink-0 flex-col gap-2.5 overflow-y-auto border-r border-border bg-surface-1 px-2.5 py-3 md:flex"
    >
      <div className="flex items-center gap-1.5 rounded-[9px] border border-border bg-canvas px-2 py-1.5 transition-colors focus-within:border-accent">
        <Search className="h-3 w-3 shrink-0 text-ink-secondary" />
        <input
          ref={searchRef}
          type="search"
          value={query}
          onChange={(event) => setQuery(event.target.value)}
          aria-label="Rechercher un bot ou une session"
          placeholder="Rechercher…"
          className="w-full min-w-0 border-none bg-transparent text-[11.5px] text-ink outline-none placeholder:text-ink-secondary"
        />
        <kbd className="shrink-0 whitespace-nowrap rounded bg-surface-2 px-1 py-0.5 text-[9.5px] text-ink-secondary">
          ⌘K
        </kbd>
      </div>

      <section className="flex flex-col gap-0.5">
        <div className="px-1.5 pb-0.5 text-[10px] font-semibold tracking-[0.04em] text-ink-secondary uppercase">
          À suivre
        </div>
        <button
          type="button"
          onClick={() => onNavigate("tasks")}
          aria-current={section === "tasks" ? "page" : undefined}
          className={
            section === "tasks"
              ? "flex w-full items-center justify-between gap-2 rounded-[9px] bg-canvas px-1.5 py-1.5 text-left text-xs font-medium text-ink shadow-xs"
              : "flex w-full items-center justify-between gap-2 rounded-[9px] px-1.5 py-1.5 text-left text-xs font-medium text-ink transition-colors hover:bg-canvas/60"
          }
        >
          <span className="flex min-w-0 items-center gap-2">
            <CheckCircle2 className="h-[13px] w-[13px] shrink-0 text-accent" />
            <span className="truncate">Mes tâches</span>
          </span>
          <span
            className={
              openTasksCount > 0
                ? "tabular-nums inline-grid h-[17px] min-w-[17px] place-items-center rounded-full bg-warning px-1.5 text-[10px] font-semibold text-white"
                : "tabular-nums inline-grid h-[17px] min-w-[17px] place-items-center rounded-full bg-surface-2 px-1.5 text-[10px] font-semibold text-ink-secondary"
            }
          >
            {openTasksCount}
          </span>
        </button>
        <button
          type="button"
          onClick={() => onNavigate("files")}
          aria-current={section === "files" ? "page" : undefined}
          className={
            section === "files"
              ? "flex w-full items-center justify-between gap-2 rounded-[9px] bg-canvas px-1.5 py-1.5 text-left text-xs font-medium text-ink shadow-xs"
              : "flex w-full items-center justify-between gap-2 rounded-[9px] px-1.5 py-1.5 text-left text-xs font-medium text-ink transition-colors hover:bg-canvas/60"
          }
        >
          <span className="flex min-w-0 items-center gap-2">
            <Files className="h-[13px] w-[13px] shrink-0 text-accent" />
            <span className="truncate">Fichiers</span>
          </span>
          <span className="tabular-nums inline-grid h-[17px] min-w-[17px] place-items-center rounded-full bg-surface-2 px-1.5 text-[10px] font-semibold text-ink-secondary">
            {filesCount}
          </span>
        </button>
        <button
          type="button"
          onClick={() => onNavigate("memory")}
          aria-current={section === "memory" ? "page" : undefined}
          className={
            section === "memory"
              ? "flex w-full items-center justify-between gap-2 rounded-[9px] bg-canvas px-1.5 py-1.5 text-left text-xs font-medium text-ink shadow-xs"
              : "flex w-full items-center justify-between gap-2 rounded-[9px] px-1.5 py-1.5 text-left text-xs font-medium text-ink transition-colors hover:bg-canvas/60"
          }
        >
          <span className="flex min-w-0 items-center gap-2">
            <Brain className="h-[13px] w-[13px] shrink-0 text-ink-secondary" />
            <span className="truncate">Mémoire &amp; outils</span>
          </span>
          <span className="tabular-nums inline-grid h-[17px] min-w-[17px] place-items-center rounded-full bg-surface-2 px-1.5 text-[10px] font-semibold text-ink-secondary">
            {memoryCount}
          </span>
        </button>
      </section>

      <section className="flex flex-col gap-0.5">
        <div className="flex items-center justify-between px-1.5 pb-0.5">
          <span className="text-[10px] font-semibold tracking-[0.04em] text-ink-secondary uppercase">
            Bots IA
          </span>
          <button
            type="button"
            onClick={onAddAgent}
            title="Nouveau bot"
            aria-label="Nouveau bot"
            className="rounded-md px-1 text-ink-secondary transition-colors hover:bg-surface-2 hover:text-ink"
          >
            <Plus className="h-3.5 w-3.5" />
          </button>
        </div>
        <div className="space-y-0.5">
          {filteredAgents.length === 0 ? (
            <p className="px-1.5 py-1 text-[11px] text-ink-secondary">
              {normalized ? "Aucun bot trouvé." : "Aucun bot configuré."}
            </p>
          ) : (
            filteredAgents.map((agent) => {
              const active =
                section === "chat" && selectedAgent === agent.name;
              return (
                <button
                  key={agent.name}
                  type="button"
                  onClick={() => onSelectAgent(agent.name)}
                  title={agent.description || agentRoleLabel(agent.role)}
                  className={
                    active
                      ? "flex w-full items-center gap-2 rounded-[9px] bg-canvas px-1.5 py-1.5 text-left shadow-xs"
                      : "flex w-full items-center gap-2 rounded-[9px] px-1.5 py-1.5 text-left transition-colors hover:bg-canvas/60"
                  }
                >
                  <span
                    className="grid h-6 w-6 shrink-0 place-items-center rounded-[7px] text-[10px] font-semibold text-white"
                    style={{ background: agentGradient(agent.name) }}
                  >
                    {agentInitials(agent.name)}
                  </span>
                  <span className="min-w-0">
                    <span className="block truncate text-xs font-medium text-ink">
                      {agent.name}
                    </span>
                    <span className="block truncate text-[10px] text-ink-secondary">
                      {agentRoleLabel(agent.role)}
                    </span>
                  </span>
                </button>
              );
            })
          )}
        </div>
      </section>

      <section className="flex flex-col gap-0.5">
        <div className="flex items-center justify-between px-1.5 pb-0.5">
          <span className="text-[10px] font-semibold tracking-[0.04em] text-ink-secondary uppercase">
            Espaces
          </span>
          <button
            type="button"
            onClick={onCreateSession}
            title="Nouvelle session"
            aria-label="Nouvelle session"
            className="rounded-md px-1 text-ink-secondary transition-colors hover:bg-surface-2 hover:text-ink"
          >
            <Plus className="h-3.5 w-3.5" />
          </button>
        </div>
        <div className="space-y-0.5">
          {filteredSessions.length === 0 ? (
            <p className="px-1.5 py-1 text-[11px] text-ink-secondary">
              {normalized ? "Aucun espace trouvé." : "Aucune session."}
            </p>
          ) : (
            filteredSessions.map((session) => {
              const active =
                section === "chat" && selectedSessionId === session.id;
              return (
                <button
                  key={session.id}
                  type="button"
                  onClick={() => onSelectSession(session.id)}
                  className={
                    active
                      ? "flex w-full items-center gap-1.5 rounded-[9px] bg-canvas px-1.5 py-1.5 text-left text-xs font-medium text-ink shadow-xs"
                      : "flex w-full items-center gap-1.5 rounded-[9px] px-1.5 py-1.5 text-left text-xs font-medium text-ink transition-colors hover:bg-canvas/60"
                  }
                >
                  <span className="shrink-0 font-semibold text-ink-secondary">
                    #
                  </span>
                  <span className="truncate">{session.id}</span>
                </button>
              );
            })
          )}
        </div>
      </section>

      <div className="mt-auto flex items-center gap-1.5 border-t border-border px-1.5 pt-2 text-[10px] text-ink-secondary">
        <span
          aria-hidden="true"
          className={`h-1.5 w-1.5 shrink-0 rounded-full ${statusDot}`}
        />
        <span className="truncate">{statusLabel}</span>
      </div>
    </aside>
  );
}
