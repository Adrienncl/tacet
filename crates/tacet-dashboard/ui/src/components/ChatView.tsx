import { useEffect, useRef, useState } from "react";
import {
  ArrowRight,
  ArrowUp,
  AtSign,
  BookOpen,
  CalendarDays,
  ChevronDown,
  FilePenLine,
  FileText,
  Image as ImageIcon,
  Mail,
  Paperclip,
  ShieldAlert,
  Square,
  X,
} from "lucide-react";
import type {
  AuthStatus,
  HandoffView,
  LiveEventView,
  PendingApproval,
  SessionDetailView,
  TaskItem,
  TeamAgent,
  TurnAttachment,
} from "../types";
import { isLocalAuthMode, isRemoteAuthRequired } from "../lib/auth";
import { agentRoleLabel } from "../lib/agents";
import { formatMessageTime } from "../lib/time";

const MAX_ATTACHMENTS = 4;
const MAX_ATTACHMENT_BYTES = 16 * 1024;
const MAX_TOTAL_ATTACHMENT_BYTES = 32 * 1024;

const TEXT_ATTACHMENT_MIMES = new Set([
  "text/plain",
  "text/markdown",
  "text/csv",
  "application/json",
  "application/x-ndjson",
  "text/xml",
  "application/xml",
  "application/yaml",
  "text/yaml",
  "application/toml",
]);

const DOCUMENT_ATTACHMENT_MIMES = new Set([
  "application/pdf",
  "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
  "application/msword",
  "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
  "application/vnd.ms-excel",
]);

const IMAGE_ATTACHMENT_MIMES = new Set([
  "image/png",
  "image/jpeg",
  "image/webp",
  "image/gif",
]);

function inferAttachmentMime(file: File): string {
  const declared = file.type.split(";")[0]?.trim().toLowerCase() ?? "";
  if (
    TEXT_ATTACHMENT_MIMES.has(declared) ||
    DOCUMENT_ATTACHMENT_MIMES.has(declared) ||
    IMAGE_ATTACHMENT_MIMES.has(declared)
  ) {
    return declared;
  }
  const lower = file.name.toLowerCase();
  if (lower.endsWith(".md") || lower.endsWith(".markdown")) return "text/markdown";
  if (lower.endsWith(".txt") || lower.endsWith(".log")) return "text/plain";
  if (lower.endsWith(".csv")) return "text/csv";
  if (lower.endsWith(".json")) return "application/json";
  if (lower.endsWith(".ndjson")) return "application/x-ndjson";
  if (lower.endsWith(".xml")) return "application/xml";
  if (lower.endsWith(".yaml") || lower.endsWith(".yml")) return "application/yaml";
  if (lower.endsWith(".toml")) return "application/toml";
  if (lower.endsWith(".pdf")) return "application/pdf";
  if (lower.endsWith(".png")) return "image/png";
  if (lower.endsWith(".jpg") || lower.endsWith(".jpeg")) return "image/jpeg";
  if (lower.endsWith(".webp")) return "image/webp";
  if (lower.endsWith(".gif")) return "image/gif";
  return declared;
}

