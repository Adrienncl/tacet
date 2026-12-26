const UTC_TIMESTAMP_PATTERN =
  /^(\d{4})-(\d{2})-(\d{2}) (\d{2}):(\d{2}):(\d{2}) UTC$/;

const MINUTE_MS = 60_000;
const HOUR_MS = 3_600_000;
const DAY_MS = 86_400_000;

/**
 * Parses the deterministic timestamp labels produced by the HTTP transport
 * (`YYYY-MM-DD HH:MM:SS UTC`) as well as ISO-8601 strings.
 */
export function parseTimestampMs(value: string): number | null {
  const trimmed = value.trim();
  if (!trimmed) return null;
  const match = UTC_TIMESTAMP_PATTERN.exec(trimmed);
  if (match) {
    return Date.UTC(
      Number(match[1]),
      Number(match[2]) - 1,
      Number(match[3]),
      Number(match[4]),
      Number(match[5]),
      Number(match[6]),
    );
  }
  if (/^\d{4}-\d{2}-\d{2}T/.test(trimmed)) {
    const parsed = Date.parse(trimmed);
    return Number.isFinite(parsed) ? parsed : null;
  }
  return null;
}

/**
 * Formats a message timestamp as a short human label for the chat transcript.
 * Unrecognized labels are returned unchanged so custom backend labels remain
 * visible instead of being replaced by an empty value.
 */
export function formatMessageTime(
  timestamp: string | null | undefined,
  nowMs: number = Date.now(),
): string {
  const trimmed = (timestamp ?? "").trim();
  if (!trimmed) return "";
  const parsed = parseTimestampMs(trimmed);
  if (parsed === null) return trimmed;

  const delta = nowMs - parsed;
  if (delta < MINUTE_MS) {
    return "à l'instant";
  }
  if (delta < HOUR_MS) {
    return `il y a ${Math.floor(delta / MINUTE_MS)} min`;
  }
  if (delta < DAY_MS) {
    return `il y a ${Math.floor(delta / HOUR_MS)} h`;
  }

  const date = new Date(parsed);
  const now = new Date(nowMs);
  const day = String(date.getUTCDate()).padStart(2, "0");
  const month = String(date.getUTCMonth() + 1).padStart(2, "0");
  if (date.getUTCFullYear() === now.getUTCFullYear()) {
    return `${day}/${month}`;
  }
  return `${day}/${month}/${date.getUTCFullYear()}`;
}

/**
 * Formats a Unix timestamp (seconds), UTC transport label, or ISO-8601 string
 * in the user's local timezone as `DD/MM/YYYY HH:MM`.
 */
export function formatLocalDateTime(
  value: string | number | null | undefined,
  locale = "fr-FR",
): string {
  let ms: number | null = null;
  if (typeof value === "number") {
    ms = Number.isFinite(value) && value > 0 ? value * 1000 : null;
  } else if (typeof value === "string") {
    const trimmed = value.trim();
    if (!trimmed) return "—";
    if (/^\d+$/.test(trimmed)) {
      const numeric = Number(trimmed);
      ms = Number.isFinite(numeric) && numeric > 0 ? numeric * 1000 : null;
    } else {
      ms = parseTimestampMs(trimmed);
      if (ms === null) return trimmed;
    }
  }
  if (ms === null) return "—";
  const date = new Date(ms);
  if (Number.isNaN(date.getTime())) return "—";
  try {
    return date
      .toLocaleString(locale, {
        day: "2-digit",
        month: "2-digit",
        year: "numeric",
        hour: "2-digit",
        minute: "2-digit",
      })
      .replace(",", "");
  } catch {
    const dd = String(date.getDate()).padStart(2, "0");
    const mm = String(date.getMonth() + 1).padStart(2, "0");
    const yyyy = date.getFullYear();
    const hh = String(date.getHours()).padStart(2, "0");
    const min = String(date.getMinutes()).padStart(2, "0");
    return `${dd}/${mm}/${yyyy} ${hh}:${min}`;
  }
}
