import { useEffect, useRef, useState } from "react";
import {
  Bot,
  Brain,
  Check,
  CheckCircle2,
  Files,
  Pencil,
  Plus,
  Search,
  Settings,
  ShieldAlert,
  ShieldCheck,
  Trash2,
  X,
} from "lucide-react";
import type {
  PrimaryNavTarget,
  SessionListItemView,
  TeamAgent,
} from "../types";
import { botEverydayRole } from "../lib/botTemplates";
import { AgentAvatar } from "./AgentAvatar";
import { deriveBotAvatarState } from "../lib/botAvatar";
import { ConfirmModal } from "./ConfirmModal";
import { TacetMark } from "./NavRail";

const UNTITLED_SESSION_LABEL = "Nouvelle conversation";

function sessionDisplayLabel(session: SessionListItemView): string {
  return session.title?.trim() || UNTITLED_SESSION_LABEL;
}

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
  mobileOpen?: boolean;
  onCloseMobile?: () => void;
  onNavigate: (target: PrimaryNavTarget) => void;
  onSelectSession: (id: string) => void;
  onSelectAgent: (name: string) => void;
  onAddAgent: () => void;
  onCreateSession: () => void;
  onRenameSession?: (id: string, title: string) => Promise<void>;
  onDeleteSession?: (id: string) => Promise<void>;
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
  mobileOpen = false,
  onCloseMobile,
  onNavigate,
  onSelectSession,
  onSelectAgent,
  onAddAgent,
  onCreateSession,
  onRenameSession,
  onDeleteSession,
}: WorkspaceSidebarProps) {
  const [query, setQuery] = useState("");
  const [editingSessionId, setEditingSessionId] = useState<string | null>(null);
  const [editingTitle, setEditingTitle] = useState("");
  const [deleteTarget, setDeleteTarget] = useState<SessionListItemView | null>(
    null,
  );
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
      botEverydayRole(agent).toLowerCase().includes(normalized)
    );
  });
  const filteredSessions = sessions.filter((session) => {
    if (!normalized) return true;
    const title = session.title ?? "";
    return (
      session.id.toLowerCase().includes(normalized) ||
      title.toLowerCase().includes(normalized) ||
      sessionDisplayLabel(session).toLowerCase().includes(normalized)
    );
  });

  const statusLabel = emergencyStopped
    ? "Arrêt d'urgence actif"
    : connected
      ? "Privé · sur cet appareil"
      : "Hors ligne · Privé";

  const handleNavigate = (target: PrimaryNavTarget) => {
    onNavigate(target);
    onCloseMobile?.();
  };

  const handleSelectSession = (id: string) => {
    onSelectSession(id);
    onCloseMobile?.();
  };

  const handleSelectAgent = (name: string) => {
    onSelectAgent(name);
    onCloseMobile?.();
  };

  const handleAddAgent = () => {
    onAddAgent();
    onCloseMobile?.();
  };

  const handleCreateSession = () => {
    onCreateSession();
    onCloseMobile?.();
  };

  return (
    <>
      {mobileOpen && (
        <button
          type="button"
          aria-label="Fermer le menu"
          onClick={onCloseMobile}
          className="fixed inset-0 z-20 bg-black/35 backdrop-blur-[2px] md:hidden"
        />
      )}
      <aside
        aria-label="Espace de travail"
        className={
          mobileOpen
            ? "safe-top safe-bottom fixed inset-y-0 left-0 z-30 flex w-[272px] max-w-[85vw] shrink-0 flex-col gap-2.5 overflow-y-auto border-r border-border bg-surface-1 px-2.5 py-3 shadow-2xl md:static md:z-auto md:w-[240px] md:max-w-none md:shadow-none"
            : "hidden w-[240px] shrink-0 flex-col gap-2.5 overflow-y-auto border-r border-border bg-surface-1 px-2.5 py-3 md:flex"
        }
      >
        <div className="hidden items-center px-1.5 pt-0.5 pb-0.5 md:flex">
          <span className="text-[15px] font-semibold tracking-tight text-ink">
            Tacet
          </span>
        </div>
        <div className="flex items-center justify-between gap-2 px-1 pb-1 md:hidden">
          <div className="flex items-center gap-2">
            <div className="flex h-7 w-7 items-center justify-center rounded-[9px] bg-ink text-canvas">
              <TacetMark className="h-4 w-4" />
            </div>
            <span className="text-sm font-semibold tracking-tight text-ink">
              Tacet
            </span>
          </div>
          <button
            type="button"
            onClick={onCloseMobile}
            aria-label="Fermer le menu"
            className="rounded-md p-1 text-ink-secondary transition-colors hover:bg-surface-2 hover:text-ink"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

      <button
        type="button"
        onClick={handleCreateSession}
        className="flex w-full items-center gap-2 rounded-[10px] border border-border-subtle bg-surface-2 px-3 py-2 text-left text-[13px] font-medium text-ink transition-colors hover:border-border hover:bg-surface-3"
      >
        <Plus className="h-4 w-4 shrink-0 text-ink-secondary" />
        Nouvelle conversation
      </button>

      <div className="flex items-center gap-1.5 rounded-[9px] border border-transparent px-2 py-1.5 transition-colors focus-within:border-border focus-within:bg-canvas">
        <Search className="h-3.5 w-3.5 shrink-0 text-ink-muted" />
        <input
          ref={searchRef}
          type="search"
          value={query}
          onChange={(event) => setQuery(event.target.value)}
          aria-label="Rechercher un bot ou une session"
          placeholder="Rechercher"
          className="w-full min-w-0 border-none bg-transparent text-xs text-ink outline-none placeholder:text-ink-muted"
        />
        <kbd className="shrink-0 whitespace-nowrap rounded bg-surface-2 px-1 py-0.5 text-[9.5px] text-ink-secondary">
          ⌘K
        </kbd>
      </div>

      <section className="flex flex-col gap-0.5 md:hidden">
        <div className="px-1.5 pb-0.5 text-[10px] font-semibold tracking-[0.04em] text-ink-secondary uppercase">
          À suivre
        </div>
        <button
          type="button"
          onClick={() => handleNavigate("agents")}
          aria-current={section === "agents" ? "page" : undefined}
          className={
            section === "agents"
              ? "flex w-full items-center justify-between gap-2 rounded-[9px] bg-canvas px-1.5 py-1.5 text-left text-xs font-medium text-ink shadow-xs md:hidden"
              : "flex w-full items-center justify-between gap-2 rounded-[9px] px-1.5 py-1.5 text-left text-xs font-medium text-ink transition-colors hover:bg-canvas/60 md:hidden"
          }
        >
          <span className="flex min-w-0 items-center gap-2">
            <Bot className="h-[13px] w-[13px] shrink-0 text-accent" />
            <span className="truncate">Agents</span>
          </span>
          {agents.length > 0 && (
            <span className="tabular-nums inline-grid h-[17px] min-w-[17px] place-items-center rounded-full bg-surface-2 px-1.5 text-[10px] font-semibold text-ink-secondary">
              {agents.length}
            </span>
          )}
        </button>
        <button
          type="button"
          onClick={() => handleNavigate("tasks")}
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
          {openTasksCount > 0 && (
            <span className="tabular-nums inline-grid h-[17px] min-w-[17px] place-items-center rounded-full bg-warning px-1.5 text-[10px] font-semibold text-white">
              {openTasksCount}
            </span>
          )}
        </button>
        <button
          type="button"
          onClick={() => handleNavigate("files")}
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
          {filesCount > 0 && (
            <span className="tabular-nums inline-grid h-[17px] min-w-[17px] place-items-center rounded-full bg-surface-2 px-1.5 text-[10px] font-semibold text-ink-secondary">
              {filesCount}
            </span>
          )}
        </button>
        <button
          type="button"
          onClick={() => handleNavigate("memory")}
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
          {memoryCount > 0 && (
            <span className="tabular-nums inline-grid h-[17px] min-w-[17px] place-items-center rounded-full bg-surface-2 px-1.5 text-[10px] font-semibold text-ink-secondary">
              {memoryCount}
            </span>
          )}
        </button>
      </section>

      <section className="flex flex-col gap-0.5">
        <div className="flex items-center justify-between px-1.5 pb-0.5">
          <span className="text-[10px] font-semibold tracking-[0.04em] text-ink-secondary uppercase">
            Agents
          </span>
          <button
            type="button"
            onClick={handleAddAgent}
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
                  onClick={() => handleSelectAgent(agent.name)}
                  title={agent.description || botEverydayRole(agent)}
                  className={
                    active
                      ? "flex w-full items-center gap-2 rounded-[9px] bg-canvas px-1.5 py-1.5 text-left shadow-xs"
                      : "flex w-full items-center gap-2 rounded-[9px] px-1.5 py-1.5 text-left transition-colors hover:bg-canvas/60"
                  }
                >
                  <AgentAvatar
                    name={agent.name}
                    memoryScope={agent.memory_scope}
                    avatar={agent.avatar}
                    state={deriveBotAvatarState({
                      agentStatus: agent.status,
                      emergencyStopped,
                    })}
                    size="sm"
                  />
                  <span className="min-w-0">
                    <span className="block truncate text-xs font-medium text-ink">
                      {agent.name}
                    </span>
                    <span className="block truncate text-[10px] text-ink-secondary">
                      {botEverydayRole(agent)}
                    </span>
                  </span>
                </button>
              );
            })
          )}
        </div>
      </section>

      <section className="flex flex-col gap-0.5">
        <div className="px-1.5 pb-0.5">
          <span className="text-[10px] font-semibold tracking-[0.04em] text-ink-secondary uppercase">
            Conversations
          </span>
        </div>
        <div className="space-y-0.5">
          {filteredSessions.length === 0 ? (
            <p className="px-1.5 py-1 text-[11px] text-ink-secondary">
              {normalized
                ? "Aucune conversation trouvée."
                : "Aucune conversation."}
            </p>
          ) : (
            filteredSessions.map((session) => {
              const active =
                section === "chat" && selectedSessionId === session.id;
              const displayLabel = sessionDisplayLabel(session);
              const isEditing = editingSessionId === session.id;
              if (isEditing) {
                const submitRename = () => {
                  const trimmed = editingTitle.trim();
                  setEditingSessionId(null);
                  if (trimmed && trimmed !== (session.title?.trim() || "")) {
                    void onRenameSession?.(session.id, trimmed);
                  }
                };
                return (
                  <form
                    key={session.id}
                    onSubmit={(event) => {
                      event.preventDefault();
                      submitRename();
                    }}
                    className="flex items-center gap-1 rounded-[9px] border border-accent bg-canvas px-1.5 py-1"
                  >
                    <input
                      type="text"
                      value={editingTitle}
                      onChange={(event) => setEditingTitle(event.target.value)}
                      onKeyDown={(event) => {
                        if (event.key === "Escape") {
                          setEditingSessionId(null);
                        }
                      }}
                      autoFocus
                      maxLength={120}
                      aria-label="Nouveau titre de la session"
                      className="min-w-0 flex-1 bg-transparent text-xs text-ink outline-none"
                    />
                    <button
                      type="submit"
                      aria-label="Valider le titre"
                      className="rounded p-0.5 text-accent hover:bg-surface-2"
                    >
                      <Check className="h-3 w-3" />
                    </button>
                    <button
                      type="button"
                      onClick={() => setEditingSessionId(null)}
                      aria-label="Annuler le renommage"
                      className="rounded p-0.5 text-ink-secondary hover:bg-surface-2 hover:text-ink"
                    >
                      <X className="h-3 w-3" />
                    </button>
                  </form>
                );
              }
              return (
                <div
                  key={session.id}
                  className={
                    active
                      ? "group flex w-full items-center gap-1 rounded-[9px] bg-canvas px-1.5 py-1.5 text-xs font-medium text-ink shadow-xs"
                      : "group flex w-full items-center gap-1 rounded-[9px] px-1.5 py-1.5 text-xs font-medium text-ink transition-colors hover:bg-canvas/60"
                  }
                >
                  <button
                    type="button"
                    onClick={() => handleSelectSession(session.id)}
                    title={displayLabel}
                    className="flex min-w-0 flex-1 items-center gap-1.5 text-left"
                  >
                    <span className="shrink-0 font-semibold text-ink-secondary">
                      #
                    </span>
                    <span className="truncate">{displayLabel}</span>
                  </button>
                  {onRenameSession && (
                    <button
                      type="button"
                      onClick={(event) => {
                        event.stopPropagation();
                        setEditingSessionId(session.id);
                        setEditingTitle(session.title?.trim() || "");
                      }}
                      aria-label={`Renommer ${displayLabel}`}
                      title="Renommer la session"
                      className="shrink-0 rounded p-0.5 text-ink-secondary opacity-0 transition-opacity hover:bg-surface-2 hover:text-ink focus:opacity-100 group-hover:opacity-100"
                    >
                      <Pencil className="h-3 w-3" />
                    </button>
                  )}
                  {onDeleteSession && (
                    <button
                      type="button"
                      onClick={(event) => {
                        event.stopPropagation();
                        setDeleteTarget(session);
                      }}
                      aria-label={`Supprimer ${displayLabel}`}
                      title="Supprimer la session"
                      className="shrink-0 rounded p-0.5 text-ink-secondary opacity-0 transition-opacity hover:bg-danger-soft hover:text-danger focus:opacity-100 group-hover:opacity-100"
                    >
                      <Trash2 className="h-3 w-3" />
                    </button>
                  )}
                </div>
              );
            })
          )}
        </div>
      </section>

      <div className="mt-auto flex flex-col gap-1.5 border-t border-border pt-2">
        <button
          type="button"
          onClick={() => handleNavigate("settings")}
          aria-current={section === "settings" ? "page" : undefined}
          className={
            section === "settings"
              ? "flex w-full items-center gap-2 rounded-[9px] bg-canvas px-1.5 py-1.5 text-left text-xs font-medium text-ink shadow-xs md:hidden"
              : "flex w-full items-center gap-2 rounded-[9px] px-1.5 py-1.5 text-left text-xs font-medium text-ink transition-colors hover:bg-canvas/60 md:hidden"
          }
        >
          <Settings className="h-[13px] w-[13px] shrink-0 text-ink-secondary" />
          <span className="truncate">Réglages</span>
        </button>
        <div className="flex items-center gap-1.5 px-1.5 text-[11px] text-ink-muted">
          {emergencyStopped ? (
            <ShieldAlert className="h-3.5 w-3.5 shrink-0 text-danger" />
          ) : connected ? (
            <ShieldCheck className="h-3.5 w-3.5 shrink-0" />
          ) : (
            <ShieldAlert className="h-3.5 w-3.5 shrink-0 text-warning" />
          )}
          <span className="truncate">{statusLabel}</span>
        </div>
      </div>
    </aside>
      <ConfirmModal
        open={deleteTarget !== null}
        title="Supprimer cette session ?"
        description={
          deleteTarget
            ? `La session « ${sessionDisplayLabel(deleteTarget)} » et tout son historique de messages seront définitivement supprimés.`
            : ""
        }
        confirmLabel="Supprimer"
        danger
        onCancel={() => setDeleteTarget(null)}
        onConfirm={() => {
          const target = deleteTarget;
          setDeleteTarget(null);
          if (target) {
            void onDeleteSession?.(target.id);
          }
        }}
      />
    </>
  );
}
