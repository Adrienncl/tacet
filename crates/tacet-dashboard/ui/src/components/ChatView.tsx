import { useEffect, useRef, useState } from "react";
import {
  CheckCircle2,
  ChevronDown,
  Loader2,
  MessageSquarePlus,
  Send,
  ShieldAlert,
  Sparkles,
  Square,
  XCircle,
} from "lucide-react";
import type {
  AuthStatus,
  LiveEventView,
  PendingApproval,
  SessionDetailView,
  SessionListItemView,
  TeamAgent,
} from "../types";
import { MarkdownMessage } from "./MarkdownMessage";

const QUICK_PROMPTS = [
  {
    title: "Rédiger un email",
    prompt:
      "Aide-moi à rédiger un email clair, poli et concis pour faire un point d'avancement à un client.",
  },
  {
    title: "Organiser ma journée",
    prompt:
      "Aide-moi à structurer mes priorités de la journée en 3 blocs de travail efficaces.",
  },
  {
    title: "Résumer un sujet",
    prompt:
      "Explique-moi de façon simple et structurée un sujet complexe : demande-moi d'abord ce que je veux comprendre.",
  },
  {
    title: "Préparer une note",
    prompt:
      "Aide-moi à transformer des idées en vrac en une note claire avec plan et prochaines actions.",
  },
];

interface ChatViewProps {
  sessions: SessionListItemView[];
  selectedSessionId: string | null;
  sessionDetail: SessionDetailView | null;
  loadingSession: boolean;
  sending: boolean;
  liveEvents: LiveEventView[];
  approvals: PendingApproval[];
  agents: TeamAgent[];
  authStatus: AuthStatus;
  onSelectSession: (id: string) => void;
  onCreateSession: () => Promise<void>;
  onSendMessage: (prompt: string, agent?: string) => Promise<void>;
  onStopTurn: () => Promise<void>;
  onDecideApproval: (id: string, approve: boolean) => Promise<void>;
  onOpenSettings: () => void;
}

