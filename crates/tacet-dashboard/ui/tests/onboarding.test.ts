import assert from "node:assert/strict";
import { describe, it } from "node:test";
import {
  DEFAULT_DRIVER_OPTIONS,
  extractActiveDriverFromSettings,
  shouldShowOnboarding,
  sortDriversSubscriptionsFirst,
  validateConnectionUrl,
  validateDriverSelection,
} from "../src/lib/onboarding.ts";
import { createHttpTransport } from "../src/lib/httpTransport.ts";

describe("onboarding & driver switcher helpers", () => {
  it("lists subscription CLIs first and keeps API key optional last", () => {
    assert.ok(DEFAULT_DRIVER_OPTIONS.length >= 5);
    const last = DEFAULT_DRIVER_OPTIONS[DEFAULT_DRIVER_OPTIONS.length - 1];
    assert.equal(last.kind, "api");
    assert.equal(last.subscription, false);
    for (const opt of DEFAULT_DRIVER_OPTIONS.slice(0, -1)) {
      assert.equal(opt.subscription, true);
    }
  });

  it("sorts detected subscription CLIs ahead of undetected ones and API key last", () => {
    const quota = {
      status: "unknown" as const,
      remaining_percent: null,
      resets_at: null,
      message: null,
    };
    const sorted = sortDriversSubscriptionsFirst([
      {
        kind: "api",
        label: "API",
        detected: true,
        configured: false,
        active: false,
        transport: null,
        quota,
      },
      {
        kind: "codex",
        label: "Codex",
        detected: false,
        configured: false,
        active: false,
        transport: null,
        quota,
      },
      {
        kind: "claude",
        label: "Claude",
        detected: true,
        configured: false,
        active: false,
        transport: null,
        quota,
      },
      {
        kind: "agy",
        label: "Gemini",
        detected: true,
        configured: false,
        active: false,
        transport: null,
        quota,
      },
    ]);
    assert.deepEqual(
      sorted.map((d) => d.kind),
      ["claude", "agy", "codex", "api"],
    );
  });

  it("validates loopback http and remote https URLs only", () => {
    assert.equal(validateConnectionUrl("http://127.0.0.1:7878"), null);
    assert.equal(validateConnectionUrl("http://localhost:7878/"), null);
    assert.equal(validateConnectionUrl("https://tacet.example.com"), null);
    assert.ok(validateConnectionUrl(""));
    assert.ok(validateConnectionUrl("http://tacet.example.com"));
    assert.ok(validateConnectionUrl("ftp://tacet.example.com"));
    assert.ok(validateConnectionUrl("https://user:pass@example.com"));
    assert.ok(validateConnectionUrl("https://tacet.example.com/v1"));
    assert.ok(validateConnectionUrl("https://tacet.example.com/?a=1"));
  });

  it("validates active driver kind and optional model override", () => {
    assert.equal(validateDriverSelection("claude", "claude-sonnet-4-5"), null);
    assert.equal(validateDriverSelection("agy", ""), null);
    assert.equal(validateDriverSelection("codex", null), null);
    assert.ok(validateDriverSelection("unknown", null));
    assert.ok(validateDriverSelection("claude", "bad; rm -rf /"));
    assert.ok(validateDriverSelection("claude", "a".repeat(129)));
  });

  it("shows onboarding only after initial load when disconnected and not dismissed", () => {
    assert.equal(
      shouldShowOnboarding({
        initialLoadDone: false,
        connected: false,
        dismissed: false,
      }),
      false,
    );
    assert.equal(
      shouldShowOnboarding({
        initialLoadDone: true,
        connected: false,
        dismissed: false,
      }),
      true,
    );
    assert.equal(
      shouldShowOnboarding({
        initialLoadDone: true,
        connected: true,
        dismissed: false,
      }),
      false,
    );
    assert.equal(
      shouldShowOnboarding({
        initialLoadDone: true,
        connected: false,
        dismissed: true,
      }),
      false,
    );
  });

  it("extracts active driver, model and reason from /v1/settings payload", () => {
    assert.deepEqual(
      extractActiveDriverFromSettings({
        driver: {
          active: "CLAUDE",
          model: "claude-sonnet-4-5",
          reason: "DETECTED_CLI",
        },
      }),
      { active: "claude", model: "claude-sonnet-4-5", reason: "detected_cli" },
    );
    assert.deepEqual(
      extractActiveDriverFromSettings({
        driver: { active: "agy", model: null, reason: null },
      }),
      { active: "agy", model: null, reason: null },
    );
    assert.deepEqual(extractActiveDriverFromSettings(null), {
      active: null,
      model: null,
      reason: null,
    });
  });

  it("sends PUT /v1/settings/driver via httpTransport", async () => {
    let seenMethod = "";
    let seenUrl = "";
    let seenBody = "";
    const transport = createHttpTransport({
      fetchImpl: async (input, init) => {
        seenUrl = typeof input === "string" ? input : String(input);
        seenMethod = init?.method ?? "GET";
        seenBody = typeof init?.body === "string" ? init.body : "";
        return new Response(
          JSON.stringify({
            schema_version: 1,
            driver: { active: "claude", model: "claude-sonnet-4-5" },
            restart_required: false,
          }),
          { status: 200, headers: { "Content-Type": "application/json" } },
        );
      },
    });
    const res = await transport.api.saveActiveDriver(
      "claude",
      "claude-sonnet-4-5",
    );
    assert.equal(seenMethod, "PUT");
    assert.equal(seenUrl, "/v1/settings/driver");
    assert.deepEqual(JSON.parse(seenBody), {
      driver: "claude",
      model: "claude-sonnet-4-5",
    });
    assert.equal(
      (res.driver as Record<string, unknown>).active,
      "claude",
    );
  });
});
