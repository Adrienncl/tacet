import type {
  AuthStatus,
  ActivateConnectorPayload,
  ConnectorBinding,
  ConnectorTemplate,
  ConnectorsView,
  DashboardConfigView,
  DesktopHealthView,
  DesktopSchedulerHealthView,
  LocalDaemonStartResult,
  HealthView,
  LiveEventView,
  LiveStatusView,
  LiveUpdate,
  MessageView,
  MintedPairingCode,
  SessionDetailView,
  SessionListItemView,
  SessionsPageView,
} from "../types";

export interface EventSourceLike {
  onopen: ((ev: unknown) => void) | null;
  onmessage: ((ev: { data: string }) => void) | null;
  onerror: ((ev: unknown) => void) | null;
  addEventListener(type: string, listener: (ev: { data?: string }) => void): void;
  close(): void;
}

export type EventSourceConstructor = new (url: string) => EventSourceLike;

export interface HttpTransportDeps {
  fetchImpl?: typeof fetch;
  eventSourceCtor?: EventSourceConstructor | null;
  getOrigin?: () => string;
}

interface RawSchedulerHealth {
  enabled_jobs?: number;
  next_due_at?: number | null;
  last_run_at?: number | null;
  last_run_job_id?: string | null;
  last_run_outcome?: string | null;
  last_run_tokens?: number;
  max_turns_per_day?: number;
  max_tokens_per_day?: number;
}

interface RawHealthSnapshot {
  pid?: number;
  started_at?: number;
  state?: string;
  turns_completed?: number;
  turns_failed?: number;
  last_turn_at?: number | null;
  scheduler?: RawSchedulerHealth;
  refresh_hint_seconds?: number;
}

interface RawSessionSummary {
  id: string;
  title?: string | null;
  created_at?: number;
  updated_at?: number;
  message_count?: number;
  archived_count?: number;
}

interface RawSessionsPage {
  sessions?: RawSessionSummary[];
  next_before?: string | null;
}

interface RawMessageDto {
  position: number;
  role: "system" | "user" | "assistant";
  content: string;
  agent?: string | null;
  created_at?: number;
}

interface RawSessionDetail {
  session?: {
    id?: string;
    title?: string | null;
    created_at?: number;
    updated_at?: number;
    members?: string[];
  };
  messages?: RawMessageDto[];
}

interface RawMetricsSummary {
  prompt_tokens?: number;
  completion_tokens?: number;
  cached_tokens?: number;
  total_tokens?: number;
  tool_calls_count?: number;
  raw_tool_chars?: number;
  sent_tool_chars?: number;
  tool_rust_ms?: number;
  llm_ms?: number;
}

interface RawStreamEvent {
  schema_version?: number;
  cursor?: number;
  timestamp?: number;
  session_id?: string;
  type?: string;
  delta?: string;
  tool_name?: string;
  duration_ms?: number;
  raw_chars?: number;
  sent_chars?: number;
  vault_id?: string | number;
  entries_cleared?: number;
  removed?: number;
  kept?: number;
  calls_used?: number;
  job_id?: string;
  routine_id?: string;
  routine_name?: string;
  run_id?: string;
  status?: string;
  outcome?: string;
  tokens?: number;
  error_code?: string;
  agent?: string;
  control?: string;
  reason?: string;
  action?: string;
  tab_id?: string;
  metrics?: RawMetricsSummary | null;
}

const MAX_SESSIONS_LIMIT = 200;
const MAX_TASKS_LIMIT = 100;
const MAX_AUDIT_LIMIT = 200;
const MAX_AUDIT_EXPORT_LIMIT = 500;
const MAX_ARCHIVE_SEARCH_LIMIT = 100;
const MAX_SESSION_SUMMARY_CHARS = 4_000;
const DEFAULT_REQUEST_TIMEOUT_MS = 30_000;
const LONG_REQUEST_TIMEOUT_MS = 10 * 60 * 1000;

function clamp(value: number, min: number, max: number): number {
  if (!Number.isFinite(value)) return min;
  return Math.min(max, Math.max(min, Math.trunc(value)));
}

function encodePathSegment(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed) {
    throw new Error("Identifiant de ressource invalide.");
  }
  return encodeURIComponent(trimmed);
}

export function formatTimestamp(unixSeconds: number | string | null | undefined): string {
  if (typeof unixSeconds === "string") {
    return unixSeconds;
  }
  if (typeof unixSeconds !== "number" || !Number.isFinite(unixSeconds)) {
    return "—";
  }
  const date = new Date(unixSeconds * 1000);
  if (Number.isNaN(date.getTime())) {
    return "—";
  }
  const yyyy = date.getUTCFullYear();
  const mm = String(date.getUTCMonth() + 1).padStart(2, "0");
  const dd = String(date.getUTCDate()).padStart(2, "0");
  const hh = String(date.getUTCHours()).padStart(2, "0");
  const min = String(date.getUTCMinutes()).padStart(2, "0");
  const ss = String(date.getUTCSeconds()).padStart(2, "0");
  return `${yyyy}-${mm}-${dd} ${hh}:${min}:${ss} UTC`;
}

function formatDurationMs(ms: number): string {
  if (ms < 1000) {
    return `${ms} ms`;
  }
  return `${(ms / 1000).toFixed(2).replace(".", ",")} s`;
}

function healthStateLabel(state: string): string {
  switch (state) {
    case "starting":
      return "Démarrage";
    case "ready":
      return "Prêt";
    case "busy":
      return "Occupé";
    case "shutting_down":
      return "Arrêt en cours";
    case "stopped":
      return "Arrêté";
    default:
      return `Inconnu (${state.slice(0, 32)})`;
  }
}

function roleLabelFr(role: MessageView["role"]): string {
  switch (role) {
    case "system":
      return "Système";
    case "user":
      return "Utilisateur";
    case "assistant":
      return "Assistant";
  }
}