function sanitizeAttachmentName(name: string): string {
  const segment = name.split(/[/\\]/).pop() ?? "";
  return segment.replace(/[\u0000-\u001f\u007f]/g, "").trim().slice(0, 128);
}

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} o`;
  return `${(bytes / 1024).toFixed(1)} Ko`;
}
import { baseName, extractFileReferences } from "../lib/files";
import {
  computeTurnProgress,
  deriveWorkflowSteps,
  isTerminalTaskStatus,
} from "../lib/workflow";
import { MarkdownMessage } from "./MarkdownMessage";
import { AgentAvatar } from "./AgentAvatar";
import {
  deriveBotAvatarState,
  hasPendingApprovalForSession,
} from "../lib/botAvatar";
import { BrowserPanel } from "./BrowserPanel";
import { InlineApprovalCard } from "./chat/InlineApprovalCard";
import { InlineFileCard } from "./chat/InlineFileCard";
import { InlineProgressCard } from "./chat/InlineProgressCard";
import { WorkflowStepper } from "./chat/WorkflowStepper";
import { Badge, Button, LoadingState, Select } from "./ui";

const QUICK_PROMPTS = [
  {
    title: "Rédiger un email",
    icon: Mail,
    prompt:
      "Aide-moi à rédiger un email clair, poli et concis pour faire un point d'avancement à un client.",
  },
  {
    title: "Organiser ma journée",
    icon: CalendarDays,
    prompt:
      "Aide-moi à structurer mes priorités de la journée en 3 blocs de travail efficaces.",
  },
  {
    title: "Résumer un sujet",
    icon: BookOpen,
    prompt:
      "Explique-moi de façon simple et structurée un sujet complexe : demande-moi d'abord ce que je veux comprendre.",
  },
  {
    title: "Préparer une note",
    icon: FilePenLine,
    prompt:
      "Aide-moi à transformer des idées en vrac en une note claire avec plan et prochaines actions.",
  },
];

interface ChatViewProps {
  selectedSessionId: string | null;
  sessionDetail: SessionDetailView | null;
  loadingSession: boolean;
  sending: boolean;
  streamingText?: string;
  liveEvents: LiveEventView[];
  approvals: PendingApproval[];
  agents: TeamAgent[];
  tasks: TaskItem[];
  handoffs: HandoffView[];
  authStatus: AuthStatus;
  isLocal?: boolean;
  emergencyStopped?: boolean;
  preselectedAgent?: string;
  browserOpen: boolean;
  onCloseBrowser: () => void;
  onSendMessage: (
    prompt: string,
    agent?: string,
    attachments?: TurnAttachment[],
  ) => Promise<boolean>;
  onStopTurn: () => Promise<void>;
  onDecideApproval: (id: string, approve: boolean) => Promise<void>;
  onOpenSettings: () => void;
}

export function ChatView({
  selectedSessionId,
  sessionDetail,
  loadingSession,
  sending,
  streamingText = "",
  liveEvents,
  approvals,
  agents,
  tasks,
  handoffs,
  authStatus,
  isLocal,
  emergencyStopped = false,
  preselectedAgent,
  browserOpen,
  onCloseBrowser,
  onSendMessage,
  onStopTurn,
  onDecideApproval,
  onOpenSettings,
}: ChatViewProps) {
  const [draft, setDraft] = useState("");
  const [selectedAgent, setSelectedAgent] = useState("");
  const [decidingId, setDecidingId] = useState<string | null>(null);
  const [eventsExpanded, setEventsExpanded] = useState(false);
  const [attachments, setAttachments] = useState<TurnAttachment[]>([]);
  const [attachmentError, setAttachmentError] = useState<string | null>(null);
  const [draggingFiles, setDraggingFiles] = useState(false);
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const bottomRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    if (preselectedAgent !== undefined) {
      setSelectedAgent(preselectedAgent);
    }
  }, [preselectedAgent]);

  const visibleMessages = (sessionDetail?.messages ?? []).filter(
    (msg) => msg.role !== "system",
  );

  const activeSessionEvents = liveEvents
    .filter((ev) => !selectedSessionId || ev.session_id === selectedSessionId)
    .slice(0, 4);

  const activeTasks = tasks.filter(
    (task) => !isTerminalTaskStatus(task.status),
  );

  const recipientName = selectedAgent || preselectedAgent || "";
  const activeResponderAgent = recipientName
    ? (agents.find((agent) => agent.name === recipientName) ?? null)
    : null;
  const sessionHasApproval = hasPendingApprovalForSession(
    approvals,
    selectedSessionId,
  );
  const sessionAvatarState = deriveBotAvatarState({
    events: activeSessionEvents,
    sessionId: selectedSessionId,
    sending,
    hasStreamingText: Boolean(streamingText),
    hasPendingApproval: sessionHasApproval,
    emergencyStopped,
    agentStatus: activeResponderAgent?.status,
  });

  const workflowSteps = deriveWorkflowSteps({
    sending,
    eventTypes: activeSessionEvents.map((event) => event.event_type),
    pendingApprovals: approvals.length,
    activeTaskCount: activeTasks.length,
  });

  useEffect(() => {
    bottomRef.current?.scrollIntoView({ behavior: "smooth" });
  }, [visibleMessages.length, sending, streamingText, approvals.length]);

  const addFiles = async (fileList: FileList | File[]) => {
    setAttachmentError(null);
    const incoming = Array.from(fileList);
    if (incoming.length === 0) return;
    if (attachments.length + incoming.length > MAX_ATTACHMENTS) {
      setAttachmentError(
        `Maximum ${MAX_ATTACHMENTS} pièces jointes par message.`,
      );
      return;
    }

    let runningBytes = attachments.reduce(
      (sum, item) => sum + (item.size_bytes ?? item.text?.length ?? 0),
      0,
    );
    const next: TurnAttachment[] = [];

    for (const file of incoming) {
      const name = sanitizeAttachmentName(file.name);
      if (!name || name === "." || name === ".." || name.includes("..")) {
        setAttachmentError(`Nom de fichier invalide : ${file.name}`);
        return;
      }
      const mime = inferAttachmentMime(file);
      const isText = TEXT_ATTACHMENT_MIMES.has(mime);
      const isDoc = DOCUMENT_ATTACHMENT_MIMES.has(mime);
      const isImage = IMAGE_ATTACHMENT_MIMES.has(mime);
      if (!isText && !isDoc && !isImage) {
        setAttachmentError(
          `Type de fichier non autorisé pour « ${name} » (${mime || "inconnu"}).`,
        );
        return;
      }
      if (file.size > MAX_ATTACHMENT_BYTES) {
        setAttachmentError(
          `« ${name} » dépasse la limite de ${formatBytes(MAX_ATTACHMENT_BYTES)} par fichier.`,
        );
        return;
      }
      if (runningBytes + file.size > MAX_TOTAL_ATTACHMENT_BYTES) {
        setAttachmentError(
          `La taille totale dépasse ${formatBytes(MAX_TOTAL_ATTACHMENT_BYTES)}.`,
        );
        return;
      }
      runningBytes += file.size;
      if (isText) {
        const text = await file.text();
        next.push({ name, mime_type: mime, text, size_bytes: file.size });
      } else {
        next.push({ name, mime_type: mime, size_bytes: file.size });
      }
    }

    setAttachments((prev) => [...prev, ...next]);
  };

  const removeAttachment = (index: number) => {
    setAttachments((prev) => prev.filter((_, idx) => idx !== index));
    setAttachmentError(null);
  };

  const handleSubmit = async (e?: React.FormEvent) => {
    e?.preventDefault();
    const trimmed = draft.trim();
    if (!trimmed || sending) return;
    const previousDraft = draft;
    const toSend = attachments;
    setDraft("");
    setAttachments([]);
    setAttachmentError(null);
    let sent = false;
    try {
      sent = await onSendMessage(
        trimmed,
        selectedAgent || undefined,
        toSend.length > 0 ? toSend : undefined,
      );
    } catch {
      sent = false;
    }
    if (!sent) {
      setDraft((current) =>
        current.trim().length === 0 ? previousDraft : current,
      );
      setAttachments((current) => (current.length === 0 ? toSend : current));
    }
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
      {/* Main chat stage */}
      <div className="flex min-h-0 min-w-0 flex-1 flex-col">
        {/* Pending tool approvals strip */}
        {approvals.length > 0 && (
          <div className="border-b border-border-subtle bg-surface-1/40 px-4 py-3 sm:px-6">
            <div className="mx-auto max-w-3xl space-y-2">
              <div className="flex items-center justify-between gap-2">
                <div className="flex items-center gap-2 text-xs font-medium text-ink-secondary">
                  <ShieldAlert className="h-3.5 w-3.5 shrink-0 text-accent" />
                  <span>
                    {approvals.length} action{approvals.length > 1 ? "s" : ""}{" "}
                    en attente de votre validation
                  </span>
                </div>
                <Badge tone="accent" dot>
                  Contrôle humain
                </Badge>
              </div>
              <div className="space-y-2">
                {approvals.map((item) => (
                  <InlineApprovalCard
                    key={item.id}
                    id={item.id}
                    title={item.tool_name || item.tool || "Action demandée"}
                    description={item.summary || item.arguments_preview}
                    details={
                      item.arguments_preview &&
                      item.arguments_preview !== item.summary
                        ? item.arguments_preview
                        : undefined
                    }
                    agent={item.agent}
                    expiresAt={item.expires_at}
                    deciding={decidingId === item.id}
                    onApprove={() => void handleApproval(item.id, true)}
                    onReject={() => void handleApproval(item.id, false)}
                  />
                ))}
              </div>
            </div>
          </div>
        )}

        {/* Messages stream */}
        <div className="flex-1 overflow-y-auto px-4 py-6 sm:px-8">
          <div className="mx-auto max-w-3xl">
            {isRemoteAuthRequired(
              authStatus,
              isLocal ?? isLocalAuthMode(authStatus.mode),
            ) && (
              <div className="mb-6 flex flex-wrap items-center justify-between gap-3 rounded-2xl border border-border bg-surface-2 px-4 py-3 text-sm">
                <span className="text-xs leading-relaxed text-ink-secondary sm:text-sm">
                  Connectez votre session (code d'appairage ou jeton) pour
                  échanger avec votre assistant.
                </span>
                <Button variant="primary" size="sm" onClick={onOpenSettings}>
                  Connecter
                </Button>
              </div>
            )}

            {loadingSession ? (
              <LoadingState label="Chargement de la discussion…" />
            ) : visibleMessages.length === 0 ? (
              <div className="flex flex-col items-center justify-center py-10 text-center sm:py-16">
                <div className="mb-5 flex h-12 w-12 items-center justify-center rounded-2xl border border-accent-border bg-accent-soft text-accent">
                  <svg
                    viewBox="0 0 24 24"
                    fill="none"
                    className="h-6 w-6"
                    aria-hidden="true"
                  >
                    <path
                      d="M5 7.5H19M12 7.5V17.5M8.5 17.5H15.5"
                      stroke="currentColor"
                      strokeWidth="2"
                      strokeLinecap="round"
                      strokeLinejoin="round"
                    />
                  </svg>
                </div>
                <h2 className="text-2xl font-semibold tracking-tight text-ink">
                  Comment puis-je vous aider ?
                </h2>
                <p className="mt-2 max-w-md text-sm leading-relaxed text-ink-secondary">
                  Votre assistant personnel fonctionne sur vos abonnements,
                  conserve votre mémoire et demande toujours votre accord avant
                  d'agir.
                </p>

                <div className="mt-8 grid w-full grid-cols-1 gap-2.5 sm:grid-cols-2">
                  {QUICK_PROMPTS.map((item) => {
                    const Icon = item.icon;
                    return (
                      <button
                        key={item.title}
                        type="button"
                        onClick={() => setDraft(item.prompt)}
                        className="group rounded-2xl border border-border bg-surface-2/70 p-4 text-left transition-colors hover:border-border-strong hover:bg-surface-2"
                      >
                        <div className="flex items-center gap-2 text-sm font-medium text-ink">
                          <Icon className="h-4 w-4 text-ink-muted transition-colors group-hover:text-accent" />
                          <span>{item.title}</span>
                        </div>
                        <p className="mt-1.5 line-clamp-2 text-xs leading-relaxed text-ink-muted">
                          {item.prompt}
                        </p>
                      </button>
                    );
                  })}
                </div>
              </div>
            ) : (
              <div className="space-y-6 pb-4">
                {visibleMessages.map((msg) => {
                  const isUser = msg.role === "user";
                  const responder =
                    msg.role === "assistant" && msg.agent ? msg.agent : null;
                  const teammate = responder
                    ? agents.find((agent) => agent.name === responder)
                    : null;
                  const fileReferences = isUser
                    ? []
                    : extractFileReferences(msg.content).slice(0, 3);
                  return (
                    <div
                      key={`${msg.position}-${msg.created_at}`}
                      className={isUser ? "flex justify-end" : "flex justify-start"}
                    >
                      {isUser ? (
                        <div className="max-w-[78%] rounded-[18px] rounded-br-md bg-accent px-4 py-2.5 text-[15px] leading-relaxed text-accent-ink shadow-xs">
                          <p className="whitespace-pre-wrap">{msg.content}</p>
                        </div>
                      ) : (
                        <article className="flex w-full items-start gap-3">
                          <AgentAvatar
                            name={responder ?? "Tacet"}
                            memoryScope={teammate?.memory_scope}
                            avatar={teammate?.avatar}
                            state={emergencyStopped ? "stopped" : "idle"}
                            size="md"
                            trackCursor={false}
                            className="mt-0.5"
                          />
                          <div className="min-w-0 flex-1">
                            <div className="mb-1 flex flex-wrap items-center gap-x-2 gap-y-0.5 text-xs">
                              <span className="font-semibold text-ink">
                                {responder ?? "Tacet"}
                              </span>
                              {teammate?.role && (
                                <span className="rounded-full border border-border-subtle bg-surface-2 px-2 py-0.5 text-[10.5px] font-medium text-ink-secondary">
                                  {agentRoleLabel(teammate.role)}
                                </span>
                              )}
                              <span
                                className="tabular-nums text-[11px] text-ink-muted"
                                title={msg.created_at}
                              >
                                {formatMessageTime(msg.created_at)}
                              </span>
                            </div>
                            <MarkdownMessage content={msg.content} />
                            {fileReferences.length > 0 && (
                              <div className="mt-3 flex flex-col gap-2">
                                {fileReferences.map((reference) => (
                                  <InlineFileCard
                                    key={reference.name}
                                    name={reference.name}
                                    meta={`${reference.extension.toUpperCase()} · Référencé dans la réponse`}
                                    content={msg.content}
                                    fileName={reference.name}
                                  />
                                ))}
                              </div>
                            )}
                          </div>
                        </article>
                      )}
                    </div>
                  );
                })}

                {handoffs.length > 0 && (
                  <div className="rounded-2xl border border-border-subtle bg-surface-1/50 px-4 py-3">
                    <div className="mb-2 flex items-center gap-2 text-xs font-semibold text-ink-secondary">
                      <ArrowRight className="h-3.5 w-3.5 text-accent" />
                      <span>Passages de relais structurés</span>
                    </div>
                    <ul className="space-y-1.5">
                      {handoffs.slice(0, 5).map((handoff) => (
                        <li
                          key={handoff.id}
                          className="flex flex-wrap items-center gap-1.5 rounded-lg border border-border-subtle bg-canvas/70 px-2.5 py-1.5 text-[11px]"
                        >
                          <span className="font-mono text-accent">
                            {handoff.from_agent}
                          </span>
                          <ArrowRight className="h-3 w-3 text-ink-muted" />
                          <span className="font-mono font-medium text-ink">
                            @{handoff.to_agent}
                          </span>
                          {handoff.summary && (
                            <span className="min-w-0 flex-1 truncate text-ink-muted">
                              {handoff.summary}
                            </span>
                          )}
                        </li>
                      ))}
                    </ul>
                    {handoffs.some((handoff) => (handoff.artifacts ?? []).length > 0) && (
                      <div className="mt-3 flex flex-col gap-2 border-t border-border-subtle pt-3">
                        {handoffs.flatMap((handoff) =>
                          (handoff.artifacts ?? []).slice(0, 2).map((artifact, index) => {
                            const artifactName =
                              baseName(artifact.location) ||
                              `${artifact.kind || "artefact"}-${handoff.id}-${index + 1}.txt`;
                            return (
                              <InlineFileCard
                                key={`${handoff.id}-${index}`}
                                name={artifactName}
                                meta={`${artifact.kind || "Artefact"} · @${handoff.from_agent} → @${handoff.to_agent}`}
                                content={
                                  artifact.summary ||
                                  handoff.report ||
                                  handoff.summary ||
                                  undefined
                                }
                              />
                            );
                          }),
                        )}
                      </div>
                    )}
                  </div>
                )}

                {sending && (
                  <div className="flex flex-col gap-2">
                    {streamingText ? (
                      <article
                        aria-live="polite"
                        className="flex items-start gap-3"
                      >
                        <AgentAvatar
                          name={recipientName || "Tacet"}
                          memoryScope={activeResponderAgent?.memory_scope}
                          avatar={activeResponderAgent?.avatar}
                          state={sessionAvatarState}
                          size="md"
                          className="mt-0.5"
                        />
                        <div className="flex min-w-0 flex-1 flex-col gap-1.5">
                          <div className="flex items-center gap-2 text-[11px] font-medium text-ink-secondary">
                            <span className="h-1.5 w-1.5 animate-pulse rounded-full bg-accent" />
                            <span>Réponse en cours…</span>
                          </div>
                          <div className="max-w-[85%] rounded-2xl rounded-tl-md border border-border-subtle bg-surface-1 px-4 py-3 text-sm text-ink shadow-xs">
                            <MarkdownMessage content={streamingText} />
                            <span
                              aria-hidden="true"
                              className="ml-0.5 inline-block h-3.5 w-1.5 animate-pulse rounded-xs bg-accent align-middle"
                            />
                          </div>
                        </div>
                      </article>
                    ) : (
                      <div className="flex items-start gap-3">
                        <AgentAvatar
                          name={recipientName || "Tacet"}
                          memoryScope={activeResponderAgent?.memory_scope}
                          avatar={activeResponderAgent?.avatar}
                          state={sessionAvatarState}
                          size="md"
                          className="mt-1"
                        />
                        <div className="min-w-0 flex-1">
                          <InlineProgressCard
                            title={
                              activeSessionEvents[0]?.event_label ??
                              "Tacet prépare sa réponse…"
                            }
                            percent={computeTurnProgress(activeSessionEvents.length)}
                            status="En cours"
                            detail={activeSessionEvents[0]?.summary || undefined}
                          />
                        </div>
                      </div>
                    )}
                    {activeSessionEvents.length > 0 && (
                      <div className="max-w-[360px]">
                        <button
                          type="button"
                          onClick={() => setEventsExpanded((open) => !open)}
                          aria-expanded={eventsExpanded}
                          className="inline-flex items-center gap-1 text-[10.5px] text-ink-muted transition-colors hover:text-ink-secondary"
                        >
                          <ChevronDown
                            className={
                              eventsExpanded
                                ? "h-3 w-3 rotate-180 transition-transform"
                                : "h-3 w-3 transition-transform"
                            }
                          />
                          Détails techniques ({activeSessionEvents.length})
                        </button>
                        {eventsExpanded && (
                          <ul className="mt-1.5 space-y-1 rounded-xl border border-border-subtle bg-surface-1/60 px-2.5 py-2 font-mono text-[10.5px] text-ink-secondary">
                            {activeSessionEvents.map((ev) => (
                              <li
                                key={ev.cursor}
                                className="flex items-center gap-2 truncate"
                              >
                                <span className="h-1 w-1 shrink-0 rounded-full bg-accent" />
                                <span className="truncate">
                                  {ev.event_label}
                                  {ev.summary ? ` — ${ev.summary}` : ""}
                                </span>
                              </li>
                            ))}
                          </ul>
                        )}
                      </div>
                    )}
                  </div>
                )}

                {!sending &&
                  activeTasks.slice(0, 3).map((task) => {
                    const status = (task.status ?? "").toLowerCase();
                    const running =
                      status.includes("run") ||
                      status.includes("progress") ||
                      status.includes("pending");
                    return (
                      <InlineProgressCard
                        key={task.id}
                        title={task.title || task.input || `Tâche ${task.id}`}
                        percent={running ? 65 : 25}
                        status={running ? "En cours" : "En attente"}
                        detail={task.agent ? `Par ${task.agent}` : undefined}
                      />
                    );
                  })}
              </div>
            )}
            <div ref={bottomRef} />
          </div>
        </div>

        {workflowSteps && <WorkflowStepper steps={workflowSteps} />}

        {/* Modern composer */}
        <div
          className={
            workflowSteps
              ? "bg-canvas/95 px-4 py-3.5 sm:px-8 sm:py-4"
              : "border-t border-border-subtle bg-canvas/95 px-4 py-3.5 sm:px-8 sm:py-4"
          }
        >
          <form
            onSubmit={(e) => void handleSubmit(e)}
            className="mx-auto max-w-3xl"
          >
            <div
              className={`rounded-[20px] border bg-surface-1 p-2 shadow-sm transition-colors ${
                draggingFiles
                  ? "border-accent ring-2 ring-accent/25"
                  : "border-border focus-within:border-border-strong"
              }`}
              onDragOver={(e) => {
                e.preventDefault();
                if (!draggingFiles) setDraggingFiles(true);
              }}
              onDragLeave={(e) => {
                if (e.currentTarget === e.target) setDraggingFiles(false);
              }}
              onDrop={(e) => {
                e.preventDefault();
                setDraggingFiles(false);
                if (e.dataTransfer.files?.length) {
                  void addFiles(e.dataTransfer.files);
                }
              }}
            >
              <input
                ref={fileInputRef}
                type="file"
                multiple
                className="hidden"
                accept=".txt,.md,.csv,.json,.ndjson,.xml,.yaml,.yml,.toml,.pdf,.doc,.docx,.xls,.xlsx,.png,.jpg,.jpeg,.webp,.gif"
                onChange={(e) => {
                  if (e.target.files?.length) {
                    void addFiles(e.target.files);
                  }
                  e.target.value = "";
                }}
              />
              {agents.length > 1 && (
                <div className="mb-2 flex flex-wrap items-center gap-1.5 border-b border-border-subtle px-1 pb-2">
                  <span className="inline-flex items-center gap-1 text-[11px] text-ink-muted">
                    <AtSign className="h-3 w-3" />
                    Mentionner :
                  </span>
                  {agents.slice(0, 8).map((agent) => (
                    <button
                      key={agent.name}
                      type="button"
                      onClick={() =>
                        setDraft((prev) => {
                          const prefix =
                            prev && !prev.endsWith(" ") && !prev.endsWith("\n")
                              ? `${prev} `
                              : prev;
                          return `${prefix}@${agent.name} `;
                        })
                      }
                      title={agent.description || agent.role || agent.name}
                      className="rounded-full border border-border bg-surface-3 px-2 py-0.5 font-mono text-[11px] text-ink-secondary transition-colors hover:border-accent-border hover:text-accent"
                    >
                      @{agent.name}
                    </button>
                  ))}
                </div>
              )}
              <textarea
                rows={2}
                value={draft}
                onChange={(e) => setDraft(e.target.value)}
                onKeyDown={handleKeyDown}
                placeholder={
                  recipientName
                    ? `Écrivez à ${recipientName}…`
                    : "Écrivez un message à Tacet…"
                }
                title="Entrée pour envoyer · Maj+Entrée nouvelle ligne"
                className="w-full resize-none bg-transparent px-2.5 py-1.5 text-[15px] leading-relaxed text-ink placeholder:text-ink-muted outline-none"
              />
              {attachments.length > 0 && (
                <div className="mb-2 flex flex-wrap items-center gap-1.5 px-1">
                  {attachments.map((file, idx) => {
                    const isImage = IMAGE_ATTACHMENT_MIMES.has(file.mime_type);
                    const Icon = isImage ? ImageIcon : FileText;
                    return (
                      <span
                        key={`${file.name}-${idx}`}
                        className="inline-flex max-w-full items-center gap-1.5 rounded-lg border border-border bg-surface-3 px-2 py-1 text-[11px] text-ink-secondary"
                      >
                        <Icon className="h-3.5 w-3.5 shrink-0 text-accent" />
                        <span className="max-w-[160px] truncate font-medium text-ink">
                          {file.name}
                        </span>
                        <span className="tabular-nums text-[10px] text-ink-muted">
                          {formatBytes(file.size_bytes ?? file.text?.length ?? 0)}
                        </span>
                        <button
                          type="button"
                          onClick={() => removeAttachment(idx)}
                          aria-label={`Retirer ${file.name}`}
                          className="rounded p-0.5 text-ink-muted transition-colors hover:bg-canvas hover:text-ink"
                        >
                          <X className="h-3 w-3" />
                        </button>
                      </span>
                    );
                  })}
                </div>
              )}
              {attachmentError && (
                <p
                  role="alert"
                  className="mb-2 px-1 text-[11px] font-medium text-red-400"
                >
                  {attachmentError}
                </p>
              )}
              <div className="mt-2 flex flex-wrap items-center justify-between gap-2 border-t border-border-subtle px-1 pt-2">
                <div className="flex items-center gap-2">
                  <button
                    type="button"
                    onClick={() => fileInputRef.current?.click()}
                    disabled={sending || attachments.length >= MAX_ATTACHMENTS}
                    title={`Joindre un fichier (max ${MAX_ATTACHMENTS}, ${formatBytes(MAX_ATTACHMENT_BYTES)}/fichier)`}
                    aria-label="Joindre un fichier"
                    className="inline-flex h-8 w-8 items-center justify-center rounded-lg text-ink-secondary transition-colors hover:bg-surface-2 hover:text-ink disabled:cursor-not-allowed disabled:opacity-50"
                  >
                    <Paperclip className="h-4 w-4" />
                  </button>
                  {agents.length > 1 && (
                    <Select
                      aria-label="Choisir un assistant"
                      value={selectedAgent}
                      onChange={(e) => setSelectedAgent(e.target.value)}
                      className="h-8 py-1 text-xs"
                    >
                      <option value="">Assistant par défaut</option>
                      {agents.map((a) => (
                        <option key={a.name} value={a.name}>
                          {a.name}
                          {a.model ? ` (${a.model})` : ""}
                        </option>
                      ))}
                    </Select>
                  )}
                </div>

                <div className="flex items-center gap-2">
                  {sending ? (
                    <Button
                      variant="danger"
                      size="sm"
                      onClick={() => void onStopTurn()}
                      className="min-h-[36px] md:min-h-0"
                    >
                      <Square className="h-3 w-3 fill-current" />
                      Arrêter
                    </Button>
                  ) : (
                    <button
                      type="submit"
                      disabled={!draft.trim()}
                      title="Envoyer (Entrée)"
                      aria-label="Envoyer"
                      className="inline-flex h-8 w-8 items-center justify-center rounded-full bg-accent text-accent-ink transition-colors hover:bg-accent-hover disabled:cursor-default disabled:bg-surface-3 disabled:text-ink-muted"
                    >
                      <ArrowUp className="h-4 w-4" />
                    </button>
                  )}
                </div>
              </div>
            </div>
          </form>
        </div>
      </div>

      {browserOpen && (
        <div className="fixed inset-x-0 top-12 bottom-0 z-30 flex min-h-0 bg-canvas md:static md:z-auto md:w-80 md:shrink-0 md:border-l md:border-border">
          <BrowserPanel
            agents={agents}
            liveEvents={liveEvents}
            authStatus={authStatus}
            isLocal={isLocal}
            onClose={onCloseBrowser}
          />
        </div>
      )}
    </div>
  );
}
