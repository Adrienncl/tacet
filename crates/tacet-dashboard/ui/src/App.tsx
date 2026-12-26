import { useCallback, useEffect, useRef, useState } from "react";
import {
  AlertCircle,
  AlertOctagon,
  CheckCircle2,
  Info,
  Menu,
  MoreHorizontal,
  PanelRight,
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
  LocalDaemonStartResult,
  MemoryEntry,
  NavSection,
  PairedSessionInfo,
  PendingApproval,
  PrimaryNavTarget,
  RoutineInput,
  RoutineItem,
  RoutineRunItem,
  SessionDetailView,
  SessionListItemView,
  SessionSummaryView,
  TaskItem,
  TeamAgent,
  ToastMessage,
  TriggerStatusView,
} from "./types";
import { api, isTauriRuntime, listenLiveUpdates } from "./lib/tauri";
import {
  getHeaderAuthStatusText,
  isLocalSession,
} from "./lib/auth";
import {
  applyTheme,
  readStoredTheme,
  storeTheme,
  type ThemePreference,
} from "./lib/theme";
import {
  HealthMonitor,
  attemptDaemonRecovery,
  isLocalDaemonStartSuccess,
  nextReconnectDelayMs,
  shouldAutoRecoverLocalDaemon,
} from "./lib/connection";
import { retryCoreBurst, retryCoreFetch } from "./lib/coreRefresh";
import { maybeShowDesktopNotification } from "./lib/notifications";
import { ChatView } from "./components/ChatView";
import { TasksView } from "./components/TasksView";
import { FilesView } from "./components/FilesView";
import { MemoryToolsView } from "./components/MemoryToolsView";
import { SettingsView } from "./components/SettingsView";
import { OnboardingView } from "./components/OnboardingView";
import {
  extractActiveDriverFromSettings,
  shouldShowOnboarding,
} from "./lib/onboarding";
import { DevModeView } from "./components/DevModeView";
import { ConfirmModal } from "./components/ConfirmModal";
import { NavRail } from "./components/NavRail";
import { WorkspaceSidebar } from "./components/WorkspaceSidebar";
import { DetailsDrawer } from "./components/DetailsDrawer";
import { AgentAvatar } from "./components/AgentAvatar";
import {
  deriveBotAvatarState,
  hasPendingApprovalForSession,
} from "./lib/botAvatar";
import { agentRoleLabel } from "./lib/agents";
import { BotsView } from "./components/BotsView";
import { BotProfileView } from "./components/BotProfileView";
import { NewBotSheet } from "./components/NewBotSheet";
import {
  buildBotProfilePayload,
  getBotTemplate,
  uniqueBotName,
  type CreateBotInput,
} from "./lib/botTemplates";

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

const SECTION_TITLES: Record<NavSection, string> = {
  chat: "Accueil",
  agents: "Mes Agents",
  tasks: "Tâches & Routines",
  memory: "Mémoire & Outils",
  files: "Fichiers",
  settings: "Réglages",
  dev: "Mode Développeur",
};

const SECTION_SUBTITLES: Record<NavSection, string> = {
  chat: "Discutez avec vos assistants et suivez vos sessions.",
  agents: "Chaque assistant a son rôle, sa mémoire et ses limites.",
  tasks: "Missions, routines et approbations en attente.",
  memory: "Vos souvenirs, fichiers et outils connectés.",
  files: "Résumés, artéfacts et notes générés par vos assistants.",
  settings: "Connexion, apparence et options avancées.",
  dev: "Équipe, permissions et journal d'activité.",
};

function isAgentProfileRejection(error: unknown): boolean {
  const message = String(error).toLowerCase();
  if (/erreur http (400|401|403|409|422)\b/.test(message)) return true;
  if (/\binvalid(_[a-z_]+)?\b/.test(message)) return true;
  if (
    message.includes("must be") ||
    message.includes("must not") ||
    message.includes("too long") ||
    message.includes("too many") ||
    message.includes("already exists") ||
    message.includes("exceeds") ||
    message.includes("authentification requise") ||
    message.includes("accès refusé")
  ) {
    return true;
  }
  return false;
}

function isTerminalTaskStatus(status?: string): boolean {
  const normalized = (status ?? "").toLowerCase();
  return [
    "success",
    "done",
    "completed",
    "fail",
    "error",
    "cancel",
    "interrupt",
    "stop",
  ].some((marker) => normalized.includes(marker));
}