export function eventLabelFr(eventType: string): string {
  switch (eventType) {
    case "turn_started":
      return "Tour démarré";
    case "tool_started":
      return "Outil lancé";
    case "tool_completed":
      return "Outil terminé";
    case "scratchpad_purged":
      return "Brouillon purgé";
    case "history_compacted":
      return "Historique compacté";
    case "tool_budget_exhausted":
      return "Budget d'outils épuisé";
    case "answer_delta":
      return "Réponse en cours";
    case "turn_completed":
      return "Tour terminé";
    case "scheduler_run_finished":
      return "Job planifié terminé";
    case "routine_run_finished":
      return "Routine terminée";
    case "tool_approval_requested":
      return "Approbation d'outil demandée";
    case "tool_approval_resolved":
      return "Approbation d'outil traitée";
    case "browser_state_changed":
      return "Navigateur : état";
    case "browser_frame":
      return "Navigateur : aperçu";
    default:
      return `Événement ${eventType.slice(0, 48)}`;
  }
}

function summarizeEvent(raw: RawStreamEvent, eventType: string): {
  summary: string;
  metrics: string | null;
} {
  if (raw.metrics) {
    const m = raw.metrics;
    const total = m.total_tokens ?? 0;
    const prompt = m.prompt_tokens ?? 0;
    const completion = m.completion_tokens ?? 0;
    const tools = m.tool_calls_count ?? 0;
    const toolWord = tools <= 1 ? "outil" : "outils";
    const rustMs = formatDurationMs(m.tool_rust_ms ?? 0);
    const llmMs = formatDurationMs(m.llm_ms ?? 0);
    const text = `${total} tokens · ${prompt} prompt / ${completion} complétion · ${tools} ${toolWord} · Rust ${rustMs} · LLM ${llmMs}`;
    return { summary: text, metrics: text };
  }

  switch (eventType) {
    case "tool_started":
      return {
        summary: raw.tool_name ? `Outil : ${raw.tool_name}` : "",
        metrics: null,
      };
    case "tool_completed": {
      const name = raw.tool_name || "(outil inconnu)";
      const dur = formatDurationMs(raw.duration_ms ?? 0);
      const rawChars = raw.raw_chars ?? 0;
      const sentChars = raw.sent_chars ?? 0;
      const vault = raw.vault_id != null ? ` · vault#${raw.vault_id}` : "";
      return {
        summary: `Outil : ${name} · ${dur} · ${rawChars} → ${sentChars} car.${vault}`,
        metrics: null,
      };
    }
    case "scratchpad_purged":
      return {
        summary:
          raw.entries_cleared != null
            ? `${raw.entries_cleared} entrée(s) libérée(s)`
            : "",
        metrics: null,
      };
    case "history_compacted":
      return {
        summary: `${raw.removed ?? 0} message(s) retiré(s), ${raw.kept ?? 0} conservé(s)`,
        metrics: null,
      };
    case "tool_budget_exhausted":
      return {
        summary:
          raw.calls_used != null
            ? `${raw.calls_used} appel(s) utilisé(s)`
            : "",
        metrics: null,
      };
    case "answer_delta":
      return {
        summary: typeof raw.delta === "string" ? raw.delta : "",
        metrics: null,
      };
    case "scheduler_run_finished": {
      const job = raw.job_id || "(job inconnu)";
      const outcome = raw.outcome || "inconnu";
      const tokens = raw.tokens ?? 0;
      const err = raw.error_code ? ` · erreur ${raw.error_code}` : "";
      return {
        summary: `Job ${job} · ${outcome} · ${tokens} tokens${err}`,
        metrics: null,
      };
    }
    case "routine_run_finished": {
      const label = (raw.routine_name || raw.routine_id || "(routine)").slice(0, 80);
      const status = raw.status || "inconnu";
      const err = raw.error_code ? ` · ${raw.error_code}` : "";
      return {
        summary: `${label} · ${status}${err}`,
        metrics: null,
      };
    }
    case "tool_approval_requested": {
      // Never include raw tool arguments or secrets in event summaries.
      const tool = (raw.tool_name || "(outil)").slice(0, 80);
      return {
        summary: `Outil : ${tool} — validation requise`,
        metrics: null,
      };
    }
    case "browser_state_changed": {
      const agent = raw.agent || "(agent)";
      const control = raw.control || "agent";
      const reason = raw.reason ? ` · ${raw.reason}` : "";
      return {
        summary: `${agent} · contrôle ${control}${reason}`,
        metrics: null,
      };
    }
    case "browser_frame": {
      const agent = raw.agent || "(agent)";
      return { summary: `Aperçu en direct · ${agent}`, metrics: null };
    }
    default:
      return { summary: "", metrics: null };
  }
}

export function mapStreamEventToLiveView(data: string): LiveEventView | null {
  let parsed: RawStreamEvent;
  try {
    parsed = JSON.parse(data) as RawStreamEvent;
  } catch {
    return null;
  }
  if (!parsed || typeof parsed !== "object" || !parsed.type) {
    return null;
  }
  const eventType = String(parsed.type);
  const { summary, metrics } = summarizeEvent(parsed, eventType);
  return {
    cursor: typeof parsed.cursor === "number" ? parsed.cursor : 0,
    timestamp: formatTimestamp(parsed.timestamp),
    session_id: typeof parsed.session_id === "string" ? parsed.session_id : "",
    event_type: eventType,
    event_label: eventLabelFr(eventType),
    summary,
    metrics,
  };
}

function nonEmptyLabel(value: unknown): string | null {
  return typeof value === "string" && value.trim().length > 0 ? value : null;
}

