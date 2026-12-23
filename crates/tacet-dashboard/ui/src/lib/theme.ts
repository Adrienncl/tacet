export type ThemePreference = "auto" | "light" | "dark" | "slate";
export type ResolvedTheme = "light" | "dark" | "slate";

const STORAGE_KEY = "tacet-theme";

export function parseThemePreference(
  raw: string | null | undefined,
): ThemePreference {
  if (raw === "light" || raw === "dark" || raw === "slate" || raw === "auto") {
    return raw;
  }
  return "auto";
}

export function resolveTheme(
  preference: ThemePreference,
  systemPrefersDark: boolean,
): ResolvedTheme {
  if (preference === "light" || preference === "dark" || preference === "slate") {
    return preference;
  }
  return systemPrefersDark ? "dark" : "light";
}

function systemPrefersDark(): boolean {
  if (typeof window !== "undefined" && typeof window.matchMedia === "function") {
    return window.matchMedia("(prefers-color-scheme: dark)").matches;
  }
  return true;
}

export function readStoredTheme(): ThemePreference {
  try {
    if (typeof window === "undefined" || !window.localStorage) return "auto";
    return parseThemePreference(window.localStorage.getItem(STORAGE_KEY));
  } catch {
    return "auto";
  }
}

export function storeTheme(preference: ThemePreference): void {
  try {
    if (typeof window === "undefined" || !window.localStorage) return;
    window.localStorage.setItem(STORAGE_KEY, preference);
  } catch {
    // Storage can be unavailable in private or restricted webviews.
  }
}

export function applyTheme(preference: ThemePreference): ResolvedTheme {
  const resolved = resolveTheme(preference, systemPrefersDark());
  if (typeof document !== "undefined") {
    const root = document.documentElement;
    root.dataset.theme = resolved;
    root.style.colorScheme = resolved === "light" ? "light" : "dark";
    const meta = document.querySelector<HTMLMetaElement>(
      'meta[name="theme-color"]',
    );
    if (meta) {
      meta.content =
        resolved === "slate"
          ? "#18232c"
          : resolved === "dark"
            ? "#141416"
            : "#ffffff";
    }
  }
  return resolved;
}
