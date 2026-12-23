import type { DriverInfo, TeamAgent } from "../types";
import { agentGradient, agentRoleLabel } from "./agents.ts";

export type BotTemplateId = "notes" | "travel" | "research" | "code";
export type BotAppId = "mail" | "calendar" | "web" | "notes" | "files";

export interface BotTemplate {
  id: BotTemplateId;
  defaultName: string;
  everydayRole: string;
  tagline: string;
  mission: string;
  role: string;
  apps: BotAppId[];
  gradient: string;
}

export interface BotAppDefinition {
  id: BotAppId;
  label: string;
}

export interface DriverSubscription {
  kind: string;
  label: string;
  active: boolean;
  statusText?: string;
  resetAt?: string;
}

export interface CreateBotInput {
  templateId: BotTemplateId;
  name: string;
  mission: string;
  driver: string;
}

export interface AgentProfilePatch {
  description?: string;
  driver?: string;
  model?: string | null;
  allowed_tools?: string[];
  role?: string;
  memory_scope?: string;
}

export const BOT_TEMPLATES: BotTemplate[] = [
  {
    id: "notes",
    defaultName: "Maya",
    everydayRole: "Notes & Réunions",
    tagline: "Résume et range tes idées",
    mission:
      "Transforme mes notes et comptes rendus en synthèses claires, et range-les soigneusement.",
    role: "synthesis",
    apps: ["notes", "files"],
    gradient: "linear-gradient(135deg, #ec4899, #db2777)",
  },
  {
    id: "travel",
    defaultName: "Léo",
    everydayRole: "Voyages & Admin",
    tagline: "Compare et prépare tes trajets",
    mission:
      "Compare les options de voyage et prépare mes démarches administratives avec des récapitulatifs simples.",
    role: "ops",
    apps: ["mail", "calendar", "web"],
    gradient: "linear-gradient(135deg, #14b8a6, #0d9488)",
  },
  {
    id: "research",
    defaultName: "Nora",
    everydayRole: "Recherche Web",
    tagline: "Réponses fiables sans pub",
    mission:
      "Cherche des sources fiables sur le web et résume l'essentiel sans publicité ni bruit.",
    role: "research",
    apps: ["web", "notes"],
    gradient: "linear-gradient(135deg, #6366f1, #4f46e5)",
  },
  {
    id: "code",
    defaultName: "Atlas",
    everydayRole: "Assistant Code",
    tagline: "Projets Git en sécurité",
    mission:
      "M'aide sur mes projets de code dans un espace isolé et ne fusionne rien sans mon accord.",
    role: "dev",
    apps: ["files"],
    gradient: "linear-gradient(135deg, #34d399, #059669)",
  },
];

export const BOT_APPS: BotAppDefinition[] = [
  { id: "mail", label: "Mail" },
  { id: "calendar", label: "Calendrier" },
  { id: "web", label: "Web" },
  { id: "notes", label: "Notes" },
  { id: "files", label: "Fichiers" },
];

const APP_TOKENS: Record<BotAppId, string[]> = {
  mail: ["mail", "http_fetch"],
  calendar: ["calendar", "http_fetch"],
  web: ["web", "http_fetch"],
  notes: ["notes", "read_file", "search_text"],
  files: ["files", "read_file", "list_files", "search_text"],
};

const CAPABILITY_TOKENS = new Set<string>(["mail", "calendar", "web", "notes", "files"]);
const KNOWN_TOKENS = new Set<string>([
  ...CAPABILITY_TOKENS,
  "http_fetch",
  "read_file",
  "write_file",
  "edit_file",
  "list_files",
  "search_text",
  "run_shell",
]);

const DRIVER_LABELS: Record<string, string> = {
  claude: "Claude Max",
  codex: "ChatGPT (Codex)",
  agy: "Gemini",
  opencode: "opencode Go",
  api: "API (optionnel)",
};

export function getBotTemplate(id: string): BotTemplate | undefined {
  return BOT_TEMPLATES.find((template) => template.id === id);
}

export const MAX_BOT_DESCRIPTION_BYTES = 512;

export function normalizeAgentDescriptionText(raw: string): string {
  return raw.replace(/[\s\u0000-\u001f\u007f-\u009f]+/g, " ").trim();
}

