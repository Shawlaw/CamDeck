/**
 * C18 — tile layout invariant: in the single-camera view the picture must not own the tile.
 *
 * The owner's 1-up screenshot showed the header floating on the video's own letterbox band,
 * the toolbar painted over the picture and the camera's burned-in timestamp OSD (and its
 * logo) reaching up into the header row. The cause was geometric, not cosmetic: `.tile` is
 * `position: relative`, and `.tile__video` was `position: absolute; inset: 0` as a **direct
 * child of the tile**, so the picture's containing block was the whole tile — header,
 * toolbar and the tile's unused height included.
 *
 * This is a layout **contract** test (not a pixel snapshot and not a jsdom geometry
 * measurement, which jsdom cannot do): it checks the invariant that makes the geometry
 * correct —
 *
 *   1. the video's containing block is a `.tile__stage`, never the `.tile` itself;
 *   2. in 1-up (and single-tile focus, which is a CSS focus of the same mounted tile) the
 *      stage is a **normal-flow flex row** (`position: relative`, `flex: 1 1 0`), so it
 *      occupies only the space the chrome left over;
 *   3. the 1-up header and toolbar stay in flow and become bars of their own, so the stage
 *      sits between them and any burned-in OSD inside the picture cannot reach the header;
 *   4. in the 4/9/16 grids the stage stays an absolute overlay (the unchanged look), so the
 *      fix cannot silently restyle the multi-camera grids.
 *
 * The real-renderer harness (`scripts/ui/c18_tile_layout.mjs`) measures the same invariant
 * in Chromium at several window sizes; this test is the fast gate.
 *
 * Proven to fail on the C18 base commit (`cb3039a`): the old component has no stage, so
 * assertion 1 fails ("the video is a direct child of the tile"), and the old stylesheet has
 * no 1-up stage/chrome rules, so assertions 2–3 fail as well. See
 * `.agent-local/evidence/C18/` for the failing runs.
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

const isOneUpStage = (selector: string): boolean =>
  selector.includes(".grid--one") && selector.includes(".tile__stage");
const isFocusStage = (selector: string): boolean =>
  selector.includes(".grid--focused") && selector.includes(".tile__stage");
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

describe("C18 1-up tile layout invariant", () => {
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

  it("makes the 1-up stage a normal-flow flex row between the chrome", () => {
    for (const [label, predicate] of [
      [".grid--one .tile__stage", isOneUpStage],
      [".grid--focused .tile__stage", isFocusStage],
    ] as const) {
      const declarations = declarationsFor(rules, predicate);
      expect(declarations, `${label} rule is missing: the picture would cover the tile again`).not.toEqual({});
      expect(declarations["position"], `${label} must establish the stage's containing block`).toBe(
        "relative",
      );
      expect(declarations["inset"], `${label} must not be an absolute overlay`).toBe("auto");
      expect(declarations["flex"], `${label} must take exactly the chrome-free space`).toBe("1 1 0");
      expect(declarations["min-height"], `${label} must be allowed to shrink`).toBe("0");
    }

    // The default (4/9/16-up) stage stays the absolute overlay the grids already had.
    const overlay = declarationsFor(
      rules,
      (selector) => selector === ".tile__stage",
    );
    expect(overlay["position"], "the multi-camera stage must remain an overlay").toBe("absolute");
    expect(overlay["inset"], "the multi-camera stage must still cover the tile").toBe("0");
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
      "tile-ptz-0",
      "tile-snapshot-0",
    ]) {
      expect(wrapper.find(`[data-testid="${testId}"]`).exists(), `missing ${testId}`).toBe(true);
    }
    expect(wrapper.find('[data-testid="tile-video-0"]').attributes("aria-hidden")).toBeUndefined();
    wrapper.unmount();
  });
});
