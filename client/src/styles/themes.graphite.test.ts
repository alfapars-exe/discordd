import { afterEach, describe, expect, it, vi } from "vitest";

afterEach(() => { vi.unstubAllEnvs(); vi.resetModules(); });

describe("Graphite theme", () => {
  it("is registered but offered only in redesign builds", async () => {
    vi.stubEnv("VITE_UI_REDESIGN", "");
    const off = await import("./themes");
    expect(off.THEMES.graphite.nameKey).toBe("themeGraphite");
    expect(off.THEME_ORDER).not.toContain("graphite");
    expect(off.DEFAULT_THEME).toBe("midnight");
    vi.resetModules();
    vi.stubEnv("VITE_UI_REDESIGN", "true");
    const on = await import("./themes");
    expect(on.THEME_ORDER[on.THEME_ORDER.length - 1]).toBe("graphite");
    expect(on.DEFAULT_THEME).toBe("midnight");
  });

  it("sets dark on-accent text and resets it when another theme is applied", async () => {
    vi.useFakeTimers();
    const { applyTheme } = await import("./themes");
    const root = document.documentElement;
    applyTheme("graphite");
    expect(root.style.getPropertyValue("--on-primary")).toBe("#08110e");
    expect(root.style.getPropertyValue("--primary")).toBe("#2ec4a0");
    applyTheme("ocean");
    expect(root.style.getPropertyValue("--on-primary")).toBe("#ffffff");
    vi.runAllTimers();
    vi.useRealTimers();
  });
});

describe("Default theme in redesign builds", () => {
  it("uses the draft palette only when the redesign flag is set", async () => {
    vi.stubEnv("VITE_UI_REDESIGN", "");
    const off = await import("./themes");
    expect(off.THEMES.midnight.colors["--primary"]).toBe("#5865F2");
    expect(off.THEMES.midnight.colors["--bg-2"]).toBe("#202024");
    vi.resetModules();
    vi.stubEnv("VITE_UI_REDESIGN", "true");
    const on = await import("./themes");
    expect(on.THEMES.midnight.colors["--primary"]).toBe("#3b82f6");
    expect(on.THEMES.midnight.colors["--t2"]).toBe("#96979E");
    expect(on.THEMES.midnight.swatches[1]).toBe("#3b82f6");
    expect(on.THEMES.ocean.colors["--primary"]).toBe("#00d0fc");
  });
});
