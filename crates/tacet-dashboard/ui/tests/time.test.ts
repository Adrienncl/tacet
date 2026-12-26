import assert from "node:assert/strict";
import { describe, it } from "node:test";
import {
  formatLocalDateTime,
  formatMessageTime,
  parseTimestampMs,
} from "../src/lib/time.ts";

const NOW = Date.UTC(2026, 11, 25, 12, 0, 0);

describe("message time formatting", () => {
  it("parses UTC transport labels and ISO timestamps", () => {
    assert.equal(
      parseTimestampMs("2026-12-25 00:33:45 UTC"),
      Date.UTC(2026, 11, 25, 0, 33, 45),
    );
    assert.equal(
      parseTimestampMs("2026-12-25T00:33:45.000Z"),
      Date.UTC(2026, 11, 25, 0, 33, 45),
    );
    assert.equal(parseTimestampMs("hier"), null);
  });

  it("keeps empty or custom labels untouched", () => {
    assert.equal(formatMessageTime("", NOW), "");
    assert.equal(formatMessageTime("—", NOW), "—");
    assert.equal(formatMessageTime("à l'instant", NOW), "à l'instant");
  });

  it("uses relative labels for recent messages", () => {
    assert.equal(
      formatMessageTime("2026-12-25 11:59:30 UTC", NOW),
      "à l'instant",
    );
    assert.equal(
      formatMessageTime("2026-12-25 12:05:00 UTC", NOW),
      "à l'instant",
    );
    assert.equal(
      formatMessageTime("2026-12-25 11:55:00 UTC", NOW),
      "il y a 5 min",
    );
    assert.equal(
      formatMessageTime("2026-12-25 10:00:00 UTC", NOW),
      "il y a 2 h",
    );
  });

  it("falls back to a compact UTC date for older messages", () => {
    assert.equal(
      formatMessageTime("2026-12-22 09:00:00 UTC", NOW),
      "22/12",
    );
    assert.equal(
      formatMessageTime("2025-12-25 09:00:00 UTC", NOW),
      "25/12/2025",
    );
  });
});

describe("local date-time formatting", () => {
  it("formats Unix seconds, UTC labels, and ISO strings without raw UTC suffix", () => {
    for (const input of [
      1_700_000_000,
      "1700000000",
      "2023-11-14 22:13:20 UTC",
      "2023-11-14T22:13:20.000Z",
    ]) {
      const formatted = formatLocalDateTime(input);
      assert.match(formatted, /^\d{2}\/\d{2}\/\d{4}\s\d{2}:\d{2}$/);
      assert.equal(formatted.includes("UTC"), false);
    }
  });

  it("handles empty, zero, and custom values gracefully", () => {
    assert.equal(formatLocalDateTime(null), "—");
    assert.equal(formatLocalDateTime(undefined), "—");
    assert.equal(formatLocalDateTime(0), "—");
    assert.equal(formatLocalDateTime(""), "—");
    assert.equal(formatLocalDateTime("bientôt"), "bientôt");
  });
});
