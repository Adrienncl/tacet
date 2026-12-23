import type {
  ArchiveSearchMatch,
  HandoffView,
  MemoryEntry,
  SessionListItemView,
  SessionSummaryView,
} from "../types";

export type FileLibraryKind = "artifact" | "summary" | "note" | "archive";

export interface FileReference {
  name: string;
  extension: string;
}

export interface FileLibraryItem {
  id: string;
  name: string;
  kind: FileLibraryKind;
  kindLabel: string;
  author: string;
  dateLabel: string;
  dateValue: number;
  sizeLabel: string;
  preview: string;
  sourceLabel: string;
  sessionId?: string;
}

const FILE_EXTENSIONS =
  "md|markdown|txt|csv|json|pdf|docx?|xlsx?|pptx?|zip|tar|gz|png|jpe?g|svg|html?|tsx?|jsx?|rs|py|toml|ya?ml|log";

const FILE_REFERENCE_RE = new RegExp(
  `([A-Za-z0-9\\u00C0-\\u017F][A-Za-z0-9\\u00C0-\\u017F_.-]{0,80}\\.(?:${FILE_EXTENSIONS}))`,
  "gi",
);

const CATEGORY_LABELS: Record<string, string> = {
  fact: "Préférence",
  rule: "Règle",
  lesson: "Leçon",
};

export function baseName(location: string): string {
  const trimmed = location.trim().replace(/\\/g, "/");
  const parts = trimmed.split("/").filter(Boolean);
  return parts.length > 0 ? parts[parts.length - 1] : "";
}

export function extractFileReferences(content: string): FileReference[] {
  const withoutCodeFences = content.replace(/```[\s\S]*?```/g, " ");
  const seen = new Set<string>();
  const references: FileReference[] = [];
  for (const match of withoutCodeFences.matchAll(FILE_REFERENCE_RE)) {
    const raw = match[1];
    if (!raw) continue;
    const name = baseName(raw);
    const key = name.toLowerCase();
    if (!name || seen.has(key)) continue;
    const dot = name.lastIndexOf(".");
    const extension = dot >= 0 ? name.slice(dot + 1).toLowerCase() : "";
    seen.add(key);
    references.push({ name, extension });
  }
  return references;
}

export function byteLength(text: string): number {
  return new TextEncoder().encode(text).length;
}

export function formatFileSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 o";
  if (bytes < 1024) return `${Math.round(bytes)} o`;
  const ko = bytes / 1024;
  if (ko < 1024) {
    return `${ko >= 10 ? Math.round(ko) : ko.toFixed(1).replace(".", ",")} ko`;
  }
  const mo = ko / 1024;
  return `${mo.toFixed(1).replace(".", ",")} Mo`;
}

export function slugify(value: string): string {
  const normalized = value
    .normalize("NFD")
    .replace(/[\u0300-\u036f]/g, "")
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "");
  return normalized || "fichier";
}

export function formatDateLabel(unixSeconds?: number): string {
  if (typeof unixSeconds !== "number" || !Number.isFinite(unixSeconds) || unixSeconds <= 0) {
    return "—";
  }
  const date = new Date(unixSeconds * 1000);
  if (Number.isNaN(date.getTime())) return "—";
  const yyyy = date.getUTCFullYear();
  const mm = String(date.getUTCMonth() + 1).padStart(2, "0");
  const dd = String(date.getUTCDate()).padStart(2, "0");
  const hh = String(date.getUTCHours()).padStart(2, "0");
  const min = String(date.getUTCMinutes()).padStart(2, "0");
  return `${yyyy}-${mm}-${dd} ${hh}:${min} UTC`;
}

function parseFormattedDate(label: string): number {
  const normalized = label.trim().replace(/ UTC$/, "Z").replace(" ", "T");
  const parsed = Date.parse(normalized);
  return Number.isNaN(parsed) ? 0 : Math.floor(parsed / 1000);
}

export interface FileLibraryInput {
  sessions: SessionListItemView[];
  summaries: SessionSummaryView[];
  handoffs: HandoffView[];
  archiveMatches: ArchiveSearchMatch[];
  memoryEntries: MemoryEntry[];
}

