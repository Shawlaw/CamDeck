/**
 * C18/C19 — tile layout invariant: in **every** grid the picture must not own the tile.
 *
 * The owner's 1-up screenshot showed the header floating on the video's own letterbox band,
 * the toolbar painted over the picture and the camera's burned-in timestamp OSD (and its
 * logo) reaching up into the header row. The cause was geometric, not cosmetic: `.tile` is
 * `position: relative`, and `.tile__video` was `position: absolute; inset: 0` as a **direct
 * child of the tile**, so the picture's containing block was the whole tile — header,
 * toolbar and the tile's unused height included.
 *
 * C18 fixed that for 1-up and single-tile focus only, on the assumption that the multi-camera
 * grids read as a normal overlay. The owner's live 4-up grid disproved it (measured
 * `video.top === head.top`, so the OSD was under the header and the toolbar sat on the
 * picture), so C19 makes the same containment structural in 4/9/16-up and adds a compact
 * chrome tier so the reserved space stays proportionate in a small tile.
 *
 * This is a layout **contract** test (not a pixel snapshot and not a jsdom geometry
 * measurement, which jsdom cannot do): it checks the invariants that make the geometry
 * correct —
 *
 *   1. the video's containing block is a `.tile__stage`, never the `.tile` itself;
 *   2. the stage is a **normal-flow flex row** (`position: relative`, `flex: 1 1 0`) in
 *      every grid, 1-up, focus, 4-up, 9-up and the deferred 16-up included, and no rule may
 *      promote it back to an absolute overlay;
 *   3. the header and toolbar are non-shrinkable rows that consume a per-grid compact tier,
 *      with single-tile focus reset to the 1-up tier;
 *   4. every tile surface (test ids, roles, ARIA names, keyboard stop) still renders.
 *
 * The real-renderer harness (`scripts/ui/c18_tile_layout.mjs`) measures the same invariant
 * in Chromium in every grid at several window sizes; this test is the fast gate.
 *
 * Proven to fail on the C18/C19 base source (`ba3f5a5`): the base stylesheet still makes
 * `.tile__stage` an `absolute; inset: 0` overlay, so assertion 2 fails ("the stage must be a
 * normal-flow row in every grid"), and there is no compact tier, so assertion 3 fails. See
 * `.agent-local/evidence/C19/`.
 */
import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { afterEach, describe, expect, it } from "vitest";

import { mountApp } from "./helpers";

const here = dirname(fileURLToPath(import.meta.url));

/**
 * The stylesheet and the component under test. The environment overrides exist so the C18
 * evidence run can point the same assertions at the pre-fix files and show them failing;
 * normal runs read the real sources.
 */
const stylesheetPath = process.env.C18_APP_CSS ?? resolve(here, "../src/styles/app.css");
const componentPath = process.env.C18_TILE_VUE ?? resolve(here, "../src/components/CameraTile.vue");

type Declarations = Record<string, string>;
interface CssRule {
  /** Raw, comma-separated selector list. */
  selector: string;
  /** Nearest enclosing at-rule prelude (`@media ...`), or null at the top level. */
  condition: string | null;
  declarations: Declarations;
}

