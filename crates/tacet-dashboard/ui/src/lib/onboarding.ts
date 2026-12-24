import type { DriverInfo } from "../types.ts";
import { driverIsAvailable } from "./drivers.ts";

export interface DriverOption {
  kind: string;
  label: string;
  subscription: boolean;
}

/**
 * Canonical driver choices ordered with subscription CLIs first.
 * The optional API-key backend always appears last.
 */
export const DEFAULT_DRIVER_OPTIONS: DriverOption[] = [
  { kind: "claude", label: "Claude Max", subscription: true },
  { kind: "codex", label: "ChatGPT (Codex)", subscription: true },
  { kind: "agy", label: "Gemini (agy)", subscription: true },
  { kind: "opencode", label: "opencode Go", subscription: true },
  { kind: "api", label: "Clé API (optionnel)", subscription: false },
];

const ALLOWED_DRIVER_KINDS = new Set(DEFAULT_DRIVER_OPTIONS.map((d) => d.kind));
const MAX_MODEL_NAME_BYTES = 128;
const SAFE_MODEL_RE = /^[A-Za-z0-9._:/@-]+$/;

/**
 * Returns `true` when the onboarding overlay should be visible.
 */
export function shouldShowOnboarding(params: {
  initialLoadDone: boolean;
  connected: boolean;
  dismissed: boolean;
}): boolean {
  return params.initialLoadDone && !params.connected && !params.dismissed;
}

/**
 * Orders driver entries so detected subscription CLIs appear first and the
 * optional API-key driver always appears last.
 */
export function sortDriversSubscriptionsFirst(
  drivers: DriverInfo[],
): DriverInfo[] {
  const rank = (drv: DriverInfo): number => {
    const kind = (drv.kind || "").trim().toLowerCase();
    if (kind === "api") return 3;
    if (driverIsAvailable(drv)) return 0;
    return 1;
  };
  return [...drivers].sort((a, b) => rank(a) - rank(b));
}

/**
 * Validates a daemon connection URL from the onboarding / settings form.
 * Allows plain `http://` only for loopback hosts; remote hosts must use `https://`.
 */
export function validateConnectionUrl(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) {
    return "Veuillez saisir l'adresse du serveur Tacet.";
  }
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return "URL invalide. Exemple : http://127.0.0.1:7878 ou https://mon-vps.example.com";
  }
  if (parsed.username || parsed.password) {
    return "L'URL ne doit pas contenir d'identifiants.";
  }
  if (parsed.search || parsed.hash) {
    return "L'URL ne doit pas contenir de requête ni de fragment.";
  }
  if (parsed.pathname !== "" && parsed.pathname !== "/") {
    return "L'URL ne doit pas contenir de chemin (utilisez uniquement l'origine).";
  }
  if (parsed.protocol === "https:") {
    return null;
  }
  if (parsed.protocol === "http:") {
    const host = parsed.hostname.toLowerCase();
    if (
      host === "localhost" ||
      host === "127.0.0.1" ||
      host.startsWith("127.") ||
      host === "[::1]" ||
      host === "::1"
    ) {
      return null;
    }
    return "Pour un serveur distant / VPS, utilisez https:// (ex. Tailscale Serve).";
  }
  return "Seuls http:// (local) et https:// (distant) sont acceptés.";
}

/**
 * Validates a driver kind and optional model override before calling
 * `PUT /v1/settings/driver`.
 */
export function validateDriverSelection(
  driver: string,
  model?: string | null,
): string | null {
  const normalized = driver.trim().toLowerCase();
  if (!ALLOWED_DRIVER_KINDS.has(normalized)) {
    return "Driver inconnu. Choisissez claude, codex, agy, opencode ou api.";
  }
  if (model !== undefined && model !== null) {
    const trimmed = model.trim();
    if (trimmed.length > 0) {
      if (new TextEncoder().encode(trimmed).length > MAX_MODEL_NAME_BYTES) {
        return `Le nom du modèle ne doit pas dépasser ${MAX_MODEL_NAME_BYTES} octets.`;
      }
      if (!SAFE_MODEL_RE.test(trimmed)) {
        return "Le nom du modèle contient des caractères non pris en charge.";
      }
    }
  }
  return null;
}

/**
 * Extracts `{ active, model, reason }` from a raw `GET /v1/settings` payload.
 * `reason` is a stable selection code (`detected_cli`, `env_override`,
 * `profile`, `saved_selection`, `settings_selection`, `api_key_fallback`).
 */
export function extractActiveDriverFromSettings(
  payload: Record<string, unknown> | null | undefined,
): { active: string | null; model: string | null; reason: string | null } {
  if (!payload || typeof payload !== "object") {
    return { active: null, model: null, reason: null };
  }
  const driverObj = payload.driver;
  if (!driverObj || typeof driverObj !== "object") {
    return { active: null, model: null, reason: null };
  }
  const rec = driverObj as Record<string, unknown>;
  const active =
    typeof rec.active === "string" && rec.active.trim()
      ? rec.active.trim().toLowerCase()
      : null;
  const model =
    typeof rec.model === "string" && rec.model.trim()
      ? rec.model.trim()
      : null;
  const reason =
    typeof rec.reason === "string" && rec.reason.trim()
      ? rec.reason.trim().toLowerCase()
      : null;
  return { active, model, reason };
}
