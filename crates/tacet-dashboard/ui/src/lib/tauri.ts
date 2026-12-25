import type {
  ActivateConnectorPayload,
  AuthStatus,
  ConnectorBinding,
  ConnectorsView,
  DashboardConfigView,
  DesktopHealthView,
  DesktopUpdateView,
  HealthView,
  LiveStatusView,
  LiveUpdate,
  LocalDaemonStartResult,
  MessageView,
  MintedPairingCode,
  SessionDetailView,
  SessionsPageView,
} from "../types";
import {
  formatTimestamp,
  httpTransport,
  mapConnectorBinding,
  mapConnectorsView,
  mapHealthSnapshot,
} from "./httpTransport.ts";

interface TauriCore {
  invoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T>;
}

interface TauriEvent {
  listen<T>(
    event: string,
    handler: (event: { payload: T }) => void,
  ): Promise<() => void>;
}

interface GlobalTauri {
  core: TauriCore;
  event: TauriEvent;
}

declare global {
  interface Window {
    __TAURI__?: GlobalTauri;
  }
}

function getTauri(): GlobalTauri {
  if (typeof window === "undefined" || !window.__TAURI__?.core) {
    throw new Error(
      "L'interface Tauri n'est pas disponible dans cet environnement.",
    );
  }
  return window.__TAURI__;
}

export function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && Boolean(window.__TAURI__?.core);
}

export async function invoke<T>(
  cmd: string,
  args?: Record<string, unknown>,
): Promise<T> {
  return getTauri().core.invoke<T>(cmd, args);
}

interface RawDesktopTextContent {
  full?: string;
  preview?: string;
  truncated?: boolean;
  total_chars?: number;
}

interface RawDesktopMessageView {
  position?: number;
  role?: string;
  role_label?: string;
  agent?: string | null;
  content?: string | RawDesktopTextContent | null;
  created_at?: string | number;
  created_at_label?: string;
}

interface RawDesktopSessionDetailView {
  id?: string;
  session_id?: string;
  title?: string | null;
  created_at?: string | number;
  updated_at?: string | number;
  created_at_label?: string;
  updated_at_label?: string;
  members?: string[];
  messages?: RawDesktopMessageView[];
}

const ROLE_LABELS: Record<MessageView["role"], string> = {
  system: "Système",
  user: "Utilisateur",
  assistant: "Assistant",
};

function normalizeRole(rawRole: unknown): MessageView["role"] {
  if (rawRole === "system" || rawRole === "user" || rawRole === "assistant") {
    return rawRole;
  }
  return "assistant";
}

function normalizeTextContent(content: unknown): string {
  if (typeof content === "string") {
    return content;
  }
  if (content && typeof content === "object") {
    const payload = content as RawDesktopTextContent;
    if (typeof payload.full === "string") {
      return payload.full;
    }
    if (typeof payload.preview === "string") {
      return payload.preview;
    }
  }
  return "";
}

function normalizeTimestamp(label: unknown, value: unknown): string {
  if (typeof label === "string" && label.trim().length > 0) {
    return label;
  }
  if (typeof value === "string" && value.trim().length > 0) {
    return value;
  }
  if (typeof value === "number" && Number.isFinite(value)) {
    return formatTimestamp(value);
  }
  return "—";
}

/**
 * Maps the Rust desktop view shape (`session_id`, `TextContent` bodies,
 * numeric and `*_label` timestamps) to the shared UI `SessionDetailView`
 * contract used by both the web transport and `ChatView`.
 */
export function mapTauriSessionDetail(
  raw: RawDesktopSessionDetailView | null | undefined,
  fallbackId: string,
): SessionDetailView {
  const rawMessages = Array.isArray(raw?.messages) ? raw.messages : [];
  const messages: MessageView[] = [...rawMessages]
    .sort((left, right) => (left?.position ?? 0) - (right?.position ?? 0))
    .map((message, index) => {
      const role = normalizeRole(message?.role);
      const position =
        typeof message?.position === "number" ? message.position : index;
      const roleLabel =
        typeof message?.role_label === "string" && message.role_label
          ? message.role_label
          : ROLE_LABELS[role];
      const agent =
        typeof message?.agent === "string" ? message.agent : null;
      return {
        position,
        role,
        role_label: roleLabel,
        agent,
        content: normalizeTextContent(message?.content),
        created_at: normalizeTimestamp(
          message?.created_at_label,
          message?.created_at,
        ),
      };
    });
  const rawId =
    typeof raw?.session_id === "string" && raw.session_id
      ? raw.session_id
      : typeof raw?.id === "string" && raw.id
        ? raw.id
        : fallbackId;
  const members = Array.isArray(raw?.members)
    ? raw.members.filter(
        (member): member is string => typeof member === "string",
      )
    : undefined;
  return {
    id: rawId,
    title: typeof raw?.title === "string" ? raw.title : null,
    created_at: normalizeTimestamp(raw?.created_at_label, raw?.created_at),
    updated_at: normalizeTimestamp(raw?.updated_at_label, raw?.updated_at),
    members,
    messages,
  };
}

