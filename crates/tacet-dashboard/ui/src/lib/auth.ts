import type { AuthStatus } from "../types.ts";

/**
 * Returns `true` when the backend reports a trusted local IPC auth mode
 * (no pairing code or bearer token required).
 */
export function isLocalAuthMode(mode: string | null | undefined): boolean {
  const normalized = (mode ?? "").trim().toLowerCase();
  return normalized === "local_ipc" || normalized === "local";
}

/**
 * Returns `true` when `rawUrl` points to a local loopback host or OS IPC
 * endpoint rather than a remote server.
 */
export function isLoopbackDaemonUrl(rawUrl: string | null | undefined): boolean {
  const trimmed = (rawUrl ?? "").trim();
  if (!trimmed) {
    return false;
  }
  const lower = trimmed.toLowerCase();
  if (
    lower.startsWith("unix://") ||
    lower.startsWith("ipc://") ||
    lower.startsWith("\\\\.\\pipe\\")
  ) {
    return true;
  }
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return false;
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    return false;
  }
  const host = parsed.hostname.toLowerCase();
  return (
    host === "localhost" ||
    host === "127.0.0.1" ||
    host.startsWith("127.") ||
    host === "::1" ||
    host === "[::1]"
  );
}

/**
 * Determines whether the current session is a trusted local connection
 * (suppressing pairing codes, bearer tokens, and paired-session management).
 *
 * - An explicit `"local_ipc"` / `"local"` auth mode from the backend always
 *   qualifies as local regardless of runtime or URL.
 * - Inside the Tauri desktop app, a missing/default or loopback daemon URL
 *   also qualifies as local to stay compatible before the backend switches
 *   local traffic to OS IPC.
 */
export function isLocalSession(params: {
  authStatus: AuthStatus;
  apiUrl?: string | null;
  isDesktop: boolean;
}): boolean {
  if (isLocalAuthMode(params.authStatus.mode)) {
    return true;
  }
  if (params.isDesktop) {
    const url = (params.apiUrl ?? "").trim();
    if (!url || isLoopbackDaemonUrl(url)) {
      return true;
    }
  }
  return false;
}

/**
 * Returns `true` when the UI should prompt the user to authenticate via a
 * pairing code or bearer token (remote sessions only).
 */
export function isRemoteAuthRequired(
  authStatus: AuthStatus,
  isLocal: boolean,
): boolean {
  return !isLocal && !authStatus.authenticated;
}

/**
 * Label for the badge displayed on the Settings connection/auth card.
 */
export function getAuthBadgeText(
  authStatus: AuthStatus,
  isLocal: boolean,
): string {
  if (isLocal) {
    return "Connexion locale sécurisée";
  }
  if (authStatus.authenticated) {
    return authStatus.mode === "paired" ? "Session appairée" : "Jeton actif";
  }
  return "Non connecté";
}

/**
 * Short status text for the top header pill.
 */
export function getHeaderAuthStatusText(
  authStatus: AuthStatus,
  connected: boolean,
  isLocal: boolean,
): string {
  if (isLocal) {
    return connected ? "Connexion locale" : "Hors ligne";
  }
  if (authStatus.authenticated) {
    return "Session active";
  }
  return connected ? "Connexion" : "Hors ligne";
}

/**
 * Status text for the Details drawer summary.
 */
export function getDrawerAuthStatusText(
  authStatus: AuthStatus,
  isLocal: boolean,
): string {
  if (isLocal) {
    return "Connexion locale (sans jeton)";
  }
  return authStatus.authenticated ? "Session active" : "Non connecté";
}
