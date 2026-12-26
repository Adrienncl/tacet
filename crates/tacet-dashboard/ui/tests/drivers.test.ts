import assert from "node:assert/strict";
import { describe, it } from "node:test";
import type { DriverInfo } from "../src/types.ts";
import {
  AUTOMATIC_MODEL_VALUE,
  CUSTOM_MODEL_VALUE,
  driverCardQuotaSummary,
  driverDefaultModelLabel,
  driverInstallHint,
  driverIsAvailable,
  driverIsUsable,
  driverKind,
  driverLabel,
  driverModelSummary,
  driverModels,
  driverModelsFallbackNote,
  driverQuotaSummary,
  driverSelectionReasonLabel,
  driverStatusLabel,
} from "../src/lib/drivers.ts";

function driver(overrides: Partial<DriverInfo> = {}): DriverInfo {
  return {
    kind: "opencode",
    label: "opencode Go",
    binary: "opencode",
    detected: true,
    configured: true,
    active: true,
    transport: "acp",
    quota: {
      status: "available",
      remaining_percent: null,
      resets_at: null,
      message: null,
    },
    ...overrides,
  };
}

describe("driver presentation helpers", () => {
  it("uses the real backend label and falls back to kind", () => {
    assert.equal(driverLabel(driver()), "opencode Go");
    assert.equal(
      driverLabel(driver({ kind: "custom-cli", label: "" })),
      "custom-cli",
    );
    assert.equal(driverKind(driver({ kind: "OpenCode" })), "opencode");
    assert.equal(driverKind(driver({ kind: "" }), 2), "driver-3");
  });

  it("derives detected/available state from real detection, configuration and active flags", () => {
    assert.equal(
      driverIsAvailable(
        driver({
          detected: false,
          configured: false,
          active: false,
        }),
      ),
      false,
    );
    assert.equal(
      driverIsAvailable(
        driver({ detected: true, configured: false, active: false }),
      ),
      true,
    );
    assert.equal(
      driverIsAvailable(
        driver({ detected: false, configured: true, active: false }),
      ),
      true,
    );
    assert.equal(
      driverIsAvailable(
        driver({ detected: false, configured: false, active: true }),
      ),
      true,
    );
    assert.equal(
      driverIsUsable(
        driver({
          quota: {
            status: "exhausted",
            remaining_percent: null,
            resets_at: "2026-12-25T00:00:00Z",
            message: "Quota mensuel épuisé",
          },
        }),
      ),
      false,
    );
  });

  it("formats why the active driver was selected", () => {
    assert.equal(
      driverSelectionReasonLabel("opencode", "detected_cli"),
      "CLI détecté",
    );
    assert.equal(
      driverSelectionReasonLabel("api", "env_override"),
      "Forcé par TACET_DRIVER=api",
    );
    assert.equal(
      driverSelectionReasonLabel("claude", "profile"),
      "Profil configuré",
    );
    assert.equal(
      driverSelectionReasonLabel("api", "saved_selection"),
      "Sélectionné dans Réglages",
    );
    assert.equal(
      driverSelectionReasonLabel("opencode", "settings_selection"),
      "Sélectionné dans Réglages",
    );
    assert.equal(
      driverSelectionReasonLabel("api", "api_key_fallback"),
      "Repli clé API",
    );
    assert.equal(driverSelectionReasonLabel("claude", null), null);
    assert.equal(driverSelectionReasonLabel("claude", "other"), null);
  });

  it("exposes model choices from detection, fallback and saved default", () => {
    assert.equal(AUTOMATIC_MODEL_VALUE, "__automatic__");
    assert.equal(CUSTOM_MODEL_VALUE, "__custom__");
    assert.deepEqual(driverModels(driver({ models: [] })), [
      "opencode-go/deepseek-v4.1-flash",
      "opencode-go/deepseek-v4-pro",
      "opencode-go/gemini-4-argon",
    ]);
    assert.deepEqual(
      driverModels(
        driver({
          models: ["opencode/a", "opencode/b"],
          default_model: "opencode/custom",
        }),
      ),
      ["opencode/custom", "opencode/a", "opencode/b"],
    );
    assert.equal(
      driverModelsFallbackNote(
        driver({ detected: true, models_source: "fallback" }),
      ),
      "Liste automatique indisponible — modèles suggérés par Tacet.",
    );
    assert.equal(
      driverModelsFallbackNote(
        driver({ detected: true, models_source: "detected" }),
      ),
      null,
    );
    assert.equal(driverInstallHint(driver({ detected: true })), null);
    assert.equal(
      driverInstallHint(driver({ kind: "claude", binary: "claude", detected: false })),
      "Installe le CLI « claude » pour l'utiliser.",
    );
    assert.equal(driverInstallHint(driver({ kind: "api", detected: false })), null);
    assert.equal(
      driverDefaultModelLabel(driver({ default_model: null })),
      "Automatique",
    );
    assert.equal(
      driverDefaultModelLabel(driver({ default_model: "deepseek-v4" })),
      "deepseek-v4",
    );
    assert.equal(
      driverModelSummary(
        driver({ active: true, default_model: "deepseek-v4" }),
        "claude-haiku",
      ),
      "Modèle effectif : claude-haiku",
    );
    assert.equal(
      driverModelSummary(driver({ active: true }), null),
      "Modèle effectif : Automatique",
    );
    assert.equal(
      driverModelSummary(
        driver({ active: false, default_model: "deepseek-v4" }),
        "claude-haiku",
      ),
      "Modèle par défaut : deepseek-v4",
    );
  });

  it("hides unknown quota on undetected drivers and labels detected ones clearly", () => {
    assert.equal(
      driverCardQuotaSummary(
        driver({
          detected: false,
          configured: false,
          active: false,
          quota: {
            status: "unknown",
            remaining_percent: null,
            resets_at: null,
            message: null,
          },
        }),
      ),
      undefined,
    );
    assert.equal(
      driverCardQuotaSummary(
        driver({
          detected: true,
          quota: {
            status: "unknown",
            remaining_percent: null,
            resets_at: null,
            message: null,
          },
        }),
      ),
      "Quota indisponible",
    );
    assert.equal(
      driverCardQuotaSummary(
        driver({
          kind: "api",
          detected: false,
          configured: true,
          quota: {
            status: "not_applicable",
            remaining_percent: null,
            resets_at: null,
            message: null,
          },
        }),
      ),
      "Quota non applicable",
    );
  });

  it("formats quota status, remaining percent, messages and reset time", () => {
    assert.equal(driverQuotaSummary(driver()), "Quota disponible");
    assert.equal(
      driverQuotaSummary(
        driver({
          quota: {
            status: "available",
            remaining_percent: 74.4,
            resets_at: null,
            message: null,
          },
        }),
      ),
      "74 % restants",
    );
    assert.equal(
      driverQuotaSummary(
        driver({
          quota: {
            status: "exhausted",
            remaining_percent: null,
            resets_at: "2026-12-25T00:00:00Z",
            message: "Quota mensuel épuisé",
          },
        }),
      ),
      "Quota mensuel épuisé",
    );
    assert.equal(
      driverQuotaSummary(
        driver({
          quota: {
            status: "unknown",
            remaining_percent: null,
            resets_at: null,
            message: null,
          },
        }),
      ),
      "Quota inconnu",
    );
    assert.equal(
      driverQuotaSummary(
        driver({
          kind: "api",
          label: "API key (optional)",
          quota: {
            status: "not_applicable",
            remaining_percent: null,
            resets_at: null,
            message: null,
          },
        }),
      ),
      "Quota non applicable",
    );
  });

  it("returns consistent status badge labels for Settings and Memory & Tools", () => {
    assert.equal(
      driverStatusLabel(
        driver({
          active: false,
          detected: false,
          configured: false,
          quota: {
            status: "exhausted",
            remaining_percent: null,
            resets_at: null,
            message: null,
          },
        }),
      ),
      "Quota épuisé",
    );
    assert.equal(driverStatusLabel(driver({ active: true })), "Actif");
    assert.equal(
      driverStatusLabel(driver({ active: false, detected: true })),
      "Détecté",
    );
    assert.equal(
      driverStatusLabel(
        driver({ active: false, detected: false, configured: true }),
      ),
      "Configuré",
    );
    assert.equal(
      driverStatusLabel(
        driver({ active: false, detected: false, configured: false }),
      ),
      "Non détecté",
    );
  });
});
