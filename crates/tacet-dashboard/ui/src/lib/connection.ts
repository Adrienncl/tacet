import type {
  AuthStatus,
  HealthView,
  LocalDaemonStartResult,
} from "../types.ts";
import { isLocalSession, isLoopbackDaemonUrl } from "./auth.ts";

/** First delay before retrying the daemon connection while offline. */
export const RECONNECT_BASE_DELAY_MS = 2000;

/** Upper bound between two offline connection retries. */
export const RECONNECT_MAX_DELAY_MS = 30000;

/** Lower bound for the connected health surveillance interval. */
export const HEALTH_MONITOR_MIN_INTERVAL_MS = 2000;

/** Upper bound for the connected health surveillance interval. */
export const HEALTH_MONITOR_MAX_INTERVAL_MS = 30000;

/** Default health surveillance interval when no hint is available. */
export const HEALTH_MONITOR_DEFAULT_INTERVAL_MS = 15000;

/**
 * Computes a bounded exponential backoff delay for a 0-based retry attempt.
 * Attempt 0 waits `baseDelayMs`, then each retry doubles up to `maxDelayMs`.
 */
export function nextReconnectDelayMs(
  attempt: number,
  baseDelayMs: number = RECONNECT_BASE_DELAY_MS,
  maxDelayMs: number = RECONNECT_MAX_DELAY_MS,
): number {
  const safeBase = Number.isFinite(baseDelayMs)
    ? Math.max(0, Math.trunc(baseDelayMs))
    : 0;
  const safeMax = Number.isFinite(maxDelayMs)
    ? Math.max(safeBase, Math.trunc(maxDelayMs))
    : safeBase;
  const safeAttempt = Number.isFinite(attempt)
    ? Math.max(0, Math.trunc(attempt))
    : 0;
  if (safeBase === 0) return 0;
  const cappedAttempt = Math.min(safeAttempt, 30);
  const delay = safeBase * 2 ** cappedAttempt;
  if (!Number.isFinite(delay)) return safeMax;
  return Math.min(safeMax, delay);
}

/**
 * Converts the daemon's `refresh_hint_seconds` hint into a bounded monitoring
 * interval in milliseconds. Missing or invalid hints fall back to the default.
 */
export function healthMonitorIntervalMs(
  refreshHintSeconds?: number | null,
): number {
  if (
    typeof refreshHintSeconds !== "number" ||
    !Number.isFinite(refreshHintSeconds) ||
    refreshHintSeconds <= 0
  ) {
    return HEALTH_MONITOR_DEFAULT_INTERVAL_MS;
  }
  const delay = Math.round(refreshHintSeconds * 1000);
  return Math.min(
    HEALTH_MONITOR_MAX_INTERVAL_MS,
    Math.max(HEALTH_MONITOR_MIN_INTERVAL_MS, delay),
  );
}

/**
 * Returns `true` only when automatic recovery may reuse the local desktop
 * daemon start path. Remote HTTPS targets must only retry health checks.
 */
export function shouldAutoRecoverLocalDaemon(params: {
  apiUrl?: string | null;
  authStatus: AuthStatus;
  isDesktop: boolean;
}): boolean {
  if (!params.isDesktop) return false;
  const url = (params.apiUrl ?? "").trim();
  if (url && !isLoopbackDaemonUrl(url)) return false;
  return isLocalSession({
    authStatus: params.authStatus,
    apiUrl: params.apiUrl,
    isDesktop: params.isDesktop,
  });
}

export type LocalDaemonResultKind = "success" | "info" | "error";

export const DAEMON_ALREADY_RUNNING_CODE = "daemon_already_running";

export const DAEMON_ALREADY_RUNNING_MESSAGE =
  "Un daemon Tacet tourne déjà pour cet utilisateur. Utilisez le serveur déjà démarré ou arrêtez-le avant d'en lancer un nouveau.";

/** Returns the user-facing message for a daemon start result. */
export function localDaemonResultMessage(
  result: Pick<LocalDaemonStartResult, "message" | "error_code">,
): string {
  if (result.error_code === DAEMON_ALREADY_RUNNING_CODE) {
    return DAEMON_ALREADY_RUNNING_MESSAGE;
  }
  return result.message;
}

/** Returns `true` when the daemon is reachable and the app is connected. */
export function isLocalDaemonStartSuccess(
  result: Pick<LocalDaemonStartResult, "status"> | null | undefined,
): boolean {
  return (
    result?.status === "started" || result?.status === "already_running"
  );
}

/**
 * Maps a daemon start result status to a UI feedback tone:
 * `success` when connected, `info` when the binary must be installed, and
 * `error` for any other failure.
 */
export function localDaemonResultKind(
  result: Pick<LocalDaemonStartResult, "status"> | null | undefined,
): LocalDaemonResultKind {
  if (isLocalDaemonStartSuccess(result)) return "success";
  if (result?.status === "not_installed") return "info";
  return "error";
}