export async function listenLiveUpdates(
  onUpdate: (update: LiveUpdate) => void,
): Promise<() => void> {
  if (isTauriRuntime()) {
    if (!window.__TAURI__?.event) {
      return () => {};
    }
    return window.__TAURI__.event.listen<LiveUpdate>("live-update", (ev) => {
      onUpdate(ev.payload);
    });
  }
  return httpTransport.listenLiveUpdates(onUpdate);
}

export const api = {
  dashboardConfig: () =>
    isTauriRuntime()
      ? invoke<DashboardConfigView>("dashboard_config")
      : httpTransport.api.dashboardConfig(),
  startLocalDaemon: () =>
    isTauriRuntime()
      ? invoke<LocalDaemonStartResult>("start_local_daemon")
      : httpTransport.api.startLocalDaemon(),
  connectDaemon: (url: string) =>
    isTauriRuntime()
      ? invoke<DashboardConfigView>("connect_daemon", { url })
      : httpTransport.api.connectDaemon(url),
  authStatus: () =>
    isTauriRuntime()
      ? invoke<AuthStatus>("auth_status")
      : httpTransport.api.authStatus(),
  setBearerToken: (token: string | null) =>
    isTauriRuntime()
      ? invoke<AuthStatus>("set_bearer_token", { token })
      : httpTransport.api.setBearerToken(token),
  pairWithCode: (code: string) =>
    isTauriRuntime()
      ? invoke<AuthStatus>("pair_with_code", { code })
      : httpTransport.api.pairWithCode(code),
  logoutAuth: () =>
    isTauriRuntime()
      ? invoke<AuthStatus>("logout_auth")
      : httpTransport.api.logoutAuth(),
  fetchAuthSessions: () =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("fetch_auth_sessions")
      : httpTransport.api.fetchAuthSessions(),
  mintPairingCode: () =>
    isTauriRuntime()
      ? invoke<MintedPairingCode>("mint_pairing_code")
      : httpTransport.api.mintPairingCode(),
  revokeAuthSession: (id: string) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("revoke_auth_session", { id })
      : httpTransport.api.revokeAuthSession(id),

  fetchHealth: async (): Promise<HealthView> => {
    if (isTauriRuntime()) {
      const raw = await invoke<DesktopHealthView>("fetch_health");
      return mapHealthSnapshot(raw);
    }
    return httpTransport.api.fetchHealth();
  },
  fetchSessions: (limit = 50, before?: string | null) =>
    isTauriRuntime()
      ? invoke<SessionsPageView>("fetch_sessions", {
          limit,
          before: before ?? undefined,
        })
      : httpTransport.api.fetchSessions(limit, before),
  createSession: (title?: string) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("create_session", {
          title: title || undefined,
        })
      : httpTransport.api.createSession(title),
  renameSession: (session: string, title: string) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("rename_session", { session, title })
      : httpTransport.api.renameSession(session, title),
  deleteSession: (session: string) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("delete_session", { session })
      : httpTransport.api.deleteSession(session),
  fetchSession: async (session: string): Promise<SessionDetailView> => {
    if (isTauriRuntime()) {
      const raw = await invoke<RawDesktopSessionDetailView>("fetch_session", {
        session,
      });
      return mapTauriSessionDetail(raw, session);
    }
    return httpTransport.api.fetchSession(session);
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
  ) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("send_turn", {
          session,
          prompt,
          agent: agent || undefined,
          attachments: attachments?.length ? attachments : undefined,
        })
      : httpTransport.api.sendTurn(session, prompt, agent, attachments),
  interruptSession: (session: string) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("interrupt_session", { session })
      : httpTransport.api.interruptSession(session),

  fetchApprovals: () =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("fetch_approvals")
      : httpTransport.api.fetchApprovals(),
  decideApproval: (id: string, approve: boolean) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("decide_approval", { id, approve })
      : httpTransport.api.decideApproval(id, approve),

  fetchBrowserSessions: () =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("fetch_browser_sessions")
      : httpTransport.api.fetchBrowserSessions(),
  fetchBrowserSession: (agent: string) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("fetch_browser_session", { agent })
      : httpTransport.api.fetchBrowserSession(agent),
  startBrowserSession: (agent: string) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("start_browser_session", { agent })
      : httpTransport.api.startBrowserSession(agent),
  browserAction: (agent: string, payload: Record<string, unknown>) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("browser_action", { agent, payload })
      : httpTransport.api.browserAction(agent, payload),
  browserHumanAction: (agent: string, payload: Record<string, unknown>) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("browser_human_action", { agent, payload })
      : httpTransport.api.browserHumanAction(agent, payload),
  browserTakeover: (agent: string) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("browser_takeover", { agent })
      : httpTransport.api.browserTakeover(agent),
  browserHandback: (agent: string) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("browser_handback", { agent })
      : httpTransport.api.browserHandback(agent),
  setBrowserTabPermission: (agent: string, tabId: string, granted: boolean) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("set_browser_tab_permission", {
          agent,
          tabId,
          granted,
        })
      : httpTransport.api.setBrowserTabPermission(agent, tabId, granted),
  teardownBrowserSession: (agent: string) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("teardown_browser_session", { agent })
      : httpTransport.api.teardownBrowserSession(agent),

  fetchTasks: (limit = 30) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("fetch_tasks", { limit })
      : httpTransport.api.fetchTasks(limit),
  fetchTask: (id: string) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("fetch_task", { id })
      : httpTransport.api.fetchTask(id),
  fetchRoutines: (limit = 50) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("fetch_routines", { limit })
      : httpTransport.api.fetchRoutines(limit),
  fetchRoutine: (id: string) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("fetch_routine", { id })
      : httpTransport.api.fetchRoutine(id),
  createRoutine: (payload: Record<string, unknown>) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("create_routine", { payload })
      : httpTransport.api.createRoutine(payload),
  updateRoutine: (id: string, payload: Record<string, unknown>) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("update_routine", { id, payload })
      : httpTransport.api.updateRoutine(id, payload),
  deleteRoutine: (id: string) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("delete_routine", { id })
      : httpTransport.api.deleteRoutine(id),
  runRoutine: (id: string) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("run_routine", { id })
      : httpTransport.api.runRoutine(id),
  fetchRoutineRuns: (id: string, limit = 20) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("fetch_routine_runs", { id, limit })
      : httpTransport.api.fetchRoutineRuns(id, limit),
  fetchTriggers: () =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("fetch_triggers")
      : httpTransport.api.fetchTriggers(),
  pollTriggers: () =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("poll_triggers")
      : httpTransport.api.pollTriggers(),
  launchTask: (
    input: string,
    options?: { push?: boolean; pr?: boolean; agent?: string },
  ) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("launch_task", {
          input,
          push: options?.push ?? false,
          pr: options?.pr ?? false,
          agent: options?.agent || undefined,
        })
      : httpTransport.api.launchTask(input, options),
  validatePr: (number: number) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("validate_pr", { number })
      : httpTransport.api.validatePr(number),

  fetchConnectors: async (): Promise<ConnectorsView> => {
    if (isTauriRuntime()) {
      const raw = await invoke<Record<string, unknown>>("fetch_connectors");
      return mapConnectorsView(raw);
    }
    return httpTransport.api.fetchConnectors();
  },
  fetchConnector: async (id: string): Promise<ConnectorBinding> => {
    if (isTauriRuntime()) {
      const raw = await invoke<Record<string, unknown>>("fetch_connector", {
        id,
      });
      return mapConnectorBinding(raw);
    }
    return httpTransport.api.fetchConnector(id);
  },
  activateConnector: async (
    payload: ActivateConnectorPayload,
  ): Promise<ConnectorBinding> => {
    if (isTauriRuntime()) {
      const raw = await invoke<Record<string, unknown>>("activate_connector", {
        payload,
      });
      return mapConnectorBinding(raw);
    }
    return httpTransport.api.activateConnector(payload);
  },
  revokeConnector: (id: string) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("revoke_connector", { id })
      : httpTransport.api.revokeConnector(id),

  fetchMemory: (query?: string, category?: string, scope?: string) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("fetch_memory", {
          query: query || undefined,
          category: category || undefined,
          scope: scope || undefined,
        })
      : httpTransport.api.fetchMemory(query, category, scope),
  createMemory: (
    category: string,
    content: string,
    source: string,
    scope?: string,
  ) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("create_memory", {
          category,
          content,
          source,
          scope: scope || undefined,
        })
      : httpTransport.api.createMemory(category, content, source, scope),
  updateMemory: (
    id: number,
    category: string,
    content: string,
    source: string,
  ) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("update_memory", {
          id,
          category,
          content,
          source,
        })
      : httpTransport.api.updateMemory(id, category, content, source),
  deleteMemory: (id: number) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("delete_memory", { id })
      : httpTransport.api.deleteMemory(id),
  purgeMemory: (category?: string) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("purge_memory", {
          category: category || undefined,
        })
      : httpTransport.api.purgeMemory(category),

  fetchDrivers: () =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("fetch_drivers")
      : httpTransport.api.fetchDrivers(),
  fetchPlanning: () =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("fetch_planning")
      : httpTransport.api.fetchPlanning(),
  fetchSettings: () =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("fetch_settings")
      : httpTransport.api.fetchSettings(),
  saveActiveDriver: (driver: string, model?: string | null) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("save_active_driver", {
          driver,
          model: model && model.trim() ? model.trim() : null,
        })
      : httpTransport.api.saveActiveDriver(driver, model),
  saveDriverDefaultModel: (kind: string, model?: string | null) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("save_driver_default_model", {
          kind,
          model: model && model.trim() ? model.trim() : null,
        })
      : httpTransport.api.saveDriverDefaultModel(kind, model),
  fetchPermissions: () =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("fetch_permissions")
      : httpTransport.api.fetchPermissions(),
  savePermissions: (rules: Record<string, unknown>) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("save_permissions", { rules })
      : httpTransport.api.savePermissions(rules),
  fetchTeam: () =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("fetch_team")
      : httpTransport.api.fetchTeam(),
  stopTeam: () =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("stop_team")
      : httpTransport.api.stopTeam(),
  stopAgent: (name: string) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("stop_agent", { name })
      : httpTransport.api.stopAgent(name),
  fetchAgents: () =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("fetch_agents")
      : httpTransport.api.fetchAgents(),
  fetchAgentPresets: () =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("fetch_agent_presets")
      : httpTransport.api.fetchAgentPresets(),
  fetchAgent: (name: string) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("fetch_agent", { name })
      : httpTransport.api.fetchAgent(name),
  createAgent: (profile: Record<string, unknown>) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("create_agent", { profile })
      : httpTransport.api.createAgent(profile),
  updateAgent: (name: string, profile: Record<string, unknown>) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("update_agent", { name, profile })
      : httpTransport.api.updateAgent(name, profile),
  deleteAgent: (name: string) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("delete_agent", { name })
      : httpTransport.api.deleteAgent(name),
  fetchSessionHandoffs: (session: string, limit = 20) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("fetch_session_handoffs", {
          session,
          limit,
        })
      : httpTransport.api.fetchSessionHandoffs(session, limit),
  fetchAudit: (limit = 50) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("fetch_audit", { limit })
      : httpTransport.api.fetchAudit(limit),
  fetchAuditIntegrity: () =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("fetch_audit_integrity")
      : httpTransport.api.fetchAuditIntegrity(),
  exportAudit: (limit = 100) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("export_audit", { limit })
      : httpTransport.api.exportAudit(limit),
  searchArchive: (query?: string, session?: string, limit = 20) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("search_archive", {
          query: query || undefined,
          session: session || undefined,
          limit,
        })
      : httpTransport.api.searchArchive(query, session, limit),
  fetchSessionSummary: (session: string, maxChars?: number) =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("fetch_session_summary", {
          session,
          maxChars: maxChars ?? undefined,
        })
      : httpTransport.api.fetchSessionSummary(session, maxChars),
  emergencyStop: () =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("emergency_stop")
      : httpTransport.api.emergencyStop(),
  emergencyReset: () =>
    isTauriRuntime()
      ? invoke<Record<string, unknown>>("emergency_reset")
      : httpTransport.api.emergencyReset(),

  startLive: () =>
    isTauriRuntime()
      ? invoke<LiveStatusView>("start_live")
      : httpTransport.api.startLive(),
  stopLive: () =>
    isTauriRuntime()
      ? invoke<LiveStatusView>("stop_live")
      : httpTransport.api.stopLive(),

  desktopVersion: () =>
    isTauriRuntime()
      ? invoke<string>("desktop_version")
      : Promise.resolve<string | null>(null),
  checkDesktopUpdate: () =>
    isTauriRuntime()
      ? invoke<DesktopUpdateView>("check_desktop_update")
      : Promise.reject(new Error("Mises à jour disponibles uniquement dans l'application desktop.")),
  installDesktopUpdate: () =>
    isTauriRuntime()
      ? invoke<void>("install_desktop_update")
      : Promise.reject(new Error("Mises à jour disponibles uniquement dans l'application desktop.")),
};
