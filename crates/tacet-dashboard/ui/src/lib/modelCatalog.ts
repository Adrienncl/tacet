import type { DriverInfo } from "../types.ts";
import { driverKind } from "./drivers.ts";
import { validateDriverSelection } from "./onboarding.ts";

export const AGENT_INHERIT_MODEL_VALUE = "__provider_default__";
export const AGENT_CUSTOM_MODEL_VALUE = "__custom__";

/**
 * Mirrors Tacet's curated provider catalog so agent forms stay usable on
 * daemons that do not yet expose per-driver `models` / `default_model`.
 */
export const FALLBACK_PROVIDER_MODELS: Record<string, string[]> = {
  claude: ["claude-sonnet", "claude-opus", "claude-haiku"],
  codex: ["gpt-5", "gpt-5-codex", "gpt-5-mini"],
  agy: ["gemini-2.5-flash", "gemini-2.5-pro", "gemini-2.5-flash-lite"],
  opencode: ["deepseek-v4", "deepseek-v4.1-flash", "gemini-2.5-pro"],
  api: ["deepseek-v4.1-flash"],
};

interface DriverModelFields {
  models?: string[];
  default_model?: string | null;
}

/** Models proposed for a provider (detected list, fallback, plus custom default). */
export function providerModels(
  driver: DriverInfo | undefined,
  kind: string,
): string[] {
  const normalizedKind = driver
    ? driverKind(driver)
    : kind.trim().toLowerCase() || "opencode";
  const raw = (driver as (DriverInfo & DriverModelFields) | undefined)?.models;
  const detected = Array.isArray(raw)
    ? raw.map((model) => model.trim()).filter(Boolean)
    : [];
  const base =
    detected.length > 0
      ? detected
      : (FALLBACK_PROVIDER_MODELS[normalizedKind] ?? []);
  const defaultModel = providerDefaultModel(driver);
  if (defaultModel && !base.includes(defaultModel)) {
    return [defaultModel, ...base];
  }
  return base;
}

/** Provider default model configured in Settings, or null for automatic. */
export function providerDefaultModel(
  driver: DriverInfo | undefined,
): string | null {
  const raw = (driver as (DriverInfo & DriverModelFields) | undefined)
    ?.default_model;
  return typeof raw === "string" && raw.trim() ? raw.trim() : null;
}

export function findDriverByKind(
  kind: string | undefined,
  drivers: DriverInfo[],
): DriverInfo | undefined {
  const normalized = (kind ?? "").trim().toLowerCase();
  return drivers.find((driver) => driverKind(driver) === normalized);
}

/** Effective model for an agent: explicit override, else provider default. */
export function effectiveAgentModel(
  agent: { driver?: string; model?: string },
  drivers: DriverInfo[],
): string | null {
  const explicit = agent.model?.trim();
  if (explicit) return explicit;
  return providerDefaultModel(findDriverByKind(agent.driver, drivers));
}

/** Short badge value: model name or « automatique ». */
export function effectiveAgentModelLabel(
  agent: { driver?: string; model?: string },
  drivers: DriverInfo[],
): string {
  return effectiveAgentModel(agent, drivers) ?? "automatique";
}

/** Label for the inherit option, showing the provider default when known. */
export function inheritModelLabel(driver: DriverInfo | undefined): string {
  const defaultModel = providerDefaultModel(driver);
  return defaultModel
    ? `Hériter du fournisseur (défaut : ${defaultModel})`
    : "Hériter du fournisseur (automatique)";
}

/** Validates a custom model override against the shared model rules. */
export function validateAgentModel(
  driver: string,
  model: string | null,
): string | null {
  return validateDriverSelection(driver.trim() || "opencode", model);
}
