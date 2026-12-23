export interface AgentAvatarConfig {
  kind: "emoji" | "image" | "color";
  value: string;
}

const STORAGE_PREFIX = "tacet-agent-avatar:";
const AVATAR_EVENT = "tacet-agent-avatar-change";
export const MAX_AVATAR_IMAGE_BYTES = 128 * 1024;

export const AVATAR_PRESET_COLORS = [
  "#5ec9d6",
  "#0a84ff",
  "#14b8a6",
  "#22c55e",
  "#f59e0b",
  "#f43f5e",
  "#8b5cf6",
  "#64748b",
] as const;

export const AVATAR_PRESET_EMOJIS = [
  "🤖",
  "🧠",
  "✨",
  "🔎",
  "📬",
  "⚡",
  "🛡️",
  "🧭",
] as const;

function storageKey(agentName: string): string {
  return `${STORAGE_PREFIX}${agentName.trim().toLowerCase()}`;
}

export function readAgentAvatar(agentName: string): AgentAvatarConfig | null {
  try {
    if (typeof window === "undefined" || !window.localStorage) return null;
    const raw = window.localStorage.getItem(storageKey(agentName));
    if (!raw) return null;
    const parsed = JSON.parse(raw) as Partial<AgentAvatarConfig>;
    if (
      (parsed.kind === "emoji" ||
        parsed.kind === "image" ||
        parsed.kind === "color") &&
      typeof parsed.value === "string" &&
      parsed.value.length > 0
    ) {
      return { kind: parsed.kind, value: parsed.value };
    }
    return null;
  } catch {
    return null;
  }
}

export function saveAgentAvatar(
  agentName: string,
  config: AgentAvatarConfig,
): boolean {
  try {
    if (typeof window === "undefined" || !window.localStorage) return false;
    window.localStorage.setItem(storageKey(agentName), JSON.stringify(config));
    window.dispatchEvent(
      new CustomEvent(AVATAR_EVENT, { detail: { agentName } }),
    );
    return true;
  } catch {
    return false;
  }
}

export function clearAgentAvatar(agentName: string): void {
  try {
    if (typeof window === "undefined" || !window.localStorage) return;
    window.localStorage.removeItem(storageKey(agentName));
    window.dispatchEvent(
      new CustomEvent(AVATAR_EVENT, { detail: { agentName } }),
    );
  } catch {
    // Storage may be unavailable in restricted contexts.
  }
}

export function subscribeAgentAvatars(
  onChange: () => void,
): () => void {
  if (typeof window === "undefined") return () => {};
  const handler = () => onChange();
  window.addEventListener(AVATAR_EVENT, handler);
  window.addEventListener("storage", handler);
  return () => {
    window.removeEventListener(AVATAR_EVENT, handler);
    window.removeEventListener("storage", handler);
  };
}
