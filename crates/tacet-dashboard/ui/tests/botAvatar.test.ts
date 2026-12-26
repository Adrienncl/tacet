import assert from "node:assert/strict";
import { describe, it } from "node:test";
import {
  BOT_AVATAR_EYE_PALETTE,
  BOT_AVATAR_SHAPES,
  BOT_AVATAR_YARN_PALETTE,
  blinkInitialDelayMs,
  blinkIntervalMs,
  botAvatarSpriteUrl,
  computeEyeGazeOffset,
  deriveBotAvatarSpec,
  deriveBotAvatarState,
  deriveEyeTokens,
  fnv1a32Domain,
  hasPendingApprovalForSession,
  normalizeBotAvatarState,
  resolveBotAvatarSpec,
  shadeHex,
} from "../src/lib/botAvatar.ts";

describe("botAvatar deterministic spec", () => {
  it("resolves flagship 'tacet' to the signature slate-blue squircle", () => {
    assert.deepEqual(deriveBotAvatarSpec("Tacet"), {
      shape: "squircle",
      yarn_color: "#4a647c",
      eye_color: "#5ce8ff",
    });
    assert.deepEqual(deriveBotAvatarSpec("  tacet "), deriveBotAvatarSpec("Tacet"));
  });

  it("is deterministic and case-insensitive across names", () => {
    const a = deriveBotAvatarSpec("Research");
    const b = deriveBotAvatarSpec("  research  ");
    assert.deepEqual(a, b);
    assert.ok(BOT_AVATAR_SHAPES.includes(a.shape));
    assert.ok(BOT_AVATAR_YARN_PALETTE.includes(a.yarn_color));
    assert.ok(BOT_AVATAR_EYE_PALETTE.includes(a.eye_color));
    assert.deepEqual(
      deriveBotAvatarSpec("Étude"),
      deriveBotAvatarSpec("étude"),
    );
  });

  it("covers all 5 shapes across a small set of bot names", () => {
    const shapes = new Set<string>();
    for (let i = 0; i < 64; i += 1) {
      shapes.add(deriveBotAvatarSpec(`bot-${i}`).shape);
    }
    assert.equal(shapes.size, BOT_AVATAR_SHAPES.length);
  });

  it("matches Rust FNV-1a domain hash parity vectors", () => {
    assert.equal(fnv1a32Domain("shape:", "research"), 0x2faa2939);
    assert.equal(fnv1a32Domain("yarn:", "research"), 0x60c9cfba);
    assert.equal(fnv1a32Domain("eye:", "research"), 0xa77a01d5);

    const vectors = [
      ["tacet", { shape: "squircle", yarn_color: "#4a647c", eye_color: "#5ce8ff" }],
      ["research", { shape: "squircle", yarn_color: "#4a647c", eye_color: "#4ef2d8" }],
      ["inbox", { shape: "beanie", yarn_color: "#b58536", eye_color: "#5ce8ff" }],
      ["monitor", { shape: "capsule", yarn_color: "#5c7459", eye_color: "#ffd166" }],
      ["synthesis", { shape: "pebble", yarn_color: "#b4a188", eye_color: "#c68cff" }],
      ["dev", { shape: "beanie", yarn_color: "#cfc7b4", eye_color: "#7dd3fc" }],
      ["reviewer", { shape: "beanie", yarn_color: "#6c2d3a", eye_color: "#54f0a8" }],
    ] as const;

    for (const [name, expected] of vectors) {
      assert.deepEqual(deriveBotAvatarSpec(name), expected);
    }
  });

  it("resolves local same-origin WebP sprite URLs and normalizes SSE states", () => {
    for (const shape of BOT_AVATAR_SHAPES) {
      assert.equal(botAvatarSpriteUrl(shape), `./avatars/${shape}.webp`);
    }
    assert.equal(normalizeBotAvatarState("approval"), "approval");
    assert.equal(normalizeBotAvatarState("approval_required"), "approval");
    assert.equal(normalizeBotAvatarState("thinking"), "thinking");
    assert.equal(normalizeBotAvatarState("stopped"), "stopped");
    assert.equal(normalizeBotAvatarState("idle"), "idle");
    assert.equal(normalizeBotAvatarState(undefined), "idle");
  });

  it("falls back safely when a partial or invalid backend spec is passed", () => {
    const fallback = deriveBotAvatarSpec("inbox");
    assert.deepEqual(resolveBotAvatarSpec("inbox", null), fallback);
    assert.deepEqual(
      resolveBotAvatarSpec("inbox", {
        shape: "beanie",
        yarn_color: "not-a-hex",
        eye_color: "#54f0a8",
      }),
      {
        shape: "beanie",
        yarn_color: fallback.yarn_color,
        eye_color: "#54f0a8",
      },
    );
  });
});

