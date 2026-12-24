import type { LocalDaemonStartResult } from "../types.ts";

/** First delay before retrying the daemon connection while offline. */
export const RECONNECT_BASE_DELAY_MS = 2000;

/** Upper bound between two offline connection retries. */
export const RECONNECT_MAX_DELAY_MS = 30000;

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
