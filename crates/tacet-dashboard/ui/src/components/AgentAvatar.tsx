import { useEffect, useState } from "react";
import { agentInitials } from "../lib/agents";
import {
  readAgentAvatar,
  subscribeAgentAvatars,
  type AgentAvatarConfig,
} from "../lib/avatars";
import { botGradient } from "../lib/botTemplates";

interface AgentAvatarProps {
  name: string;
  memoryScope?: string;
  size?: "sm" | "md" | "lg";
  className?: string;
}

const SIZE_CLASSES: Record<NonNullable<AgentAvatarProps["size"]>, string> = {
  sm: "h-6 w-6 rounded-[7px] text-[10px]",
  md: "h-8 w-8 rounded-[9px] text-xs",
  lg: "h-12 w-12 rounded-2xl text-base",
};

export function AgentAvatar({
  name,
  memoryScope,
  size = "sm",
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

  if (config?.kind === "color") {
    return (
      <span
        className={base}
        style={{ backgroundColor: config.value }}
        aria-hidden="true"
      >
        {agentInitials(name)}
      </span>
    );
  }

  return (
    <span
      className={base}
      style={{ background: botGradient({ name, memory_scope: memoryScope }) }}
      aria-hidden="true"
    >
      {agentInitials(name)}
    </span>
  );
}