export function mapHealthSnapshot(
  raw: RawHealthSnapshot | DesktopHealthView,
): HealthView {
  const desktop = raw as DesktopHealthView;
  const state = raw.state ?? "unknown";
  const sched = raw.scheduler;
  const desktopSched = sched as DesktopSchedulerHealthView | undefined;
  return {
    pid: raw.pid ?? 0,
    state,
    state_label: nonEmptyLabel(desktop.state_label) ?? healthStateLabel(state),
    started_at:
      nonEmptyLabel(desktop.started_at_label) ??
      formatTimestamp(raw.started_at),
    last_turn_at:
      nonEmptyLabel(desktop.last_turn_at_label) ??
      (raw.last_turn_at != null ? formatTimestamp(raw.last_turn_at) : "jamais"),
    turns_completed: raw.turns_completed ?? 0,
    turns_failed: raw.turns_failed ?? 0,
    scheduler_enabled_jobs: sched?.enabled_jobs ?? 0,
    scheduler_next_due_at:
      nonEmptyLabel(desktopSched?.next_due_at_label) ??
      (sched?.next_due_at != null
        ? formatTimestamp(sched.next_due_at)
        : "aucune"),
    scheduler_last_run:
      nonEmptyLabel(desktopSched?.last_run_at_label) ??
      (sched?.last_run_at != null
        ? formatTimestamp(sched.last_run_at)
        : "jamais"),
    scheduler_limits: `${sched?.max_turns_per_day ?? 0} tours / ${sched?.max_tokens_per_day ?? 0} tokens`,
    ...(typeof raw.refresh_hint_seconds === "number"
      ? { refresh_hint_seconds: raw.refresh_hint_seconds }
      : {}),
  };
}

export function mapSessionsPage(raw: RawSessionsPage): SessionsPageView {
  const sessions: SessionListItemView[] = (raw.sessions ?? []).map((s) => ({
    id: s.id,
    title: typeof s.title === "string" ? s.title : null,
    created_at: formatTimestamp(s.created_at),
    updated_at: formatTimestamp(s.updated_at),
    message_count: s.message_count ?? 0,
    archived_count: s.archived_count ?? 0,
  }));
  return {
    sessions,
    next_before: raw.next_before ?? null,
  };
}

export function mapSessionDetail(
  raw: RawSessionDetail,
  fallbackId: string,
): SessionDetailView {
  const sorted = [...(raw.messages ?? [])].sort(
    (a, b) => a.position - b.position,
  );
  const messages: MessageView[] = sorted.map((m) => ({
    position: m.position,
    role: m.role,
    role_label: roleLabelFr(m.role),
    agent: m.agent ?? null,
    content: m.content,
    created_at: formatTimestamp(m.created_at),
  }));
  return {
    id: raw.session?.id ?? fallbackId,
    title: typeof raw.session?.title === "string" ? raw.session.title : null,
    created_at: formatTimestamp(raw.session?.created_at),
    updated_at: formatTimestamp(raw.session?.updated_at),
    members: raw.session?.members,
    messages,
  };
}

function normalizeConnectorTemplate(raw: Record<string, unknown>): ConnectorTemplate {
  const fieldsRaw = Array.isArray(raw.fields) ? raw.fields : [];
  return {
    id: String(raw.id ?? ""),
    name: String(raw.name ?? raw.id ?? ""),
    description: String(raw.description ?? ""),
    network: String(raw.network ?? "none"),
    requires_credentials: Boolean(raw.requires_credentials),
    skill_filename:
      typeof raw.skill_filename === "string" ? raw.skill_filename : null,
    fields: fieldsRaw
      .filter((field): field is Record<string, unknown> => Boolean(field && typeof field === "object"))
      .map((field) => ({
        key: String(field.key ?? ""),
        label: String(field.label ?? field.key ?? ""),
        kind: String(field.kind ?? "text"),
        required: Boolean(field.required),
        default_value:
          typeof field.default_value === "string" ? field.default_value : null,
        placeholder:
          typeof field.placeholder === "string" ? field.placeholder : null,
        options: Array.isArray(field.options)
          ? field.options.filter((item): item is string => typeof item === "string")
          : [],
      })),
  };
}

function normalizeConnectorBinding(raw: Record<string, unknown>): ConnectorBinding {
  return {
    id: String(raw.id ?? ""),
    template: String(raw.template ?? ""),
    name: String(raw.name ?? ""),
    agent: String(raw.agent ?? ""),
    network: String(raw.network ?? "none"),
    status: String(raw.status ?? "missing"),
    credential_fields: Array.isArray(raw.credential_fields)
      ? raw.credential_fields.filter((item): item is string => typeof item === "string")
      : [],
    created_at: typeof raw.created_at === "number" ? raw.created_at : 0,
    updated_at: typeof raw.updated_at === "number" ? raw.updated_at : 0,
  };
}

export function mapConnectorsView(raw: unknown): ConnectorsView {
  const payload =
    raw && typeof raw === "object" ? (raw as Record<string, unknown>) : {};
  const templatesRaw = Array.isArray(payload.templates) ? payload.templates : [];
  const bindingsRaw = Array.isArray(payload.bindings) ? payload.bindings : [];
  return {
    templates: templatesRaw
      .filter((item): item is Record<string, unknown> => Boolean(item && typeof item === "object"))
      .map(normalizeConnectorTemplate),
    bindings: bindingsRaw
      .filter((item): item is Record<string, unknown> => Boolean(item && typeof item === "object"))
      .map(normalizeConnectorBinding),
  };
}

export function mapConnectorBinding(raw: unknown): ConnectorBinding {
  const payload =
    raw && typeof raw === "object" ? (raw as Record<string, unknown>) : {};
  const binding =
    payload.binding && typeof payload.binding === "object"
      ? (payload.binding as Record<string, unknown>)
      : payload;
  return normalizeConnectorBinding(binding);
}

