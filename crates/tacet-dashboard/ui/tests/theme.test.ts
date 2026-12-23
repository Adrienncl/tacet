import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { parseThemePreference, resolveTheme } from "../src/lib/theme.ts";

describe("theme preference", () => {
  it("parses persisted values and defaults to auto", () => {
    assert.equal(parseThemePreference("auto"), "auto");
    assert.equal(parseThemePreference("light"), "light");
    assert.equal(parseThemePreference("dark"), "dark");
    assert.equal(parseThemePreference(null), "auto");
    assert.equal(parseThemePreference(undefined), "auto");
    assert.equal(parseThemePreference("sepia"), "auto");
  });

  it("resolves auto from the system preference while explicit modes win", () => {
    assert.equal(resolveTheme("auto", true), "dark");
    assert.equal(resolveTheme("auto", false), "light");
    assert.equal(resolveTheme("light", true), "light");
    assert.equal(resolveTheme("dark", false), "dark");
  });
});
