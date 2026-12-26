import { useEffect, useMemo, useRef, useState, type CSSProperties } from "react";
import type {
  BotAvatarShape,
  BotAvatarSpec,
  BotAvatarState,
} from "../types";
import {
  blinkInitialDelayMs,
  blinkIntervalMs,
  botAvatarSpriteUrl,
  computeEyeGazeOffset,
  deriveEyeTokens,
  normalizeBotAvatarState,
  resolveBotAvatarSpec,
  subscribeSharedPointer,
  type Point2D,
} from "../lib/botAvatar";

export interface BotAvatarProps {
  /** Bot name used for deterministic spec fallback and blink phase staggering. */
  name: string;
  /** Optional explicit `BotAvatarSpec` (from Rust backend or local override). */
  spec?: Partial<BotAvatarSpec> | null;
  /** Animation state driven by SSE session events. */
  state?: BotAvatarState;
  /** Rendered square size in pixels or named token. */
  size?: "xs" | "sm" | "md" | "lg" | "xl" | number;
  /** Enables subtle cursor-tracking gaze parallax (defaults to `true`). */
  trackCursor?: boolean;
  /** Optional extra container classes. */
  className?: string;
  /** Optional accessible label (defaults to decorative `aria-hidden`). */
  label?: string;
}

const SIZE_PX: Record<Exclude<NonNullable<BotAvatarProps["size"]>, number>, number> = {
  xs: 20,
  sm: 26,
  md: 34,
  lg: 50,
  xl: 76,
};

interface VisorPlacement {
  /** Visor opening bounding box in percentage of the 256×256 WebP canvas. */
  leftPct: number;
  topPct: number;
  widthPct: number;
  heightPct: number;
  /** Pure CSS LED pill eye dimensions relative to the visor box. */
  eyeWidthPct: number;
  eyeHeightPct: number;
  eyeGapPct: number;
}

/**
 * Per-shape visor placement calibrated to the 5 local neutral-grey WebP sprites
 * in `public/avatars/{squircle,beanie,pebble,dome,capsule}.webp`.
 */
const VISOR_PLACEMENT: Record<BotAvatarShape, VisorPlacement> = {
  squircle: {
    leftPct: 23.0,
    topPct: 39.5,
    widthPct: 54.3,
    heightPct: 20.3,
    eyeWidthPct: 16,
    eyeHeightPct: 58,
    eyeGapPct: 26,
  },
  beanie: {
    leftPct: 30.1,
    topPct: 42.6,
    widthPct: 39.8,
    heightPct: 13.7,
    eyeWidthPct: 17.5,
    eyeHeightPct: 62,
    eyeGapPct: 25,
  },
  pebble: {
    leftPct: 26.6,
    topPct: 30.9,
    widthPct: 46.1,
    heightPct: 18.8,
    eyeWidthPct: 16.5,
    eyeHeightPct: 56,
    eyeGapPct: 26,
  },
  dome: {
    leftPct: 26.6,
    topPct: 31.2,
    widthPct: 46.5,
    heightPct: 18.8,
    eyeWidthPct: 16.5,
    eyeHeightPct: 56,
    eyeGapPct: 26,
  },
  capsule: {
    leftPct: 27.0,
    topPct: 30.9,
    widthPct: 45.7,
    heightPct: 18.8,
    eyeWidthPct: 16.5,
    eyeHeightPct: 56,
    eyeGapPct: 26,
  },
};

function prefersReducedMotion(): boolean {
  if (typeof window === "undefined" || !window.matchMedia) return false;
  return window.matchMedia("(prefers-reduced-motion: reduce)").matches;
}

/**
 * 2.5D ribbed merino-wool bot avatar powered by 5 local neutral-grey WebP
 * sprites (`public/avatars/*.webp`), dynamic yarn tinting via
 * `mix-blend-mode: multiply` + `mask-image` (strict-CSP compatible, zero
 * external assets), and pure HTML/CSS luminous LED pill eyes animated by SSE
 * session state (`idle`, `thinking`, `approval`, `stopped`).
 */