export function ChatView({
  sessions,
  selectedSessionId,
  sessionDetail,
  loadingSession,
  sending,
  liveEvents,
  approvals,
  agents,
  authStatus,
  onSelectSession,
  onCreateSession,
  onSendMessage,
  onStopTurn,
  onDecideApproval,
  onOpenSettings,
}: ChatViewProps) {
  const [draft, setDraft] = useState("");
  const [selectedAgent, setSelectedAgent] = useState("");
  const [decidingId, setDecidingId] = useState<string | null>(null);
  const [mobileSessionsOpen, setMobileSessionsOpen] = useState(false);
  const bottomRef = useRef<HTMLDivElement | null>(null);

  const visibleMessages = (sessionDetail?.messages ?? []).filter(
    (msg) => msg.role !== "system",
  );

  const activeSessionEvents = liveEvents
    .filter((ev) => !selectedSessionId || ev.session_id === selectedSessionId)
    .slice(0, 4);

  useEffect(() => {
    bottomRef.current?.scrollIntoView({ behavior: "smooth" });
  }, [visibleMessages.length, sending, approvals.length]);

  const handleSubmit = async (e?: React.FormEvent) => {
    e?.preventDefault();
    const trimmed = draft.trim();
    if (!trimmed || sending) return;
    setDraft("");
    await onSendMessage(trimmed, selectedAgent || undefined);
  };

  const handleKeyDown = (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    if (e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      void handleSubmit();
    }
  };

  const handleApproval = async (id: string, approve: boolean) => {
    setDecidingId(id);
    try {
      await onDecideApproval(id, approve);
    } finally {
      setDecidingId(null);
    }
  };

  return (
    <div className="flex h-full min-h-0">
      {/* Conversations list */}
      <aside className="hidden w-64 shrink-0 flex-col border-r border-zinc-800/80 bg-zinc-950/60 md:flex">
        <div className="flex items-center justify-between border-b border-zinc-800/80 px-4 py-3">
          <span className="text-xs font-semibold uppercase tracking-wider text-zinc-400">
            Discussions
          </span>
          <button
            type="button"
            onClick={() => void onCreateSession()}
            className="inline-flex items-center gap-1.5 rounded-lg bg-zinc-800 px-2.5 py-1.5 text-xs font-medium text-zinc-200 transition hover:bg-zinc-700 hover:text-white"
            title="Nouvelle discussion"
          >
            <MessageSquarePlus className="h-3.5 w-3.5" />
            <span>Nouveau</span>
          </button>
        </div>

        <div className="flex-1 space-y-1 overflow-y-auto p-2">
          {sessions.length === 0 ? (
            <p className="px-3 py-6 text-center text-xs text-zinc-500">
              Aucune discussion pour le moment.
            </p>
          ) : (
            sessions.map((s) => {
              const active = s.id === selectedSessionId;
              return (
                <button
                  key={s.id}
                  type="button"
                  onClick={() => onSelectSession(s.id)}
                  className={
                    active
                      ? "w-full rounded-xl bg-zinc-800/90 px-3 py-2.5 text-left transition"
                      : "w-full rounded-xl px-3 py-2.5 text-left text-zinc-400 transition hover:bg-zinc-900 hover:text-zinc-200"
                  }
                >
                  <div className="truncate text-sm font-medium text-zinc-100">
                    {s.id}
                  </div>
                  <div className="mt-0.5 flex items-center justify-between text-[11px] text-zinc-500">
                    <span>{s.message_count} msg</span>
                    <span className="truncate">{s.updated_at}</span>
                  </div>
                </button>
              );
            })
          )}
        </div>
      </aside>

      {/* Main chat stage */}
      <div className="flex min-h-0 min-w-0 flex-1 flex-col">
        {/* Mobile discussions bar */}
        <div className="border-b border-zinc-800/80 bg-zinc-950/80 px-4 py-2 md:hidden">
          <div className="flex items-center justify-between gap-2">
            <button
              type="button"
              onClick={() => setMobileSessionsOpen((prev) => !prev)}
              aria-expanded={mobileSessionsOpen}
              className="flex min-h-[40px] min-w-0 flex-1 items-center justify-between gap-2 rounded-xl border border-zinc-800 bg-zinc-900/80 px-3 py-1.5 text-left text-xs font-medium text-zinc-200"
            >
              <span className="truncate">
                {selectedSessionId ?? "Discussions"}
              </span>
              <ChevronDown
                className={
                  mobileSessionsOpen
                    ? "h-4 w-4 shrink-0 rotate-180 text-zinc-400 transition"
                    : "h-4 w-4 shrink-0 text-zinc-400 transition"
                }
              />
            </button>
            <button
              type="button"
              onClick={() => {
                setMobileSessionsOpen(false);
                void onCreateSession();
              }}
              className="inline-flex min-h-[40px] shrink-0 items-center gap-1.5 rounded-xl bg-zinc-800 px-3 py-1.5 text-xs font-medium text-zinc-100 transition active:bg-zinc-700"
              title="Nouvelle discussion"
            >
              <MessageSquarePlus className="h-4 w-4" />
              <span>Nouveau</span>
            </button>
          </div>
          {mobileSessionsOpen && (
            <div className="mt-2 max-h-56 space-y-1 overflow-y-auto rounded-xl border border-zinc-800 bg-zinc-900 p-1.5">
              {sessions.length === 0 ? (
                <p className="px-3 py-4 text-center text-xs text-zinc-500">
                  Aucune discussion pour le moment.
                </p>
              ) : (
                sessions.map((s) => {
                  const active = s.id === selectedSessionId;
                  return (
                    <button
                      key={s.id}
                      type="button"
                      onClick={() => {
                        onSelectSession(s.id);
                        setMobileSessionsOpen(false);
                      }}
                      className={
                        active
                          ? "flex min-h-[44px] w-full flex-col justify-center rounded-lg bg-zinc-800 px-3 py-2 text-left"
                          : "flex min-h-[44px] w-full flex-col justify-center rounded-lg px-3 py-2 text-left text-zinc-300 active:bg-zinc-800"
                      }
                    >
                      <span className="truncate text-xs font-medium text-zinc-100">
                        {s.id}
                      </span>
                      <span className="text-[11px] text-zinc-500">
                        {s.message_count} msg · {s.updated_at}
                      </span>
                    </button>
                  );
                })
              )}
            </div>
          )}
        </div>

        {/* Pending approvals strip */}
        {approvals.length > 0 && (
          <div className="border-b border-amber-500/30 bg-amber-500/10 px-6 py-3">
            <div className="mx-auto max-w-3xl space-y-2.5">
              <div className="flex items-center gap-2 text-xs font-semibold uppercase tracking-wider text-amber-300">
                <ShieldAlert className="h-4 w-4" />
                <span>
                  {approvals.length} action{approvals.length > 1 ? "s" : ""} en
                  attente de votre accord
                </span>
              </div>
              {approvals.map((item) => (
                <div
                  key={item.id}
                  className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-amber-500/25 bg-zinc-900/90 px-4 py-3"
                >
                  <div className="min-w-0 flex-1">
                    <div className="text-sm font-medium text-white">
                      {item.tool_name || item.tool || "Action demandée"}
                      {item.agent ? (
                        <span className="ml-2 text-xs font-normal text-zinc-400">
                          par {item.agent}
                        </span>
                      ) : null}
                    </div>
                    {(item.summary || item.arguments_preview) && (
                      <p className="mt-0.5 truncate text-xs text-zinc-400">
                        {item.summary || item.arguments_preview}
                      </p>
                    )}
                  </div>
                  <div className="flex items-center gap-2">
                    <button
                      type="button"
                      disabled={decidingId === item.id}
                      onClick={() => void handleApproval(item.id, false)}
                      className="inline-flex min-h-[40px] items-center gap-1.5 rounded-lg border border-zinc-700 bg-zinc-800 px-3.5 py-2 text-xs font-medium text-zinc-200 transition hover:bg-zinc-700 disabled:opacity-50 md:min-h-0 md:px-3 md:py-1.5"
                    >
                      <XCircle className="h-3.5 w-3.5 text-red-400" />
                      Refuser
                    </button>
                    <button
                      type="button"
                      disabled={decidingId === item.id}
                      onClick={() => void handleApproval(item.id, true)}
                      className="inline-flex min-h-[40px] items-center gap-1.5 rounded-lg bg-emerald-600 px-3.5 py-2 text-xs font-medium text-white transition hover:bg-emerald-500 disabled:opacity-50 md:min-h-0 md:px-3 md:py-1.5"
                    >
                      <CheckCircle2 className="h-3.5 w-3.5" />
                      Approuver
                    </button>
                  </div>
                </div>
              ))}
            </div>
          </div>
        )}

        {/* Messages area */}
        <div className="flex-1 overflow-y-auto px-4 py-6 sm:px-8">
          <div className="mx-auto max-w-3xl">
            {!authStatus.authenticated && (
              <div className="mb-6 flex flex-wrap items-center justify-between gap-3 rounded-2xl border border-zinc-800 bg-zinc-900/80 px-4 py-3 text-sm">
                <span className="text-zinc-300">
                  Connectez votre session (code d'appairage ou jeton) pour
                  envoyer des messages à votre assistant.
                </span>
                <button
                  type="button"
                  onClick={onOpenSettings}
                  className="rounded-xl bg-amber-500 px-3.5 py-1.5 text-xs font-semibold text-zinc-950 transition hover:bg-amber-400"
                >
                  Connecter
                </button>
              </div>
            )}

            {loadingSession ? (
              <div className="flex items-center justify-center py-20 text-zinc-400">
                <Loader2 className="mr-2 h-5 w-5 animate-spin" />
                <span>Chargement de la discussion…</span>
              </div>
            ) : visibleMessages.length === 0 ? (
              <div className="flex flex-col items-center justify-center py-14 text-center">
                <div className="mb-4 flex h-14 w-14 items-center justify-center rounded-2xl bg-amber-500/15 text-amber-400 ring-1 ring-amber-500/30">
                  <Sparkles className="h-7 w-7" />
                </div>
                <h2 className="text-2xl font-semibold tracking-tight text-white">
                  Comment puis-je vous aider aujourd'hui ?
                </h2>
                <p className="mt-2 max-w-md text-sm text-zinc-400">
                  Votre assistant personnel fonctionne avec vos abonnements,
                  garde votre mémoire et vous demande toujours votre accord
                  avant d'agir.
                </p>

                <div className="mt-8 grid w-full grid-cols-1 gap-3 sm:grid-cols-2">
                  {QUICK_PROMPTS.map((item) => (
                    <button
                      key={item.title}
                      type="button"
                      onClick={() => setDraft(item.prompt)}
                      className="rounded-2xl border border-zinc-800 bg-zinc-900/60 p-4 text-left transition hover:border-zinc-700 hover:bg-zinc-900"
                    >
                      <div className="text-sm font-medium text-zinc-100">
                        {item.title}
                      </div>
                      <div className="mt-1 line-clamp-2 text-xs text-zinc-400">
                        {item.prompt}
                      </div>
                    </button>
                  ))}
                </div>
              </div>
            ) : (
              <div className="space-y-6">
                {visibleMessages.map((msg) => {
                  const isUser = msg.role === "user";
                  return (
                    <div
                      key={`${msg.position}-${msg.created_at}`}
                      className={isUser ? "flex justify-end" : "flex justify-start"}
                    >
                      <div
                        className={
                          isUser
                            ? "max-w-[82%] rounded-2xl rounded-br-md bg-amber-500/15 px-4 py-3 text-[14.5px] leading-relaxed text-zinc-100 ring-1 ring-amber-500/25"
                            : "w-full rounded-2xl border border-zinc-800/80 bg-zinc-900/60 px-5 py-4"
                        }
                      >
                        {!isUser && (
                          <div className="mb-2 flex items-center justify-between text-xs text-zinc-500">
                            <span className="font-medium text-amber-400">
                              Tacet
                            </span>
                            <span>{msg.created_at}</span>
                          </div>
                        )}
                        {isUser ? (
                          <p className="whitespace-pre-wrap">{msg.content}</p>
                        ) : (
                          <MarkdownMessage content={msg.content} />
                        )}
                      </div>
                    </div>
                  );
                })}

                {sending && (
                  <div className="rounded-2xl border border-zinc-800 bg-zinc-900/70 px-5 py-4">
                    <div className="flex items-center gap-2 text-sm text-amber-300">
                      <Loader2 className="h-4 w-4 animate-spin" />
                      <span>Tacet réfléchit…</span>
                    </div>
                    {activeSessionEvents.length > 0 && (
                      <ul className="mt-2.5 space-y-1 text-xs text-zinc-400">
                        {activeSessionEvents.map((ev) => (
                          <li key={ev.cursor} className="truncate">
                            · {ev.event_label}
                            {ev.summary ? ` — ${ev.summary}` : ""}
                          </li>
                        ))}
                      </ul>
                    )}
                  </div>
                )}
              </div>
            )}
            <div ref={bottomRef} />
          </div>
        </div>

        {/* Composer */}
        <div className="border-t border-zinc-800/80 bg-zinc-950/90 px-4 py-4 sm:px-8">
          <form
            onSubmit={(e) => void handleSubmit(e)}
            className="mx-auto max-w-3xl"
          >
            <div className="rounded-2xl border border-zinc-800 bg-zinc-900/90 p-2.5 transition focus-within:border-amber-500/50">
              <textarea
                rows={2}
                value={draft}
                onChange={(e) => setDraft(e.target.value)}
                onKeyDown={handleKeyDown}
                placeholder="Écrivez un message à Tacet… (Entrée pour envoyer, Maj+Entrée pour un saut de ligne)"
                className="w-full resize-none bg-transparent px-2 py-1 text-sm text-zinc-100 placeholder-zinc-500 outline-none"
              />
              <div className="mt-2 flex items-center justify-between gap-2 px-1">
                <div className="flex items-center gap-2">
                  {agents.length > 0 && (
                    <select
                      aria-label="Choisir un assistant"
                      value={selectedAgent}
                      onChange={(e) => setSelectedAgent(e.target.value)}
                      className="rounded-lg border border-zinc-800 bg-zinc-950 px-2.5 py-1 text-xs text-zinc-300 outline-none focus:border-amber-500/50"
                    >
                      <option value="">Assistant par défaut</option>
                      {agents.map((a) => (
                        <option key={a.name} value={a.name}>
                          {a.name}
                          {a.model ? ` (${a.model})` : ""}
                        </option>
                      ))}
                    </select>
                  )}
                </div>

                <div className="flex items-center gap-2">
                  {sending ? (
                    <button
                      type="button"
                      onClick={() => void onStopTurn()}
                      className="inline-flex min-h-[40px] items-center gap-1.5 rounded-xl bg-red-600 px-4 py-2 text-xs font-semibold text-white transition hover:bg-red-500 md:min-h-0 md:px-3.5"
                    >
                      <Square className="h-3.5 w-3.5 fill-current" />
                      Arrêter
                    </button>
                  ) : (
                    <button
                      type="submit"
                      disabled={!draft.trim()}
                      className="inline-flex min-h-[40px] items-center gap-1.5 rounded-xl bg-amber-500 px-4 py-2 text-xs font-semibold text-zinc-950 transition hover:bg-amber-400 disabled:cursor-not-allowed disabled:opacity-40 md:min-h-0 md:px-3.5"
                    >
                      <Send className="h-3.5 w-3.5" />
                      Envoyer
                    </button>
                  )}
                </div>
              </div>
            </div>
          </form>
        </div>
      </div>
    </div>
  );
}
