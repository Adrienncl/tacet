import type {
  BotAvatarShape,
  BotAvatarSpec,
  BotAvatarState,
  LiveEventView,
} from "../types";

/**
 * Supported knitted 2.5D silhouette variants in deterministic indexing order.
 * Must stay identical to `BotAvatarShape::ALL` in `crates/tacet-drivers/src/avatar.rs`.
 */
export const BOT_AVATAR_SHAPES: readonly BotAvatarShape[] = [
  "squircle",
  "beanie",
  "pebble",
  "dome",
  "capsule",
] as const;

/**
 * Curated ribbed merino wool yarn palette.
 * Must stay identical to `BOT_AVATAR_YARN_PALETTE` in `crates/tacet-drivers/src/avatar.rs`.
 */
export const BOT_AVATAR_YARN_PALETTE: readonly string[] = [
  "#4a647c", // Slate Blue (signature Tacet merino)
  "#9d5034", // Terracotta Rust
  "#cfc7b4", // Oatmeal Cream
  "#5c7459", // Sage Green
  "#3c4754", // Charcoal Knit
  "#b58536", // Ochre Mustard
  "#6c2d3a", // Mulberry Burgundy
  "#b4a188", // Warm Sand
  "#364962", // Deep Navy
  "#3f5a44", // Forest Pine
] as const;

/**
 * Curated luminous pill-eye glow palette.
 * Must stay identical to `BOT_AVATAR_EYE_PALETTE` in `crates/tacet-drivers/src/avatar.rs`.
 */
export const BOT_AVATAR_EYE_PALETTE: readonly string[] = [
  "#5ce8ff", // Cyan Glow (signature Tacet eyes)
  "#ffbe66", // Warm Amber
  "#c68cff", // Soft Lavender
  "#54f0a8", // Mint Emerald
  "#ff8473", // Coral Peach
  "#4ef2d8", // Electric Teal
  "#ffd166", // Golden Honey
  "#7dd3fc", // Ice Blue
] as const;

const HEX_COLOR_RE = /^#[0-9a-fA-F]{6}$/;
const UTF8 = new TextEncoder();

/** Validates a `#RRGGBB` hex color string. */
export function isValidHexColor(raw: unknown): raw is string {
  return typeof raw === "string" && HEX_COLOR_RE.test(raw);
}

/** Validates a supported `BotAvatarShape` identifier. */
export function isBotAvatarShape(raw: unknown): raw is BotAvatarShape {
  return (
    typeof raw === "string" &&
    (BOT_AVATAR_SHAPES as readonly string[]).includes(raw)
  );
}

/** Local same-origin WebP sprite path for a given silhouette (`public/avatars/`). */
export function botAvatarSpriteUrl(shape: BotAvatarShape): string {
  return `./avatars/${shape}.webp`;
}

/** Normalizes `"approval"` and `"approval_required"` into one canonical state. */
export function normalizeBotAvatarState(
  state?: BotAvatarState | null,
): "idle" | "thinking" | "approval" | "stopped" {
  if (state === "thinking") return "thinking";
  if (state === "approval" || state === "approval_required") return "approval";
  if (state === "stopped") return "stopped";
  return "idle";
}

/**
 * 32-bit FNV-1a hash with explicit domain separation.
 * Matches `fnv1a_32_domain` in `crates/tacet-drivers/src/avatar.rs` bit-for-bit.
 */
