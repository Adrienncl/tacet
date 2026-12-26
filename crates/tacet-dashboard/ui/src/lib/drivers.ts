import type { DriverInfo } from "../types.ts";

export const DRIVER_LABELS: Record<string, string> = {
  claude: "Claude Max",
  codex: "ChatGPT (Codex)",
  agy: "Gemini (agy)",
  opencode: "opencode Go",
  api: "API key (optional)",
};

/** Mirrors the daemon fallback catalog for older daemons without `models`. */
export const FALLBACK_DRIVER_MODELS: Record<string, string[]> = {
  claude: ["claude-sonnet", "claude-opus", "claude-haiku"],
  codex: ["gpt-5", "gpt-5-codex", "gpt-5-mini"],
  agy: ["gemini-2.5-flash", "gemini-2.5-pro", "gemini-2.5-flash-lite"],
  opencode: [
    "opencode-go/deepseek-v4.1-flash",
    "opencode-go/deepseek-v4-pro",
    "opencode-go/gemini-4-argon",
  ],
  api: ["deepseek-v4.1-flash"],
};

export const AUTOMATIC_MODEL_VALUE = "__automatic__";
export const CUSTOM_MODEL_VALUE = "__custom__";

/** Model choices for a driver, preferring live/backend data then fallback. */
export function driverModels(driver: DriverInfo): string[] {
  const kind = driverKind(driver);
  const fromBackend = Array.isArray(driver.models)
    ? driver.models.map((model) => model.trim()).filter(Boolean)
    : [];
  const base =
    fromBackend.length > 0 ? fromBackend : (FALLBACK_DRIVER_MODELS[kind] ?? []);
  const defaultModel = driver.default_model?.trim();
  if (defaultModel && !base.includes(defaultModel)) {
    return [defaultModel, ...base];
  }
  return base;
}

/** Discreet note shown when the live model list could not be detected. */
export function driverModelsFallbackNote(driver: DriverInfo): string | null {
  if (driver.detected && driver.models_source === "fallback") {
    return "Liste automatique indisponible — modèles suggérés par Tacet.";
  }
  return null;
}

/** Hint shown instead of a quota line for CLIs that are not installed. */
export function driverInstallHint(driver: DriverInfo): string | null {
  if (driverKind(driver) === "api" || driver.detected) return null;
  const binary = driver.binary?.trim() || driverKind(driver);
  return `Installe le CLI « ${binary} » pour l'utiliser.`;
}

/** Card quota line: hide unknown quotas on undetected drivers. */
export function driverCardQuotaSummary(driver: DriverInfo): string | undefined {
  if (driverKind(driver) !== "api" && !driverIsAvailable(driver)) {
    return undefined;
  }
  if (driver.quota?.status === "unknown") {
    return driver.detected ? "Quota indisponible" : undefined;
  }
  return driverQuotaSummary(driver);
}

/** Provider default model from the backend, or null for automatic. */
export function driverDefaultModel(driver: DriverInfo): string | null {
  const model = driver.default_model?.trim();
  return model || null;
}

/** Label for the configured default model of a provider. */
export function driverDefaultModelLabel(driver: DriverInfo): string {
  return driverDefaultModel(driver) || "Automatique";
}

/**
 * Card model line: show the effective model for the active driver (which may
 * come from an explicit override or profile) and the configured default for
 * the other providers.
 */
export function driverModelSummary(
  driver: DriverInfo,
  activeModel?: string | null,
): string {
  if (driver.active) {
    const effective = activeModel?.trim();
    return `Modèle effectif : ${effective || "Automatique"}`;
  }
  return `Modèle par défaut : ${driverDefaultModelLabel(driver)}`;
}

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

/** Consistent badge label shared between Settings and Memory & Tools cards. */
export function driverStatusLabel(driver: DriverInfo): string {
  if (driver.quota?.status === "exhausted") return "Quota épuisé";
  if (driver.active) return "Actif";
  if (driver.detected) return "Détecté";
  if (driverIsAvailable(driver)) return "Configuré";
  return "Non détecté";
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
