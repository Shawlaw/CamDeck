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

  /**
   * C16F-R01: the account-token sentences must describe what the code actually does.
   *
   * Startup `main` → `CloudAccountService::restore` → `AccountSession::restore` →
   * `token::load` reads the stored credentials from the OS secret store, exposes the pass
   * token and installs it as the active session; `stream_plan` then hands that token to the
   * local engine's in-memory `xiaomi:` config. The previous copy claimed the app never reads
   * the token, which is false. This test pins the true, checkable claims so a future copy
   * edit cannot quietly reintroduce the falsehood.
   */
  it("describes account-token handling the way the code actually does it", () => {
    for (const locale of ["zh_cn", "en_us"] as const) {
      const hint = translate(locale, "account.signedInHint");
      // The false claim from C16f R1 must never come back.
      expect(hint, locale).not.toMatch(/不读取|never reads/i);
      // Where it lives: only the OS secret manager.
      expect(hint, locale).toMatch(/凭据管理器|secret manager/i);
      // It is never written to a config file, log or URL.
      expect(hint, locale).toMatch(/配置文件|config file/i);
      expect(hint, locale).toMatch(/日志|log/i);
      expect(hint, locale).toMatch(/URL/);
      // It is read at startup to restore the session and sign requests.
      expect(hint, locale).toMatch(/启动|startup/i);
      expect(hint, locale).toMatch(/签名|sign/i);
      // For streaming it is handed only to the local engine process.
      expect(hint, locale).toMatch(/本机引擎|local engine/i);
    }
  });

  it("keeps the live privacy/about/tile sentences checkable against the code", () => {
    for (const locale of ["zh_cn", "en_us"] as const) {
      const privacy = translate(locale, "settings.privacyText");
      expect(privacy, locale).toMatch(/回环|loopback/i);
      expect(privacy, locale).toMatch(/凭据管理器|secret manager/i);
      expect(privacy, locale).toMatch(/第三方|third-party/i);
      // The synthetic-data claim belongs to the mock build only.
      expect(privacy, locale).not.toMatch(/合成|synthetic/i);
      expect(privacy, locale).not.toMatch(/不上传设备画面|uploads no camera video/i);

      const about = translate(locale, "about.forkNotice2");
      expect(about, locale).toMatch(/小米|Xiaomi/i);
      expect(about, locale).toMatch(/凭据管理器|secret manager/i);
      expect(about, locale).not.toMatch(/合成|synthetic/i);

      // ...while both mock notices still disclose the synthetic data.
      expect(translate(locale, "settings.privacyText.mock")).toMatch(/合成|synthetic/i);
      expect(translate(locale, "about.forkNotice2.mock")).toMatch(/合成|synthetic/i);

      // C16f's honest tile failure copy: no diagnosis the engine did not make.
      expect(translate(locale, "grid.tile.error")).not.toMatch(/无法播放|Cannot play/i);
      expect(translate(locale, "grid.tile.errorReason")).not.toMatch(
        /设备状态异常|Device error/i,
      );
    }
  });

  it("labels the account chip count as addressable views, not physical cameras", () => {
    // `state.devices` is the camera-slot list (a dual-lens camera contributes two slots), so
    // the copy says "路画面 / view(s)" rather than claiming a physical camera count.
    expect(translate("zh_cn", "account.deviceCount", { count: 2 })).toBe("2 路画面");
    expect(translate("en_us", "account.deviceCount", { count: 2 })).toBe("2 camera view(s)");
  });
});
