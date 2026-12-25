import assert from "node:assert/strict";
import { describe, it } from "node:test";
import type { DriverInfo, TeamAgent } from "../src/types.ts";
import {
  BOT_APPS,
  BOT_TEMPLATES,
  allowedToolsForApps,
  appsFromAllowedTools,
  botEverydayRole,
  botGradient,
  buildAgentUpdatePayload,
  buildBotProfilePayload,
  cliSubscriptions,
  driverLabelForKind,
  normalizeDrivers,
  uniqueBotName,
  utf8ByteLength,
} from "../src/lib/botTemplates.ts";

describe("bot templates", () => {
  it("offers the four everyday templates with matching apps and roles", () => {
    assert.deepEqual(
      BOT_TEMPLATES.map((template) => template.everydayRole),
      ["Notes & Réunions", "Voyages & Admin", "Recherche Web", "Assistant Code"],
    );
    for (const template of BOT_TEMPLATES) {
      assert.ok(template.defaultName.length > 0);
      assert.ok(template.mission.length > 0);
      assert.ok(template.apps.length > 0);
    }
  });

  it("maps everyday app pills to capability tokens and preserves custom tools", () => {
    assert.deepEqual(
      BOT_APPS.map((app) => app.label),
      ["Mail", "Calendrier", "Web", "Notes", "Fichiers"],
    );

    const tools = allowedToolsForApps(["mail", "web"], ["custom_tool", "run_shell"]);
    assert.ok(tools.includes("mail"));
    assert.ok(tools.includes("web"));
    assert.ok(tools.includes("http_fetch"));
    assert.ok(tools.includes("custom_tool"));
    assert.ok(!tools.includes("run_shell"));

    assert.deepEqual(appsFromAllowedTools(tools), ["mail", "web"]);
    assert.deepEqual(appsFromAllowedTools(["read_file", "list_files"]), [
      "notes",
      "files",
    ]);
    assert.deepEqual(appsFromAllowedTools([]), []);
  });

  it("normalizes detected CLI subscriptions from real /v1/drivers fields and keeps API keys out of the lead list", () => {
    const backendDrivers: DriverInfo[] = [
      {
        kind: "claude",
        label: "Claude Max",
        binary: "claude",
        detected: true,
        configured: false,
        active: false,
        transport: null,
        quota: {
          status: "available",
          remaining_percent: 74,
          resets_at: null,
          message: null,
        },
      },
      {
        kind: "agy",
        label: "Gemini (agy)",
        binary: "agy",
        detected: false,
        configured: false,
        active: false,
        transport: null,
        quota: {
          status: "unknown",
          remaining_percent: null,
          resets_at: null,
          message: null,
        },
      },
      {
        kind: "opencode",
        label: "opencode Go",
        binary: "opencode",
        detected: true,
        configured: true,
        active: true,
        transport: "acp",
        quota: {
          status: "exhausted",
          remaining_percent: null,
          resets_at: "2026-12-25T00:00:00Z",
          message: "Quota mensuel épuisé",
        },
      },
      {
        kind: "api",
        label: "API key (optional)",
        detected: false,
        configured: false,
        active: false,
        transport: null,
        quota: {
          status: "not_applicable",
          remaining_percent: null,
          resets_at: null,
          message: null,
        },
      },
    ];
    const normalized = normalizeDrivers(backendDrivers);
    assert.equal(normalized[0]?.kind, "claude");
    assert.equal(normalized[0]?.label, "Claude Max");
    assert.equal(normalized[0]?.active, true);
    assert.equal(normalized[0]?.statusText, "74 % restants");

    assert.equal(normalized[1]?.active, false);
    assert.equal(normalized[1]?.statusText, "Quota inconnu");

    assert.equal(normalized[2]?.active, false);
    assert.equal(normalized[2]?.statusText, "Quota mensuel épuisé");
    assert.equal(normalized[2]?.resetAt, "2026-12-25T00:00:00Z");

    const cli = cliSubscriptions(backendDrivers);
    assert.deepEqual(
      cli.map((driver) => driver.kind),
      ["claude", "agy", "opencode"],
    );
    assert.equal(driverLabelForKind("codex", backendDrivers), "ChatGPT (Codex)");

    const fallback = normalizeDrivers([
      {
        kind: "custom-cli",
        label: "",
        detected: false,
        configured: false,
        active: false,
        transport: null,
        quota: {
          status: "unknown",
          remaining_percent: null,
          resets_at: null,
          message: null,
        },
      },
    ]);
    assert.equal(fallback[0]?.label, "custom-cli");
  });

  it("generates unique, safe bot names and keeps everyday roles for created bots", () => {
    assert.equal(uniqueBotName("", "Maya", []), "Maya");
    assert.equal(uniqueBotName("Maya", "Maya", []), "Maya");
    assert.equal(uniqueBotName("Maya", "Maya", ["maya"]), "Maya 2");
    assert.equal(uniqueBotName("Maya", "Maya", ["maya", "Maya 2"]), "Maya 3");
    assert.equal(uniqueBotName("  ../evil ", "Maya", []), "evil");
    assert.equal(uniqueBotName("a/b", "Maya", []), "a b");
    assert.equal(uniqueBotName(" .. .Maya ", "Fallback", []), "Maya");
    assert.equal(uniqueBotName(" ... ", "Fallback", []), "Fallback");
  });

  it("sanitizes multiline and control characters from descriptions before saving", () => {
    const profilePayload = buildBotProfilePayload(
      {
        templateId: "notes",
        name: "Maya",
        mission: "  Ligne 1\nLigne 2\tavec\r\ncontrôle\u0007 ",
        driver: "opencode",
      },
      "Maya",
    );
    assert.equal(profilePayload.description, "Ligne 1 Ligne 2 avec contrôle");
    assert.ok(
      !/[\u0000-\u001f\u007f-\u009f]/.test(
        String(profilePayload.description),
      ),
    );

    const updatePayload = buildAgentUpdatePayload(
      {
        name: "Maya",
        role: "synthesis",
        driver: "opencode",
        description: "Ancienne mission",
      },
      { description: "A\nB\tC\r\n" },
    );
    assert.equal(updatePayload.description, "A B C");
    assert.ok(
      !/[\u0000-\u001f\u007f-\u009f]/.test(
        String(updatePayload.description),
      ),
    );
  });

  it("carries an optional model at creation and clears it back to inherit on update", () => {
    const created = buildBotProfilePayload(
      {
        templateId: "research",
        name: "Nora",
        mission: "Veille",
        driver: "opencode",
        model: " deepseek-v4 ",
      },
      "Nora",
    );
    assert.equal(created.model, "deepseek-v4");

    const inherited = buildBotProfilePayload(
      {
        templateId: "research",
        name: "Nora",
        mission: "Veille",
        driver: "opencode",
        model: null,
      },
      "Nora",
    );
    assert.equal("model" in inherited, false);

    const cleared = buildAgentUpdatePayload(
      {
        name: "Nora",
        role: "research",
        driver: "opencode",
        model: "deepseek-v4",
      },
      { model: null },
    );
    assert.equal("model" in cleared, false);

    const overridden = buildAgentUpdatePayload(
      {
        name: "Nora",
        role: "research",
        driver: "opencode",
      },
      { model: " deepseek-v4.1-flash " },
    );
    assert.equal(overridden.model, "deepseek-v4.1-flash");
  });

  it("builds a valid create profile and truncates long missions to 512 UTF-8 bytes", () => {
    const payload = buildBotProfilePayload(
      {
        templateId: "travel",
        name: "Léo",
        mission: "Prépare mes voyages",
        driver: "claude",
      },
      "Léo",
    );
    assert.equal(payload.name, "Léo");
    assert.equal(payload.role, "ops");
    assert.equal(payload.driver, "claude");
    assert.equal(payload.memory_scope, "travel-leo");
    assert.equal(payload.description, "Prépare mes voyages");
    assert.ok(Array.isArray(payload.allowed_tools));
    assert.ok((payload.allowed_tools as string[]).includes("mail"));

    const longMission = "é".repeat(400);
    const longPayload = buildBotProfilePayload(
      {
        templateId: "notes",
        name: "Maya",
        mission: longMission,
        driver: "opencode",
      },
      "Maya",
    );
    const description = longPayload.description as string;
    assert.ok(utf8ByteLength(description) <= 512);

    const agent: Pick<TeamAgent, "memory_scope" | "role" | "name"> = {
      name: "Léo",
      role: "ops",
      memory_scope: payload.memory_scope as string,
    };
    assert.equal(botEverydayRole(agent), "Voyages & Admin");
    assert.match(botGradient(agent), /linear-gradient/);
  });

  it("builds update payloads that preserve profile fields and drop stale models on driver change", () => {
    const agent: TeamAgent = {
      name: "Maya",
      role: "synthesis",
      driver: "opencode",
      model: "old-model",
      description: "Ancienne mission",
      memory_scope: "notes-maya",
      allowed_tools: ["notes", "read_file"],
      quota_budget: 12,
      permissions: { allow: [{ tool: "read_file" }], deny: [] },
    };

    const updated = buildAgentUpdatePayload(agent, {
      description: "",
      driver: "claude",
      model: null,
    });
    assert.equal(updated.name, "Maya");
    assert.equal(updated.role, "synthesis");
    assert.equal(updated.driver, "claude");
    assert.equal(updated.model, undefined);
    assert.equal(updated.description, undefined);
    assert.equal(updated.memory_scope, "notes-maya");
    assert.equal(updated.quota_budget, 12);
    assert.deepEqual(updated.permissions, agent.permissions);

    const kept = buildAgentUpdatePayload(agent, {
      description: "Nouvelle mission",
      allowed_tools: allowedToolsForApps(["files"], agent.allowed_tools),
    });
    assert.equal(kept.description, "Nouvelle mission");
    assert.equal(kept.model, "old-model");
    assert.ok((kept.allowed_tools as string[]).includes("files"));
  });
});
