import { useEffect, useState } from "react";
import {
  readAgentAvatar,
  subscribeAgentAvatars,
  type AgentAvatarConfig,
} from "../lib/avatars";
import type { BotAvatarSpec, BotAvatarState } from "../types";
import { BotAvatar } from "./BotAvatar";

interface AgentAvatarProps {
  name: string;
  memoryScope?: string;
  avatar?: Partial<BotAvatarSpec> | null;
  state?: BotAvatarState;
  size?: "sm" | "md" | "lg";
  trackCursor?: boolean;
  className?: string;
}

const SIZE_CLASSES: Record<NonNullable<AgentAvatarProps["size"]>, string> = {
  sm: "h-[26px] w-[26px] rounded-[7px] text-[10px]",
  md: "h-[34px] w-[34px] rounded-[9px] text-xs",
  lg: "h-[50px] w-[50px] rounded-2xl text-base",
};

export function AgentAvatar({
  name,
  avatar,
  state = "idle",
  size = "sm",
  trackCursor = true,
  className = "",
}: AgentAvatarProps) {
  const [config, setConfig] = useState<AgentAvatarConfig | null>(() =>
    readAgentAvatar(name),
  );

  useEffect(() => {
    setConfig(readAgentAvatar(name));
    return subscribeAgentAvatars(() => {
      setConfig(readAgentAvatar(name));
    });
  }, [name]);

  const base = `grid shrink-0 place-items-center overflow-hidden font-semibold text-white ${SIZE_CLASSES[size]} ${className}`;

  if (config?.kind === "image") {
    return (
      <img
        src={config.value}
        alt={name}
        className={`shrink-0 object-cover ${SIZE_CLASSES[size]} ${className}`}
      />
    );
  }

  if (config?.kind === "emoji") {
    return (
      <span
        className={`${base} border border-border bg-surface-2`}
        aria-hidden="true"
      >
        <span className="leading-none">{config.value}</span>
      </span>
    );
  }

  // A custom color override recolors the merino yarn while keeping the
  // procedural 2.5D silhouette, acoustic visor, eyes, and SSE animations.
  const effectiveSpec: Partial<BotAvatarSpec> | null | undefined =
    config?.kind === "color"
      ? { ...(avatar ?? {}), yarn_color: config.value }
      : avatar;

  return (
    <BotAvatar
      name={name}
      spec={effectiveSpec}
      state={state}
      size={size}
      trackCursor={trackCursor}
      className={className}
    />
  );
}
