import assert from "node:assert/strict";
import { describe, it } from "node:test";
import type {
  ArchiveSearchMatch,
  HandoffView,
  MemoryEntry,
  SessionListItemView,
  SessionSummaryView,
} from "../src/types.ts";
import {
  baseName,
  buildFileLibrary,
  extractFileReferences,
  filterFileItems,
  formatFileSize,
} from "../src/lib/files.ts";

describe("file library helpers", () => {
  it("extracts unique file references and ignores code fences and plain domains", () => {
    const refs = extractFileReferences(
      "Voici le résumé : Résumé_lancement_v1.md et rapport.pdf.\n```\nsecret.md\n```\nVisitez exemple.com.",
    );
    assert.deepEqual(
      refs.map((ref) => ref.name),
      ["Résumé_lancement_v1.md", "rapport.pdf"],
    );
    assert.equal(refs[0]?.extension, "md");
    assert.equal(refs[1]?.extension, "pdf");

    const deduped = extractFileReferences("a/b/notes.txt puis notes.txt");
    assert.deepEqual(
      deduped.map((ref) => ref.name),
      ["notes.txt"],
    );
  });

  it("hides directory paths and formats synthetic byte sizes", () => {
    assert.equal(baseName("exports/2026/report.docx"), "report.docx");
    assert.equal(baseName("folder\\sub\\notes.md"), "notes.md");
    assert.equal(baseName("plain-name.md"), "plain-name.md");
    assert.equal(formatFileSize(0), "0 o");
    assert.equal(formatFileSize(512), "512 o");
    assert.equal(formatFileSize(2048), "2,0 ko");
    assert.equal(formatFileSize(10 * 1024), "10 ko");
  });

  it("aggregates handoff artifacts, summaries, notes and archive matches newest first", () => {
    const sessions: SessionListItemView[] = [
      {
        id: "session-demo",
        updated_at: "2026-01-02 10:00:00 UTC",
        created_at: "2026-01-02 09:00:00 UTC",
        message_count: 4,
        archived_count: 1,
      },
    ];
    const summaries: SessionSummaryView[] = [
      {
        session_id: "session-demo",
        message_count: 4,
        text: "Résumé synthétique de la session.",
      },
    ];
    const handoffs: HandoffView[] = [
      {
        id: 7,
        session_id: "session-demo",
        created_at: 1_700_000_000,
        from_agent: "milo",
        to_agent: "clara",
        summary: "Brouillon transmis",
        artifacts: [
          {
            kind: "draft",
            location: "drafts/brief.md",
            summary: "Brief structuré",
          },
        ],
      },
    ];
    const archiveMatches: ArchiveSearchMatch[] = [
      {
        session_id: "session-demo",
        turn_index: 2,
        created_at: 1_600_000_000,
        snippet: "Sortie d'outil archivée",
      },
    ];
    const memoryEntries: MemoryEntry[] = [
      {
        id: 3,
        category: "rule",
        content: "Toujours répondre en français.",
        source: "utilisateur",
        updated_at: 1_650_000_000,
      },
    ];

    const items = buildFileLibrary({
      sessions,
      summaries,
      handoffs,
      archiveMatches,
      memoryEntries,
    });

    assert.equal(items.length, 4);
    assert.equal(items[0]?.kind, "summary");
    assert.equal(items[0]?.name, "resume-session-demo.md");
    assert.equal(items.find((item) => item.kind === "artifact")?.name, "brief.md");
    assert.equal(
      items.find((item) => item.kind === "artifact")?.author,
      "milo",
    );
    assert.equal(items.find((item) => item.kind === "note")?.kindLabel, "Règle");
    assert.equal(
      items.find((item) => item.kind === "archive")?.name,
      "archive-session-demo-tour-2.txt",
    );
    assert.ok(
      items.every((item) => !item.name.includes("drafts/")),
      "artifact names must not expose directory paths",
    );
    assert.ok(
      items.every((item) => !item.dateLabel.includes("UTC")),
      "file library dates must be formatted in local time without UTC suffix",
    );

    assert.equal(filterFileItems(items, "brief", "all").length, 1);
    assert.equal(filterFileItems(items, "", "note").length, 1);
    assert.equal(filterFileItems(items, "introuvable", "all").length, 0);
  });
});
