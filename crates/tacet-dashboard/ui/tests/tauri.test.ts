import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { extractFileReferences } from "../src/lib/files.ts";
import {
  api,
  isTauriRuntime,
  mapTauriSessionDetail,
} from "../src/lib/tauri.ts";

function restoreWindow(originalWindow: unknown) {
  if (originalWindow === undefined) {
    delete (globalThis as { window?: unknown }).window;
  } else {
    (globalThis as { window?: unknown }).window = originalWindow;
  }
}

describe("desktop Tauri session detail contract", () => {
  it("normalizes TextContent messages and labelled timestamps from fetch_session", async () => {
    const originalWindow = (globalThis as { window?: unknown }).window;
    const calls: Array<{ cmd: string; args?: Record<string, unknown> }> = [];
    const desktopDetail = {
      session_id: "sess-desktop-1",
      title: "Discussion desktop",
      created_at: 1_700_000_000,
      updated_at: 1_700_000_120,
      created_at_label: "2023-11-14 22:13:20 UTC",
      updated_at_label: "2023-11-14 22:15:20 UTC",
      messages: [
        {
          position: 0,
          role: "user",
          role_label: "Utilisateur",
          agent: null,
          created_at: 1_700_000_000,
          created_at_label: "2023-11-14 22:13:20 UTC",
          content: {
            full: "Peux-tu relire le rapport.md ?",
            preview: "Peux-tu relire le rapport.md ?",
            truncated: false,
            total_chars: 27,
          },
        },
        {
          position: 1,
          role: "assistant",
          role_label: "Assistant",
          agent: "writer",
          created_at: 1_700_000_060,
          created_at_label: "2023-11-14 22:14:20 UTC",
          content: {
            full: "J'ai corrigé synthèse.md et notes.pdf pour le client.",
            preview: "J'ai corrigé synthèse.md…",
            truncated: true,
            total_chars: 48,
          },
        },
      ],
    };

    (globalThis as { window?: unknown }).window = {
      __TAURI__: {
        core: {
          invoke: async <T,>(cmd: string, args?: Record<string, unknown>) => {
            calls.push({ cmd, args });
            return desktopDetail as T;
          },
        },
        event: {
          listen: async () => () => {},
        },
      },
    };

    try {
      assert.equal(isTauriRuntime(), true);
      const detail = await api.fetchSession("sess-desktop-1");

      assert.deepEqual(calls, [
        { cmd: "fetch_session", args: { session: "sess-desktop-1" } },
      ]);
      assert.equal(detail.id, "sess-desktop-1");
      assert.equal(detail.title, "Discussion desktop");
      assert.equal(detail.created_at, "2023-11-14 22:13:20 UTC");
      assert.equal(detail.updated_at, "2023-11-14 22:15:20 UTC");
      assert.equal(detail.messages.length, 2);

      const [userMessage, assistantMessage] = detail.messages;
      assert.equal(userMessage.role, "user");
      assert.equal(userMessage.role_label, "Utilisateur");
      assert.equal(typeof userMessage.content, "string");
      assert.equal(userMessage.content, "Peux-tu relire le rapport.md ?");
      assert.equal(userMessage.created_at, "2023-11-14 22:13:20 UTC");

      assert.equal(assistantMessage.role, "assistant");
      assert.equal(assistantMessage.role_label, "Assistant");
      assert.equal(assistantMessage.agent, "writer");
      assert.equal(typeof assistantMessage.content, "string");
      assert.equal(
        assistantMessage.content,
        "J'ai corrigé synthèse.md et notes.pdf pour le client.",
      );
      assert.equal(assistantMessage.created_at, "2023-11-14 22:14:20 UTC");
      assert.deepEqual(
        extractFileReferences(assistantMessage.content).map(
          (reference) => reference.name,
        ),
        ["synthèse.md", "notes.pdf"],
      );
    } finally {
      restoreWindow(originalWindow);
    }
  });

  it("maps raw desktop shapes with preview fallback, numeric timestamps and position sorting", () => {
    const detail = mapTauriSessionDetail(
      {
        session_id: "sess-raw",
        created_at: 1_700_000_000,
        updated_at: 1_700_000_010,
        messages: [
          {
            position: 2,
            role: "assistant",
            agent: null,
            content: { preview: "aperçu seul" },
            created_at: 1_700_000_005,
          },
          {
            position: 1,
            role: "user",
            content: "message texte",
            created_at: "2023-11-14 22:13:25 UTC",
          },
        ],
      },
      "fallback-id",
    );

    assert.equal(detail.id, "sess-raw");
    assert.equal(detail.created_at, "2023-11-14 22:13:20 UTC");
    assert.equal(detail.updated_at, "2023-11-14 22:13:30 UTC");
    assert.deepEqual(
      detail.messages.map((message) => message.position),
      [1, 2],
    );
    assert.equal(detail.messages[0].content, "message texte");
    assert.equal(detail.messages[0].role_label, "Utilisateur");
    assert.equal(detail.messages[0].created_at, "2023-11-14 22:13:25 UTC");
    assert.equal(detail.messages[1].content, "aperçu seul");
    assert.equal(detail.messages[1].created_at, "2023-11-14 22:13:25 UTC");
  });
});
