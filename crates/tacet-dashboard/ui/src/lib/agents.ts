export const AGENT_GRADIENTS = [
  "linear-gradient(135deg, #38bdf8, #2563eb)",
  "linear-gradient(135deg, #fb923c, #ea580c)",
  "linear-gradient(135deg, #a855f7, #6366f1)",
  "linear-gradient(135deg, #14b8a6, #0d9488)",
  "linear-gradient(135deg, #ec4899, #db2777)",
  "linear-gradient(135deg, #34d399, #059669)",
];

const ROLE_LABELS: Record<string, string> = {
  research: "Recherche",
  inbox: "Tri d'inbox",
  monitor: "Veille",
  synthesis: "Synthèse",
  ops: "Opérations",
  generalist: "Généraliste",
  dev: "Développeur",
  reviewer: "Relecteur",
};

export function agentRoleLabel(role?: string): string {
  if (!role) return "Assistant";
  return ROLE_LABELS[role.toLowerCase()] ?? role;
}

export function agentInitials(name: string): string {
  const clean = name.trim();
  if (!clean) return "?";
  const parts = clean.split(/[\s._-]+/).filter(Boolean);
  if (parts.length >= 2) {
    return `${parts[0][0]}${parts[1][0]}`.toUpperCase();
  }
  return clean.slice(0, 2).toUpperCase();
}

export function agentGradient(name: string): string {
  let hash = 0;
  for (let i = 0; i < name.length; i += 1) {
    hash = (hash * 31 + name.charCodeAt(i)) % AGENT_GRADIENTS.length;
  }
  return AGENT_GRADIENTS[Math.abs(hash) % AGENT_GRADIENTS.length];
}
