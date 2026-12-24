import type { DriverInfo } from "../types.ts";

export const DRIVER_LABELS: Record<string, string> = {
  claude: "Claude Max",
  codex: "ChatGPT (Codex)",
  agy: "Gemini (agy)",
  opencode: "opencode Go",
  api: "API key (optional)",
};

/** Returns the normalized driver kind, falling back to an index-based key. */
export function driverKind(driver: DriverInfo, index = 0): string {
  const kind = driver.kind?.trim().toLowerCase();
  return kind || `driver-${index + 1}`;
}

/** Returns the backend label, falling back to the kind (never a generic "Driver N"). */
export function driverLabel(driver: DriverInfo, index = 0): string {
  const label = driver.label?.trim();
  if (label) return label;
  const kind = driver.kind?.trim();
  if (kind) {
    return DRIVER_LABELS[kind.toLowerCase()] ?? kind;
  }
  return `Driver ${index + 1}`;
}

/** True when the driver CLI is present, configured, or currently active. */
export function driverIsAvailable(driver: DriverInfo): boolean {
  return Boolean(driver.detected || driver.configured || driver.active);
}

/** True when the driver can currently run (available and quota not exhausted). */
export function driverIsUsable(driver: DriverInfo): boolean {
  return driverIsAvailable(driver) && driver.quota?.status !== "exhausted";
}

/**
 * Formats why the daemon selected its active driver for the Settings view.
 * Returns `null` for unknown/absent codes so the UI hides the reason row.
 */
export function driverSelectionReasonLabel(
  driver: string | null | undefined,
  reason: string | null | undefined,
): string | null {
  const code = (reason ?? "").trim().toLowerCase();
  switch (code) {
    case "detected_cli":
      return "CLI détecté";
    case "env_override": {
      const name = (driver ?? "").trim().toLowerCase();
      return name
        ? `Forcé par TACET_DRIVER=${name}`
        : "Forcé par TACET_DRIVER";
    }
    case "profile":
      return "Profil configuré";
    case "saved_selection":
    case "settings_selection":
      return "Sélectionné dans Réglages";
    case "api_key_fallback":
      return "Repli clé API";
    case "unknown":
      return "Sélection automatique";
    default:
      return null;
  }
}

/** Short human-readable quota status for a driver card or subscription row. */
export function driverQuotaSummary(driver: DriverInfo): string | undefined {
  const quota = driver.quota;
  if (!quota) return undefined;
  const percent =
    typeof quota.remaining_percent === "number"
      ? `${Math.round(quota.remaining_percent)} % restants`
      : null;
  const message = quota.message?.trim() || null;
  switch (quota.status) {
    case "exhausted":
      return message || percent || "Quota épuisé";
    case "available":
      return percent || message || "Quota disponible";
    case "unknown":
      return message || "Quota inconnu";
    case "not_applicable":
      return message || "Quota non applicable";
    default:
      return message || percent || undefined;
  }
}
