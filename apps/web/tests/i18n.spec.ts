import { describe, expect, it } from "vitest";

import { enUS, locales, translate, zhCN, type MessageKey } from "../src/i18n/locales";

const PLACEHOLDER = /\{(\w+)\}/g;

function placeholders(value: string): string[] {
  return [...value.matchAll(PLACEHOLDER)].map((match) => match[1]).sort();
}

describe("i18n", () => {
  it("has exactly the same keys in both locales (no silent fallback)", () => {
    const zhKeys = Object.keys(zhCN).sort();
    const enKeys = Object.keys(enUS).sort();
    expect(enKeys).toEqual(zhKeys);
    expect(zhKeys.length).toBeGreaterThan(100);
  });

  it("has no empty strings and matching placeholders", () => {
    for (const key of Object.keys(zhCN) as MessageKey[]) {
      expect(zhCN[key].trim().length, key).toBeGreaterThan(0);
      expect(enUS[key].trim().length, key).toBeGreaterThan(0);
      expect(placeholders(enUS[key]), key).toEqual(placeholders(zhCN[key]));
    }
  });

  it("defaults to zh-CN and exposes en-US", () => {
    expect(locales.zh_cn).toBe(zhCN);
    expect(locales.en_us).toBe(enUS);
    expect(translate("zh_cn", "nav.live")).toBe("实时");
    expect(translate("en_us", "nav.live")).toBe("Live");
  });

  it("interpolates parameters and leaves unknown placeholders visible", () => {
    expect(translate("zh_cn", "grid.occupancy", { used: 3, total: 9 })).toBe("3/9");
    expect(translate("en_us", "grid.tile.reconnecting", { attempt: 2 })).toBe(
      "Reconnecting (attempt 2)",
    );
    expect(translate("zh_cn", "grid.occupancy", { used: 1 })).toBe("1/{total}");
  });

  it("keeps the fork/parity wording honest in both locales", () => {
    for (const locale of ["zh_cn", "en_us"] as const) {
      const notice = translate(locale, "about.forkNotice");
      expect(notice).toMatch(/independent fork|独立 fork/);
      expect(notice).toMatch(/parity|完全一致/);
      expect(translate(locale, "app.underConstruction")).toMatch(/release|发布/);
    }
  });
});