export function sanitizeAgentDescription(
  raw: string,
  maxBytes = MAX_BOT_DESCRIPTION_BYTES,
): string {
  return truncateUtf8(normalizeAgentDescriptionText(raw), maxBytes).trim();
}

export function truncateUtf8(input: string, maxBytes: number): string {
  let output = "";
  let used = 0;
  const encoder = new TextEncoder();
  for (const char of input) {
    const size = encoder.encode(char).length;
    if (used + size > maxBytes) break;
    output += char;
    used += size;
  }
  return output;
}

export function utf8ByteLength(input: string): number {
  return new TextEncoder().encode(input).length;
}

export function sanitizeBotName(raw: string, fallback: string): string {
  const cleaned = raw
    .replace(/[/\\]/g, " ")
    .replace(/[\s\u0000-\u001f\u007f-\u009f]+/g, " ")
    .trim()
    .replace(/^[\s.]+/, "")
    .trim();
  const base = cleaned || fallback;
  return truncateUtf8(base, 64).trim() || fallback;
}

export function uniqueBotName(
  raw: string,
  fallback: string,
  existingNames: string[],
): string {
  const base = sanitizeBotName(raw, fallback);
  const taken = new Set(existingNames.map((name) => name.toLowerCase()));
  if (!taken.has(base.toLowerCase())) return base;
  let suffix = 2;
  while (taken.has(`${base} ${suffix}`.toLowerCase())) {
    suffix += 1;
  }
  return `${base} ${suffix}`;
}

export function slugifyBotName(name: string): string {
  const slug = name
    .normalize("NFD")
    .replace(/[\u0300-\u036f]/g, "")
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 48);
  return slug || "bot";
}

export function appsFromAllowedTools(tools?: string[]): BotAppId[] {
  const normalized = new Set(
    (tools ?? []).map((tool) => tool.trim().toLowerCase()).filter(Boolean),
  );
  const hasCapabilityTokens = BOT_APPS.some((app) => normalized.has(app.id));
  if (hasCapabilityTokens) {
    return BOT_APPS.filter((app) => normalized.has(app.id)).map((app) => app.id);
  }
  const inferred: BotAppId[] = [];
  if (normalized.has("http_fetch")) inferred.push("web");
  if (normalized.has("read_file") || normalized.has("search_text")) {
    inferred.push("notes");
  }
  if (normalized.has("list_files")) inferred.push("files");
  return inferred;
}

export function allowedToolsForApps(
  apps: BotAppId[],
  existingTools?: string[],
): string[] {
  const selected = new Set(apps);
  const output = new Set<string>();
  for (const tool of existingTools ?? []) {
    const trimmed = tool.trim();
    if (trimmed && !KNOWN_TOKENS.has(trimmed.toLowerCase())) {
      output.add(trimmed);
    }
  }
  for (const app of BOT_APPS) {
    if (!selected.has(app.id)) continue;
    for (const token of APP_TOKENS[app.id]) {
      output.add(token);
    }
  }
  return Array.from(output).slice(0, 32);
}

function driverKind(driver: DriverInfo, index: number): string {
  const raw = driver.kind || driver.id || driver.name || "";
  const cleaned = raw.trim().toLowerCase();
  return cleaned || `driver-${index + 1}`;
}

function driverInfoIsActive(driver: DriverInfo): boolean {
  if (typeof driver.authenticated === "boolean") return driver.authenticated;
  if (typeof driver.available === "boolean") return driver.available;
  return Boolean(driver.detected || driver.configured);
}

function driverDisplayLabel(driver: DriverInfo, kind: string): string {
  const explicit = (driver.label || driver.name || "").trim();
  if (explicit) return explicit;
  return DRIVER_LABELS[kind] ?? kind.charAt(0).toUpperCase() + kind.slice(1);
}

