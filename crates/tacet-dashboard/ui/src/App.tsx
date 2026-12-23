import { useCallback, useEffect, useRef, useState } from "react";
import {
  AlertCircle,
  AlertOctagon,
  Brain,
  CalendarCheck2,
  CheckCircle2,
  Code2,
  Info,
  MessageSquare,
  Settings,
  ShieldCheck,
  X,
} from "lucide-react";
import type {
  ArchiveSearchMatch,
  AuditIntegrityView,
  AuthStatus,
  ConnectorBinding,
  ConnectorsView,
  DashboardConfigView,
  DriverInfo,
  HandoffView,
  HealthView,
  LiveEventView,
  MemoryEntry,
  NavSection,
  PairedSessionInfo,
  PendingApproval,
  RoutineInput,
  RoutineItem,
  RoutineRunItem,
  SessionDetailView,
  SessionListItemView,
  SessionSummaryView,
  TaskItem,
  TeamAgent,
  ToastMessage,
} from "./types";
import { api, listenLiveUpdates } from "./lib/tauri";
import { ChatView } from "./components/ChatView";
import { TasksView } from "./components/TasksView";
import { MemoryToolsView } from "./components/MemoryToolsView";
import { SettingsView } from "./components/SettingsView";
import { DevModeView } from "./components/DevModeView";
import { TeammatesPanel } from "./components/TeammatesPanel";
import { ConfirmModal } from "./components/ConfirmModal";
import { Badge, Button } from "./components/ui";

const MAX_LIVE_EVENTS = 100;

interface ConfirmDialogState {
  title: string;
  description: string;
  confirmLabel: string;
  danger?: boolean;
  action: () => Promise<void>;
}

function initialSection(): NavSection {
  if (typeof window !== "undefined") {
    const action = new URLSearchParams(window.location.search).get("action");
    if (action === "new-task") {
      return "tasks";
    }
  }
  return "chat";
}

function TacetMark({ className = "h-4 w-4" }: { className?: string }) {
  return (
    <svg
      viewBox="0 0 24 24"
      fill="none"
      className={className}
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
  );
}

const SECTION_TITLES: Record<NavSection, string> = {
  chat: "Chat",
  tasks: "Tâches & Routines",
  memory: "Mémoire & Outils",
  settings: "Réglages",
  dev: "Mode Développeur",
};