export function BotAvatar({
  name,
  spec,
  state = "idle",
  size = "md",
  trackCursor = true,
  className = "",
  label,
}: BotAvatarProps) {
  const rootRef = useRef<HTMLSpanElement | null>(null);
  const [gaze, setGaze] = useState<Point2D>({ x: 0, y: 0 });
  const [blinking, setBlinking] = useState(false);

  const normalizedState = normalizeBotAvatarState(state);
  const resolved = useMemo(
    () => resolveBotAvatarSpec(name, spec),
    [name, spec],
  );
  const spriteUrl = botAvatarSpriteUrl(resolved.shape);
  const visor = VISOR_PLACEMENT[resolved.shape];

  const eyeColor =
    normalizedState === "approval"
      ? "#ffbe55"
      : normalizedState === "stopped"
        ? "#64748b"
        : resolved.eye_color;
  const eye = useMemo(() => deriveEyeTokens(eyeColor), [eyeColor]);

  const pixelSize = typeof size === "number" ? size : SIZE_PX[size];

  // Shared passive pointer tracking for subtle eye parallax inside the visor.
  useEffect(() => {
    if (!trackCursor || normalizedState === "stopped" || prefersReducedMotion()) {
      setGaze({ x: 0, y: 0 });
      return;
    }
    return subscribeSharedPointer((pointer) => {
      if (!pointer || !rootRef.current) {
        setGaze({ x: 0, y: 0 });
        return;
      }
      const rect = rootRef.current.getBoundingClientRect();
      if (rect.width === 0 || rect.height === 0) return;
      const next = computeEyeGazeOffset(rect, pointer, 11, 13);
      setGaze((prev) =>
        Math.abs(prev.x - next.x) < 0.2 && Math.abs(prev.y - next.y) < 0.2
          ? prev
          : next,
      );
    });
  }, [trackCursor, normalizedState]);

  // Organic periodic blinking with deterministic per-bot phase staggering.
  useEffect(() => {
    if (normalizedState === "stopped" || prefersReducedMotion()) {
      setBlinking(false);
      return;
    }
    let cancelled = false;
    let cycle = 0;
    let waitTimer: ReturnType<typeof setTimeout> | null = null;
    let closeTimer: ReturnType<typeof setTimeout> | null = null;

    const scheduleNext = (delay: number) => {
      waitTimer = setTimeout(() => {
        if (cancelled) return;
        setBlinking(true);
        closeTimer = setTimeout(() => {
          if (cancelled) return;
          setBlinking(false);
          cycle += 1;
          scheduleNext(blinkIntervalMs(name, cycle));
        }, 145);
      }, delay);
    };

    scheduleNext(blinkInitialDelayMs(name));

    return () => {
      cancelled = true;
      if (waitTimer !== null) clearTimeout(waitTimer);
      if (closeTimer !== null) clearTimeout(closeTimer);
    };
  }, [name, normalizedState]);

  const stateClass =
    normalizedState === "thinking"
      ? "tacet-bot-avatar--thinking"
      : normalizedState === "approval"
        ? "tacet-bot-avatar--approval"
        : normalizedState === "stopped"
          ? "tacet-bot-avatar--stopped"
          : "tacet-bot-avatar--idle";

  const eyeScaleY = normalizedState === "stopped" ? 0.16 : blinking ? 0.1 : 1;
  const glowRadius = Math.max(3, Math.round(pixelSize * 0.14));
  const innerRadius = Math.max(1.5, Math.round(pixelSize * 0.05));

  const tintStyle: CSSProperties = {
    backgroundColor: resolved.yarn_color,
    mixBlendMode: "multiply",
    maskImage: `url(${spriteUrl})`,
    WebkitMaskImage: `url(${spriteUrl})`,
    maskSize: "contain",
    WebkitMaskSize: "contain",
    maskRepeat: "no-repeat",
    WebkitMaskRepeat: "no-repeat",
    maskPosition: "center",
    WebkitMaskPosition: "center",
  };

  const eyeStyle: CSSProperties = {
    width: "100%",
    height: `${visor.eyeHeightPct}%`,
    background:
      normalizedState === "stopped"
        ? eye.base
        : `radial-gradient(ellipse at 50% 42%, ${eye.core} 0%, ${eye.base} 66%, ${eye.base} 100%)`,
    boxShadow:
      normalizedState === "stopped"
        ? "none"
        : `0 0 ${innerRadius}px ${eye.core}, 0 0 ${glowRadius}px ${eye.glow}, 0 0 ${glowRadius * 2}px ${eye.halo}`,
    opacity: normalizedState === "stopped" ? 0.38 : 1,
    transform: `scaleY(${eyeScaleY})`,
  };

  return (
    <span
      ref={rootRef}
      data-bot-avatar-shape={resolved.shape}
      data-bot-avatar-state={normalizedState}
      role={label ? "img" : undefined}
      aria-label={label}
      aria-hidden={label ? undefined : true}
      className={`tacet-bot-avatar ${stateClass} relative inline-block shrink-0 select-none ${className}`}
      style={{ width: pixelSize, height: pixelSize }}
    >
      <span className="tacet-bot-avatar__body relative block h-full w-full">
        {/* Local neutral-grey merino WebP sprite with empty dark acoustic visor */}
        <img
          src={spriteUrl}
          alt=""
          draggable={false}
          decoding="async"
          className="tacet-bot-avatar__sprite pointer-events-none block h-full w-full object-contain"
        />

        {/* Dynamic yarn tint masked cleanly to the WebP alpha silhouette */}
        <span
          aria-hidden="true"
          className="tacet-bot-avatar__tint pointer-events-none absolute inset-0"
          style={tintStyle}
        />

        {/* Pure HTML/CSS luminous LED pill eyes inside the recessed visor */}
        <span
          aria-hidden="true"
          className="tacet-bot-avatar__visor pointer-events-none absolute overflow-hidden rounded-full"
          style={{
            left: `${visor.leftPct}%`,
            top: `${visor.topPct}%`,
            width: `${visor.widthPct}%`,
            height: `${visor.heightPct}%`,
          }}
        >
          <span
            className="tacet-bot-avatar__gaze flex h-full w-full items-center justify-center"
            style={{
              gap: `${visor.eyeGapPct}%`,
              transform: `translate3d(${gaze.x}%, ${gaze.y}%, 0)`,
            }}
          >
            <span
              className="tacet-bot-avatar__eye-slot tacet-bot-avatar__eye-slot--left"
              style={{ width: `${visor.eyeWidthPct}%` }}
            >
              <span className="tacet-bot-avatar__eye" style={eyeStyle} />
            </span>
            <span
              className="tacet-bot-avatar__eye-slot tacet-bot-avatar__eye-slot--right"
              style={{ width: `${visor.eyeWidthPct}%` }}
            >
              <span className="tacet-bot-avatar__eye" style={eyeStyle} />
            </span>
          </span>
        </span>
      </span>
    </span>
  );
}