function withoutComments(css: string): string {
  return css.replace(/\/\*[\s\S]*?\*\//g, "");
}

function parseDeclarations(body: string): Declarations {
  const declarations: Declarations = {};
  for (const part of body.split(";")) {
    const index = part.indexOf(":");
    if (index < 0) continue;
    const property = part.slice(0, index).trim().toLowerCase();
    const value = part
      .slice(index + 1)
      .trim()
      .replace(/\s+/g, " ")
      .toLowerCase();
    if (property && value) declarations[property] = value;
  }
  return declarations;
}

/**
 * Minimal block parser: enough for this stylesheet (flat rules plus one level of `@media`
 * and `@keyframes`). Rule bodies contain no nested braces in this file, and `@keyframes`
 * frames (`from`/`0%`) are recorded as ordinary rules, which no assertion looks at.
 */
function parseRules(source: string): CssRule[] {
  const css = withoutComments(source);
  const rules: CssRule[] = [];
  const frames: { prelude: string; body: string; isAtRule: boolean }[] = [];
  let pending = "";

  for (const char of css) {
    if (char === "{") {
      const prelude = pending.trim();
      frames.push({ prelude, body: "", isAtRule: prelude.startsWith("@") });
      pending = "";
      continue;
    }
    if (char === "}") {
      const frame = frames.pop();
      if (!frame) continue;
      if (!frame.isAtRule && frame.prelude) {
        const condition = [...frames].reverse().find((entry) => entry.isAtRule)?.prelude ?? null;
        rules.push({
          selector: frame.prelude,
          condition,
          declarations: parseDeclarations(frame.body),
        });
      }
      pending = "";
      continue;
    }
    const top = frames[frames.length - 1];
    if (!top || top.isAtRule) pending += char;
    else top.body += char;
  }
  return rules;
}

const selectorsOf = (rule: CssRule): string[] => rule.selector.split(",").map((part) => part.trim());

/** All declarations that apply to a selector matching `predicate`. */
function declarationsFor(rules: CssRule[], predicate: (selector: string) => boolean): Declarations {
  const merged: Declarations = {};
  for (const rule of rules) {
    if (selectorsOf(rule).some(predicate)) Object.assign(merged, rule.declarations);
  }
  return merged;
}

const isOneUpHead = (selector: string): boolean =>
  selector.includes(".grid--one") && selector.includes(".tile__head");
const isFocusHead = (selector: string): boolean =>
  selector.includes(".grid--focused") && selector.includes(".tile__head");
const isOneUpFoot = (selector: string): boolean =>
  selector.includes(".grid--one") && selector.includes(".tile__foot");
const isFocusFoot = (selector: string): boolean =>
  selector.includes(".grid--focused") && selector.includes(".tile__foot");

function expectNormalFlow(declarations: Declarations, label: string): void {
  expect(
    declarations["position"] ?? "",
    `${label} must stay in normal flow so it reserves its own space`,
  ).not.toMatch(/^(absolute|fixed)$/);
  expect(declarations["inset"], `${label} must not be pinned over the tile`).toBeUndefined();
}

afterEach(() => {
  document.body.innerHTML = "";
});

describe("C18/C19 tile layout invariant (the picture never owns the tile)", () => {
  const css = readFileSync(stylesheetPath, "utf8");
  const component = readFileSync(componentPath, "utf8");
  const rules = parseRules(css);

  it("gives the live picture a dedicated stage instead of the whole tile", async () => {
    // Markup contract (the source guard, independent of the runtime mount).
    const stageIndex = component.indexOf('class="tile__stage"');
    const videoIndex = component.indexOf('class="tile__video"');
    expect(stageIndex, "CameraTile.vue must render a .tile__stage wrapper").toBeGreaterThan(-1);
    expect(videoIndex, "CameraTile.vue must still render the live <video>").toBeGreaterThan(-1);
    expect(
      videoIndex,
      "the <video> must sit inside .tile__stage, not directly inside .tile",
    ).toBeGreaterThan(stageIndex);

    // Rendered-DOM contract: the video's containing block is the stage, and the stage is a
    // sibling *between* the header and the toolbar.
    const { wrapper } = await mountApp();
    const tile = wrapper.find('[data-testid="tile-0"]').element as HTMLElement;
    const video = tile.querySelector('[data-testid="tile-video-0"]') as HTMLElement | null;
    const stage = tile.querySelector('[data-testid="tile-stage-0"]') as HTMLElement | null;
    const head = tile.querySelector(".tile__head") as HTMLElement | null;
    const foot = tile.querySelector(".tile__foot") as HTMLElement | null;
    expect(video, "the live video element must still exist").not.toBeNull();
    expect(stage, "the live video must be wrapped in .tile__stage").not.toBeNull();
    expect(video?.parentElement, "the video must be inside the stage").toBe(stage);
    expect(
      stage?.parentElement,
      "the stage must be the tile's own child (never the video directly)",
    ).toBe(tile);
    expect(
      video?.closest(".tile__stage"),
      "the video's positioned ancestor chain must go through the stage",
    ).toBe(stage);
    // Header, then stage, then body, then toolbar: the stage cannot overlap the chrome.
    const order = [head, stage, foot].map((element) => (element ? [...tile.children].indexOf(element) : -1));
    expect(order[0], "the header must precede the stage").toBeGreaterThanOrEqual(0);
    expect(order[1], "the stage must follow the header").toBeGreaterThan(order[0]);
    expect(order[2], "the toolbar must follow the stage").toBeGreaterThan(order[1]);
    wrapper.unmount();
  });

  it("makes the stage a normal-flow flex row in every grid", () => {
    // The base rule is what every grid inherits: it must put the stage in normal flow.
    const stage = declarationsFor(rules, (selector) => selector === ".tile__stage");
    expect(stage, "the .tile__stage rule is missing: the picture would cover the tile again").not.toEqual(
      {},
    );
    expect(stage["position"], "the stage must establish the video's containing block").toBe(
      "relative",
    );
    expect(stage["inset"], "the stage must not be pinned over the tile").toBe("auto");
    expect(stage["flex"], "the stage must take exactly the chrome-free space").toBe("1 1 0");
    expect(stage["min-height"], "the stage must be allowed to shrink").toBe("0");
    expect(stage["min-width"], "the stage must not widen the tile").toBe("0");

    // No rule — 1-up, focus, 4-up, 9-up or the deferred 16-up — may turn the stage back into
    // an overlay. This is the C19 invariant: one absolute `inset: 0` override in any grid is
    // enough to paint the picture under that grid's chrome again.
    for (const rule of rules) {
      const selectors = selectorsOf(rule).filter((selector) => selector.includes(".tile__stage"));
      if (selectors.length === 0) continue;
      expect(
        rule.declarations["position"] ?? "",
        `a rule makes the stage an overlay again (${selectors.join(", ")})`,
      ).not.toMatch(/^(absolute|fixed)$/);
      expect(
        rule.declarations["inset"] ?? "",
        `a rule pins the stage over the tile again (${selectors.join(", ")})`,
      ).not.toBe("0");
    }
  });

  it("gives the multi-camera grids a compact chrome tier (and focus the 1-up tier)", () => {
    const base = declarationsFor(rules, (selector) => selector === ".tile");
    const four = declarationsFor(rules, (selector) => selector === ".grid--four > .tile");
    const nine = declarationsFor(rules, (selector) => selector === ".grid--nine > .tile");
    const sixteen = declarationsFor(
      rules,
      (selector) => selector === ".grid--sixteen > .tile",
    );
    const focus = declarationsFor(
      rules,
      (selector) => selector === ".grid--focused > .tile--focused",
    );

    const tierKeys = [
      "--tile-head-pad-y",
      "--tile-head-pad-x",
      "--tile-head-gap",
      "--tile-head-font",
      "--tile-index-size",
      "--tile-chip-font",
      "--tile-foot-pad-y",
      "--tile-foot-pad-x",
      "--tile-foot-gap",
      "--tile-cap-gap",
      "--tile-cap-w",
      "--tile-cap-h",
      "--tile-cap-icon",
    ] as const;

    const px = (value: string | undefined): number => Number.parseFloat(value ?? "0");
    for (const key of tierKeys) {
      expect(base[key], `the base (1-up/focus) tier must declare ${key}`).toBeTruthy();
      expect(Number.isFinite(px(base[key])), `the base tier must express ${key} in pixels`).toBe(
        true,
      );
      // A multi-camera tile must not inherit the 1-up chrome: that is the measured defect
      // (75 px of chrome in a 502x335 tile) this tier exists to remove.
      expect(px(four[key]), `the 4-up tier must shrink ${key} below the 1-up tier`).toBeLessThan(
        px(base[key]),
      );
      // 9-up is denser than 4-up, and 16-up never larger than 9-up (its tiles are smallest).
      expect(px(nine[key]), `the 9-up tier must not be larger than 4-up (${key})`).toBeLessThanOrEqual(
        px(four[key]),
      );
      expect(px(sixteen[key]), `the 16-up tier must not be larger than 9-up (${key})`).toBeLessThanOrEqual(
        px(nine[key]),
      );
      // Single-tile focus is a 1-up-sized surface: it must reset to the measured 1-up chrome.
      expect(focus[key], `single-tile focus must reset ${key} to the 1-up tier`).toBe(base[key]);
    }
    // The dense tier must actually be denser, not merely equal, where the header is tightest.
    for (const key of [
      "--tile-head-pad-y",
      "--tile-foot-pad-y",
      "--tile-cap-w",
      "--tile-cap-h",
      "--tile-chip-font",
    ] as const) {
      expect(px(nine[key]), `${key} must be denser in 9-up than in 4-up`).toBeLessThan(px(four[key]));
    }

    // The tiers must stay materially smaller than the 1-up chrome, not merely different.
    for (const [label, tier] of [
      ["4-up", four],
      ["9-up", nine],
      ["16-up", sixteen],
    ] as const) {
      const head = px(tier["--tile-head-pad-y"]) * 2 + px(tier["--tile-head-font"]);
      const foot =
        px(tier["--tile-foot-pad-y"]) * 2 + px(tier["--tile-cap-h"]) + 1; /* top border */
      expect(head, `the ${label} header must be compact`).toBeLessThanOrEqual(24);
      expect(foot, `the ${label} toolbar must be compact`).toBeLessThanOrEqual(28);
    }

    // The header and toolbar must consume the tier (a rule that ignores the variables would
    // silently keep 1-up metrics everywhere) and must not be shrinkable by the picture stage.
    for (const selector of [".tile__head", ".tile__foot"]) {
      const rule = rules.find((entry) => selectorsOf(entry).some((s) => s === selector));
      expect(rule, `the ${selector} rule is missing`).toBeTruthy();
      expect(rule?.declarations["flex"], `${selector} must keep its own height`).toBe("none");
    }
    const head = declarationsFor(rules, (selector) => selector === ".tile__head");
    expect(head["padding"], "the header must take its height from the tier").toContain(
      "var(--tile-head-pad-y",
    );
    const foot = declarationsFor(rules, (selector) => selector === ".tile__foot");
    expect(foot["padding"], "the toolbar must take its height from the tier").toContain(
      "var(--tile-foot-pad-y",
    );
    const cap = declarationsFor(rules, (selector) => selector === ".cap-btn");
    expect(cap["height"], "the icon buttons must take their size from the tier").toContain(
      "var(--tile-cap-h",
    );
  });

  it("keeps the 1-up header and toolbar as in-flow bars of their own", () => {
    for (const [label, predicate] of [
      ["header", isOneUpHead],
      ["toolbar", isOneUpFoot],
    ] as const) {
      const declarations = declarationsFor(rules, predicate);
      expect(declarations, `the 1-up ${label} rule is missing`).not.toEqual({});
      expectNormalFlow(declarations, `the 1-up ${label}`);
      expect(
        declarations["background"],
        `the 1-up ${label} must read as a bar, not as a gradient over the picture`,
      ).toBeTruthy();
      expect(
        declarations["border-bottom"] ?? declarations["border-top"],
        `the 1-up ${label} must be visually separated from the picture`,
      ).toBeTruthy();
    }
    for (const [label, predicate] of [
      ["header", isFocusHead],
      ["toolbar", isFocusFoot],
    ] as const) {
      const declarations = declarationsFor(rules, predicate);
      expect(declarations, `the focused-tile ${label} rule is missing`).not.toEqual({});
      expectNormalFlow(declarations, `the focused-tile ${label}`);
    }
  });

  it("keeps the video filling its stage (and only its stage)", () => {
    const videoRule = rules.find(
      (rule) =>
        selectorsOf(rule).some((selector) => selector === ".tile__video") &&
        rule.declarations["object-fit"] !== undefined,
    );
    expect(videoRule, "the .tile__video rule is missing").toBeTruthy();
    expect(videoRule?.declarations["position"], "the video must fill its containing block").toBe(
      "absolute",
    );
    expect(videoRule?.declarations["inset"], "the video must pin to its containing block").toBe("0");
    expect(videoRule?.declarations["width"]).toBe("100%");
    expect(videoRule?.declarations["height"]).toBe("100%");
    expect(videoRule?.declarations["object-fit"], "the aspect ratio must be preserved").toBe(
      "contain",
    );

    // No rule may promote the video back out of the stage (e.g. `.tile > .tile__video`).
    for (const rule of rules) {
      for (const selector of selectorsOf(rule)) {
        expect(
          selector,
          `a rule positions the video against the tile itself (${selector})`,
        ).not.toMatch(/^\.tile\s*>\s*\.tile__video$/);
      }
    }
  });

  it("keeps every existing tile test id, role and keyboard surface", async () => {
    const { wrapper } = await mountApp();
    const tile = wrapper.find('[data-testid="tile-0"]');
    expect(tile.exists(), "the tile keeps data-testid=tile-N").toBe(true);
    expect(tile.attributes("role"), "the tile keeps role=group").toBe("group");
    expect(tile.attributes("tabindex"), "the tile keeps its keyboard focus").toBe("0");
    for (const testId of [
      "tile-video-0",
      "tile-stage-0",
      "tile-phase-0",
      "tile-mute-0",
      "tile-fullscreen-0",
      "tile-remove-0",
      "tile-controls-0",
      "tile-snapshot-0",
    ]) {
      expect(wrapper.find(`[data-testid="${testId}"]`).exists(), `missing ${testId}`).toBe(true);
    }
    expect(wrapper.find('[data-testid="tile-video-0"]').attributes("aria-hidden")).toBeUndefined();
    wrapper.unmount();
  });
});
