import assert from "node:assert/strict";
import { describe, it } from "node:test";
import type { LiveUpdate } from "../src/types.ts";
import {
  createHttpTransport,
  type EventSourceLike,
  mapHealthSnapshot,
  mapStreamEventToLiveView,
} from "../src/lib/httpTransport.ts";
import { api, isTauriRuntime, listenLiveUpdates } from "../src/lib/tauri.ts";

interface RecordedRequest {
  url: string;
  method: string;
  credentials?: RequestCredentials;
  headers: Record<string, string>;
  body: string | null;
}

function createMockFetch(
  handler: (req: RecordedRequest) => { status?: number; body?: unknown },
) {
  const requests: RecordedRequest[] = [];
  const fetchImpl: typeof fetch = async (input, init) => {
    const url = typeof input === "string" ? input : String(input);
    const headers: Record<string, string> = {};
    if (init?.headers && typeof init.headers === "object") {
      for (const [k, v] of Object.entries(
        init.headers as Record<string, string>,
      )) {
        headers[k.toLowerCase()] = v;
      }
    }
    const recorded: RecordedRequest = {
      url,
      method: init?.method ?? "GET",
      credentials: init?.credentials,
      headers,
      body: typeof init?.body === "string" ? init.body : null,
    };
    requests.push(recorded);
    const res = handler(recorded);
    const status = res.status ?? 200;
    const text = res.body === undefined ? "{}" : JSON.stringify(res.body);
    return new Response(text, {
      status,
      headers: { "Content-Type": "application/json" },
    });
  };
  return { fetchImpl, requests };
}

class MockEventSource implements EventSourceLike {
  static instances: MockEventSource[] = [];
  url: string;
  closed = false;
  onopen: ((ev: unknown) => void) | null = null;
  onmessage: ((ev: { data: string }) => void) | null = null;
  onerror: ((ev: unknown) => void) | null = null;
  listeners = new Map<string, ((ev: { data?: string }) => void)[]>();

  constructor(url: string) {
    this.url = url;
    MockEventSource.instances.push(this);
  }

  addEventListener(type: string, listener: (ev: { data?: string }) => void) {
    const list = this.listeners.get(type) ?? [];
    list.push(listener);
    this.listeners.set(type, list);
  }

  emitNamed(type: string, data?: string) {
    for (const fn of this.listeners.get(type) ?? []) {
      fn({ data });
    }
  }

  close() {
    this.closed = true;
  }
}