export function App() {
  const [section, setSection] = useState<NavSection>(initialSection);
  const [devMode, setDevMode] = useState(false);

  const [config, setConfig] = useState<DashboardConfigView | null>(null);
  const [authStatus, setAuthStatus] = useState<AuthStatus>({
    authenticated: false,
    mode: "none",
  });
  const [health, setHealth] = useState<HealthView | null>(null);
  const [connected, setConnected] = useState(false);

  const [sessions, setSessions] = useState<SessionListItemView[]>([]);
  const [selectedSessionId, setSelectedSessionId] = useState<string | null>(
    null,
  );
  const [sessionDetail, setSessionDetail] = useState<SessionDetailView | null>(
    null,
  );
  const [handoffs, setHandoffs] = useState<HandoffView[]>([]);
  const [teammatesOpen, setTeammatesOpen] = useState(false);
  const [loadingSession, setLoadingSession] = useState(false);
  const [sending, setSending] = useState(false);

  const [liveEvents, setLiveEvents] = useState<LiveEventView[]>([]);
  const [approvals, setApprovals] = useState<PendingApproval[]>([]);
  const [tasks, setTasks] = useState<TaskItem[]>([]);
  const [routines, setRoutines] = useState<RoutineItem[]>([]);
  const [planning, setPlanning] = useState<Record<string, unknown> | null>(
    null,
  );
  const [memoryEntries, setMemoryEntries] = useState<MemoryEntry[]>([]);
  const [drivers, setDrivers] = useState<DriverInfo[]>([]);
  const [connectors, setConnectors] = useState<ConnectorsView>({
    templates: [],
    bindings: [],
  });
  const [agents, setAgents] = useState<TeamAgent[]>([]);
  const [auditEvents, setAuditEvents] = useState<Record<string, unknown>[]>([]);
  const [auditIntegrity, setAuditIntegrity] =
    useState<AuditIntegrityView | null>(null);
  const [pairedSessions, setPairedSessions] = useState<PairedSessionInfo[]>([]);
  const [currentAuthSessionId, setCurrentAuthSessionId] = useState<
    string | null
  >(null);
  const [permissionsJson, setPermissionsJson] = useState(
    '{\n  "allow": [],\n  "deny": []\n}',
  );

  const [toasts, setToasts] = useState<ToastMessage[]>([]);
  const [confirmDialog, setConfirmDialog] =
    useState<ConfirmDialogState | null>(null);
  const toastSeq = useRef(1);
  const selectedSessionRef = useRef<string | null>(null);
  selectedSessionRef.current = selectedSessionId;

  const pushToast = useCallback(
    (kind: ToastMessage["kind"], text: string) => {
      const id = toastSeq.current++;
      setToasts((prev) => [...prev.slice(-3), { id, kind, text }]);
      window.setTimeout(() => {
        setToasts((prev) => prev.filter((item) => item.id !== id));
      }, 4200);
    },
    [],
  );

  const dismissToast = useCallback((id: number) => {
    setToasts((prev) => prev.filter((item) => item.id !== id));
  }, []);

  const loadSessionDetail = useCallback(
    async (id: string) => {
      setLoadingSession(true);
      try {
        const [detail, handoffRes] = await Promise.all([
          api.fetchSession(id),
          api.fetchSessionHandoffs(id, 20).catch(() => null),
        ]);
        setSessionDetail(detail);
        const list =
          handoffRes && Array.isArray(handoffRes.handoffs)
            ? (handoffRes.handoffs as HandoffView[])
            : [];
        setHandoffs(list);
      } catch (err) {
        pushToast("error", String(err));
      } finally {
        setLoadingSession(false);
      }
    },
    [pushToast],
  );

  const refreshAgents = useCallback(async () => {
    try {
      const teamRes = await api.fetchTeam();
      const list = Array.isArray(teamRes.agents)
        ? (teamRes.agents as TeamAgent[])
        : [];
      setAgents(list);
    } catch {
      // A profile mutation succeeded even if the background refresh failed.
    }
  }, []);

  const refreshApprovals = useCallback(async () => {
    try {
      const res = await api.fetchApprovals();
      const list = Array.isArray(res.approvals)
        ? (res.approvals as PendingApproval[])
        : [];
      setApprovals(list);
    } catch {
      // Non-blocking background refresh.
    }
  }, []);

  const refreshCore = useCallback(async () => {
    try {
      const [cfg, auth] = await Promise.all([
        api.dashboardConfig(),
        api.authStatus().catch(() => ({ authenticated: false, mode: "none" })),
      ]);
      setConfig(cfg);
      setAuthStatus(auth);

      const healthRes = await api.fetchHealth();
      setHealth(healthRes);
      setConnected(true);

      const [sessionsRes, teamRes, approvalsRes, driversRes] =
        await Promise.allSettled([
          api.fetchSessions(50),
          api.fetchTeam(),
          api.fetchApprovals(),
          api.fetchDrivers(),
        ]);

      if (sessionsRes.status === "fulfilled") {
        setSessions(sessionsRes.value.sessions);
        if (
          !selectedSessionRef.current &&
          sessionsRes.value.sessions.length > 0
        ) {
          const firstId = sessionsRes.value.sessions[0].id;
          setSelectedSessionId(firstId);
          void loadSessionDetail(firstId);
        }
      }
      if (teamRes.status === "fulfilled") {
        const list = Array.isArray(teamRes.value.agents)
          ? (teamRes.value.agents as TeamAgent[])
          : [];
        setAgents(list);
      }
      if (approvalsRes.status === "fulfilled") {
        const list = Array.isArray(approvalsRes.value.approvals)
          ? (approvalsRes.value.approvals as PendingApproval[])
          : [];
        setApprovals(list);
      }
      if (driversRes.status === "fulfilled") {
        const raw = driversRes.value.drivers ?? driversRes.value;
        setDrivers(Array.isArray(raw) ? (raw as DriverInfo[]) : []);
      }
    } catch {
      setConnected(false);
    }
  }, [loadSessionDetail]);

  const refreshTasks = useCallback(async () => {
    try {
      const [tasksRes, planRes, routinesRes] = await Promise.allSettled([
        api.fetchTasks(30),
        api.fetchPlanning(),
        api.fetchRoutines(50),
      ]);
      if (tasksRes.status === "fulfilled") {
        const list = Array.isArray(tasksRes.value.tasks)
          ? (tasksRes.value.tasks as TaskItem[])
          : [];
        setTasks(list);
      }
      if (planRes.status === "fulfilled") {
        setPlanning(planRes.value);
      }
      if (routinesRes.status === "fulfilled") {
        const list = Array.isArray(routinesRes.value.routines)
          ? (routinesRes.value.routines as RoutineItem[])
          : [];
        setRoutines(list);
      }
    } catch (err) {
      pushToast("error", String(err));
    }
  }, [pushToast]);

  const refreshMemory = useCallback(
    async (query?: string, category?: string) => {
      try {
        const [memRes, drvRes, connRes] = await Promise.allSettled([
          api.fetchMemory(query, category),
          api.fetchDrivers(),
          api.fetchConnectors(),
        ]);
        if (memRes.status === "fulfilled") {
          const list = Array.isArray(memRes.value.entries)
            ? (memRes.value.entries as MemoryEntry[])
            : [];
          setMemoryEntries(list);
        }
        if (drvRes.status === "fulfilled") {
          const raw = drvRes.value.drivers ?? drvRes.value;
          setDrivers(Array.isArray(raw) ? (raw as DriverInfo[]) : []);
        }
        if (connRes.status === "fulfilled") {
          setConnectors(connRes.value);
        }
      } catch (err) {
        pushToast("error", String(err));
      }
    },
    [pushToast],
  );

  const refreshDev = useCallback(async () => {
    try {
      const [teamRes, auditRes, permRes] = await Promise.allSettled([
        api.fetchTeam(),
        api.fetchAudit(50),
        api.fetchPermissions(),
      ]);
      if (teamRes.status === "fulfilled") {
        const list = Array.isArray(teamRes.value.agents)
          ? (teamRes.value.agents as TeamAgent[])
          : [];
        setAgents(list);
      }
      if (auditRes.status === "fulfilled") {
        const list = Array.isArray(auditRes.value.events)
          ? (auditRes.value.events as Record<string, unknown>[])
          : [];
        setAuditEvents(list);
      }
      if (permRes.status === "fulfilled") {
        const clean = {
          allow: permRes.value.allow ?? [],
          deny: permRes.value.deny ?? [],
        };
        setPermissionsJson(JSON.stringify(clean, null, 2));
      }
    } catch (err) {
      pushToast("error", String(err));
    }
  }, [pushToast]);

  const refreshPairedSessions = useCallback(async () => {
    try {
      const res = await api.fetchAuthSessions();
      const list = Array.isArray(res.sessions)
        ? (res.sessions as PairedSessionInfo[])
        : [];
      setPairedSessions(list);
      setCurrentAuthSessionId(
        typeof res.current_session_id === "string"
          ? res.current_session_id
          : null,
      );
    } catch (err) {
      setPairedSessions([]);
      setCurrentAuthSessionId(null);
      const message = String(err);
      if (
        !message.includes("401") &&
        !message.toLowerCase().includes("authentification")
      ) {
        pushToast("error", message);
      }
    }
  }, [pushToast]);

  useEffect(() => {
    void refreshCore();
  }, [refreshCore]);

  useEffect(() => {
    let unlisten: (() => void) | null = null;
    void (async () => {
      unlisten = await listenLiveUpdates((update) => {
        if (update.event) {
          const ev = update.event;
          setLiveEvents((prev) => [ev, ...prev].slice(0, MAX_LIVE_EVENTS));
          if (ev.event_type.includes("approval")) {
            void refreshApprovals();
          }
        }
      });
      await api.startLive().catch(() => {});
    })();

    return () => {
      unlisten?.();
      void api.stopLive().catch(() => {});
    };
  }, [refreshApprovals]);

  useEffect(() => {
    if (section === "tasks") void refreshTasks();
    if (section === "memory") void refreshMemory();
    if (section === "settings") {
      void refreshPairedSessions();
    }
    if (section === "dev") void refreshDev();
  }, [section, refreshTasks, refreshMemory, refreshPairedSessions, refreshDev]);

  const handleSelectSession = (id: string) => {
    setSelectedSessionId(id);
    void loadSessionDetail(id);
  };

  const handleCreateSession = async () => {
    try {
      const res = await api.createSession();
      const sessionObj = res.session as { id?: string } | undefined;
      const newId = sessionObj?.id;
      const list = await api.fetchSessions(50);
      setSessions(list.sessions);
      if (newId) {
        setSelectedSessionId(newId);
        await loadSessionDetail(newId);
      }
    } catch (err) {
      pushToast("error", String(err));
    }
  };

  const handleSendMessage = async (prompt: string, agent?: string) => {
    setSending(true);
    try {
      let targetSession = selectedSessionId;
      if (!targetSession) {
        const created = await api.createSession();
        const sessionObj = created.session as { id?: string } | undefined;
        targetSession = sessionObj?.id ?? null;
        if (!targetSession) {
          throw new Error("Impossible de créer une nouvelle discussion.");
        }
        setSelectedSessionId(targetSession);
      }
      await api.sendTurn(targetSession, prompt, agent);
      await loadSessionDetail(targetSession);
      const list = await api.fetchSessions(50);
      setSessions(list.sessions);
    } catch (err) {
      pushToast("error", String(err));
    } finally {
      setSending(false);
    }
  };

  const handleStopTurn = async () => {
    if (!selectedSessionId) return;
    try {
      await api.interruptSession(selectedSessionId);
      pushToast("info", "Tour interrompu.");
    } catch (err) {
      pushToast("error", String(err));
    }
  };

  const handleDecideApproval = async (id: string, approve: boolean) => {
    try {
      await api.decideApproval(id, approve);
      pushToast(
        "success",
        approve ? "Action approuvée." : "Action refusée.",
      );
      await refreshApprovals();
    } catch (err) {
      pushToast("error", String(err));
    }
  };

  const requestEmergencyStop = () => {
    setConfirmDialog({
      title: "Activer l'arrêt d'urgence ?",
      description:
        "Toutes les activités en cours seront stoppées et aucune nouvelle tâche ne pourra démarrer tant que l'arrêt d'urgence reste actif.",
      confirmLabel: "Activer l'arrêt d'urgence",
      danger: true,
      action: async () => {
        await api.emergencyStop();
        pushToast("info", "Arrêt d'urgence activé.");
      },
    });
  };

  interface NavItem {
    id: NavSection;
    label: string;
    mobileLabel: string;
    icon: React.ComponentType<{ className?: string }>;
    badge?: number;
  }

  const primaryNavItems: NavItem[] = [
    {
      id: "chat",
      label: "Chat",
      mobileLabel: "Chat",
      icon: MessageSquare,
      badge: approvals.length > 0 ? approvals.length : undefined,
    },
    {
      id: "tasks",
      label: "Tâches & Routines",
      mobileLabel: "Tâches",
      icon: CalendarCheck2,
    },
    {
      id: "memory",
      label: "Mémoire & Outils",
      mobileLabel: "Mémoire",
      icon: Brain,
    },
    {
      id: "settings",
      label: "Réglages",
      mobileLabel: "Réglages",
      icon: Settings,
    },
  ];

  const allNavItems: NavItem[] = devMode
    ? [
        ...primaryNavItems,
        {
          id: "dev",
          label: "Développeur",
          mobileLabel: "Dev",
          icon: Code2,
        },
      ]
    : primaryNavItems;

  return (
    <div className="flex h-dvh w-screen flex-col overflow-hidden bg-canvas text-ink md:flex-row">
      {/* Desktop left navigation sidebar */}
      <aside
        aria-label="Navigation principale"
        className="hidden w-60 shrink-0 flex-col border-r border-border bg-surface-1 md:flex"
      >
        {/* Brand header */}
        <div className="flex h-12 items-center justify-between border-b border-border-subtle px-4">
          <div className="flex items-center gap-2.5">
            <div className="flex h-7 w-7 items-center justify-center rounded-lg border border-accent-border bg-accent-soft text-accent">
              <TacetMark className="h-4 w-4" />
            </div>
            <span className="text-sm font-semibold tracking-tight text-ink">
              Tacet
            </span>
          </div>
          <span
            title={connected ? "Daemon connecté" : "Daemon hors ligne"}
            className="inline-flex items-center gap-1.5 text-[11px] text-ink-muted"
          >
            <span
              className={
                connected
                  ? "h-1.5 w-1.5 rounded-full bg-success"
                  : "h-1.5 w-1.5 rounded-full bg-ink-muted/60"
              }
            />
            <span>{connected ? "Actif" : "Hors ligne"}</span>
          </span>
        </div>

        {/* Navigation links */}
        <nav className="flex-1 overflow-y-auto px-2.5 py-3">
          <div className="space-y-0.5">
            {primaryNavItems.map((item) => {
              const Icon = item.icon;
              const active = section === item.id;
              return (
                <button
                  key={item.id}
                  type="button"
                  onClick={() => setSection(item.id)}
                  aria-current={active ? "page" : undefined}
                  className={
                    active
                      ? "group relative flex w-full items-center justify-between rounded-xl bg-surface-3 px-3 py-2 text-[13px] font-medium text-ink shadow-xs transition-colors"
                      : "group relative flex w-full items-center justify-between rounded-xl px-3 py-2 text-[13px] font-medium text-ink-secondary transition-colors hover:bg-surface-2 hover:text-ink"
                  }
                >
                  <span className="flex items-center gap-2.5">
                    <Icon
                      className={
                        active
                          ? "h-4 w-4 text-accent"
                          : "h-4 w-4 text-ink-muted transition-colors group-hover:text-ink-secondary"
                      }
                    />
                    <span>{item.label}</span>
                  </span>
                  {item.badge !== undefined && (
                    <span className="tabular-nums rounded-full bg-accent px-1.5 py-0.5 text-[10px] font-bold leading-none text-accent-ink">
                      {item.badge}
                    </span>
                  )}
                </button>
              );
            })}
          </div>

          {devMode && (
            <div className="mt-5 border-t border-border-subtle pt-4">
              <div className="mb-1.5 px-3 text-[10px] font-semibold uppercase tracking-wider text-ink-muted">
                Avancé
              </div>
              <button
                type="button"
                onClick={() => setSection("dev")}
                aria-current={section === "dev" ? "page" : undefined}
                className={
                  section === "dev"
                    ? "group flex w-full items-center gap-2.5 rounded-xl bg-surface-3 px-3 py-2 text-[13px] font-medium text-ink shadow-xs transition-colors"
                    : "group flex w-full items-center gap-2.5 rounded-xl px-3 py-2 text-[13px] font-medium text-ink-secondary transition-colors hover:bg-surface-2 hover:text-ink"
                }
              >
                <Code2
                  className={
                    section === "dev"
                      ? "h-4 w-4 text-accent"
                      : "h-4 w-4 text-ink-muted group-hover:text-ink-secondary"
                  }
                />
                <span>Mode Développeur</span>
              </button>
            </div>
          )}
        </nav>

        {/* Daemon & session footer */}
        <div className="border-t border-border-subtle p-3">
          <button
            type="button"
            onClick={() => setSection("settings")}
            className="flex w-full items-center justify-between gap-2 rounded-xl border border-border-subtle bg-surface-2/70 px-3 py-2 text-left transition-colors hover:border-border hover:bg-surface-2"
          >
            <div className="min-w-0">
              <div className="truncate font-mono text-[11px] text-ink-secondary">
                {(config?.api_url ?? "http://127.0.0.1:7878").replace(
                  /^https?:\/\//,
                  "",
                )}
              </div>
              <div className="mt-0.5 flex items-center gap-1.5 text-[11px] text-ink-muted">
                <span
                  className={
                    authStatus.authenticated
                      ? "h-1.5 w-1.5 rounded-full bg-success"
                      : "h-1.5 w-1.5 rounded-full bg-warning"
                  }
                />
                <span>
                  {authStatus.authenticated ? "Session active" : "Lecture seule"}
                </span>
              </div>
            </div>
            <ShieldCheck
              className={
                authStatus.authenticated
                  ? "h-4 w-4 shrink-0 text-success"
                  : "h-4 w-4 shrink-0 text-ink-muted"
              }
            />
          </button>
        </div>
      </aside>

      {/* Main content column */}
      <div className="flex min-h-0 min-w-0 flex-1 flex-col">
        {/* Unified top header (mobile + desktop) */}
        <header className="safe-top safe-x flex h-12 shrink-0 items-center justify-between gap-3 border-b border-border bg-surface-1/90 px-4 backdrop-blur-md md:bg-canvas/90 md:px-5">
          {/* Left: brand on mobile, view title on desktop */}
          <div className="flex min-w-0 items-center gap-2.5">
            <div className="flex items-center gap-2 md:hidden">
              <div className="flex h-7 w-7 items-center justify-center rounded-lg border border-accent-border bg-accent-soft text-accent">
                <TacetMark className="h-4 w-4" />
              </div>
              <span className="text-sm font-semibold tracking-tight text-ink">
                Tacet
              </span>
            </div>
            <h2 className="hidden truncate text-sm font-medium tracking-tight text-ink md:block">
              {SECTION_TITLES[section]}
            </h2>
          </div>

          {/* Right: status indicators & accessible emergency stop */}
          <div className="flex shrink-0 items-center gap-2">
            <Badge
              tone={connected ? "success" : "neutral"}
              dot
              pulse={connected}
              className="hidden sm:inline-flex"
            >
              {connected ? "Connecté" : "Hors ligne"}
            </Badge>

            <button
              type="button"
              onClick={() => setSection("settings")}
              className="inline-flex h-7 items-center gap-1.5 rounded-full border border-border bg-surface-2 px-2.5 text-[11px] font-medium text-ink-secondary transition-colors hover:border-border-strong hover:text-ink"
            >
              <span
                className={
                  authStatus.authenticated
                    ? "h-1.5 w-1.5 rounded-full bg-success"
                    : "h-1.5 w-1.5 rounded-full bg-ink-muted"
                }
              />
              <span>
                {authStatus.authenticated ? "Session active" : "Connexion"}
              </span>
            </button>

            <Button
              variant="danger-subtle"
              size="xs"
              onClick={requestEmergencyStop}
              title="Activer l'arrêt d'urgence"
              aria-label="Arrêt d'urgence"
              className="rounded-full"
            >
              <AlertOctagon className="h-3.5 w-3.5" />
              <span className="hidden sm:inline">Arrêt d'urgence</span>
            </Button>
          </div>
        </header>

        {/* Active view */}
        <main className="min-h-0 min-w-0 flex-1 overflow-hidden bg-canvas">
          {section === "chat" && (
            <ChatView
              sessions={sessions}
              selectedSessionId={selectedSessionId}
              sessionDetail={sessionDetail}
              loadingSession={loadingSession}
              sending={sending}
              liveEvents={liveEvents}
              approvals={approvals}
              agents={agents}
              handoffs={handoffs}
              authStatus={authStatus}
              onSelectSession={handleSelectSession}
              onCreateSession={handleCreateSession}
              onSendMessage={handleSendMessage}
              onStopTurn={handleStopTurn}
              onDecideApproval={handleDecideApproval}
              onOpenSettings={() => setSection("settings")}
              onOpenTeammates={() => setTeammatesOpen(true)}
            />
          )}

          {section === "tasks" && (
            <TasksView
              tasks={tasks}
              routines={routines}
              planning={planning}
              agents={agents}
              devMode={devMode}
              onRefresh={refreshTasks}
              onLaunchTask={async (input, options) => {
                try {
                  await api.launchTask(input, options);
                  pushToast("success", "Mission lancée.");
                  await refreshTasks();
                } catch (err) {
                  pushToast("error", String(err));
                }
              }}
              onSelectTask={async (id) => {
                try {
                  return await api.fetchTask(id);
                } catch (err) {
                  pushToast("error", String(err));
                  return null;
                }
              }}
              onCreateRoutine={async (payload: RoutineInput) => {
                try {
                  await api.createRoutine(
                    payload as unknown as Record<string, unknown>,
                  );
                  pushToast("success", "Routine guidée enregistrée.");
                  await refreshTasks();
                  return true;
                } catch (err) {
                  pushToast("error", String(err));
                  return false;
                }
              }}
              onUpdateRoutine={async (id, payload) => {
                try {
                  await api.updateRoutine(
                    id,
                    payload as unknown as Record<string, unknown>,
                  );
                  pushToast("success", "Routine mise à jour.");
                  await refreshTasks();
                  return true;
                } catch (err) {
                  pushToast("error", String(err));
                  return false;
                }
              }}
              onDeleteRoutine={async (id) => {
                try {
                  await api.deleteRoutine(id);
                  pushToast("info", "Routine supprimée.");
                  await refreshTasks();
                } catch (err) {
                  pushToast("error", String(err));
                }
              }}
              onRunRoutine={async (id) => {
                try {
                  await api.runRoutine(id);
                  pushToast(
                    "success",
                    "Routine lancée en arrière-plan. Les étapes sensibles attendent votre validation.",
                  );
                } catch (err) {
                  pushToast("error", String(err));
                }
              }}
              onFetchRoutineRuns={async (id) => {
                try {
                  const res = await api.fetchRoutineRuns(id, 20);
                  return Array.isArray(res.runs)
                    ? (res.runs as RoutineRunItem[])
                    : [];
                } catch (err) {
                  pushToast("error", String(err));
                  return [];
                }
              }}
            />
          )}

          {section === "memory" && (
            <MemoryToolsView
              entries={memoryEntries}
              drivers={drivers}
              sessions={sessions}
              agents={agents}
              connectors={connectors}
              onActivateConnector={async (payload) => {
                try {
                  await api.activateConnector(payload);
                  pushToast(
                    "success",
                    `Connecteur ${payload.template} activé pour ${payload.agent}.`,
                  );
                  await refreshMemory();
                } catch (err) {
                  pushToast("error", String(err));
                  throw err;
                }
              }}
              onRevokeConnector={async (id) => {
                try {
                  await api.revokeConnector(id);
                  pushToast("info", "Connecteur révoqué et identifiants supprimés.");
                  await refreshMemory();
                } catch (err) {
                  pushToast("error", String(err));
                }
              }}
              onCheckConnector={async (id): Promise<ConnectorBinding | null> => {
                try {
                  const binding = await api.fetchConnector(id);
                  setConnectors((prev) => ({
                    ...prev,
                    bindings: prev.bindings.map((item) =>
                      item.id === binding.id ? binding : item,
                    ),
                  }));
                  pushToast(
                    binding.status === "active" ? "success" : "error",
                    binding.status === "active"
                      ? "Connecteur actif et configuration valide."
                      : `Connecteur indisponible (${binding.status}).`,
                  );
                  return binding;
                } catch (err) {
                  pushToast("error", String(err));
                  return null;
                }
              }}
              onRefresh={() => refreshMemory()}
              onSearch={(q, c) => refreshMemory(q, c)}
              onCreateMemory={async (cat, content, src) => {
                try {
                  await api.createMemory(cat, content, src);
                  pushToast("success", "Enregistré dans votre mémoire.");
                  await refreshMemory();
                } catch (err) {
                  pushToast("error", String(err));
                }
              }}
              onUpdateMemory={async (id, cat, content, src) => {
                try {
                  await api.updateMemory(id, cat, content, src);
                  pushToast("success", "Mémoire mise à jour.");
                  await refreshMemory();
                } catch (err) {
                  pushToast("error", String(err));
                }
              }}
              onDeleteMemory={async (id) => {
                try {
                  await api.deleteMemory(id);
                  pushToast("info", "Entrée supprimée.");
                  await refreshMemory();
                } catch (err) {
                  pushToast("error", String(err));
                }
              }}
              onSearchArchive={async (q, session, limit) => {
                try {
                  const res = await api.searchArchive(q, session, limit);
                  return Array.isArray(res.matches)
                    ? (res.matches as ArchiveSearchMatch[])
                    : [];
                } catch (err) {
                  pushToast("error", String(err));
                  return [];
                }
              }}
              onFetchSessionSummary={async (session) => {
                try {
                  const res = await api.fetchSessionSummary(session);
                  return {
                    session_id: String(res.session_id ?? session),
                    max_chars:
                      typeof res.max_chars === "number"
                        ? res.max_chars
                        : undefined,
                    message_count:
                      typeof res.message_count === "number"
                        ? res.message_count
                        : undefined,
                    system_messages:
                      typeof res.system_messages === "number"
                        ? res.system_messages
                        : undefined,
                    user_messages:
                      typeof res.user_messages === "number"
                        ? res.user_messages
                        : undefined,
                    assistant_messages:
                      typeof res.assistant_messages === "number"
                        ? res.assistant_messages
                        : undefined,
                    included_messages:
                      typeof res.included_messages === "number"
                        ? res.included_messages
                        : undefined,
                    omitted_messages:
                      typeof res.omitted_messages === "number"
                        ? res.omitted_messages
                        : undefined,
                    truncated: Boolean(res.truncated),
                    text: typeof res.text === "string" ? res.text : "",
                  } satisfies SessionSummaryView;
                } catch (err) {
                  pushToast("error", String(err));
                  return null;
                }
              }}
            />
          )}

          {section === "settings" && (
            <SettingsView
              config={config}
              authStatus={authStatus}
              health={health}
              drivers={drivers}
              devMode={devMode}
              pairedSessions={pairedSessions}
              currentAuthSessionId={currentAuthSessionId}
              onToggleDevMode={(enabled) => {
                setDevMode(enabled);
                pushToast(
                  "info",
                  enabled
                    ? "Mode Développeur activé."
                    : "Mode Développeur désactivé.",
                );
              }}
              onConnectDaemon={async (url) => {
                try {
                  const next = await api.connectDaemon(url);
                  setConfig(next);
                  setAuthStatus({ authenticated: false, mode: "none" });
                  setHealth(null);
                  setSessions([]);
                  setSelectedSessionId(null);
                  selectedSessionRef.current = null;
                  setSessionDetail(null);
                  setLiveEvents([]);
                  setApprovals([]);
                  setTasks([]);
                  setRoutines([]);
                  setPlanning(null);
                  setMemoryEntries([]);
                  setDrivers([]);
                  setAgents([]);
                  setAuditEvents([]);
                  setAuditIntegrity(null);
                  setPairedSessions([]);
                  setCurrentAuthSessionId(null);
                  setPermissionsJson('{\n  "allow": [],\n  "deny": []\n}');
                  pushToast("success", "Serveur mis à jour.");
                  await refreshCore();
                  await refreshPairedSessions();
                  await api.startLive().catch(() => {});
                } catch (err) {
                  pushToast("error", String(err));
                }
              }}
              onPairWithCode={async (code) => {
                try {
                  const status = await api.pairWithCode(code);
                  setAuthStatus(status);
                  pushToast("success", "Application appairée avec succès.");
                  await refreshCore();
                  await refreshPairedSessions();
                } catch (err) {
                  pushToast("error", String(err));
                }
              }}
              onSetBearerToken={async (token) => {
                try {
                  const status = await api.setBearerToken(token);
                  setAuthStatus(status);
                  pushToast("success", "Jeton API configuré.");
                  await refreshCore();
                  await refreshPairedSessions();
                } catch (err) {
                  pushToast("error", String(err));
                }
              }}
              onLogout={async () => {
                try {
                  const status = await api.logoutAuth();
                  setAuthStatus(status);
                  pushToast("info", "Session déconnectée.");
                  await refreshPairedSessions();
                } catch (err) {
                  pushToast("error", String(err));
                }
              }}
              onRefreshPairedSessions={refreshPairedSessions}
              onRevokePairedSession={(id, isCurrent) =>
                setConfirmDialog({
                  title: "Révoquer cette session appairée ?",
                  description: isCurrent
                    ? `La session actuelle (${id}) sera déconnectée immédiatement.`
                    : `L'appareil associé à la session ${id} devra s'appairer à nouveau.`,
                  confirmLabel: "Révoquer",
                  danger: true,
                  action: async () => {
                    await api.revokeAuthSession(id);
                    pushToast("info", "Session révoquée.");
                    const nextAuth = await api
                      .authStatus()
                      .catch(() => ({ authenticated: false, mode: "none" }));
                    setAuthStatus(nextAuth);
                    await refreshPairedSessions();
                  },
                })
              }
            />
          )}

          {section === "dev" && devMode && (
            <DevModeView
              agents={agents}
              auditEvents={auditEvents}
              auditIntegrity={auditIntegrity}
              permissionsJson={permissionsJson}
              onRefresh={refreshDev}
              onStopAgent={async (name) => {
                try {
                  await api.stopAgent(name);
                  pushToast("info", `Agent ${name} arrêté.`);
                  await refreshDev();
                } catch (err) {
                  pushToast("error", String(err));
                }
              }}
              onStopTeam={() =>
                setConfirmDialog({
                  title: "Arrêter toute l'équipe ?",
                  description:
                    "Tous les tours et tâches en cours seront interrompus immédiatement.",
                  confirmLabel: "Tout arrêter",
                  danger: true,
                  action: async () => {
                    await api.stopTeam();
                    pushToast("info", "Équipe arrêtée.");
                    await refreshDev();
                  },
                })
              }
              onValidatePr={(num) =>
                setConfirmDialog({
                  title: `Valider et fusionner la PR #${num} ?`,
                  description:
                    "Cette action confirme votre accord humain et lance la fusion sur GitHub.",
                  confirmLabel: "Valider & fusionner",
                  action: async () => {
                    await api.validatePr(num);
                    pushToast("success", `PR #${num} validée.`);
                  },
                })
              }
              onSavePermissions={async (rawJson) => {
                try {
                  const parsed = JSON.parse(rawJson) as Record<string, unknown>;
                  await api.savePermissions(parsed);
                  pushToast("success", "Permissions enregistrées.");
                  await refreshDev();
                } catch (err) {
                  pushToast("error", String(err));
                }
              }}
              onVerifyAuditIntegrity={async () => {
                try {
                  const res = await api.fetchAuditIntegrity();
                  setAuditIntegrity(res as AuditIntegrityView);
                  pushToast("info", "Vérification d'intégrité terminée.");
                } catch (err) {
                  pushToast("error", String(err));
                }
              }}
              onExportAudit={async () => {
                try {
                  const payload = await api.exportAudit(100);
                  const blob = new Blob([JSON.stringify(payload, null, 2)], {
                    type: "application/json",
                  });
                  const url = URL.createObjectURL(blob);
                  const link = document.createElement("a");
                  link.href = url;
                  link.download = "tacet-audit-export.json";
                  document.body.appendChild(link);
                  link.click();
                  link.remove();
                  URL.revokeObjectURL(url);
                  pushToast(
                    "success",
                    "Export JSON du journal d'audit téléchargé.",
                  );
                } catch (err) {
                  pushToast("error", String(err));
                }
              }}
              onEmergencyStop={requestEmergencyStop}
              onEmergencyReset={async () => {
                try {
                  await api.emergencyReset();
                  pushToast("success", "Arrêt d'urgence réinitialisé.");
                } catch (err) {
                  pushToast("error", String(err));
                }
              }}
            />
          )}
        </main>
      </div>

      {/* Mobile bottom navigation bar */}
      <nav
        aria-label="Navigation mobile"
        className="safe-bottom safe-x flex shrink-0 items-stretch border-t border-border bg-surface-1/95 backdrop-blur-md md:hidden"
      >
        {allNavItems.map((item) => {
          const Icon = item.icon;
          const active = section === item.id;
          return (
            <button
              key={item.id}
              type="button"
              onClick={() => setSection(item.id)}
              aria-current={active ? "page" : undefined}
              className={
                active
                  ? "relative flex min-h-[56px] flex-1 flex-col items-center justify-center gap-1 px-1 py-2 text-[11px] font-medium text-accent transition-colors"
                  : "relative flex min-h-[56px] flex-1 flex-col items-center justify-center gap-1 px-1 py-2 text-[11px] font-medium text-ink-muted transition-colors active:bg-surface-2"
              }
            >
              {active && (
                <span className="absolute top-0 right-4 left-4 h-0.5 rounded-b-full bg-accent" />
              )}
              <span className="relative">
                <Icon className="h-5 w-5" />
                {item.badge !== undefined && (
                  <span className="tabular-nums absolute -top-1.5 -right-2.5 rounded-full bg-accent px-1.5 py-0.5 text-[10px] font-bold leading-none text-accent-ink">
                    {item.badge}
                  </span>
                )}
              </span>
              <span className="truncate">{item.mobileLabel}</span>
            </button>
          );
        })}
      </nav>

      {/* Floating toast notifications */}
      {toasts.length > 0 && (
        <div
          className="fixed right-4 bottom-20 left-4 z-40 flex flex-col gap-2 md:bottom-5 md:left-auto md:w-96"
          role="status"
          aria-live="polite"
        >
          {toasts.map((toast) => (
            <div
              key={toast.id}
              className={`flex items-start gap-2.5 rounded-xl border px-3.5 py-2.5 text-xs font-medium shadow-xl backdrop-blur-md ${
                toast.kind === "error"
                  ? "border-danger-border bg-surface-2/95 text-danger"
                  : toast.kind === "success"
                    ? "border-success-border bg-surface-2/95 text-success"
                    : "border-border-strong bg-surface-2/95 text-ink"
              }`}
            >
              {toast.kind === "error" ? (
                <AlertCircle className="mt-0.5 h-3.5 w-3.5 shrink-0" />
              ) : toast.kind === "success" ? (
                <CheckCircle2 className="mt-0.5 h-3.5 w-3.5 shrink-0" />
              ) : (
                <Info className="mt-0.5 h-3.5 w-3.5 shrink-0 text-ink-secondary" />
              )}
              <span className="min-w-0 flex-1 leading-relaxed text-ink">
                {toast.text}
              </span>
              <button
                type="button"
                onClick={() => dismissToast(toast.id)}
                aria-label="Fermer la notification"
                className="rounded-md p-0.5 text-ink-muted transition-colors hover:bg-surface-3 hover:text-ink"
              >
                <X className="h-3.5 w-3.5" />
              </button>
            </div>
          ))}
        </div>
      )}

      {/* Teammates management panel */}
      <TeammatesPanel
        open={teammatesOpen}
        onClose={() => setTeammatesOpen(false)}
        onChanged={refreshAgents}
      />

      {/* Confirmation modal */}
      <ConfirmModal
        open={confirmDialog !== null}
        title={confirmDialog?.title ?? ""}
        description={confirmDialog?.description ?? ""}
        confirmLabel={confirmDialog?.confirmLabel ?? "Confirmer"}
        danger={confirmDialog?.danger}
        onCancel={() => setConfirmDialog(null)}
        onConfirm={() => {
          const current = confirmDialog;
          setConfirmDialog(null);
          if (current) {
            void current
              .action()
              .catch((err) => pushToast("error", String(err)));
          }
        }}
      />
    </div>
  );
}