export function buildFileLibrary(input: FileLibraryInput): FileLibraryItem[] {
  const { sessions, summaries, handoffs, archiveMatches, memoryEntries } = input;
  const sessionsById = new Map(sessions.map((session) => [session.id, session]));
  const items: FileLibraryItem[] = [];

  for (const handoff of handoffs) {
    const artifacts = Array.isArray(handoff.artifacts) ? handoff.artifacts : [];
    if (artifacts.length === 0 && handoff.report) {
      const preview = handoff.report;
      items.push({
        id: `handoff-report-${handoff.id}`,
        name: `compte-rendu-${slugify(handoff.from_agent)}-${handoff.id}.md`,
        kind: "artifact",
        kindLabel: "Compte-rendu",
        author: handoff.from_agent || "Tacet",
        dateLabel: formatDateLabel(handoff.created_at),
        dateValue: handoff.created_at ?? 0,
        sizeLabel: formatFileSize(byteLength(preview)),
        preview,
        sourceLabel: `Relais @${handoff.from_agent} → @${handoff.to_agent}`,
        sessionId: handoff.session_id,
      });
    }
    artifacts.forEach((artifact, index) => {
      const preview =
        artifact.summary || handoff.report || handoff.summary || "(Aucun aperçu disponible)";
      const name =
        baseName(artifact.location) ||
        `${slugify(artifact.kind || "artefact")}-${handoff.id}-${index + 1}.txt`;
      items.push({
        id: `handoff-${handoff.id}-artifact-${index}`,
        name,
        kind: "artifact",
        kindLabel: artifact.kind ? `Artefact · ${artifact.kind}` : "Artefact",
        author: handoff.from_agent || "Tacet",
        dateLabel: formatDateLabel(handoff.created_at),
        dateValue: handoff.created_at ?? 0,
        sizeLabel: formatFileSize(byteLength(preview)),
        preview,
        sourceLabel: `Relais @${handoff.from_agent} → @${handoff.to_agent}`,
        sessionId: handoff.session_id,
      });
    });
  }

  for (const summary of summaries) {
    const session = sessionsById.get(summary.session_id);
    const preview = summary.text || "(Résumé vide)";
    const dateValue = session ? parseFormattedDate(session.updated_at) : 0;
    items.push({
      id: `summary-${summary.session_id}`,
      name: `resume-${slugify(summary.session_id)}.md`,
      kind: "summary",
      kindLabel: "Résumé de session",
      author: "Tacet",
      dateLabel: session?.updated_at ?? "—",
      dateValue,
      sizeLabel: formatFileSize(byteLength(preview)),
      preview,
      sourceLabel: `${summary.message_count ?? 0} message(s) · session ${summary.session_id}`,
      sessionId: summary.session_id,
    });
  }

  for (const entry of memoryEntries) {
    const preview = entry.content;
    const dateValue = entry.updated_at ?? entry.created_at ?? 0;
    items.push({
      id: `note-${entry.id}`,
      name: `note-${slugify(entry.category)}-${entry.id}.md`,
      kind: "note",
      kindLabel: CATEGORY_LABELS[entry.category] ?? "Note",
      author: entry.source || "Tacet",
      dateLabel: formatDateLabel(dateValue),
      dateValue,
      sizeLabel: formatFileSize(byteLength(preview)),
      preview,
      sourceLabel: CATEGORY_LABELS[entry.category] ?? entry.category,
    });
  }

  archiveMatches.forEach((match, index) => {
    const preview = match.snippet || "(Extrait vide)";
    items.push({
      id: `archive-${match.session_id}-${match.turn_index}-${index}`,
      name: `archive-${slugify(match.session_id)}-tour-${match.turn_index}.txt`,
      kind: "archive",
      kindLabel: "Archive d'outil",
      author: `Session ${match.session_id}`,
      dateLabel: formatDateLabel(match.created_at),
      dateValue: match.created_at ?? 0,
      sizeLabel: formatFileSize(byteLength(preview)),
      preview,
      sourceLabel: `Tour #${match.turn_index}`,
      sessionId: match.session_id,
    });
  });

  return items.sort((left, right) => {
    if (right.dateValue !== left.dateValue) {
      return right.dateValue - left.dateValue;
    }
    return left.name.localeCompare(right.name, "fr");
  });
}

export function filterFileItems(
  items: FileLibraryItem[],
  query: string,
  kind: FileLibraryKind | "all",
): FileLibraryItem[] {
  const needle = query.trim().toLowerCase();
  return items.filter((item) => {
    if (kind !== "all" && item.kind !== kind) return false;
    if (!needle) return true;
    return (
      item.name.toLowerCase().includes(needle) ||
      item.author.toLowerCase().includes(needle) ||
      item.kindLabel.toLowerCase().includes(needle) ||
      item.sourceLabel.toLowerCase().includes(needle) ||
      item.preview.toLowerCase().includes(needle)
    );
  });
}

export function downloadTextFile(name: string, content: string): void {
  if (typeof document === "undefined") return;
  const blob = new Blob([content], { type: "text/plain;charset=utf-8" });
  const url = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = url;
  link.download = name;
  document.body.appendChild(link);
  link.click();
  link.remove();
  URL.revokeObjectURL(url);
}