export interface DaemonRecoveryDeps {
  refreshCore: () => Promise<boolean>;
  startLive: () => Promise<unknown>;
  startLocalDaemon: () => Promise<LocalDaemonStartResult>;
  canStartLocalDaemon: boolean;
}

export interface DaemonRecoveryOutcome {
  connected: boolean;
  spawnedLocalDaemon: boolean;
  startedLive: boolean;
}

/**
 * Runs one bounded reconnect attempt: retries the health/data refresh first,
 * then (loopback desktop targets only) starts the local daemon at most once and
 * refreshes core data plus live updates when recovery succeeds.
 */
export async function attemptDaemonRecovery(
  deps: DaemonRecoveryDeps,
): Promise<DaemonRecoveryOutcome> {
  const restartLive = async (): Promise<boolean> => {
    try {
      await deps.startLive();
      return true;
    } catch {
      return false;
    }
  };

  let refreshed = false;
  try {
    refreshed = await deps.refreshCore();
  } catch {
    refreshed = false;
  }
  if (refreshed) {
    const startedLive = await restartLive();
    return { connected: true, spawnedLocalDaemon: false, startedLive };
  }

  if (!deps.canStartLocalDaemon) {
    return { connected: false, spawnedLocalDaemon: false, startedLive: false };
  }

  let result: LocalDaemonStartResult | null = null;
  try {
    result = await deps.startLocalDaemon();
  } catch {
    result = null;
  }
  const spawnedLocalDaemon = result?.spawned === true;
  if (!isLocalDaemonStartSuccess(result)) {
    return { connected: false, spawnedLocalDaemon, startedLive: false };
  }

  let recovered = false;
  try {
    recovered = await deps.refreshCore();
  } catch {
    recovered = false;
  }
  if (!recovered) {
    return { connected: false, spawnedLocalDaemon, startedLive: false };
  }
  const startedLive = await restartLive();
  return { connected: true, spawnedLocalDaemon, startedLive };
}

export interface HealthMonitorOptions {
  fetchHealth: () => Promise<HealthView>;
  onHealth: (health: HealthView) => void;
  onFailure: () => void;
  initialHealth?: HealthView | null;
  intervalFor?: (health: HealthView | null) => number;
  schedule?: (callback: () => void | Promise<void>, delayMs: number) => unknown;
  cancel?: (handle: unknown) => void;
}

/**
 * Periodic health surveillance while connected. Requests never overlap, each
 * next probe is scheduled only after the previous one settles, and `stop()`
 * cancels any pending timer (unmount cleanup).
 */
export class HealthMonitor {
  private readonly options: HealthMonitorOptions;
  private readonly scheduleFn: (
    callback: () => void | Promise<void>,
    delayMs: number,
  ) => unknown;
  private readonly cancelFn: (handle: unknown) => void;
  private disposed = false;
  private inFlight = false;
  private lastHealth: HealthView | null;
  private timer: unknown = undefined;

  constructor(options: HealthMonitorOptions) {
    this.options = options;
    this.lastHealth = options.initialHealth ?? null;
    this.scheduleFn =
      options.schedule ??
      ((callback, delayMs) =>
        setTimeout(() => {
          void callback();
        }, delayMs));
    this.cancelFn =
      options.cancel ??
      ((handle) => clearTimeout(handle as number | undefined));
  }

  start(): void {
    if (this.disposed) return;
    this.scheduleNext();
  }

  stop(): void {
    this.disposed = true;
    if (this.timer !== undefined) {
      this.cancelFn(this.timer);
      this.timer = undefined;
    }
  }

  private nextDelay(): number {
    const intervalFor =
      this.options.intervalFor ??
      ((health) => healthMonitorIntervalMs(health?.refresh_hint_seconds));
    const delay = intervalFor(this.lastHealth);
    if (!Number.isFinite(delay) || delay <= 0) {
      return HEALTH_MONITOR_DEFAULT_INTERVAL_MS;
    }
    return Math.trunc(delay);
  }

  private scheduleNext(): void {
    if (this.disposed || this.inFlight || this.timer !== undefined) return;
    const delay = this.nextDelay();
    this.timer = this.scheduleFn(() => {
      this.timer = undefined;
      return this.tick();
    }, delay);
  }

  async tick(): Promise<void> {
    if (this.disposed || this.inFlight) return;
    this.inFlight = true;
    try {
      const health = await this.options.fetchHealth();
      if (this.disposed) return;
      this.lastHealth = health;
      this.options.onHealth(health);
    } catch {
      if (this.disposed) return;
      this.options.onFailure();
      return;
    } finally {
      this.inFlight = false;
    }
    if (!this.disposed) this.scheduleNext();
  }
}