describe("botAvatar SSE state derivation", () => {
  it("defaults to idle with no active events", () => {
    assert.equal(deriveBotAvatarState({}), "idle");
  });

  it("prioritizes stopped over all other states", () => {
    assert.equal(
      deriveBotAvatarState({
        emergencyStopped: true,
        hasPendingApproval: true,
        sending: true,
      }),
      "stopped",
    );
    assert.equal(
      deriveBotAvatarState({
        events: [{ session_id: "s1", event_type: "turn_interrupted" }],
        sessionId: "s1",
      }),
      "stopped",
    );
  });

  it("enters approval_required on pending approvals or SSE approval requests", () => {
    assert.equal(
      deriveBotAvatarState({ hasPendingApproval: true, sending: true }),
      "approval_required",
    );
    assert.equal(
      deriveBotAvatarState({
        events: [
          { session_id: "s1", event_type: "tool_approval_requested" },
          { session_id: "s1", event_type: "turn_started" },
        ],
        sessionId: "s1",
      }),
      "approval_required",
    );
  });

  it("enters thinking during turns, tools, and streaming, then returns to idle on turn_completed", () => {
    assert.equal(
      deriveBotAvatarState({
        events: [{ session_id: "s1", event_type: "tool_started" }],
        sessionId: "s1",
      }),
      "thinking",
    );
    assert.equal(
      deriveBotAvatarState({
        events: [
          { session_id: "s1", event_type: "turn_completed" },
          { session_id: "s1", event_type: "tool_started" },
        ],
        sessionId: "s1",
      }),
      "idle",
    );
    assert.equal(
      deriveBotAvatarState({
        events: [{ session_id: "other", event_type: "tool_started" }],
        sessionId: "s1",
      }),
      "idle",
    );
  });
});

describe("botAvatar gaze, blink, and shading helpers", () => {
  it("bounds eye gaze offset smoothly within visor limits", () => {
    const rect = { left: 100, top: 100, width: 40, height: 40 };
    assert.deepEqual(computeEyeGazeOffset(rect, { x: 120, y: 120 }), {
      x: 0,
      y: 0,
    });
    const farRight = computeEyeGazeOffset(rect, { x: 2000, y: 120 }, 3.2, 1.9);
    assert.equal(farRight.x, 3.2);
    assert.equal(farRight.y, 0);
    const upLeft = computeEyeGazeOffset(rect, { x: 0, y: 0 }, 3.2, 1.9);
    assert.ok(upLeft.x < 0 && upLeft.x >= -3.2);
    assert.ok(upLeft.y < 0 && upLeft.y >= -1.9);
  });

  it("scopes pending approvals to the selected session without leaking across sessions", () => {
    const scoped = [{ session_id: "s-other" }];
    assert.equal(hasPendingApprovalForSession(scoped, ""), false);
    assert.equal(hasPendingApprovalForSession(scoped, null), false);
    assert.equal(hasPendingApprovalForSession(scoped, "s-current"), false);
    assert.equal(hasPendingApprovalForSession(scoped, "s-other"), true);
    assert.equal(hasPendingApprovalForSession([{ session_id: undefined }], ""), true);
    assert.equal(hasPendingApprovalForSession([{}], "s-current"), true);
  });

  it("generates bounded deterministic blink schedules and valid shade tokens", () => {
    const initial = blinkInitialDelayMs("research");
    assert.ok(initial >= 1600 && initial < 4400);
    const interval = blinkIntervalMs("research", 2);
    assert.ok(interval >= 3200 && interval < 5600);

    assert.match(shadeHex("#4a647c", 0.2), /^#[0-9a-f]{6}$/);
    assert.match(shadeHex("#4a647c", -0.4), /^#[0-9a-f]{6}$/);
    const eye = deriveEyeTokens("#5ce8ff");
    assert.equal(eye.base, "#5ce8ff");
  });
});