function defaultOrigin(): string {
  if (typeof window !== "undefined" && window.location?.origin) {
    return window.location.origin;
  }
  return "http://127.0.0.1:7878";
}

function normalizeBaseUrl(rawUrl: string, currentOrigin: string): string {
  const trimmed = rawUrl.trim();
  if (!trimmed) {
    return "";
  }
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    throw new Error(
      "URL du serveur invalide. Utilisez http://127.0.0.1:7878 ou https://...",
    );
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    throw new Error(
      "Protocole non pris en charge. Utilisez http:// ou https://.",
    );
  }
  const cleanPath = parsed.pathname.replace(/\/+$/, "");
  if (parsed.origin === currentOrigin && cleanPath === "") {
    return "";
  }
  return `${parsed.origin}${cleanPath}`;
}

async function extractErrorMessage(response: Response): Promise<string> {
  try {
    const text = await response.text();
    if (text) {
      const parsed = JSON.parse(text) as {
        error?: { code?: string; message?: string };
      };
      if (parsed?.error?.message) {
        return parsed.error.message;
      }
      if (parsed?.error?.code) {
        return `Erreur API (${parsed.error.code})`;
      }
    }
  } catch {
    // Fallback to HTTP status below.
  }
  if (response.status === 401) {
    return "Authentification requise (code d'appairage ou jeton Bearer).";
  }
  if (response.status === 403) {
    return "Accès refusé par le serveur Tacet.";
  }
  return `Erreur HTTP ${response.status}${response.statusText ? ` (${response.statusText})` : ""}`;
}