describe("httpTransport", () => {
  it("maps health, sessions, and session detail from daemon /v1/* endpoints with same-origin credentials", async () => {
    const { fetchImpl, requests } = createMockFetch((req) => {
      if (req.url === "/v1/health") {
        return {
          body: {
            pid: 4242,
            started_at: 1700000000,
            state: "ready",
            turns_completed: 7,
            turns_failed: 1,
            last_turn_at: 1700000100,
            scheduler: {
              enabled_jobs: 2,
              next_due_at: 1700000500,
              last_run_at: null,
              max_turns_per_day: 50,
              max_tokens_per_day: 250000,
            },
          },
        };
      }
      if (req.url === "/v1/sessions?limit=50") {
        return {
          body: {
            limit: 50,
            next_before: "cursor_1",
            sessions: [
              {
                id: "sess-1",
                created_at: 1700000000,
                updated_at: 1700000200,
                message_count: 4,
                archived_count: 1,
              },
            ],
          },
        };
      }
      if (req.url === "/v1/sessions/sess%2F1") {
        return {
          body: {
            session: {
              id: "sess/1",
              created_at: 1700000000,
              updated_at: 1700000200,
            },
            messages: [
              {
                position: 2,
                role: "assistant",
                content: "Bonjour !",
                created_at: 1700000120,
              },
              {
                position: 1,
                role: "user",
                content: "Salut",
                created_at: 1700000100,
              },
            ],
          },
        };
      }
      return { body: { ok: true } };
    });

    const transport = createHttpTransport({
      fetchImpl,
      eventSourceCtor: null,
      getOrigin: () => "https://tacet.example.com",
    });

    const health = await transport.api.fetchHealth();
    assert.equal(health.pid, 4242);
    assert.equal(health.state_label, "Prêt");
    assert.equal(health.last_turn_at, "2023-11-14 22:15:00 UTC");
    assert.equal(health.scheduler_enabled_jobs, 2);
    assert.equal(health.scheduler_last_run, "jamais");

    const page = await transport.api.fetchSessions(50);
    assert.equal(page.next_before, "cursor_1");
    assert.equal(page.sessions.length, 1);
    assert.equal(page.sessions[0].id, "sess-1");
    assert.match(page.sessions[0].updated_at, /UTC$/);

    const detail = await transport.api.fetchSession("sess/1");
    assert.equal(detail.id, "sess/1");
    assert.equal(detail.messages.length, 2);
    assert.equal(detail.messages[0].position, 1);
    assert.equal(detail.messages[0].role_label, "Utilisateur");
    assert.equal(detail.messages[1].role_label, "Assistant");

    for (const req of requests) {
      assert.equal(req.credentials, "same-origin");
    }
  });

  it("normalizes desktop Tauri health view labels and nested scheduler fields", async () => {
    const originalWindow = (globalThis as { window?: unknown }).window;
    let desktopHealth = {
      state: "ready",
      state_label: "Prêt",
      pid: 4242,
      started_at: 1700000000,
      started_at_label: "2023-11-14 22:13:20 UTC",
      turns_completed: 7,
      turns_completed_label: "7",
      turns_failed: 1,
      turns_failed_label: "1",
      last_turn_at: 1700000100,
      last_turn_at_label: "2023-11-14 22:15:00 UTC",
      scheduler: {
        enabled_jobs: 2,
        enabled_jobs_label: "2 jobs actifs",
        next_due_at: 1700000500,
        next_due_at_label: "2023-11-14 22:21:40 UTC",
        last_run_at: 1700000200,
        last_run_at_label: "2023-11-14 22:16:40 UTC",
        last_run_job_id: "routine-1",
        last_run_outcome: "ok",
        last_run_tokens: 120,
        last_run_tokens_label: "120 tokens",
        max_turns_per_day: 50,
        max_turns_per_day_label: "50 tours",
        max_tokens_per_day: 250000,
        max_tokens_per_day_label: "250 000 tokens",
      },
      refresh_hint_seconds: 15,
    };

    (globalThis as { window?: unknown }).window = {
      __TAURI__: {
        core: {
          invoke: async <T,>(cmd: string) => {
            assert.equal(cmd, "fetch_health");
            return desktopHealth as T;
          },
        },
        event: {
          listen: async () => () => {},
        },
      },
    };

    try {
      const health = await api.fetchHealth();
      assert.equal(health.state_label, "Prêt");
      assert.equal(health.started_at, "2023-11-14 22:13:20 UTC");
      assert.equal(health.last_turn_at, "2023-11-14 22:15:00 UTC");
      assert.equal(health.turns_completed, 7);
      assert.equal(health.scheduler_enabled_jobs, 2);
      assert.equal(
        health.scheduler_next_due_at,
        "2023-11-14 22:21:40 UTC",
      );
      assert.equal(health.scheduler_last_run, "2023-11-14 22:16:40 UTC");
      assert.equal(health.scheduler_limits, "50 tours / 250000 tokens");

      desktopHealth = {
        ...desktopHealth,
        last_turn_at: null,
        last_turn_at_label: "jamais",
        scheduler: {
          ...desktopHealth.scheduler,
          enabled_jobs: 0,
          enabled_jobs_label: "0 job actif",
          next_due_at: null,
          next_due_at_label: "aucune",
          last_run_at: null,
          last_run_at_label: "jamais",
        },
      };
      const emptyHealth = await api.fetchHealth();
      assert.equal(emptyHealth.last_turn_at, "jamais");
      assert.equal(emptyHealth.scheduler_enabled_jobs, 0);
      assert.equal(emptyHealth.scheduler_next_due_at, "aucune");
      assert.equal(emptyHealth.scheduler_last_run, "jamais");
    } finally {
      if (originalWindow === undefined) {
        delete (globalThis as { window?: unknown }).window;
      } else {
        (globalThis as { window?: unknown }).window = originalWindow;
      }
    }
  });

  it("computes desktop health fallbacks when labels are missing", () => {
    const noActivity = mapHealthSnapshot({
      state: "ready",
      pid: 7,
      started_at: 1700000000,
      last_turn_at: null,
      scheduler: {
        enabled_jobs: 0,
        next_due_at: null,
        last_run_at: null,
        max_turns_per_day: 5,
        max_tokens_per_day: 1000,
      },
    });
    assert.equal(noActivity.started_at, "2023-11-14 22:13:20 UTC");
    assert.equal(noActivity.last_turn_at, "jamais");
    assert.equal(noActivity.scheduler_enabled_jobs, 0);
    assert.equal(noActivity.scheduler_next_due_at, "aucune");
    assert.equal(noActivity.scheduler_last_run, "jamais");

    const withActivity = mapHealthSnapshot({
      state: "busy",
      pid: 8,
      started_at: 1700000000,
      last_turn_at: 1700000100,
      scheduler: {
        enabled_jobs: 1,
        next_due_at: 1700000500,
        last_run_at: 1700000200,
        max_turns_per_day: 10,
        max_tokens_per_day: 2000,
      },
    });
    assert.equal(withActivity.state_label, "Occupé");
    assert.equal(withActivity.last_turn_at, "2023-11-14 22:15:00 UTC");
    assert.equal(withActivity.scheduler_enabled_jobs, 1);
    assert.equal(
      withActivity.scheduler_next_due_at,
      "2023-11-14 22:21:40 UTC",
    );
    assert.equal(withActivity.scheduler_last_run, "2023-11-14 22:16:40 UTC");
  });

  it("supports pairing code login, cookie auth status, bearer token, and logout", async () => {
    let hasCookie = false;
    const { fetchImpl, requests } = createMockFetch((req) => {
      if (req.url === "/v1/auth/sessions") {
        return {
          body: {
            sessions: [],
            current_session_id: hasCookie ? "auth-sess-1" : null,
          },
        };
      }
      if (req.url === "/v1/auth/pair" && req.method === "POST") {
        hasCookie = true;
        return { body: { ok: true } };
      }
      if (req.url === "/v1/auth/pairing-codes" && req.method === "POST") {
        return {
          body: {
            ok: true,
            code: "minted-code-456",
            expires_at: 1800000600,
            ttl_secs: 600,
            magic_path: "/v1/auth/magic?code=minted-code-456",
          },
        };
      }
      if (req.url === "/v1/auth/logout" && req.method === "POST") {
        hasCookie = false;
        return { body: { ok: true, revoked: true } };
      }
      return { body: { ok: true } };
    });

    const transport = createHttpTransport({
      fetchImpl,
      eventSourceCtor: null,
      getOrigin: () => "http://127.0.0.1:7878",
    });

    assert.deepEqual(await transport.api.authStatus(), {
      authenticated: false,
      mode: "none",
    });

    const paired = await transport.api.pairWithCode("  pair-code-123  ");
    assert.deepEqual(paired, { authenticated: true, mode: "paired" });
    assert.equal(
      requests.find((r) => r.url === "/v1/auth/pair")?.body,
      JSON.stringify({ code: "pair-code-123" }),
    );

    assert.deepEqual(await transport.api.authStatus(), {
      authenticated: true,
      mode: "paired",
    });

    const minted = await transport.api.mintPairingCode();
    assert.equal(minted.code, "minted-code-456");
    assert.equal(minted.magic_path, "/v1/auth/magic?code=minted-code-456");
    assert.equal(
      requests.find((r) => r.url === "/v1/auth/pairing-codes")?.method,
      "POST",
    );

    const loggedOut = await transport.api.logoutAuth();
    assert.deepEqual(loggedOut, { authenticated: false, mode: "none" });

    const withToken = await transport.api.setBearerToken("local-token-xyz");
    assert.deepEqual(withToken, { authenticated: true, mode: "token" });

    await transport.api.createSession("Test");
    const createReq = requests.find((r) => r.url === "/v1/sessions");
    assert.equal(createReq?.headers.authorization, "Bearer local-token-xyz");
    assert.equal(createReq?.body, JSON.stringify({ title: "Test" }));
  });

  it("routes write, memory, task, approval, team, and emergency endpoints accurately", async () => {
    const { fetchImpl, requests } = createMockFetch(() => ({
      body: { ok: true },
    }));
    const transport = createHttpTransport({
      fetchImpl,
      eventSourceCtor: null,
      getOrigin: () => "http://127.0.0.1:7878",
    });

    await transport.api.sendTurn("s1", "hello", "dev");
    await transport.api.interruptSession("s1");
    await transport.api.decideApproval("ap-1", true);
    await transport.api.decideApproval("ap-2", false);
    await transport.api.launchTask("fix bug", { push: true, pr: false });
    await transport.api.validatePr(42);
    await transport.api.fetchMemory("rust lang", "rule");
    await transport.api.createMemory("fact", "prefers fr", "user");
    await transport.api.updateMemory(9, "rule", "updated", "user");
    await transport.api.deleteMemory(9);
    await transport.api.purgeMemory("lesson");
    await transport.api.savePermissions({ allow: ["read_file"], deny: [] });
    await transport.api.stopAgent("reviewer");
    await transport.api.stopTeam();
    await transport.api.fetchAudit(25);
    await transport.api.exportAudit(999);
    await transport.api.fetchAuthSessions();
    await transport.api.revokeAuthSession("auth-sess-1");
    await transport.api.searchArchive("rust test", "sess/1", 250);
    await transport.api.fetchSessionSummary("sess/1", 9000);
    await transport.api.emergencyStop();
    await transport.api.emergencyReset();

    const summary = requests.map((r) => `${r.method} ${r.url}`);
    assert.deepEqual(summary, [
      "POST /v1/sessions/s1/turns",
      "POST /v1/sessions/s1/interrupt",
      "POST /v1/approvals/ap-1/approve",
      "POST /v1/approvals/ap-2/deny",
      "POST /v1/tasks",
      "POST /v1/prs/42/validate",
      "GET /v1/memory?q=rust%20lang&category=rule",
      "POST /v1/memory",
      "PUT /v1/memory/9",
      "DELETE /v1/memory/9",
      "POST /v1/memory/purge",
      "PUT /v1/permissions",
      "POST /v1/agents/reviewer/stop",
      "POST /v1/team/stop",
      "GET /v1/audit?limit=25",
      "GET /v1/audit/export?limit=500",
      "GET /v1/auth/sessions",
      "POST /v1/auth/sessions/revoke",
      "GET /v1/archive/search?limit=100&query=rust%20test&session_id=sess%2F1",
      "GET /v1/sessions/sess%2F1/summary?max_chars=4000",
      "POST /v1/emergency-stop",
      "POST /v1/emergency-stop/reset",
    ]);

    const revokeReq = requests.find(
      (r) => r.method === "POST" && r.url === "/v1/auth/sessions/revoke",
    );
    assert.ok(revokeReq, "missing revoke request");
    assert.equal(revokeReq.headers["content-type"], "application/json");
    assert.equal(revokeReq.body, JSON.stringify({ session_id: "auth-sess-1" }));

    const byKey = new Map(requests.map((r) => [`${r.method} ${r.url}`, r]));
    for (const key of [
      "POST /v1/sessions/s1/interrupt",
      "POST /v1/approvals/ap-1/approve",
      "POST /v1/approvals/ap-2/deny",
      "POST /v1/prs/42/validate",
      "POST /v1/agents/reviewer/stop",
      "POST /v1/team/stop",
    ]) {
      const req = byKey.get(key);
      assert.ok(req, `missing request ${key}`);
      assert.equal(req.headers["content-type"], "application/json");
      assert.equal(req.body, "{}");
    }

    for (const key of [
      "POST /v1/emergency-stop",
      "POST /v1/emergency-stop/reset",
    ]) {
      const req = byKey.get(key);
      assert.ok(req, `missing request ${key}`);
      assert.equal(req.headers["content-type"], "application/json");
      assert.equal(req.body, JSON.stringify({ source: "ui" }));
    }
  });

  it("routes guided connector list, activation, status check, and one-click revoke", async () => {
    const { fetchImpl, requests } = createMockFetch((req) => {
      if (req.method === "GET" && req.url === "/v1/connectors") {
        return {
          body: {
            schema_version: 1,
            templates: [
              {
                id: "email",
                name: "Email",
                description: "Email connector",
                network: "host",
                requires_credentials: true,
                skill_filename: "email-assistant.md",
                fields: [
                  {
                    key: "token",
                    label: "Token",
                    kind: "secret",
                    required: true,
                  },
                ],
              },
            ],
            bindings: [
              {
                id: "conn-1",
                template: "email",
                name: "email",
                agent: "inbox-agent",
                network: "host",
                status: "active",
                credential_fields: ["token"],
                created_at: 1700000000,
                updated_at: 1700000000,
              },
            ],
          },
        };
      }
      if (req.method === "POST" && req.url === "/v1/connectors") {
        return {
          status: 201,
          body: {
            schema_version: 1,
            binding: {
              id: "conn-2",
              template: "custom",
              name: "notes-mcp",
              agent: "notes-agent",
              network: "none",
              status: "active",
              credential_fields: ["NOTES_MCP_TOKEN"],
              created_at: 1700000010,
              updated_at: 1700000010,
            },
          },
        };
      }
      if (req.method === "GET" && req.url === "/v1/connectors/conn-2") {
        return {
          body: {
            schema_version: 1,
            binding: {
              id: "conn-2",
              template: "custom",
              name: "notes-mcp",
              agent: "notes-agent",
              network: "none",
              status: "missing",
              credential_fields: ["NOTES_MCP_TOKEN"],
              created_at: 1700000010,
              updated_at: 1700000010,
            },
          },
        };
      }
      if (req.method === "DELETE" && req.url === "/v1/connectors/conn-2") {
        return { body: { ok: true, id: "conn-2", revoked: true } };
      }
      return { body: { ok: true } };
    });
    const transport = createHttpTransport({
      fetchImpl,
      eventSourceCtor: null,
      getOrigin: () => "http://127.0.0.1:7878",
    });

    const catalog = await transport.api.fetchConnectors();
    assert.equal(catalog.templates[0]?.id, "email");
    assert.equal(catalog.templates[0]?.fields[0]?.kind, "secret");
    assert.equal(catalog.bindings[0]?.agent, "inbox-agent");
    assert.deepEqual(catalog.bindings[0]?.credential_fields, ["token"]);

    const activated = await transport.api.activateConnector({
      template: "custom",
      name: "notes-mcp",
      agent: "notes-agent",
      config: { command: "notes-mcp" },
      credentials: { NOTES_MCP_TOKEN: "synthetic-secret" },
    });
    assert.equal(activated.id, "conn-2");
    assert.equal(activated.status, "active");

    const checked = await transport.api.fetchConnector("conn-2");
    assert.equal(checked.status, "missing");
    const revoked = await transport.api.revokeConnector("conn-2");
    assert.equal(revoked.revoked, true);

    const postReq = requests.find(
      (r) => r.method === "POST" && r.url === "/v1/connectors",
    );
    assert.ok(postReq);
    assert.deepEqual(JSON.parse(postReq.body ?? "{}"), {
      template: "custom",
      name: "notes-mcp",
      agent: "notes-agent",
      config: { command: "notes-mcp" },
      credentials: { NOTES_MCP_TOKEN: "synthetic-secret" },
    });
    assert.deepEqual(
      requests.map((r) => `${r.method} ${r.url}`),
      [
        "GET /v1/connectors",
        "POST /v1/connectors",
        "GET /v1/connectors/conn-2",
        "DELETE /v1/connectors/conn-2",
      ],
    );
  });

  it("surfaces clean daemon error messages and validates connectDaemon URLs", async () => {
    const { fetchImpl } = createMockFetch(() => ({
      status: 401,
      body: {
        error: {
          code: "unauthorized",
          message: "invalid or expired pairing code",
        },
      },
    }));
    const transport = createHttpTransport({
      fetchImpl,
      eventSourceCtor: null,
      getOrigin: () => "https://tacet.example.com",
    });

    await assert.rejects(
      () => transport.api.pairWithCode("bad"),
      /invalid or expired pairing code/,
    );

    await assert.rejects(
      () => transport.api.connectDaemon("ftp://example.com"),
      /Protocole non pris en charge/,
    );

    const cfg = await transport.api.connectDaemon("https://tacet.example.com/");
    assert.equal(cfg.api_url, "https://tacet.example.com");
    assert.equal(cfg.valid, true);
  });

  it("streams /v1/events via EventSource, maps LiveUpdate payloads, and cleans up", async () => {
    MockEventSource.instances = [];
    const transport = createHttpTransport({
      eventSourceCtor: MockEventSource,
      getOrigin: () => "http://127.0.0.1:7878",
    });

    const updates: LiveUpdate[] = [];
    const unlisten = await transport.listenLiveUpdates((u) => updates.push(u));
    await transport.api.startLive();

    assert.equal(MockEventSource.instances.length, 1);
    const es = MockEventSource.instances[0];
    assert.equal(es.url, "/v1/events");

    es.onopen?.({});
    es.onmessage?.({
      data: JSON.stringify({
        schema_version: 1,
        cursor: 12,
        timestamp: 1700000300,
        session_id: "sess-1",
        type: "tool_completed",
        tool_name: "read_file",
        duration_ms: 42,
        raw_chars: 1200,
        sent_chars: 300,
        vault_id: 3,
      }),
    });
    es.emitNamed(
      "error",
      JSON.stringify({
        error: {
          code: "subscriber_lagged",
          message: "subscriber fell behind",
        },
      }),
    );

    const eventUpdate = updates.find((u) => u.event !== null);
    assert.ok(eventUpdate?.event);
    assert.equal(eventUpdate.event.cursor, 12);
    assert.equal(eventUpdate.event.event_type, "tool_completed");
    assert.equal(eventUpdate.event.event_label, "Outil terminé");
    assert.match(eventUpdate.event.summary, /read_file.*vault#3/);
    assert.equal(updates.at(-1)?.status.dropped_events, 1);

    unlisten();
    assert.equal(es.closed, true);
    const stopped = await transport.api.stopLive();
    assert.equal(stopped.state, "stopped");
  });

  it("maps turn_completed metrics payloads cleanly", () => {
    const view = mapStreamEventToLiveView(
      JSON.stringify({
        schema_version: 1,
        cursor: 5,
        timestamp: 1700000400,
        session_id: "s-2",
        type: "turn_completed",
        metrics: {
          prompt_tokens: 100,
          completion_tokens: 50,
          total_tokens: 150,
          tool_calls_count: 2,
          tool_rust_ms: 15,
          llm_ms: 1250,
        },
      }),
    );
    assert.ok(view);
    assert.equal(view.event_label, "Tour terminé");
    assert.match(view.summary, /150 tokens/);
    assert.match(view.summary, /2 outils/);
  });

  it("routes guided routine CRUD, run and history endpoints", async () => {
    const { fetchImpl, requests } = createMockFetch(() => ({
      body: { ok: true },
    }));
    const transport = createHttpTransport({
      fetchImpl,
      eventSourceCtor: null,
      getOrigin: () => "http://127.0.0.1:7878",
    });
    const payload = {
      name: "Briefing",
      description: "Résumé quotidien",
      steps: [
        {
          title: "Lire",
          instruction: "Lire les mails",
          requires_approval: false,
        },
      ],
      trigger_mode: "schedule",
      trigger_config: "0 9 * * 1-5",
    };

    await transport.api.fetchRoutines(500);
    await transport.api.fetchRoutine("routine-1");
    await transport.api.createRoutine(payload);
    await transport.api.updateRoutine("routine-1", payload);
    await transport.api.runRoutine("routine-1");
    await transport.api.fetchRoutineRuns("routine-1", 999);
    await transport.api.deleteRoutine("routine-1");

    assert.deepEqual(
      requests.map((r) => `${r.method} ${r.url}`),
      [
        "GET /v1/routines?limit=200",
        "GET /v1/routines/routine-1",
        "POST /v1/routines",
        "PUT /v1/routines/routine-1",
        "POST /v1/routines/routine-1/run",
        "GET /v1/routines/routine-1/runs?limit=100",
        "DELETE /v1/routines/routine-1",
      ],
    );
    assert.equal(requests[2]?.body, JSON.stringify(payload));
    assert.equal(requests[4]?.body, JSON.stringify({}));
  });

  it("dispatches to Tauri IPC when window.__TAURI__.core is present", async () => {
    const originalWindow = (globalThis as { window?: unknown }).window;
    const calls: { cmd: string; args?: Record<string, unknown> }[] = [];
    let unlistened = false;

    (globalThis as { window?: unknown }).window = {
      __TAURI__: {
        core: {
          invoke: async <T,>(cmd: string, args?: Record<string, unknown>) => {
            calls.push({ cmd, args });
            return { authenticated: true, mode: "paired" } as T;
          },
        },
        event: {
          listen: async (_event: string, _handler: unknown) => {
            return () => {
              unlistened = true;
            };
          },
        },
      },
    };

    try {
      assert.equal(isTauriRuntime(), true);
      const auth = await api.authStatus();
      assert.deepEqual(auth, { authenticated: true, mode: "paired" });
      assert.equal(calls[0]?.cmd, "auth_status");

      await api.fetchAuthSessions();
      await api.revokeAuthSession("sess-9");
      await api.exportAudit(150);
      await api.searchArchive("cargo", "s1", 10);
      await api.fetchSessionSummary("s1", 500);
      assert.deepEqual(
        calls.slice(1).map((c) => c.cmd),
        [
          "fetch_auth_sessions",
          "revoke_auth_session",
          "export_audit",
          "search_archive",
          "fetch_session_summary",
        ],
      );
      assert.deepEqual(calls[2]?.args, { id: "sess-9" });
      assert.deepEqual(calls[3]?.args, { limit: 150 });
      assert.deepEqual(calls[4]?.args, {
        query: "cargo",
        session: "s1",
        limit: 10,
      });
      assert.deepEqual(calls[5]?.args, { session: "s1", maxChars: 500 });

      const beforeRoutines = calls.length;
      await api.fetchRoutines(10);
      await api.fetchRoutine("r1");
      await api.createRoutine({ name: "Routine" });
      await api.updateRoutine("r1", { name: "Routine 2" });
      await api.deleteRoutine("r1");
      await api.runRoutine("r1");
      await api.fetchRoutineRuns("r1", 5);
      assert.deepEqual(
        calls.slice(beforeRoutines).map((c) => c.cmd),
        [
          "fetch_routines",
          "fetch_routine",
          "create_routine",
          "update_routine",
          "delete_routine",
          "run_routine",
          "fetch_routine_runs",
        ],
      );
      assert.deepEqual(calls[beforeRoutines]?.args, { limit: 10 });
      assert.deepEqual(calls[beforeRoutines + 2]?.args, {
        payload: { name: "Routine" },
      });
      assert.deepEqual(calls[beforeRoutines + 3]?.args, {
        id: "r1",
        payload: { name: "Routine 2" },
      });
      assert.deepEqual(calls[beforeRoutines + 6]?.args, {
        id: "r1",
        limit: 5,
      });

      const unlisten = await listenLiveUpdates(() => {});
      unlisten();
      assert.equal(unlistened, true);
    } finally {
      if (originalWindow === undefined) {
        delete (globalThis as { window?: unknown }).window;
      } else {
        (globalThis as { window?: unknown }).window = originalWindow;
      }
    }
  });

  it("routes isolated browser endpoints and maps live browser events", async () => {
    const { fetchImpl, requests } = createMockFetch(() => ({
      body: { ok: true },
    }));
    const transport = createHttpTransport({
      fetchImpl,
      eventSourceCtor: null,
      getOrigin: () => "http://127.0.0.1:7878",
    });

    await transport.api.fetchBrowserSessions();
    await transport.api.fetchBrowserSession("research agent");
    await transport.api.startBrowserSession("research agent");
    await transport.api.browserAction("research agent", {
      action: "navigate",
      url: "https://example.com",
    });
    await transport.api.browserHumanAction("research agent", {
      action: "navigate",
      url: "https://example.org",
    });
    await transport.api.browserTakeover("research agent");
    await transport.api.browserHandback("research agent");
    await transport.api.setBrowserTabPermission("research agent", "tab-1", true);
    await transport.api.teardownBrowserSession("research agent");

    const summary = requests.map((r) => `${r.method} ${r.url}`);
    assert.deepEqual(summary, [
      "GET /v1/browser/sessions",
      "GET /v1/browser/sessions/research%20agent",
      "POST /v1/browser/sessions",
      "POST /v1/browser/sessions/research%20agent/actions",
      "POST /v1/browser/sessions/research%20agent/human-actions",
      "POST /v1/browser/sessions/research%20agent/takeover",
      "POST /v1/browser/sessions/research%20agent/handback",
      "POST /v1/browser/sessions/research%20agent/tabs/tab-1/permission",
      "POST /v1/browser/sessions/research%20agent/teardown",
    ]);
    assert.deepEqual(JSON.parse(requests[2].body ?? "{}"), {
      agent: "research agent",
    });
    assert.deepEqual(JSON.parse(requests[7].body ?? "{}"), { granted: true });
    assert.deepEqual(JSON.parse(requests[6].body ?? "{}"), {});
    for (const req of requests.slice(2)) {
      assert.equal(req.headers["content-type"], "application/json");
    }

    const stateView = mapStreamEventToLiveView(
      JSON.stringify({
        schema_version: 1,
        cursor: 21,
        timestamp: 1700000500,
        session_id: "browser:research",
        type: "browser_state_changed",
        agent: "research",
        control: "human",
        reason: "human_takeover",
      }),
    );
    assert.ok(stateView);
    assert.equal(stateView.event_label, "Navigateur : état");
    assert.match(stateView.summary, /research.*human_takeover/);

    const frameView = mapStreamEventToLiveView(
      JSON.stringify({
        schema_version: 1,
        cursor: 22,
        timestamp: 1700000501,
        session_id: "browser:research",
        type: "browser_frame",
        agent: "research",
      }),
    );
    assert.ok(frameView);
    assert.equal(frameView.event_label, "Navigateur : aperçu");
    assert.match(frameView.summary, /research/);
  });

  it("dispatches browser commands to Tauri IPC with aligned arguments", async () => {
    const originalWindow = (globalThis as { window?: unknown }).window;
    const calls: { cmd: string; args?: Record<string, unknown> }[] = [];
    (globalThis as { window?: unknown }).window = {
      __TAURI__: {
        core: {
          invoke: async <T,>(cmd: string, args?: Record<string, unknown>) => {
            calls.push({ cmd, args });
            return { ok: true } as T;
          },
        },
        event: {
          listen: async () => () => {},
        },
      },
    };
    try {
      await api.fetchBrowserSessions();
      await api.fetchBrowserSession("research");
      await api.startBrowserSession("research");
      await api.browserAction("research", { action: "screenshot" });
      await api.browserHumanAction("research", { action: "new_tab" });
      await api.browserTakeover("research");
      await api.browserHandback("research");
      await api.setBrowserTabPermission("research", "tab-1", false);
      await api.teardownBrowserSession("research");
      assert.deepEqual(
        calls.map((c) => c.cmd),
        [
          "fetch_browser_sessions",
          "fetch_browser_session",
          "start_browser_session",
          "browser_action",
          "browser_human_action",
          "browser_takeover",
          "browser_handback",
          "set_browser_tab_permission",
          "teardown_browser_session",
        ],
      );
      assert.deepEqual(calls[3]?.args, {
        agent: "research",
        payload: { action: "screenshot" },
      });
      assert.deepEqual(calls[7]?.args, {
        agent: "research",
        tabId: "tab-1",
        granted: false,
      });
    } finally {
      if (originalWindow === undefined) {
        delete (globalThis as { window?: unknown }).window;
      } else {
        (globalThis as { window?: unknown }).window = originalWindow;
      }
    }
  });

  it("dispatches desktop updater commands to Tauri IPC", async () => {
    const originalWindow = (globalThis as { window?: unknown }).window;
    const calls: { cmd: string; args?: Record<string, unknown> }[] = [];
    (globalThis as { window?: unknown }).window = {
      __TAURI__: {
        core: {
          invoke: async <T,>(cmd: string, args?: Record<string, unknown>) => {
            calls.push({ cmd, args });
            if (cmd === "desktop_version") return "0.1.0" as T;
            if (cmd === "check_desktop_update") {
              return {
                current_version: "0.1.0",
                available: true,
                version: "0.1.0-dev.2",
              } as T;
            }
            return undefined as T;
          },
        },
        event: {
          listen: async () => () => {},
        },
      },
    };
    try {
      assert.equal(await api.desktopVersion(), "0.1.0");
      const update = await api.checkDesktopUpdate();
      assert.equal(update.version, "0.1.0-dev.2");
      await api.installDesktopUpdate();
      assert.deepEqual(
        calls.map((c) => c.cmd),
        ["desktop_version", "check_desktop_update", "install_desktop_update"],
      );
    } finally {
      if (originalWindow === undefined) {
        delete (globalThis as { window?: unknown }).window;
      } else {
        (globalThis as { window?: unknown }).window = originalWindow;
      }
    }
  });

  it("maps answer_delta SSE events and session titles with rename/delete calls", async () => {
    const {
      createHttpTransport,
      mapSessionDetail,
      mapSessionsPage,
      mapStreamEventToLiveView,
    } = await import("../src/lib/httpTransport.ts");

    const deltaEvent = mapStreamEventToLiveView(
      JSON.stringify({
        schema_version: 1,
        cursor: 9,
        timestamp: 1_700_000_000,
        session_id: "sess-1",
        type: "answer_delta",
        delta: "Bonjour ",
      }),
    );
    assert.ok(deltaEvent);
    assert.equal(deltaEvent.event_type, "answer_delta");
    assert.equal(deltaEvent.summary, "Bonjour ");

    const page = mapSessionsPage({
      sessions: [
        {
          id: "sess-1",
          title: "Projet alpha",
          created_at: 1_700_000_000,
          updated_at: 1_700_000_001,
          message_count: 2,
          archived_count: 0,
        },
      ],
    });
    assert.equal(page.sessions[0].title, "Projet alpha");

    const detail = mapSessionDetail(
      {
        session: {
          id: "sess-1",
          title: "Projet alpha",
          created_at: 1_700_000_000,
          updated_at: 1_700_000_001,
        },
        messages: [],
      },
      "sess-1",
    );
    assert.equal(detail.title, "Projet alpha");

    const calls: Array<{ method: string; url: string; body?: string }> = [];
    const transport = createHttpTransport({
      baseUrl: "http://127.0.0.1:8787",
      fetchImpl: async (input, init) => {
        calls.push({
          method: init?.method ?? "GET",
          url: String(input),
          body: typeof init?.body === "string" ? init.body : undefined,
        });
        return new Response(JSON.stringify({ ok: true }), {
          status: 200,
          headers: { "content-type": "application/json" },
        });
      },
    });
    await transport.api.renameSession("sess-1", "Nouveau titre");
    await transport.api.deleteSession("sess-1");
    assert.deepEqual(calls, [
      {
        method: "PATCH",
        url: "/v1/sessions/sess-1",
        body: JSON.stringify({ title: "Nouveau titre" }),
      },
      {
        method: "DELETE",
        url: "/v1/sessions/sess-1",
        body: undefined,
      },
    ]);
  });
});

describe("httpTransport sendTurn attachments", () => {
  it("forwards bounded attachments array to POST /v1/sessions/{id}/turns", async () => {
    const captured: Array<{ method: string; url: string; body?: string }> = [];
    const transport = createHttpTransport({
      fetchImpl: async (input, init) => {
        captured.push({
          method: init?.method ?? "GET",
          url: String(input),
          body: typeof init?.body === "string" ? init.body : undefined,
        });
        return new Response(
          JSON.stringify({ ok: true, session_id: "s1", answer: "ok" }),
          {
            status: 200,
            headers: { "content-type": "application/json" },
          },
        );
      },
      eventSourceFactory: () =>
        ({
          close() {},
          addEventListener() {},
        }) as unknown as EventSource,
      storage: null,
    });

    await transport.api.sendTurn("s1", "Analyze this", "writer", [
      {
        name: "notes.md",
        mime_type: "text/markdown",
        text: "# Hello",
        size_bytes: 7,
      },
    ]);

    assert.equal(captured.length, 1);
    assert.equal(captured[0].method, "POST");
    assert.equal(captured[0].url, "/v1/sessions/s1/turns");
    assert.deepEqual(JSON.parse(captured[0].body ?? "{}"), {
      prompt: "Analyze this",
      agent: "writer",
      attachments: [
        {
          name: "notes.md",
          mime_type: "text/markdown",
          text: "# Hello",
          size_bytes: 7,
        },
      ],
    });
  });
});
