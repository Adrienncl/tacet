import assert from "node:assert/strict";
import { describe, it } from "node:test";
import type { DriverInfo } from "../src/types.ts";
import {
  driverIsAvailable,
  driverIsUsable,
  driverKind,
  driverLabel,
  driverQuotaSummary,
  driverSelectionReasonLabel,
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
});