export function createHttpTransport(deps: HttpTransportDeps = {}) {
  const getFetch = (): typeof fetch => {
    const fn = deps.fetchImpl ?? globalThis.fetch;
    if (!fn) {
      throw new Error("API fetch indisponible dans cet environnement.");
    }
    return fn;
  };

  const getEventSourceCtor = (): EventSourceConstructor | null => {
    if (deps.eventSourceCtor !== undefined) {
      return deps.eventSourceCtor;
    }
    if (typeof globalThis.EventSource === "function") {
      return globalThis.EventSource as unknown as EventSourceConstructor;
    }
    return null;
  };

  const getOrigin = deps.getOrigin ?? defaultOrigin;

  let baseUrl = "";
  let bearerToken: string | null = null;
  let activeSource: EventSourceLike | null = null;
  const listeners = new Set<(update: LiveUpdate) => void>();

  let liveStatus: LiveStatusView = {
    state: "stopped",
    state_label: "Arrêté",
    last_cursor: null,
    dropped_events: 0,
    last_error: null,
  };

  function emitUpdate(event: LiveEventView | null) {
    const payload: LiveUpdate = {
      status: { ...liveStatus },
      event,
    };
    for (const listener of listeners) {
      listener(payload);
    }
  }

  function endpoint(path: string): string {
    return `${baseUrl}${path}`;
  }

  async function requestJson<T>(
    method: "GET" | "POST" | "PUT" | "PATCH" | "DELETE",
    path: string,
    body?: Record<string, unknown>,
    timeoutMs = DEFAULT_REQUEST_TIMEOUT_MS,
  ): Promise<T> {
    const headers: Record<string, string> = {
      Accept: "application/json",
    };
    if (bearerToken) {
      headers.Authorization = `Bearer ${bearerToken}`;
    }
    const controller =
      typeof AbortController !== "undefined" ? new AbortController() : null;
    const timer =
      controller && timeoutMs > 0
        ? setTimeout(() => controller.abort(), timeoutMs)
        : null;
    const init: RequestInit = {
      method,
      credentials: "same-origin",
      headers,
      signal: controller?.signal,
    };
    if (body !== undefined) {
      headers["Content-Type"] = "application/json";
      init.body = JSON.stringify(body);
    }
    try {
      const response = await getFetch()(endpoint(path), init);
      if (!response.ok) {
        throw new Error(await extractErrorMessage(response));
      }
      return (await response.json()) as T;
    } catch (err) {
      if (err instanceof Error && err.name === "AbortError") {
        throw new Error(
          "Délai d'attente dépassé lors de la requête vers le serveur Tacet.",
        );
      }
      throw err;
    } finally {
      if (timer !== null) {
        clearTimeout(timer);
      }
    }
  }

  function closeLiveSource() {
    if (activeSource) {
      activeSource.close();
      activeSource = null;
    }
  }

  function stopLive(): Promise<LiveStatusView> {
    closeLiveSource();
    liveStatus = {
      ...liveStatus,
      state: "stopped",
      state_label: "Arrêté",
    };
    return Promise.resolve({ ...liveStatus });
  }

  function startLive(): Promise<LiveStatusView> {
    closeLiveSource();
    const EventSourceCtor = getEventSourceCtor();
    if (!EventSourceCtor) {
      liveStatus = {
        ...liveStatus,
        state: "stopped",
        state_label: "Arrêté",
        last_error: "EventSource indisponible dans cet environnement.",
      };
      return Promise.resolve({ ...liveStatus });
    }

    liveStatus = {
      ...liveStatus,
      state: "connecting",
      state_label: "Connexion…",
      last_error: null,
    };
    emitUpdate(null);

    const source = new EventSourceCtor(endpoint("/v1/events"));
    activeSource = source;

    source.onopen = () => {
      if (activeSource !== source) return;
      liveStatus = {
        ...liveStatus,
        state: "live",
        state_label: "En direct",
        last_error: null,
      };
      emitUpdate(null);
    };

    source.onmessage = (ev) => {
      if (activeSource !== source) return;
      const mapped = mapStreamEventToLiveView(ev.data);
      if (!mapped) return;
      liveStatus = {
        ...liveStatus,
        state: "live",
        state_label: "En direct",
        last_cursor: mapped.cursor,
        last_error: null,
      };
      emitUpdate(mapped);
    };

    source.addEventListener("error", (ev) => {
      if (activeSource !== source) return;
      if (typeof ev.data === "string" && ev.data.length > 0) {
        let message = "Flux interrompu par le serveur.";
        try {
          const parsed = JSON.parse(ev.data) as {
            error?: { message?: string; code?: string };
          };
          if (parsed?.error?.message) {
            message = parsed.error.message;
          }
          if (parsed?.error?.code === "subscriber_lagged") {
            liveStatus = {
              ...liveStatus,
              dropped_events: liveStatus.dropped_events + 1,
            };
          }
        } catch {
          // Ignore malformed error frame data.
        }
        liveStatus = {
          ...liveStatus,
          state: "reconnecting",
          state_label: "Reconnexion…",
          last_error: message,
        };
        emitUpdate(null);
      }
    });

    source.onerror = () => {
      if (activeSource !== source) return;
      liveStatus = {
        ...liveStatus,
        state: "reconnecting",
        state_label: "Reconnexion…",
      };
      emitUpdate(null);
    };

    return Promise.resolve({ ...liveStatus });
  }

  function listenLiveUpdates(
    onUpdate: (update: LiveUpdate) => void,
  ): Promise<() => void> {
    listeners.add(onUpdate);
    return Promise.resolve(() => {
      listeners.delete(onUpdate);
      if (listeners.size === 0) {
        closeLiveSource();
      }
    });
  }

  const api = {
    dashboardConfig: (): Promise<DashboardConfigView> =>
      Promise.resolve({
        api_url: baseUrl || getOrigin(),
        valid: true,
        error: null,
      }),

    startLocalDaemon: async (): Promise<LocalDaemonStartResult> => ({
      status: "not_installed",
      spawned: false,
      authenticated: false,
      binary_path: null,
      message:
        "Le démarrage automatique du daemon local est disponible uniquement dans l'application desktop Tacet.",
    }),

    connectDaemon: async (url: string): Promise<DashboardConfigView> => {
      const normalized = normalizeBaseUrl(url, getOrigin());
      baseUrl = normalized;
      bearerToken = null;
      await stopLive();
      return {
        api_url: baseUrl || getOrigin(),
        valid: true,
        error: null,
      };
    },

    authStatus: async (): Promise<AuthStatus> => {
      try {
        const res = await requestJson<{
          current_session_id?: string | null;
          mode?: string | null;
          auth_mode?: string | null;
        }>("GET", "/v1/auth/sessions");
        const reportedMode = (res.mode ?? res.auth_mode ?? "")
          .trim()
          .toLowerCase();
        if (reportedMode === "local_ipc" || reportedMode === "local") {
          return { authenticated: true, mode: reportedMode };
        }
        if (
          typeof res.current_session_id === "string" &&
          res.current_session_id.length > 0
        ) {
          return { authenticated: true, mode: "paired" };
        }
      } catch {
        // Fall back to in-memory token state when offline.
      }
      if (bearerToken) {
        return { authenticated: true, mode: "token" };
      }
      return { authenticated: false, mode: "none" };
    },

    setBearerToken: (token: string | null): Promise<AuthStatus> => {
      const trimmed = token?.trim() ?? "";
      bearerToken = trimmed.length > 0 ? trimmed : null;
      return Promise.resolve({
        authenticated: bearerToken !== null,
        mode: bearerToken !== null ? "token" : "none",
      });
    },

    pairWithCode: async (code: string): Promise<AuthStatus> => {
      await requestJson<Record<string, unknown>>("POST", "/v1/auth/pair", {
        code: code.trim(),
      });
      bearerToken = null;
      return { authenticated: true, mode: "paired" };
    },

    logoutAuth: async (): Promise<AuthStatus> => {
      try {
        await requestJson<Record<string, unknown>>("POST", "/v1/auth/logout");
      } catch {
        // Always clear local auth state even if the cookie was already expired.
      }
      bearerToken = null;
      return { authenticated: false, mode: "none" };
    },

    fetchAuthSessions: (): Promise<Record<string, unknown>> =>
      requestJson<Record<string, unknown>>("GET", "/v1/auth/sessions"),

    mintPairingCode: (): Promise<MintedPairingCode> =>
      requestJson<MintedPairingCode>("POST", "/v1/auth/pairing-codes", {}),

    revokeAuthSession: (id: string): Promise<Record<string, unknown>> => {
      const trimmed = id.trim();
      if (!trimmed) {
        throw new Error("Identifiant de session invalide.");
      }
      return requestJson<Record<string, unknown>>(
        "POST",
        "/v1/auth/sessions/revoke",
        { session_id: trimmed },
      );
    },

    fetchHealth: async (): Promise<HealthView> => {
      const raw = await requestJson<RawHealthSnapshot>("GET", "/v1/health");
      return mapHealthSnapshot(raw);
    },

    fetchSessions: async (
      limit = 50,
      before?: string | null,
    ): Promise<SessionsPageView> => {
      const bounded = clamp(limit, 1, MAX_SESSIONS_LIMIT);
      let path = `/v1/sessions?limit=${bounded}`;
      if (before && !before.includes("&") && !before.includes("#")) {
        path += `&before=${before}`;
      }
      const raw = await requestJson<RawSessionsPage>("GET", path);
      return mapSessionsPage(raw);
    },

    createSession: (title?: string): Promise<Record<string, unknown>> => {
      const trimmed = title?.trim() ?? "";
      return requestJson<Record<string, unknown>>(
        "POST",
        "/v1/sessions",
        trimmed ? { title: trimmed } : {},
      );
    },

    renameSession: (
      session: string,
      title: string,
    ): Promise<Record<string, unknown>> => {
      const segment = encodePathSegment(session);
      return requestJson<Record<string, unknown>>(
        "PATCH",
        `/v1/sessions/${segment}`,
        { title: title.trim() },
      );
    },

    deleteSession: (session: string): Promise<Record<string, unknown>> => {
      const segment = encodePathSegment(session);
      return requestJson<Record<string, unknown>>(
        "DELETE",
        `/v1/sessions/${segment}`,
      );
    },

    fetchSession: async (session: string): Promise<SessionDetailView> => {
      const segment = encodePathSegment(session);
      const raw = await requestJson<RawSessionDetail>(
        "GET",
        `/v1/sessions/${segment}`,
      );
      return mapSessionDetail(raw, session);
    },

    sendTurn: (
      session: string,
      prompt: string,
      agent?: string,
      attachments?: Array<{
        name: string;
        mime_type: string;
        text?: string;
        size_bytes?: number;
      }>,
    ): Promise<Record<string, unknown>> => {
      const segment = encodePathSegment(session);
      const payload: Record<string, unknown> = { prompt };
      const trimmedAgent = agent?.trim() ?? "";
      if (trimmedAgent) {
        payload.agent = trimmedAgent;
      }
      if (attachments && attachments.length > 0) {
        payload.attachments = attachments;
      }
      return requestJson<Record<string, unknown>>(
        "POST",
        `/v1/sessions/${segment}/turns`,
        payload,
        LONG_REQUEST_TIMEOUT_MS,
      );
    },

    interruptSession: (session: string): Promise<Record<string, unknown>> => {
      const segment = encodePathSegment(session);
      return requestJson<Record<string, unknown>>(
        "POST",
        `/v1/sessions/${segment}/interrupt`,
        {},
      );
    },

    fetchApprovals: (): Promise<Record<string, unknown>> =>
      requestJson<Record<string, unknown>>("GET", "/v1/approvals"),

    decideApproval: (
      id: string,
      approve: boolean,
    ): Promise<Record<string, unknown>> => {
      const segment = encodePathSegment(id);
      const action = approve ? "approve" : "deny";
      return requestJson<Record<string, unknown>>(
        "POST",
        `/v1/approvals/${segment}/${action}`,
        {},
      );
    },

    fetchBrowserSessions: (): Promise<Record<string, unknown>> =>
      requestJson<Record<string, unknown>>("GET", "/v1/browser/sessions"),

    fetchBrowserSession: (agent: string): Promise<Record<string, unknown>> => {
      const segment = encodePathSegment(agent);
      return requestJson<Record<string, unknown>>(
        "GET",
        `/v1/browser/sessions/${segment}`,
      );
    },

    startBrowserSession: (agent: string): Promise<Record<string, unknown>> => {
      const trimmed = agent.trim();
      if (!trimmed) {
        throw new Error("Nom d'agent requis pour démarrer le navigateur.");
      }
      return requestJson<Record<string, unknown>>("POST", "/v1/browser/sessions", {
        agent: trimmed,
      });
    },

    browserAction: (
      agent: string,
      payload: Record<string, unknown>,
    ): Promise<Record<string, unknown>> => {
      const segment = encodePathSegment(agent);
      return requestJson<Record<string, unknown>>(
        "POST",
        `/v1/browser/sessions/${segment}/actions`,
        payload,
      );
    },

    browserHumanAction: (
      agent: string,
      payload: Record<string, unknown>,
    ): Promise<Record<string, unknown>> => {
      const segment = encodePathSegment(agent);
      return requestJson<Record<string, unknown>>(
        "POST",
        `/v1/browser/sessions/${segment}/human-actions`,
        payload,
      );
    },

    browserTakeover: (agent: string): Promise<Record<string, unknown>> => {
      const segment = encodePathSegment(agent);
      return requestJson<Record<string, unknown>>(
        "POST",
        `/v1/browser/sessions/${segment}/takeover`,
        {},
      );
    },

    browserHandback: (agent: string): Promise<Record<string, unknown>> => {
      const segment = encodePathSegment(agent);
      return requestJson<Record<string, unknown>>(
        "POST",
        `/v1/browser/sessions/${segment}/handback`,
        {},
      );
    },

    setBrowserTabPermission: (
      agent: string,
      tabId: string,
      granted: boolean,
    ): Promise<Record<string, unknown>> => {
      const agentSegment = encodePathSegment(agent);
      const tabSegment = encodePathSegment(tabId);
      return requestJson<Record<string, unknown>>(
        "POST",
        `/v1/browser/sessions/${agentSegment}/tabs/${tabSegment}/permission`,
        { granted },
      );
    },

    teardownBrowserSession: (agent: string): Promise<Record<string, unknown>> => {
      const segment = encodePathSegment(agent);
      return requestJson<Record<string, unknown>>(
        "POST",
        `/v1/browser/sessions/${segment}/teardown`,
        {},
      );
    },

    fetchTasks: (limit = 30): Promise<Record<string, unknown>> => {
      const bounded = clamp(limit, 1, MAX_TASKS_LIMIT);
      return requestJson<Record<string, unknown>>(
        "GET",
        `/v1/tasks?limit=${bounded}`,
      );
    },

    fetchTask: (id: string): Promise<Record<string, unknown>> => {
      const segment = encodePathSegment(id);
      return requestJson<Record<string, unknown>>("GET", `/v1/tasks/${segment}`);
    },

    fetchRoutines: (limit = 50): Promise<Record<string, unknown>> => {
      const bounded = clamp(limit, 1, 200);
      return requestJson<Record<string, unknown>>(
        "GET",
        `/v1/routines?limit=${bounded}`,
      );
    },

    fetchRoutine: (id: string): Promise<Record<string, unknown>> => {
      const segment = encodePathSegment(id);
      return requestJson<Record<string, unknown>>(
        "GET",
        `/v1/routines/${segment}`,
      );
    },

    createRoutine: (
      payload: Record<string, unknown>,
    ): Promise<Record<string, unknown>> =>
      requestJson<Record<string, unknown>>("POST", "/v1/routines", payload),

    updateRoutine: (
      id: string,
      payload: Record<string, unknown>,
    ): Promise<Record<string, unknown>> => {
      const segment = encodePathSegment(id);
      return requestJson<Record<string, unknown>>(
        "PUT",
        `/v1/routines/${segment}`,
        payload,
      );
    },

    deleteRoutine: (id: string): Promise<Record<string, unknown>> => {
      const segment = encodePathSegment(id);
      return requestJson<Record<string, unknown>>(
        "DELETE",
        `/v1/routines/${segment}`,
      );
    },

    runRoutine: (id: string): Promise<Record<string, unknown>> => {
      const segment = encodePathSegment(id);
      return requestJson<Record<string, unknown>>(
        "POST",
        `/v1/routines/${segment}/run`,
        {},
      );
    },

    fetchRoutineRuns: (
      id: string,
      limit = 20,
    ): Promise<Record<string, unknown>> => {
      const segment = encodePathSegment(id);
      const bounded = clamp(limit, 1, 100);
      return requestJson<Record<string, unknown>>(
        "GET",
        `/v1/routines/${segment}/runs?limit=${bounded}`,
      );
    },

    fetchTriggers: (): Promise<Record<string, unknown>> =>
      requestJson<Record<string, unknown>>("GET", "/v1/triggers"),

    pollTriggers: (): Promise<Record<string, unknown>> =>
      requestJson<Record<string, unknown>>("POST", "/v1/triggers/poll", {}),

    launchTask: (
      input: string,
      options?: { push?: boolean; pr?: boolean; agent?: string },
    ): Promise<Record<string, unknown>> => {
      const payload: Record<string, unknown> = {
        input,
        push: Boolean(options?.push),
        pr: Boolean(options?.pr),
      };
      const trimmedAgent = options?.agent?.trim() ?? "";
      if (trimmedAgent) {
        payload.agent = trimmedAgent;
      }
      return requestJson<Record<string, unknown>>(
        "POST",
        "/v1/tasks",
        payload,
        LONG_REQUEST_TIMEOUT_MS,
      );
    },

    validatePr: (number: number): Promise<Record<string, unknown>> =>
      requestJson<Record<string, unknown>>(
        "POST",
        `/v1/prs/${Math.trunc(number)}/validate`,
        {},
      ),

    fetchConnectors: async (): Promise<ConnectorsView> => {
      const raw = await requestJson<Record<string, unknown>>(
        "GET",
        "/v1/connectors",
      );
      return mapConnectorsView(raw);
    },

    fetchConnector: async (id: string): Promise<ConnectorBinding> => {
      const segment = encodePathSegment(id);
      const raw = await requestJson<Record<string, unknown>>(
        "GET",
        `/v1/connectors/${segment}`,
      );
      return mapConnectorBinding(raw);
    },

    activateConnector: async (
      payload: ActivateConnectorPayload,
    ): Promise<ConnectorBinding> => {
      const body: Record<string, unknown> = {
        template: payload.template,
        agent: payload.agent,
        config: payload.config,
        credentials: payload.credentials,
      };
      const trimmedName = payload.name?.trim() ?? "";
      if (trimmedName) {
        body.name = trimmedName;
      }
      const raw = await requestJson<Record<string, unknown>>(
        "POST",
        "/v1/connectors",
        body,
      );
      return mapConnectorBinding(raw);
    },

    revokeConnector: (id: string): Promise<Record<string, unknown>> => {
      const segment = encodePathSegment(id);
      return requestJson<Record<string, unknown>>(
        "DELETE",
        `/v1/connectors/${segment}`,
      );
    },

    fetchMemory: (
      query?: string,
      category?: string,
      scope?: string,
    ): Promise<Record<string, unknown>> => {
      const params: string[] = [];
      const q = query?.trim() ?? "";
      const cat = category?.trim() ?? "";
      const sc = scope?.trim() ?? "";
      if (q) {
        params.push(`q=${encodeURIComponent(q)}`);
      }
      if (cat) {
        params.push(`category=${encodeURIComponent(cat)}`);
      }
      if (sc) {
        params.push(`scope=${encodeURIComponent(sc)}`);
      }
      const suffix = params.length > 0 ? `?${params.join("&")}` : "";
      return requestJson<Record<string, unknown>>("GET", `/v1/memory${suffix}`);
    },

    createMemory: (
      category: string,
      content: string,
      source: string,
      scope?: string,
    ): Promise<Record<string, unknown>> => {
      const payload: Record<string, unknown> = { category, content, source };
      const trimmedScope = scope?.trim() ?? "";
      if (trimmedScope) {
        payload.scope = trimmedScope;
      }
      return requestJson<Record<string, unknown>>("POST", "/v1/memory", payload);
    },

    updateMemory: (
      id: number,
      category: string,
      content: string,
      source: string,
    ): Promise<Record<string, unknown>> =>
      requestJson<Record<string, unknown>>("PUT", `/v1/memory/${Math.trunc(id)}`, {
        category,
        content,
        source,
      }),

    deleteMemory: (id: number): Promise<Record<string, unknown>> =>
      requestJson<Record<string, unknown>>(
        "DELETE",
        `/v1/memory/${Math.trunc(id)}`,
      ),

    purgeMemory: (category?: string): Promise<Record<string, unknown>> => {
      const trimmed = category?.trim() ?? "";
      return requestJson<Record<string, unknown>>(
        "POST",
        "/v1/memory/purge",
        trimmed ? { category: trimmed } : {},
      );
    },

    fetchDrivers: (): Promise<Record<string, unknown>> =>
      requestJson<Record<string, unknown>>("GET", "/v1/drivers"),

    fetchPlanning: (): Promise<Record<string, unknown>> =>
      requestJson<Record<string, unknown>>("GET", "/v1/planning"),

    fetchSettings: (): Promise<Record<string, unknown>> =>
      requestJson<Record<string, unknown>>("GET", "/v1/settings"),

    saveActiveDriver: (
      driver: string,
      model?: string | null,
    ): Promise<Record<string, unknown>> =>
      requestJson<Record<string, unknown>>("PUT", "/v1/settings/driver", {
        driver: driver.trim(),
        model: model && model.trim() ? model.trim() : null,
      }),

    saveDriverDefaultModel: (
      kind: string,
      model?: string | null,
    ): Promise<Record<string, unknown>> =>
      requestJson<Record<string, unknown>>(
        "PUT",
        `/v1/settings/drivers/${encodeURIComponent(kind.trim().toLowerCase())}/default-model`,
        {
          model: model && model.trim() ? model.trim() : null,
        },
      ),

    fetchPermissions: (): Promise<Record<string, unknown>> =>
      requestJson<Record<string, unknown>>("GET", "/v1/permissions"),

    savePermissions: (
      rules: Record<string, unknown>,
    ): Promise<Record<string, unknown>> =>
      requestJson<Record<string, unknown>>("PUT", "/v1/permissions", rules),

    fetchTeam: (): Promise<Record<string, unknown>> =>
      requestJson<Record<string, unknown>>("GET", "/v1/team"),

    stopTeam: (): Promise<Record<string, unknown>> =>
      requestJson<Record<string, unknown>>("POST", "/v1/team/stop", {}),

    stopAgent: (name: string): Promise<Record<string, unknown>> => {
      const segment = encodePathSegment(name);
      return requestJson<Record<string, unknown>>(
        "POST",
        `/v1/agents/${segment}/stop`,
        {},
      );
    },

    fetchAgents: (): Promise<Record<string, unknown>> =>
      requestJson<Record<string, unknown>>("GET", "/v1/agents"),

    fetchAgentPresets: (): Promise<Record<string, unknown>> =>
      requestJson<Record<string, unknown>>("GET", "/v1/agents/presets"),

    fetchAgent: (name: string): Promise<Record<string, unknown>> => {
      const segment = encodePathSegment(name);
      return requestJson<Record<string, unknown>>("GET", `/v1/agents/${segment}`);
    },

    createAgent: (
      profile: Record<string, unknown>,
    ): Promise<Record<string, unknown>> =>
      requestJson<Record<string, unknown>>("POST", "/v1/agents", profile),

    updateAgent: (
      name: string,
      profile: Record<string, unknown>,
    ): Promise<Record<string, unknown>> => {
      const segment = encodePathSegment(name);
      return requestJson<Record<string, unknown>>(
        "PUT",
        `/v1/agents/${segment}`,
        profile,
      );
    },

    deleteAgent: (name: string): Promise<Record<string, unknown>> => {
      const segment = encodePathSegment(name);
      return requestJson<Record<string, unknown>>(
        "DELETE",
        `/v1/agents/${segment}`,
      );
    },

    fetchSessionHandoffs: (
      session: string,
      limit = 20,
    ): Promise<Record<string, unknown>> => {
      const segment = encodePathSegment(session);
      const bounded = clamp(limit, 1, 100);
      return requestJson<Record<string, unknown>>(
        "GET",
        `/v1/sessions/${segment}/handoffs?limit=${bounded}`,
      );
    },

    fetchAudit: (limit = 50): Promise<Record<string, unknown>> => {
      const bounded = clamp(limit, 1, MAX_AUDIT_LIMIT);
      return requestJson<Record<string, unknown>>(
        "GET",
        `/v1/audit?limit=${bounded}`,
      );
    },

    fetchAuditIntegrity: (): Promise<Record<string, unknown>> =>
      requestJson<Record<string, unknown>>("GET", "/v1/audit/integrity"),

    exportAudit: (limit = 100): Promise<Record<string, unknown>> => {
      const bounded = clamp(limit, 1, MAX_AUDIT_EXPORT_LIMIT);
      return requestJson<Record<string, unknown>>(
        "GET",
        `/v1/audit/export?limit=${bounded}`,
      );
    },

    searchArchive: (
      query?: string,
      session?: string,
      limit = 20,
    ): Promise<Record<string, unknown>> => {
      const bounded = clamp(limit, 1, MAX_ARCHIVE_SEARCH_LIMIT);
      const params = [`limit=${bounded}`];
      const q = query?.trim() ?? "";
      const sid = session?.trim() ?? "";
      if (q) {
        params.push(`query=${encodeURIComponent(q)}`);
      }
      if (sid) {
        params.push(`session_id=${encodeURIComponent(sid)}`);
      }
      return requestJson<Record<string, unknown>>(
        "GET",
        `/v1/archive/search?${params.join("&")}`,
      );
    },

    fetchSessionSummary: (
      session: string,
      maxChars?: number,
    ): Promise<Record<string, unknown>> => {
      const segment = encodePathSegment(session);
      const suffix =
        maxChars !== undefined
          ? `?max_chars=${clamp(maxChars, 1, MAX_SESSION_SUMMARY_CHARS)}`
          : "";
      return requestJson<Record<string, unknown>>(
        "GET",
        `/v1/sessions/${segment}/summary${suffix}`,
      );
    },

    emergencyStop: (): Promise<Record<string, unknown>> =>
      requestJson<Record<string, unknown>>("POST", "/v1/emergency-stop", {
        source: "ui",
      }),

    emergencyReset: (): Promise<Record<string, unknown>> =>
      requestJson<Record<string, unknown>>("POST", "/v1/emergency-stop/reset", {
        source: "ui",
      }),

    startLive,
    stopLive,
  };

  return {
    api,
    listenLiveUpdates,
  };
}

export const httpTransport = createHttpTransport();
