import { describe, expect, it } from "vitest";
import {
  DEFAULT_ACCENT,
  deriveAccentVars,
  normalizeAccent,
} from "./accentColor";

describe("accent color", () => {
  it("defaults to the built-in cyan and rejects malformed input", () => {
    expect(normalizeAccent(undefined)).toBe("");
    expect(normalizeAccent("#0D9488")).toBe(DEFAULT_ACCENT);
    expect(normalizeAccent("red")).toBe("");
    expect(deriveAccentVars("red")).toBeNull();
  });

  it("derives hover and muted variables from the accent", () => {
    const vars = deriveAccentVars("#ff8000");
    expect(vars).toEqual({
      accent: "#ff8000",
      accentRgb: "255 128 0",
      accentHover: "#cc6600",
      accentMuted: "rgba(255, 128, 0, 0.15)",
    });
  });

  it("returns the built-in cyan for the default accent", () => {
    expect(deriveAccentVars(DEFAULT_ACCENT)?.accentRgb).toBe("13 148 136");
  });
});