export function App() {
  const [section, setSection] = useState<NavSection>(initialSection);
  const [devMode, setDevMode] = useState(false);
  const [themePreference, setThemePreference] = useState<ThemePreference>(
    () => readStoredTheme(),
  );
  const [detailsOpen, setDetailsOpen] = useState(false);
  const [headerMenuOpen, setHeaderMenuOpen] = useState(false);
  const [mobileSidebarOpen, setMobileSidebarOpen] = useState(false);
  const [browserOpen, setBrowserOpen] = useState(false);
  const [preferredAgent, setPreferredAgent] = useState("");
  const [emergencyStopped, setEmergencyStopped] = useState(false);

  const [config, setConfig] = useState<DashboardConfigView | null>(null);
  const [authStatus, setAuthStatus] = useState<AuthStatus>({
    authenticated: false,
    mode: "none",
  });
  const [health, setHealth] = useState<HealthView | null>(null);
  const [connected, setConnected] = useState(false);
  const [initialLoadDone, setInitialLoadDone] = useState(false);
  const [onboardingDismissed, setOnboardingDismissed] = useState(false);
  const [activeDriver, setActiveDriver] = useState<string | null>(null);
  const [activeModel, setActiveModel] = useState<string | null>(null);
  const [activeDriverReason, setActiveDriverReason] = useState<string | null>(
    null,
  );

  const [sessions, setSessions] = useState<SessionListItemView[]>([]);
  const [selectedSessionId, setSelectedSessionId] = useState<string | null>(
    null,
  );
  const [sessionDetail, setSessionDetail] = useState<SessionDetailView | null>(
    null,
  );
  const [handoffs, setHandoffs] = useState<HandoffView[]>([]);
  const [newBotOpen, setNewBotOpen] = useState(false);
  const [profileAgentName, setProfileAgentName] = useState<string | null>(null);
  const [loadingSession, setLoadingSession] = useState(false);
  const [sending, setSending] = useState(false);
  const [streamingBySession, setStreamingBySession] = useState<
    Record<string, string>
  >({});

  const [liveEvents, setLiveEvents] = useState<LiveEventView[]>([]);
  const [approvals, setApprovals] = useState<PendingApproval[]>([]);
  const [tasks, setTasks] = useState<TaskItem[]>([]);
  const [routines, setRoutines] = useState<RoutineItem[]>([]);
  const [planning, setPlanning] = useState<Record<string, unknown> | null>(
    null,
  );
  const [triggers, setTriggers] = useState<TriggerStatusView | null>(null);
  const [memoryEntries, setMemoryEntries] = useState<MemoryEntry[]>([]);
  const [filesCount, setFilesCount] = useState(0);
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
  const desktop = isTauriRuntime();
  const toastSeq = useRef(1);
  const headerMenuRef = useRef<HTMLDivElement | null>(null);
  const selectedSessionRef = useRef<string | null>(null);
  selectedSessionRef.current = selectedSessionId;
  const reconnectAttemptRef = useRef(0);
  const localDaemonStartRef =
    useRef<Promise<LocalDaemonStartResult> | null>(null);

  const startLocalDaemonOnce = useCallback((): Promise<LocalDaemonStartResult> => {
    const inFlight = localDaemonStartRef.current;
    if (inFlight) return inFlight;
    const pending = api.startLocalDaemon();
    localDaemonStartRef.current = pending;
    void pending
      .finally(() => {
        if (localDaemonStartRef.current === pending) {
          localDaemonStartRef.current = null;
        }
      })
      .catch(() => {});
    return pending;
  }, []);

  const canAutoRecoverLocalDaemon = shouldAutoRecoverLocalDaemon({
    apiUrl: config?.api_url,
    authStatus,
    isDesktop: desktop,
  });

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

  const refreshCore = useCallback(async (): Promise<boolean> => {
    try {
      const [cfgResult, authResult] = await Promise.all([
        retryCoreFetch(() => api.dashboardConfig()),
        retryCoreFetch(() => api.authStatus()),
      ]);
      if (!cfgResult.ok) {
        throw cfgResult.error;
      }
      const auth = authResult.ok
        ? authResult.value
        : { authenticated: false, mode: "none" };
      setConfig(cfgResult.value);
      setAuthStatus(auth);
      if (!authResult.ok) {
        pushToast(
          "error",
          `Statut d'authentification indisponible : ${String(authResult.error)}`,
        );
      }

      const healthResult = await retryCoreFetch(() => api.fetchHealth());
      if (!healthResult.ok) {
        throw healthResult.error;
      }
      setHealth(healthResult.value);
      setConnected(true);

      const core = await retryCoreBurst({
        sessions: () => api.fetchSessions(50),
        team: () => api.fetchTeam(),
        approvals: () => api.fetchApprovals(),
        drivers: () => api.fetchDrivers(),
        settings: () => api.fetchSettings(),
        tasks: () => api.fetchTasks(30),
        memory: () => api.fetchMemory(),
      });
      const { values, failures } = core;

      if (values.sessions !== undefined) {
        setSessions(values.sessions.sessions);
        if (
          !selectedSessionRef.current &&
          values.sessions.sessions.length > 0
        ) {
          const firstId = values.sessions.sessions[0].id;
          setSelectedSessionId(firstId);
          void loadSessionDetail(firstId);
        }
      }
      if (values.team !== undefined) {
        const list = Array.isArray(values.team.agents)
          ? (values.team.agents as TeamAgent[])
          : [];
        setAgents(list);
      }
      if (values.approvals !== undefined) {
        const list = Array.isArray(values.approvals.approvals)
          ? (values.approvals.approvals as PendingApproval[])
          : [];
        setApprovals(list);
      }
      if (values.drivers !== undefined) {
        const raw = values.drivers.drivers ?? values.drivers;
        setDrivers(Array.isArray(raw) ? (raw as DriverInfo[]) : []);
      }
      if (values.settings !== undefined) {
        const parsed = extractActiveDriverFromSettings(values.settings);
        setActiveDriver(parsed.active);
        setActiveModel(parsed.model);
        setActiveDriverReason(parsed.reason);
      }
      if (values.tasks !== undefined) {
        const list = Array.isArray(values.tasks.tasks)
          ? (values.tasks.tasks as TaskItem[])
          : [];
        setTasks(list);
      }
      if (values.memory !== undefined) {
        const list = Array.isArray(values.memory.entries)
          ? (values.memory.entries as MemoryEntry[])
          : [];
        setMemoryEntries(list);
      }
      if (failures.length > 0) {
        const details = failures
          .map((failure) => `${failure.key}: ${String(failure.error)}`)
          .join("; ");
        pushToast(
          "error",
          `Certaines données n'ont pas pu être chargées après plusieurs tentatives (${details}).`,
        );
      }
      return true;
    } catch {
      setConnected(false);
      setHealth(null);
      return false;
    } finally {
      setInitialLoadDone(true);
    }
  }, [loadSessionDetail, pushToast]);

  const refreshTasks = useCallback(async () => {
    try {
      const [tasksRes, planRes, routinesRes, triggersRes] =
        await Promise.allSettled([
          api.fetchTasks(30),
          api.fetchPlanning(),
          api.fetchRoutines(50),
          api.fetchTriggers(),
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
      if (triggersRes.status === "fulfilled") {
        setTriggers(triggersRes.value as unknown as TriggerStatusView);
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

  const searchArchive = useCallback(
    async (
      query?: string,
      session?: string,
      limit?: number,
    ): Promise<ArchiveSearchMatch[]> => {
      try {
        const res = await api.searchArchive(query, session, limit);
        return Array.isArray(res.matches)
          ? (res.matches as ArchiveSearchMatch[])
          : [];
      } catch (err) {
        pushToast("error", String(err));
        return [];
      }
    },
    [pushToast],
  );

  const fetchSessionSummary = useCallback(
    async (session: string): Promise<SessionSummaryView | null> => {
      try {
        const res = await api.fetchSessionSummary(session);
        return {
          session_id: String(res.session_id ?? session),
          max_chars:
            typeof res.max_chars === "number" ? res.max_chars : undefined,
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
    },
    [pushToast],
  );

  const fetchSessionHandoffs = useCallback(
    async (session: string, limit = 20): Promise<HandoffView[]> => {
      try {
        const res = await api.fetchSessionHandoffs(session, limit);
        return Array.isArray(res.handoffs)
          ? (res.handoffs as HandoffView[])
          : [];
      } catch {
        return [];
      }
    },
    [],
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
    const result = await retryCoreFetch(() => api.fetchAuthSessions());
    if (result.ok) {
      const res = result.value;
      const list = Array.isArray(res.sessions)
        ? (res.sessions as PairedSessionInfo[])
        : [];
      setPairedSessions(list);
      setCurrentAuthSessionId(
        typeof res.current_session_id === "string"
          ? res.current_session_id
          : null,
      );
      return;
    }
    setPairedSessions([]);
    setCurrentAuthSessionId(null);
    const message = String(result.error);
    if (
      !message.includes("401") &&
      !message.toLowerCase().includes("authentification")
    ) {
      pushToast("error", message);
    }
  }, [pushToast]);

  useEffect(() => {
    void refreshCore();
  }, [refreshCore]);

  // While connected, poll bounded health surveillance so a daemon that dies
  // behind an active connection is detected and recovery starts automatically.
  useEffect(() => {
    if (!connected) return;
    const monitor = new HealthMonitor({
      fetchHealth: () => api.fetchHealth(),
      initialHealth: health,
      onHealth: (next) => setHealth(next),
      onFailure: () => {
        setHealth(null);
        setConnected(false);
        void api.stopLive().catch(() => {});
      },
    });
    monitor.start();
    return () => monitor.stop();
    // Only re-create when the hint changes, not on every health payload.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [connected, health?.refresh_hint_seconds]);

  // While offline, retry the daemon health check with bounded exponential
  // backoff and, for local desktop targets only, reuse the serialized local
  // daemon start path so the daemon restarts automatically.
  useEffect(() => {
    if (connected) {
      reconnectAttemptRef.current = 0;
      return;
    }
    if (!initialLoadDone) return;
    const canStartLocalDaemon = canAutoRecoverLocalDaemon;
    let disposed = false;
    let timer: number | undefined;
    let attemptInFlight = false;
    const scheduleNext = () => {
      const delay = nextReconnectDelayMs(reconnectAttemptRef.current);
      reconnectAttemptRef.current += 1;
      timer = window.setTimeout(() => {
        if (disposed || attemptInFlight) return;
        attemptInFlight = true;
        void attemptDaemonRecovery({
          refreshCore,
          startLive: () => api.startLive(),
          startLocalDaemon: startLocalDaemonOnce,
          canStartLocalDaemon,
        })
          .then((outcome) => {
            if (outcome.connected) return;
            if (!disposed) scheduleNext();
          })
          .catch(() => {
            if (!disposed) scheduleNext();
          })
          .finally(() => {
            attemptInFlight = false;
          });
      }, delay);
    };
    scheduleNext();
    return () => {
      disposed = true;
      if (timer !== undefined) window.clearTimeout(timer);
    };
  }, [
    connected,
    initialLoadDone,
    refreshCore,
    canAutoRecoverLocalDaemon,
    startLocalDaemonOnce,
  ]);

  const handleStartLocalDaemon = useCallback(async () => {
    const result = await startLocalDaemonOnce();
    if (isLocalDaemonStartSuccess(result)) {
      pushToast("success", result.message);
      const ok = await refreshCore();
      if (ok) {
        await refreshPairedSessions();
        await api.startLive().catch(() => {});
      }
    }
    return result;
  }, [
    pushToast,
    refreshCore,
    refreshPairedSessions,
    startLocalDaemonOnce,
  ]);

  const handleStatusBadgeClick = () => {
    setSection("settings");
    if (connected) return;
    void refreshCore().then((ok) => {
      if (ok) {
        pushToast("success", "Connexion au serveur rétablie.");
        void api.startLive().catch(() => {});
      } else {
        pushToast(
          "info",
          "Serveur Tacet hors ligne. Démarrez le serveur local ou vérifiez l'adresse.",
        );
      }
    });
  };

  useEffect(() => {
    applyTheme(themePreference);
    if (themePreference !== "auto" || typeof window === "undefined") return;
    if (typeof window.matchMedia !== "function") return;
    const media = window.matchMedia("(prefers-color-scheme: dark)");
    const handleSystemChange = () => {
      applyTheme("auto");
    };
    media.addEventListener?.("change", handleSystemChange);
    return () => media.removeEventListener?.("change", handleSystemChange);
  }, [themePreference]);

  const handleThemeChange = (next: ThemePreference) => {
    setThemePreference(next);
    storeTheme(next);
  };

  useEffect(() => {
    let unlisten: (() => void) | null = null;
    void (async () => {
      unlisten = await listenLiveUpdates((update) => {
        if (update.event) {
          const ev = update.event;
          if (ev.event_type === "answer_delta") {
            const delta = ev.summary;
            if (ev.session_id && delta) {
              setStreamingBySession((prev) => ({
                ...prev,
                [ev.session_id]: (prev[ev.session_id] ?? "") + delta,
              }));
            }
            return;
          }
          if (
            ev.event_type === "turn_started" ||
            ev.event_type === "turn_completed" ||
            ev.event_type === "turn_interrupted"
          ) {
            setStreamingBySession((prev) => {
              if (!ev.session_id || !(ev.session_id in prev)) return prev;
              const next = { ...prev };
              delete next[ev.session_id];
              return next;
            });
          }
          setLiveEvents((prev) => [ev, ...prev].slice(0, MAX_LIVE_EVENTS));
          if (ev.event_type.includes("approval")) {
            void refreshApprovals();
          }
          if (ev.event_type === "routine_run_finished") {
            void api
              .fetchRoutines(50)
              .then((res) => {
                const list = Array.isArray(res.routines)
                  ? (res.routines as RoutineItem[])
                  : [];
                setRoutines(list);
              })
              .catch(() => {});
          }
          if (
            ev.event_type === "tool_approval_requested" ||
            ev.event_type === "routine_run_finished"
          ) {
            maybeShowDesktopNotification(ev);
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

  const isLocal = isLocalSession({
    authStatus,
    apiUrl: config?.api_url,
    isDesktop: desktop,
  });

  useEffect(() => {
    if (section === "agents") void refreshAgents();
    if (section === "tasks") void refreshTasks();
    if (section === "memory" || section === "files") void refreshMemory();
    if (section === "settings" && !isLocal) {
      void refreshPairedSessions();
    }
    if (section === "dev") void refreshDev();
  }, [
    section,
    isLocal,
    refreshAgents,
    refreshTasks,
    refreshMemory,
    refreshPairedSessions,
    refreshDev,
  ]);

  const handleSelectSession = (id: string) => {
    setSelectedSessionId(id);
    setPreferredAgent("");
    setProfileAgentName(null);
    setSection("chat");
    setHeaderMenuOpen(false);
    void loadSessionDetail(id);
  };

  const handleSelectAgent = (name: string) => {
    setPreferredAgent(name);
    setProfileAgentName(null);
    setSection("chat");
    setHeaderMenuOpen(false);
  };

  const handleNavigate = (target: PrimaryNavTarget) => {
    if (target === "agents") {
      setProfileAgentName(null);
    }
    if (target === "chat" && section !== "chat") {
      setPreferredAgent("");
    }
    setSection(target);
    setHeaderMenuOpen(false);
  };

  const handleCreateSession = async () => {
    try {
      const res = await api.createSession();
      const sessionObj = res.session as { id?: string } | undefined;
      const newId = sessionObj?.id;
      const list = await api.fetchSessions(50);
      setSessions(list.sessions);
      setPreferredAgent("");
      setSection("chat");
      if (newId) {
        setSelectedSessionId(newId);
        await loadSessionDetail(newId);
      }
    } catch (err) {
      pushToast("error", String(err));
    }
  };

  const handleRenameSession = async (id: string, title: string) => {
    const trimmed = title.trim();
    if (!trimmed) return;
    try {
      await api.renameSession(id, trimmed);
      setSessions((prev) =>
        prev.map((session) =>
          session.id === id ? { ...session, title: trimmed } : session,
        ),
      );
      setSessionDetail((prev) =>
        prev && prev.id === id ? { ...prev, title: trimmed } : prev,
      );
      pushToast("success", "Session renommée.");
    } catch (err) {
      pushToast("error", String(err));
    }
  };

  const handleDeleteSession = async (id: string) => {
    try {
      await api.deleteSession(id);
      setStreamingBySession((prev) => {
        if (!(id in prev)) return prev;
        const next = { ...prev };
        delete next[id];
        return next;
      });
      const list = await api.fetchSessions(50);
      setSessions(list.sessions);
      if (selectedSessionId === id) {
        const nextId = list.sessions[0]?.id ?? null;
        setSelectedSessionId(nextId);
        if (nextId) {
          await loadSessionDetail(nextId);
        } else {
          setSessionDetail(null);
        }
      }
      pushToast("success", "Session supprimée.");
    } catch (err) {
      pushToast("error", String(err));
    }
  };

  const handleCreateBot = async (
    input: CreateBotInput,
  ): Promise<{ ok: boolean; message?: string }> => {
    const template = getBotTemplate(input.templateId);
    if (!template) {
      return { ok: false, message: "Modèle d'assistant inconnu." };
    }
    const agentName = uniqueBotName(
      input.name,
      template.defaultName,
      agents.map((agent) => agent.name),
    );
    const payload = buildBotProfilePayload({ ...input, name: agentName }, agentName);
    let agentSynced = false;
    try {
      await api.createAgent(payload);
      await refreshAgents();
      agentSynced = true;
    } catch (err) {
      if (isAgentProfileRejection(err)) {
        return {
          ok: false,
          message: `Le serveur a refusé le profil de l'assistant : ${String(err)}`,
        };
      }
      // Offline or an older daemon without the agent profile endpoint: keep a
      // local view so the assistant can still be opened without breaking.
      const optimistic: TeamAgent = {
        name: agentName,
        role:
          typeof payload.role === "string" ? payload.role : template.role,
        driver:
          typeof payload.driver === "string" ? payload.driver : input.driver,
        model: typeof payload.model === "string" ? payload.model : undefined,
        description:
          typeof payload.description === "string"
            ? payload.description
            : template.mission,
        memory_scope:
          typeof payload.memory_scope === "string"
            ? payload.memory_scope
            : `${template.id}-${agentName}`,
        allowed_tools: Array.isArray(payload.allowed_tools)
          ? (payload.allowed_tools as string[])
          : [],
        active: true,
        status: "idle",
      };
      setAgents((previous) => [
        ...previous.filter((agent) => agent.name !== agentName),
        optimistic,
      ]);
    }

    let sessionId: string | null = null;
    try {
      const created = await api.createSession(
        `${template.everydayRole} · ${agentName}`,
      );
      const sessionObj = created.session as { id?: string } | undefined;
      sessionId =
        sessionObj?.id ??
        (typeof created.id === "string" ? created.id : null);
      if (sessionId) {
        setSelectedSessionId(sessionId);
        await loadSessionDetail(sessionId);
      }
      const list = await api.fetchSessions(50);
      setSessions(list.sessions);
    } catch {
      // Keep the focused agent composer usable even while the server is offline.
    }

    setPreferredAgent(agentName);
    setProfileAgentName(null);
    setSection("chat");
    if (agentSynced && sessionId) {
      pushToast("success", `${agentName} est prêt !`);
    } else if (agentSynced) {
      pushToast(
        "info",
        `${agentName} est prêt. La discussion sera créée dès que le serveur répondra.`,
      );
    } else {
      pushToast(
        "info",
        `${agentName} est prêt localement. Synchronisation dès que le serveur sera disponible.`,
      );
    }
    return { ok: true };
  };

  const handleSendMessage = async (
    prompt: string,
    agent?: string,
    attachments?: import("./types").TurnAttachment[],
  ) => {
    setSending(true);
    let turnSent = false;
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
      await api.sendTurn(targetSession, prompt, agent, attachments);
      turnSent = true;
      await loadSessionDetail(targetSession);
      setStreamingBySession((prev) => {
        if (!targetSession || !(targetSession in prev)) return prev;
        const next = { ...prev };
        delete next[targetSession];
        return next;
      });
      const list = await api.fetchSessions(50);
      setSessions(list.sessions);
      return true;
    } catch (err) {
      pushToast("error", String(err));
      return turnSent;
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
        setEmergencyStopped(true);
        pushToast("info", "Arrêt d'urgence activé.");
      },
    });
  };

  const requestEmergencyReset = () => {
    setConfirmDialog({
      title: "Réinitialiser l'arrêt d'urgence ?",
      description:
        "Les nouvelles discussions et tâches pourront redémarrer normalement.",
      confirmLabel: "Réinitialiser",
      action: async () => {
        await api.emergencyReset();
        setEmergencyStopped(false);
        pushToast("success", "Arrêt d'urgence réinitialisé.");
      },
    });
  };

  useEffect(() => {
    if (!headerMenuOpen) return;
    const onMouseDown = (event: MouseEvent) => {
      if (!headerMenuRef.current?.contains(event.target as Node)) {
        setHeaderMenuOpen(false);
      }
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") setHeaderMenuOpen(false);
    };
    document.addEventListener("mousedown", onMouseDown);
    document.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("mousedown", onMouseDown);
      document.removeEventListener("keydown", onKeyDown);
    };
  }, [headerMenuOpen]);

  const activeAgent = preferredAgent
    ? (agents.find((agent) => agent.name === preferredAgent) ?? null)
    : null;
  const activeAgentName = activeAgent?.name ?? (preferredAgent || "Tacet");
  const activeAgentRole = activeAgent?.role
    ? agentRoleLabel(activeAgent.role)
    : "";
  const activeSessionHasApproval = hasPendingApprovalForSession(
    approvals,
    selectedSessionId,
  );
  const activeSessionAvatarState = deriveBotAvatarState({
    events: liveEvents,
    sessionId: selectedSessionId,
    sending,
    hasStreamingText: Boolean(
      selectedSessionId ? streamingBySession[selectedSessionId] : "",
    ),
    hasPendingApproval: activeSessionHasApproval,
    emergencyStopped,
    agentStatus: activeAgent?.status,
  });

  const pendingTaskCount = tasks.filter(
    (task) => !isTerminalTaskStatus(task.status),
  ).length;
  const pendingWorkCount = approvals.length + pendingTaskCount;
  const activeTarget: PrimaryNavTarget =
    section === "dev" ? "settings" : section;
  const selectedSession =
    sessions.find((session) => session.id === selectedSessionId) ?? null;
  const profileAgent =
    section === "agents" && profileAgentName
      ? (agents.find((agent) => agent.name === profileAgentName) ?? null)
      : null;

  return (
    <div className="flex h-dvh w-screen flex-col overflow-hidden bg-canvas text-ink md:flex-row">
      <NavRail
        active={activeTarget}
        pendingCount={pendingWorkCount}
        onNavigate={handleNavigate}
      />

      <WorkspaceSidebar
        section={activeTarget}
        sessions={sessions}
        selectedSessionId={selectedSessionId}
        selectedAgent={preferredAgent}
        agents={agents}
        openTasksCount={pendingWorkCount}
        memoryCount={memoryEntries.length}
        filesCount={filesCount}
        connected={connected}
        emergencyStopped={emergencyStopped}
        mobileOpen={mobileSidebarOpen}
        onCloseMobile={() => setMobileSidebarOpen(false)}
        onNavigate={handleNavigate}
        onSelectSession={handleSelectSession}
        onSelectAgent={handleSelectAgent}
        onAddAgent={() => setNewBotOpen(true)}
        onCreateSession={() => void handleCreateSession()}
        onRenameSession={handleRenameSession}
        onDeleteSession={handleDeleteSession}
      />

      {/* Main content column */}
      <div className="flex min-h-0 min-w-0 flex-1 flex-col">
        {/* Unified top header (mobile + desktop) */}
        <header className="safe-top safe-x flex h-14 shrink-0 items-center justify-between gap-2.5 border-b border-border-subtle bg-canvas/90 px-3 backdrop-blur-xl md:gap-3 md:px-5">
          <div className="flex min-w-0 flex-1 items-center gap-2.5">
            <button
              type="button"
              onClick={() => setMobileSidebarOpen(true)}
              aria-label="Ouvrir le menu"
              aria-expanded={mobileSidebarOpen}
              className="inline-flex h-9 w-9 shrink-0 items-center justify-center rounded-xl border border-border bg-surface-1 text-ink transition-colors hover:bg-surface-2 md:hidden"
            >
              <Menu className="h-4 w-4" />
            </button>
            <div className="min-w-0 flex-1 md:hidden">
              <div className="truncate text-sm font-semibold tracking-tight text-ink">
                {section === "chat"
                  ? activeAgentName
                  : SECTION_TITLES[section]}
              </div>
              {section === "chat" && (
                <div className="truncate text-[11px] text-ink-secondary">
                  {activeAgentRole || "Assistant personnel"}
                </div>
              )}
            </div>
            <div className="hidden min-w-0 items-center gap-2.5 md:flex">
              {section === "chat" ? (
                <>
                  <AgentAvatar
                    name={activeAgentName}
                    memoryScope={activeAgent?.memory_scope}
                    avatar={activeAgent?.avatar}
                    state={activeSessionAvatarState}
                    size="md"
                  />
                  <div className="min-w-0">
                    <div className="flex items-center gap-2">
                      <h2 className="truncate text-sm font-semibold tracking-tight text-ink">
                        {activeAgentName}
                      </h2>
                      {activeAgentRole && (
                        <span className="rounded-full border border-border-subtle bg-surface-2 px-2 py-0.5 text-[10.5px] font-medium text-ink-secondary">
                          {activeAgentRole}
                        </span>
                      )}
                    </div>
                    <p className="truncate text-[11px] text-ink-secondary">
                      Assistant personnel
                    </p>
                  </div>
                </>
              ) : (
                <div className="min-w-0">
                  <h2 className="truncate text-sm font-semibold tracking-tight text-ink">
                    {SECTION_TITLES[section]}
                  </h2>
                  <p className="truncate text-[11px] text-ink-secondary">
                    {SECTION_SUBTITLES[section]}
                  </p>
                </div>
              )}
            </div>
          </div>

          <div className="flex shrink-0 items-center gap-2">
            {!connected && (
              <button
                type="button"
                onClick={handleStatusBadgeClick}
                title="Serveur hors ligne — cliquez pour réessayer"
                className="inline-flex h-8 items-center gap-1.5 rounded-full border border-border bg-canvas px-2.5 text-[11px] font-medium text-ink-secondary transition-colors hover:bg-surface-2 hover:text-ink"
              >
                <span className="h-1.5 w-1.5 rounded-full bg-warning" />
                <span>{getHeaderAuthStatusText(authStatus, connected, isLocal)}</span>
              </button>
            )}

            <div className="relative" ref={headerMenuRef}>
              <button
                type="button"
                onClick={() => setHeaderMenuOpen((open) => !open)}
                aria-label="Plus d'options"
                aria-haspopup="menu"
                aria-expanded={headerMenuOpen}
                className={
                  headerMenuOpen
                    ? "inline-flex h-8 w-8 items-center justify-center rounded-lg bg-surface-2 text-ink transition-colors"
                    : "inline-flex h-8 w-8 items-center justify-center rounded-lg text-ink-secondary transition-colors hover:bg-surface-2 hover:text-ink"
                }
              >
                <MoreHorizontal className="h-4 w-4" />
              </button>
              {headerMenuOpen && (
                <div
                  role="menu"
                  aria-label="Options"
                  className="absolute top-full right-0 z-30 mt-2 w-60 rounded-xl border border-border bg-surface-1 p-1.5 shadow-2xl"
                >
                  <button
                    type="button"
                    role="menuitem"
                    onClick={() => {
                      setDetailsOpen((open) => !open);
                      setHeaderMenuOpen(false);
                    }}
                    className="flex w-full items-center gap-2 rounded-lg px-2.5 py-2 text-left text-xs font-medium text-ink transition-colors hover:bg-surface-2"
                  >
                    <PanelRight className="h-3.5 w-3.5 text-ink-secondary" />
                    <span>Détails</span>
                  </button>
                  <div className="my-1 h-px bg-border-subtle" />
                  <button
                    type="button"
                    role="menuitem"
                    onClick={() => {
                      setHeaderMenuOpen(false);
                      if (emergencyStopped) requestEmergencyReset();
                      else requestEmergencyStop();
                    }}
                    className="flex w-full items-center gap-2 rounded-lg px-2.5 py-2 text-left text-xs font-medium text-danger transition-colors hover:bg-danger-soft"
                  >
                    <AlertOctagon className="h-3.5 w-3.5" />
                    <span>
                      {emergencyStopped
                        ? "Réinitialiser l'arrêt d'urgence"
                        : "Arrêt d'urgence"}
                    </span>
                  </button>
                </div>
              )}
            </div>
          </div>
        </header>

        {emergencyStopped && (
          <div
            role="alert"
            className="flex flex-wrap items-center justify-center gap-2 border-b border-danger-border bg-danger-soft px-4 py-1.5 text-[11px] font-medium text-danger"
          >
            <AlertOctagon className="h-3.5 w-3.5 shrink-0" />
            <span>Arrêt d'urgence actif — aucune nouvelle tâche ne démarre.</span>
            <button
              type="button"
              onClick={requestEmergencyReset}
              className="underline underline-offset-2 hover:no-underline"
            >
              Réinitialiser
            </button>
          </div>
        )}

        {/* Active view */}
        <main className="min-h-0 min-w-0 flex-1 overflow-hidden bg-canvas">
          {section === "chat" && (
            <ChatView
              selectedSessionId={selectedSessionId}
              sessionDetail={sessionDetail}
              loadingSession={loadingSession}
              sending={sending}
              streamingText={
                selectedSessionId
                  ? (streamingBySession[selectedSessionId] ?? "")
                  : ""
              }
              liveEvents={liveEvents}
              approvals={approvals}
              agents={agents}
              tasks={tasks}
              handoffs={handoffs}
              authStatus={authStatus}
              isLocal={isLocal}
              emergencyStopped={emergencyStopped}
              preselectedAgent={preferredAgent}
              browserOpen={browserOpen}
              onCloseBrowser={() => setBrowserOpen(false)}
              onSendMessage={handleSendMessage}
              onStopTurn={handleStopTurn}
              onDecideApproval={handleDecideApproval}
              onOpenSettings={() => setSection("settings")}
            />
          )}

          {section === "agents" &&
            (profileAgent ? (
              <BotProfileView
                key={profileAgent.name}
                agent={profileAgent}
                drivers={drivers}
                connected={connected}
                onBack={() => setProfileAgentName(null)}
                onOpenChat={handleSelectAgent}
                onAgentsChanged={refreshAgents}
                onMemoryChanged={() => refreshMemory()}
                onToast={pushToast}
              />
            ) : (
              <BotsView
                agents={agents}
                drivers={drivers}
                connected={connected}
                emergencyStopped={emergencyStopped}
                onAddBot={() => setNewBotOpen(true)}
                onRefresh={() => void refreshAgents()}
                onOpenBot={handleSelectAgent}
                onConfigureBot={setProfileAgentName}
              />
            ))}

          {section === "tasks" && (
            <TasksView
              tasks={tasks}
              routines={routines}
              triggers={triggers}
              planning={planning}
              agents={agents}
              devMode={devMode}
              onRefresh={refreshTasks}
              onPollTriggers={async () => {
                try {
                  const res = await api.pollTriggers();
                  if (res && typeof res === "object" && "triggers" in res) {
                    setTriggers(
                      (res as { triggers: TriggerStatusView }).triggers,
                    );
                  }
                  const enqueued = Number(res?.enqueued ?? 0);
                  pushToast(
                    "success",
                    enqueued > 0
                      ? `Vérification terminée : ${enqueued} événement(s) détecté(s).`
                      : "Vérification terminée : aucun nouvel événement.",
                  );
                } catch (err) {
                  pushToast("error", String(err));
                }
              }}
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
              onSearchArchive={searchArchive}
              onFetchSessionSummary={fetchSessionSummary}
            />
          )}

          {section === "files" && (
            <FilesView
              sessions={sessions}
              memoryEntries={memoryEntries}
              agents={agents}
              onSearchArchive={searchArchive}
              onFetchSessionSummary={fetchSessionSummary}
              onFetchSessionHandoffs={fetchSessionHandoffs}
              onOpenMemory={() => setSection("memory")}
              onLibraryCountChange={setFilesCount}
            />
          )}

          {section === "settings" && (
            <SettingsView
              config={config}
              authStatus={authStatus}
              isLocal={isLocal}
              health={health}
              drivers={drivers}
              activeDriver={activeDriver}
              activeModel={activeModel}
              activeDriverReason={activeDriverReason}
              devMode={devMode}
              theme={themePreference}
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
              onStartLocalDaemon={handleStartLocalDaemon}
              onThemeChange={handleThemeChange}
              onOpenDevMode={() => setSection("dev")}
              onSaveActiveDriver={async (driver, model) => {
                const res = await api.saveActiveDriver(driver, model);
                const parsed = extractActiveDriverFromSettings(res);
                setActiveDriver(parsed.active ?? driver);
                setActiveModel(parsed.model);
                setActiveDriverReason(parsed.reason);
                pushToast(
                  "success",
                  `Driver actif mis à jour : ${parsed.active ?? driver}.`,
                );
                await refreshCore();
              }}
              onSaveDriverDefaultModel={async (kind, model) => {
                await api.saveDriverDefaultModel(kind, model);
                pushToast(
                  "success",
                  model
                    ? `Modèle par défaut enregistré pour ${kind} : ${model}.`
                    : `Modèle par défaut de ${kind} : automatique.`,
                );
                await refreshCore();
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
                  setEmergencyStopped(false);
                  pushToast("success", "Serveur mis à jour.");
                  await refreshCore();
                  const nextIsLocal = isLocalSession({
                    authStatus: { authenticated: false, mode: "none" },
                    apiUrl: next.api_url,
                    isDesktop: desktop,
                  });
                  if (!nextIsLocal) {
                    await refreshPairedSessions();
                  }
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
              onMintPairingCode={async () => {
                try {
                  return await api.mintPairingCode();
                } catch (err) {
                  pushToast("error", String(err));
                  return null;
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
                  setEmergencyStopped(false);
                  pushToast("success", "Arrêt d'urgence réinitialisé.");
                } catch (err) {
                  pushToast("error", String(err));
                }
              }}
            />
          )}
        </main>
      </div>

      <DetailsDrawer
        open={detailsOpen}
        onClose={() => setDetailsOpen(false)}
        selectedSessionId={selectedSessionId}
        selectedSession={selectedSession}
        sessionDetail={sessionDetail}
        memoryEntries={memoryEntries}
        agents={agents}
        drivers={drivers}
        connected={connected}
        authStatus={authStatus}
        isLocal={isLocal}
        emergencyStopped={emergencyStopped}
        browserOpen={browserOpen}
        onToggleBrowser={() => setBrowserOpen((open) => !open)}
      />

      {/* Floating toast notifications */}
      {toasts.length > 0 && (
        <div
          className="fixed right-4 bottom-5 left-4 z-40 flex flex-col gap-2 md:left-auto md:w-96"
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

      {/* Guided first-run onboarding */}
      <OnboardingView
        open={shouldShowOnboarding({
          initialLoadDone,
          connected,
          dismissed: onboardingDismissed,
        })}
        defaultUrl={config?.api_url || "http://127.0.0.1:7878"}
        drivers={drivers}
        connected={connected}
        onStartLocal={handleStartLocalDaemon}
        onConnectRemote={async (url, pairingCode) => {
          await api.connectDaemon(url);
          if (pairingCode) {
            const status = await api.pairWithCode(pairingCode);
            setAuthStatus(status);
          }
          pushToast("success", "Connexion au serveur établie.");
          await refreshCore();
          await refreshPairedSessions();
          await api.startLive().catch(() => {});
        }}
        onDismiss={() => setOnboardingDismissed(true)}
      />

      {/* 1-click bot template sheet */}
      <NewBotSheet
        open={newBotOpen}
        agents={agents}
        drivers={drivers}
        connected={connected}
        onClose={() => setNewBotOpen(false)}
        onCreate={handleCreateBot}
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
