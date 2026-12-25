import type { DriverInfo } from "../types.ts";
import {
  FALLBACK_DRIVER_MODELS,
  driverDefaultModel,
  driverKind,
  driverModels,
} from "./drivers.ts";
import { validateDriverSelection } from "./onboarding.ts";

export const AGENT_INHERIT_MODEL_VALUE = "__provider_default__";
export const AGENT_CUSTOM_MODEL_VALUE = "__custom__";

/**
 * Shared curated provider catalog so agent forms and Settings stay usable on
 * daemons that do not expose per-driver `models` / `default_model`.
 */
export const FALLBACK_PROVIDER_MODELS = FALLBACK_DRIVER_MODELS;

/** Models proposed for a provider (detected list, fallback, plus custom default). */
export function providerModels(
  driver: DriverInfo | undefined,
  kind: string,
): string[] {
  if (driver) return driverModels(driver);
  const normalizedKind = kind.trim().toLowerCase() || "opencode";
  return FALLBACK_DRIVER_MODELS[normalizedKind] ?? [];
}

/** Provider default model configured in Settings, or null for automatic. */
export function providerDefaultModel(
  driver: DriverInfo | undefined,
): string | null {
  return driver ? driverDefaultModel(driver) : null;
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
