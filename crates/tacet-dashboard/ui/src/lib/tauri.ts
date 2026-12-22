import type {
  AuthStatus,
  DashboardConfigView,
  HealthView,
  LiveStatusView,
  LiveUpdate,
  SessionDetailView,
  SessionsPageView,
} from "../types";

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
  if (!window.__TAURI__?.core) {
    throw new Error(
      "L'interface Tauri n'est pas disponible dans cet environnement.",
    );
  }
  return window.__TAURI__;
}

export function isTauriRuntime(): boolean {
  return Boolean(window.__TAURI__?.core);
}

export async function invoke<T>(
  cmd: string,
  args?: Record<string, unknown>,
): Promise<T> {
  return getTauri().core.invoke<T>(cmd, args);
}

export async function listenLiveUpdates(
  onUpdate: (update: LiveUpdate) => void,
): Promise<() => void> {
  if (!window.__TAURI__?.event) {
    return () => {};
  }
  return window.__TAURI__.event.listen<LiveUpdate>("live-update", (ev) => {
    onUpdate(ev.payload);
  });
}

export const api = {
  dashboardConfig: () => invoke<DashboardConfigView>("dashboard_config"),
  connectDaemon: (url: string) =>
    invoke<DashboardConfigView>("connect_daemon", { url }),
  authStatus: () => invoke<AuthStatus>("auth_status"),
  setBearerToken: (token: string | null) =>
    invoke<AuthStatus>("set_bearer_token", { token }),
  pairWithCode: (code: string) =>
    invoke<AuthStatus>("pair_with_code", { code }),
  logoutAuth: () => invoke<AuthStatus>("logout_auth"),

  fetchHealth: () => invoke<HealthView>("fetch_health"),
  fetchSessions: (limit = 50, before?: string | null) =>
    invoke<SessionsPageView>("fetch_sessions", {
      limit,
      before: before ?? undefined,
    }),
  createSession: (title?: string) =>
    invoke<Record<string, unknown>>("create_session", {
      title: title || undefined,
    }),
  fetchSession: (session: string) =>
    invoke<SessionDetailView>("fetch_session", { session }),
  sendTurn: (session: string, prompt: string, agent?: string) =>
    invoke<Record<string, unknown>>("send_turn", {
      session,
      prompt,
      agent: agent || undefined,
    }),
  interruptSession: (session: string) =>
    invoke<Record<string, unknown>>("interrupt_session", { session }),

  fetchApprovals: () => invoke<Record<string, unknown>>("fetch_approvals"),
  decideApproval: (id: string, approve: boolean) =>
    invoke<Record<string, unknown>>("decide_approval", { id, approve }),

  fetchTasks: (limit = 30) =>
    invoke<Record<string, unknown>>("fetch_tasks", { limit }),
  fetchTask: (id: string) =>
    invoke<Record<string, unknown>>("fetch_task", { id }),
  launchTask: (
    input: string,
    options?: { push?: boolean; pr?: boolean; agent?: string },
  ) =>
    invoke<Record<string, unknown>>("launch_task", {
      input,
      push: options?.push ?? false,
      pr: options?.pr ?? false,
      agent: options?.agent || undefined,
    }),
  validatePr: (number: number) =>
    invoke<Record<string, unknown>>("validate_pr", { number }),

  fetchMemory: (query?: string, category?: string) =>
    invoke<Record<string, unknown>>("fetch_memory", {
      query: query || undefined,
      category: category || undefined,
    }),
  createMemory: (category: string, content: string, source: string) =>
    invoke<Record<string, unknown>>("create_memory", {
      category,
      content,
      source,
    }),
  updateMemory: (
    id: number,
    category: string,
    content: string,
    source: string,
  ) =>
    invoke<Record<string, unknown>>("update_memory", {
      id,
      category,
      content,
      source,
    }),
  deleteMemory: (id: number) =>
    invoke<Record<string, unknown>>("delete_memory", { id }),
  purgeMemory: (category?: string) =>
    invoke<Record<string, unknown>>("purge_memory", {
      category: category || undefined,
    }),

  fetchDrivers: () => invoke<Record<string, unknown>>("fetch_drivers"),
  fetchPlanning: () => invoke<Record<string, unknown>>("fetch_planning"),
  fetchSettings: () => invoke<Record<string, unknown>>("fetch_settings"),
  fetchPermissions: () => invoke<Record<string, unknown>>("fetch_permissions"),
  savePermissions: (rules: Record<string, unknown>) =>
    invoke<Record<string, unknown>>("save_permissions", { rules }),
  fetchTeam: () => invoke<Record<string, unknown>>("fetch_team"),
  stopTeam: () => invoke<Record<string, unknown>>("stop_team"),
  stopAgent: (name: string) =>
    invoke<Record<string, unknown>>("stop_agent", { name }),
  fetchAudit: (limit = 50) =>
    invoke<Record<string, unknown>>("fetch_audit", { limit }),
  fetchAuditIntegrity: () =>
    invoke<Record<string, unknown>>("fetch_audit_integrity"),
  emergencyStop: () => invoke<Record<string, unknown>>("emergency_stop"),
  emergencyReset: () => invoke<Record<string, unknown>>("emergency_reset"),

  startLive: () => invoke<LiveStatusView>("start_live"),
  stopLive: () => invoke<LiveStatusView>("stop_live"),
};
