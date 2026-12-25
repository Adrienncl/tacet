import assert from "node:assert/strict";
import { describe, it } from "node:test";
import type { DriverInfo } from "../src/types.ts";
import {
  AGENT_CUSTOM_MODEL_VALUE,
  AGENT_INHERIT_MODEL_VALUE,
  effectiveAgentModel,
  effectiveAgentModelLabel,
  findDriverByKind,
  inheritModelLabel,
  providerDefaultModel,
  providerModels,
  validateAgentModel,
} from "../src/lib/modelCatalog.ts";

function driver(overrides: Partial<DriverInfo> = {}): DriverInfo {
  return {
    kind: "opencode",
    label: "opencode Go",
    binary: "opencode",
    detected: true,
    configured: true,
    active: true,
    transport: null,
    quota: {
      status: "unknown",
      remaining_percent: null,
      resets_at: null,
      message: null,
    },
    ...overrides,
  };
}

describe("agent model catalog helpers", () => {
  it("exposes sentinel values for inherit and custom options", () => {
    assert.equal(AGENT_INHERIT_MODEL_VALUE, "__provider_default__");
    assert.equal(AGENT_CUSTOM_MODEL_VALUE, "__custom__");
  });

  it("uses backend models and default when provided, with fallback otherwise", () => {
    assert.deepEqual(providerModels(driver(), "opencode"), [
      "deepseek-v4",
      "deepseek-v4.1-flash",
      "gemini-2.5-pro",
    ]);
    const enriched = {
      ...driver(),
      models: ["opencode/a", "opencode/b"],
      default_model: "opencode/custom",
    } as DriverInfo;
    assert.deepEqual(providerModels(enriched, "opencode"), [
      "opencode/custom",
      "opencode/a",
      "opencode/b",
    ]);
    assert.equal(providerDefaultModel(enriched), "opencode/custom");
    assert.equal(providerDefaultModel(driver()), null);
  });

  it("resolves the effective agent model from explicit override then provider default", () => {
    const claude = {
      ...driver({ kind: "claude", label: "Claude Max" }),
      models: ["claude-sonnet", "claude-opus"],
      default_model: "claude-sonnet",
    } as DriverInfo;
    const drivers = [claude];
    assert.equal(findDriverByKind("claude", drivers), claude);
    assert.equal(findDriverByKind(" Claude ", drivers), claude);
    assert.equal(findDriverByKind("missing", drivers), undefined);

    assert.equal(
      effectiveAgentModel({ driver: "claude" }, drivers),
      "claude-sonnet",
    );
    assert.equal(
      effectiveAgentModel({ driver: "claude" }, drivers),
      "claude-sonnet",
    );
    assert.equal(
      effectiveAgentModel({ driver: "claude", model: "claude-opus" }, drivers),
      "claude-opus",
    );
    assert.equal(
      effectiveAgentModelLabel({ driver: "claude" }, drivers),
      "claude-sonnet",
    );
    assert.equal(
      effectiveAgentModelLabel({ driver: "codex" }, drivers),
      "automatique",
    );
  });

  it("labels the inherit option with the provider default when known", () => {
    const claude = {
      ...driver({ kind: "claude", label: "Claude Max" }),
      default_model: "claude-sonnet",
    } as DriverInfo;
    assert.equal(
      inheritModelLabel(claude),
      "Hériter du fournisseur (défaut : claude-sonnet)",
    );
    assert.equal(
      inheritModelLabel(driver({ default_model: null })),
      "Hériter du fournisseur (automatique)",
    );
    assert.equal(
      inheritModelLabel(undefined),
      "Hériter du fournisseur (automatique)",
    );
  });

  it("validates custom model names with the shared model rules", () => {
    assert.equal(validateAgentModel("claude", "claude-sonnet-4-5"), null);
    assert.equal(validateAgentModel("claude", null), null);
    assert.ok(validateAgentModel("claude", "bad; rm -rf /"));
    assert.ok(validateAgentModel("claude", "a".repeat(129)));
  });
});
