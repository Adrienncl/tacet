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
