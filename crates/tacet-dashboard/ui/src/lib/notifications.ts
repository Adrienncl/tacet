import type { LiveEventView } from "../types";

export const NOTIFICATION_PREF_KEY = "tacet.desktop_notifications";

export interface NotificationPayload {
  title: string;
  body: string;
  tag: string;
}

export type NotificationPermissionState = NotificationPermission | "unsupported";

export function getNotificationPermission(): NotificationPermissionState {
  if (typeof window === "undefined" || typeof window.Notification === "undefined") {
    return "unsupported";
  }
  return window.Notification.permission;
}

export function getNotificationsEnabled(): boolean {
  try {
    return window.localStorage.getItem(NOTIFICATION_PREF_KEY) === "true";
  } catch {
    return false;
  }
}

export function setNotificationsEnabled(enabled: boolean): void {
  try {
    window.localStorage.setItem(NOTIFICATION_PREF_KEY, enabled ? "true" : "false");
  } catch {
    // Ignore storage quota or privacy-mode failures.
  }
}

export async function requestNotificationPermission(): Promise<NotificationPermissionState> {
  if (typeof window === "undefined" || typeof window.Notification === "undefined") {
    return "unsupported";
  }
  try {
    return await window.Notification.requestPermission();
  } catch {
    return getNotificationPermission();
  }
}

export function isAppUnfocused(): boolean {
  if (typeof document === "undefined") return false;
  if (document.hidden) return true;
  if (typeof document.hasFocus === "function") {
    return !document.hasFocus();
  }
  return false;
}

/**
 * Builds a bounded, secret-free notification payload for actionable live events.
 * Uses only the pre-sanitized summary field — never raw tool arguments or secrets.
 */
export function buildEventNotification(ev: LiveEventView): NotificationPayload | null {
  const safeSummary = (ev.summary ?? "").trim().slice(0, 180);
  switch (ev.event_type) {
    case "tool_approval_requested":
      return {
        title: "Tacet — Approbation requise",
        body: safeSummary || "Un outil attend votre validation.",
        tag: `tacet-approval-${ev.session_id}-${ev.cursor}`,
      };
    case "routine_run_finished":
      return {
        title: "Tacet — Routine terminée",
        body: safeSummary || "Une routine planifiée s'est terminée.",
        tag: `tacet-routine-${ev.session_id}-${ev.cursor}`,
      };
    default:
      return null;
  }
}

export function maybeShowDesktopNotification(
  ev: LiveEventView,
  options?: {
    enabled?: boolean;
    permission?: NotificationPermissionState;
    unfocused?: boolean;
    notify?: (title: string, init: { body: string; tag: string }) => void;
  },
): boolean {
  const enabled = options?.enabled ?? getNotificationsEnabled();
  if (!enabled) return false;
  const permission = options?.permission ?? getNotificationPermission();
  if (permission !== "granted") return false;
  const unfocused = options?.unfocused ?? isAppUnfocused();
  if (!unfocused) return false;

  const payload = buildEventNotification(ev);
  if (!payload) return false;

  try {
    if (options?.notify) {
      options.notify(payload.title, { body: payload.body, tag: payload.tag });
    } else if (typeof window !== "undefined" && typeof window.Notification !== "undefined") {
      new window.Notification(payload.title, {
        body: payload.body,
        tag: payload.tag,
      });
    } else {
      return false;
    }
    return true;
  } catch {
    return false;
  }
}