export function fnv1a32Domain(domain: string, data: string): number {
  const domainBytes = UTF8.encode(domain);
  const dataBytes = UTF8.encode(data);
  let hash = 0x811c9dc5;
  for (let i = 0; i < domainBytes.length; i += 1) {
    hash ^= domainBytes[i];
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  for (let i = 0; i < dataBytes.length; i += 1) {
    hash ^= dataBytes[i];
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  return hash >>> 0;
}

/**
 * Deterministically derives a `BotAvatarSpec` from a bot name.
 * Matches `BotAvatarSpec::from_name` in Rust bit-for-bit.
 */
export function deriveBotAvatarSpec(name: string): BotAvatarSpec {
  const normalized = name.trim().toLowerCase();
  if (normalized === "tacet") {
    return {
      shape: "squircle",
      yarn_color: BOT_AVATAR_YARN_PALETTE[0],
      eye_color: BOT_AVATAR_EYE_PALETTE[0],
    };
  }

  const shapeHash = fnv1a32Domain("shape:", normalized);
  const yarnHash = fnv1a32Domain("yarn:", normalized);
  const eyeHash = fnv1a32Domain("eye:", normalized);

  return {
    shape: BOT_AVATAR_SHAPES[shapeHash % BOT_AVATAR_SHAPES.length],
    yarn_color: BOT_AVATAR_YARN_PALETTE[yarnHash % BOT_AVATAR_YARN_PALETTE.length],
    eye_color: BOT_AVATAR_EYE_PALETTE[eyeHash % BOT_AVATAR_EYE_PALETTE.length],
  };
}

/**
 * Resolves a valid `BotAvatarSpec` by combining an optional backend/custom spec
 * with the deterministic fallback derived from `name`.
 */
export function resolveBotAvatarSpec(
  name: string,
  spec?: Partial<BotAvatarSpec> | null,
): BotAvatarSpec {
  const fallback = deriveBotAvatarSpec(name);
  if (!spec) return fallback;
  return {
    shape: isBotAvatarShape(spec.shape) ? spec.shape : fallback.shape,
    yarn_color: isValidHexColor(spec.yarn_color)
      ? spec.yarn_color
      : fallback.yarn_color,
    eye_color: isValidHexColor(spec.eye_color)
      ? spec.eye_color
      : fallback.eye_color,
  };
}

interface Rgb {
  r: number;
  g: number;
  b: number;
}

function parseHexRgb(hex: string): Rgb {
  const clean = HEX_COLOR_RE.test(hex) ? hex : "#4a647c";
  return {
    r: Number.parseInt(clean.slice(1, 3), 16),
    g: Number.parseInt(clean.slice(3, 5), 16),
    b: Number.parseInt(clean.slice(5, 7), 16),
  };
}

function clampByte(n: number): number {
  return Math.max(0, Math.min(255, Math.round(n)));
}

function toHex({ r, g, b }: Rgb): string {
  const hx = (v: number) => clampByte(v).toString(16).padStart(2, "0");
  return `#${hx(r)}${hx(g)}${hx(b)}`;
}

/**
 * Blends a hex color toward white (`amount > 0`) or deep shadow (`amount < 0`).
 * Pure RGB math with zero external dependencies.
 */
export function shadeHex(hex: string, amount: number): string {
  const { r, g, b } = parseHexRgb(hex);
  if (amount >= 0) {
    const t = Math.min(1, amount);
    return toHex({
      r: r + (255 - r) * t,
      g: g + (255 - g) * t,
      b: b + (255 - b) * t,
    });
  }
  const t = Math.min(1, -amount);
  return toHex({
    r: r * (1 - t),
    g: g * (1 - t),
    b: b * (1 - t),
  });
}

/** Converts a `#RRGGBB` hex literal to an `rgba(r, g, b, a)` CSS string. */
export function hexToRgba(hex: string, alpha: number): string {
  const { r, g, b } = parseHexRgb(hex);
  const a = Math.max(0, Math.min(1, alpha));
  return `rgba(${r}, ${g}, ${b}, ${a})`;
}

export interface YarnPaletteTokens {
  base: string;
  light: string;
  highlight: string;
  deep: string;
  shadow: string;
  groove: string;
  rimLight: string;
}

/** Computes volumetric knit shading tokens from a single merino yarn base hex. */
export function deriveYarnTokens(yarnColor: string): YarnPaletteTokens {
  return {
    base: yarnColor,
    light: shadeHex(yarnColor, 0.2),
    highlight: shadeHex(yarnColor, 0.36),
    deep: shadeHex(yarnColor, -0.26),
    shadow: shadeHex(yarnColor, -0.48),
    groove: shadeHex(yarnColor, -0.64),
    rimLight: hexToRgba(shadeHex(yarnColor, 0.55), 0.34),
  };
}

export interface EyePaletteTokens {
  base: string;
  core: string;
  glow: string;
  halo: string;
}

/** Computes backlit OLED pill-eye glow tokens from a single eye color hex. */
export function deriveEyeTokens(eyeColor: string): EyePaletteTokens {
  return {
    base: eyeColor,
    core: shadeHex(eyeColor, 0.62),
    glow: hexToRgba(eyeColor, 0.55),
    halo: hexToRgba(eyeColor, 0.24),
  };
}

const THINKING_EVENTS = new Set([
  "turn_started",
  "tool_started",
  "tool_completed",
  "answer_delta",
  "history_compacted",
  "tool_budget_exhausted",
  "scratchpad_purged",
  "tool_approval_resolved",
]);

const STOPPED_EVENTS = new Set([
  "emergency_stop",
  "agent_stopped",
  "session_stopped",
  "turn_interrupted",
  "turn_failed",
]);

const IDLE_EVENTS = new Set([
  "turn_completed",
  "scheduler_run_finished",
  "routine_run_finished",
]);

export interface DeriveBotAvatarStateInput {
  /** Recent SSE live events, newest-first (as maintained by `App.tsx`). */
  events?: ReadonlyArray<Pick<LiveEventView, "event_type" | "session_id">>;
  /** Optional session filter for `events`. */
  sessionId?: string | null;
  /** Whether a turn is actively being sent for this session. */
  sending?: boolean;
  /** Whether streamed assistant tokens are currently arriving. */
  hasStreamingText?: boolean;
  /** Whether a human-in-the-loop tool/routine approval is pending. */
  hasPendingApproval?: boolean;
  /** Whether daemon emergency stop is active. */
  emergencyStopped?: boolean;
  /** Optional team status string (`"idle"`, `"working"`, `"stopped"`). */
  agentStatus?: string | null;
}

/**
 * Derives the avatar's animation state (`idle`, `thinking`, `approval_required`,
 * `stopped`) from SSE session events and live daemon/session flags.
 */
export function deriveBotAvatarState({
  events,
  sessionId,
  sending = false,
  hasStreamingText = false,
  hasPendingApproval = false,
  emergencyStopped = false,
  agentStatus,
}: DeriveBotAvatarStateInput): BotAvatarState {
  if (emergencyStopped || agentStatus === "stopped") {
    return "stopped";
  }
  if (hasPendingApproval) {
    return "approval_required";
  }

  if (events && events.length > 0) {
    for (const ev of events) {
      if (sessionId && ev.session_id && ev.session_id !== sessionId) {
        continue;
      }
      const kind = ev.event_type;
      if (STOPPED_EVENTS.has(kind)) {
        if (!sending && !hasStreamingText) {
          return "stopped";
        }
        break;
      }
      if (kind === "tool_approval_requested") {
        return "approval_required";
      }
      if (THINKING_EVENTS.has(kind)) {
        return "thinking";
      }
      if (IDLE_EVENTS.has(kind)) {
        break;
      }
    }
  }

  if (
    sending ||
    hasStreamingText ||
    agentStatus === "working" ||
    agentStatus === "running"
  ) {
    return "thinking";
  }

  return "idle";
}

export interface Point2D {
  x: number;
  y: number;
}

export interface AvatarRect {
  left: number;
  top: number;
  width: number;
  height: number;
}

/**
 * Computes a bounded, smooth eye-gaze offset in SVG viewBox units toward a
 * pointer coordinate. Pure math for easy unit testing.
 */
export function computeEyeGazeOffset(
  rect: AvatarRect,
  pointer: Point2D,
  maxOffsetX = 3.2,
  maxOffsetY = 1.9,
): Point2D {
  const centerX = rect.left + rect.width / 2;
  const centerY = rect.top + rect.height / 2;
  const dx = pointer.x - centerX;
  const dy = pointer.y - centerY;
  const distance = Math.hypot(dx, dy);
  if (distance < 1) {
    return { x: 0, y: 0 };
  }
  // Soft saturation curve so nearby cursor movement feels responsive while
  // distant pointers smoothly clamp to maxOffset.
  const radius = Math.max(rect.width * 3.5, 160);
  const strength = Math.min(1, distance / radius);
  const nx = dx / distance;
  const ny = dy / distance;
  return {
    x: Number((nx * strength * maxOffsetX).toFixed(2)),
    y: Number((ny * strength * maxOffsetY).toFixed(2)),
  };
}

/**
 * Deterministic initial blink delay (ms) so multiple bots on screen blink
 * naturally out of sync with one another.
 */
export function blinkInitialDelayMs(name: string): number {
  const hash = fnv1a32Domain("blink:", name.trim().toLowerCase());
  return 1600 + (hash % 2800);
}

/**
 * Deterministic next blink interval (ms) between 3.2s and 5.6s.
 */
export function blinkIntervalMs(name: string, cycle: number): number {
  const hash = fnv1a32Domain("blink-step:", `${name.trim().toLowerCase()}:${cycle}`);
  return 3200 + (hash % 2400);
}

type PointerListener = (point: Point2D | null) => void;

const pointerListeners = new Set<PointerListener>();
let pointerListening = false;
let latestPointer: Point2D | null = null;
let pointerRaf: number | null = null;

function flushPointer() {
  pointerRaf = null;
  for (const listener of pointerListeners) {
    listener(latestPointer);
  }
}

function handleWindowPointerMove(event: PointerEvent) {
  latestPointer = { x: event.clientX, y: event.clientY };
  if (pointerRaf === null && typeof window !== "undefined") {
    pointerRaf = window.requestAnimationFrame(flushPointer);
  }
}

function handleWindowPointerLeave() {
  latestPointer = null;
  if (pointerRaf === null && typeof window !== "undefined") {
    pointerRaf = window.requestAnimationFrame(flushPointer);
  }
}

/**
 * Subscribes to a single shared passive `pointermove` listener across all
 * mounted `BotAvatar` instances.
 */
export function subscribeSharedPointer(listener: PointerListener): () => void {
  if (typeof window === "undefined") {
    return () => {};
  }
  pointerListeners.add(listener);
  if (!pointerListening) {
    window.addEventListener("pointermove", handleWindowPointerMove, {
      passive: true,
    });
    window.addEventListener("pointerleave", handleWindowPointerLeave, {
      passive: true,
    });
    window.addEventListener("blur", handleWindowPointerLeave);
    pointerListening = true;
  }
  return () => {
    pointerListeners.delete(listener);
    if (pointerListeners.size === 0 && pointerListening) {
      window.removeEventListener("pointermove", handleWindowPointerMove);
      window.removeEventListener("pointerleave", handleWindowPointerLeave);
      window.removeEventListener("blur", handleWindowPointerLeave);
      if (pointerRaf !== null) {
        window.cancelAnimationFrame(pointerRaf);
        pointerRaf = null;
      }
      pointerListening = false;
      latestPointer = null;
    }
  };
}