export function normalizeDrivers(drivers: DriverInfo[]): DriverSubscription[] {
  const seen = new Set<string>();
  const subscriptions: DriverSubscription[] = [];
  drivers.forEach((driver, index) => {
    const kind = driverKind(driver, index);
    if (seen.has(kind)) return;
    seen.add(kind);
    const quota = driver.quota;
    const remainingPercent =
      quota && typeof quota.remaining_percent === "number"
        ? quota.remaining_percent
        : null;
    const statusText =
      driver.quota_summary ||
      driver.status ||
      driver.detail ||
      (remainingPercent != null
        ? `${Math.round(remainingPercent)} % restants`
        : undefined);
    subscriptions.push({
      kind,
      label: driverDisplayLabel(driver, kind),
      active: driverInfoIsActive(driver),
      statusText,
      resetAt: driver.reset_at,
    });
  });
  return subscriptions;
}

export function cliSubscriptions(drivers: DriverInfo[]): DriverSubscription[] {
  return normalizeDrivers(drivers).filter((driver) => driver.kind !== "api");
}

export function driverLabelForKind(kind: string, drivers: DriverInfo[]): string {
  const normalized = kind.trim().toLowerCase();
  const fromList = normalizeDrivers(drivers).find(
    (driver) => driver.kind === normalized,
  );
  if (fromList) return fromList.label;
  return (
    DRIVER_LABELS[normalized] ??
    (normalized ? normalized.charAt(0).toUpperCase() + normalized.slice(1) : "Assistant")
  );
}

export function isDriverActive(kind: string | undefined, drivers: DriverInfo[]): boolean {
  if (!kind) return false;
  const normalized = kind.trim().toLowerCase();
  return normalizeDrivers(drivers).some(
    (driver) => driver.kind === normalized && driver.active,
  );
}

export function templateIdFromAgent(
  agent: Pick<TeamAgent, "memory_scope">,
): BotTemplateId | null {
  const scope = (agent.memory_scope ?? "").trim().toLowerCase();
  if (!scope) return null;
  for (const template of BOT_TEMPLATES) {
    if (scope === template.id || scope.startsWith(`${template.id}-`)) {
      return template.id;
    }
  }
  return null;
}

export function botEverydayRole(agent: Pick<TeamAgent, "memory_scope" | "role">): string {
  const template = BOT_TEMPLATES.find((item) => item.id === templateIdFromAgent(agent));
  if (template) return template.everydayRole;
  return agentRoleLabel(agent.role);
}

export function botGradient(agent: Pick<TeamAgent, "memory_scope" | "name">): string {
  const template = BOT_TEMPLATES.find((item) => item.id === templateIdFromAgent(agent));
  return template?.gradient ?? agentGradient(agent.name);
}

export function buildBotProfilePayload(
  input: CreateBotInput,
  agentName: string,
): Record<string, unknown> {
  const template = getBotTemplate(input.templateId) ?? BOT_TEMPLATES[0];
  const missionSource = input.mission.trim() || template.mission;
  const mission = sanitizeAgentDescription(missionSource);
  const slug = slugifyBotName(agentName);
  const driver = input.driver.trim().toLowerCase() || "opencode";
  const payload: Record<string, unknown> = {
    name: agentName,
    role: template.role,
    driver,
    memory_scope: `${template.id}-${slug}`,
    allowed_tools: allowedToolsForApps(template.apps),
  };
  if (mission) payload.description = mission;
  return payload;
}

export function buildAgentUpdatePayload(
  agent: TeamAgent,
  patch: AgentProfilePatch,
): Record<string, unknown> {
  const payload: Record<string, unknown> = {
    name: agent.name,
    role: patch.role ?? agent.role ?? "generalist",
    driver: patch.driver ?? agent.driver ?? "opencode",
    allowed_tools: patch.allowed_tools ?? agent.allowed_tools ?? [],
  };

  const description = sanitizeAgentDescription(
    patch.description ?? agent.description ?? "",
  );
  if (description) {
    payload.description = description;
  }

  const memoryScope = patch.memory_scope ?? agent.memory_scope;
  if (memoryScope && memoryScope.trim()) {
    payload.memory_scope = memoryScope.trim();
  }

  const model = "model" in patch ? patch.model : agent.model;
  if (model && model.trim()) {
    payload.model = model.trim();
  }

  if (typeof agent.quota_budget === "number") {
    payload.quota_budget = agent.quota_budget;
  }
  if (agent.permissions) {
    payload.permissions = agent.permissions;
  }

  return payload;
}
