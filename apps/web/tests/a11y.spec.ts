import { readFileSync } from "node:fs";
import { resolve } from "node:path";

import { afterEach, describe, expect, it } from "vitest";

import { focusTile } from "../src/lib/keyboard";
import { createFakeIpc, mountApp, settle } from "./helpers";

afterEach(() => {
  document.body.innerHTML = "";
});

const readAsset = (relative: string): string => readFileSync(resolve(process.cwd(), relative), "utf8");

describe("accessibility and local-only assets", () => {
  it("labels the device rail, the grid and each tile", async () => {
    const { wrapper } = await mountApp();
    expect(wrapper.find('aside[aria-label="设备列表"]').exists()).toBe(true);
    expect(wrapper.find('section[aria-label="摄像头网格"]').exists()).toBe(true);
    expect(wrapper.find('[data-testid="tile-0"]').attributes("aria-label")).toBe("画面 1：Fixture camera A");
    expect(wrapper.find('[data-testid="tile-8"]').attributes("aria-label")).toBe("画面 9：空位");
    wrapper.unmount();
  });

  it("gives every icon-only control an accessible name", async () => {
    const { wrapper } = await mountApp();
    const icons = wrapper.findAll("button.btn--icon");
    expect(icons.length).toBeGreaterThan(0);
    for (const button of icons) {
      const label = button.attributes("aria-label");
      expect(label?.trim().length, button.html()).toBeGreaterThan(0);
    }
    wrapper.unmount();
  });

  it("announces banners and toasts politely", async () => {
    const ipc = createFakeIpc({ engine: { state: "error", reason: "unreachable", port: null } });
    const { wrapper, store } = await mountApp(ipc);
    expect(wrapper.find(".banner-stack").attributes("aria-live")).toBe("polite");
    expect(wrapper.find('[data-testid="banner-engine"]').attributes("role")).toBe("status");
    store.deferredFeature("feature.ptz");
    await settle();
    expect(wrapper.find(".toast-stack").attributes("role")).toBe("status");
    expect(wrapper.find(".toast-stack").attributes("aria-live")).toBe("polite");
    wrapper.unmount();
  });

  it("keeps tiles keyboard-focusable without trapping focus", async () => {
    const { wrapper } = await mountApp();
    expect(focusTile(2)).toBe(true);
    expect(document.activeElement?.getAttribute("data-testid")).toBe("tile-2");
    // Focusable tiles are real focus stops; no negative tabindex anywhere.
    expect(wrapper.findAll('[tabindex="-1"]')).toHaveLength(0);
    wrapper.unmount();
  });

  it("respects prefers-reduced-motion and uses no remote assets", () => {
    const css = readAsset("src/styles/app.css");
    expect(css).toContain("prefers-reduced-motion: reduce");
    expect(css).toContain("focus-visible");
    expect(css).not.toMatch(/@import\s+url\(/);
    expect(css).not.toMatch(/url\(\s*["']?https?:/);
    expect(css).not.toContain("fonts.googleapis.com");
    expect(css).not.toContain("cdn.");

    const html = readAsset("index.html");
    // Remote references are forbidden; the only absolute URL is the inline SVG namespace.
    expect(html).not.toMatch(/(?:src|href)="https?:/);
    // First paint is dark before any stylesheet loads (no white flash in the shell).
    expect(html).toContain("background: #0b0f14");
    // The favicon is a served asset, not a data: URI (frozen CSP has img-src 'self').
    expect(html).toContain('href="/favicon.svg"');
    expect(html).not.toContain("data:");

    const locales = readAsset("src/i18n/locales.ts");
    expect(locales).not.toMatch(/(?:src|href)="https?:/);
  });

  it("keeps the honest-status wording (no official/parity claim) in the UI sources", () => {
    const about = readAsset("src/views/AboutView.vue");
    expect(about).toContain("about.forkNotice");
    expect(about).not.toContain("官方发布");
    expect(about).not.toContain("full parity");

    const locales = readAsset("src/i18n/locales.ts");
    expect(locales).toContain("独立 fork");
    expect(locales).toContain("independent fork");
    expect(locales).toContain("不声明与上游完全一致");

    expect(about).toContain("app.underConstruction");
  });
});
