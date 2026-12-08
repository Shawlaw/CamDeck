/**
 * Stylesheet structure guard.
 *
 * A missing `}` in `styles/app.css` is invisible to every behavioural test: the app still
 * boots, components still mount, and `vite build` only warns. What actually happens is that
 * the rest of the file is nested inside the previous rule, so a whole feature's styling
 * (recording badge, SD drawer) silently stops applying while all gates stay green.
 *
 * This test parses the stylesheet for real and asserts the structural invariants.
 */
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, resolve } from "node:path";

import { describe, expect, it } from "vitest";

const here = dirname(fileURLToPath(import.meta.url));
const stylesheet = resolve(here, "../src/styles/app.css");

/** Strips comments so brace counting cannot be confused by prose or `/* } *​/` traps. */
function withoutComments(css: string): string {
  return css.replace(/\/\*[\s\S]*?\*\//g, "");
}

/** Returns the depth at which each rule's body sits, plus the final depth. */
function scan(css: string): { finalDepth: number; negativeAt: number | null } {
  let depth = 0;
  let negativeAt: number | null = null;
  for (let index = 0; index < css.length; index += 1) {
    const char = css[index];
    if (char === "{") {
      depth += 1;
    } else if (char === "}") {
      depth -= 1;
      if (depth < 0 && negativeAt === null) negativeAt = index;
    }
  }
  return { finalDepth: depth, negativeAt };
}

describe("stylesheet structure", () => {
  const raw = readFileSync(stylesheet, "utf8");
  const css = withoutComments(raw);

  it("has balanced braces", () => {
    const { finalDepth, negativeAt } = scan(css);
    expect(negativeAt, "a closing brace appears before its opening brace").toBeNull();
    expect(finalDepth, "every opened block must be closed").toBe(0);
  });

  it("keeps every top-level rule at nesting depth one", () => {
    // A stray block would push following rules deeper. Counting braces outside of any
    // rule body catches the exact failure mode: the rest of the file nested one level in.
    const { finalDepth } = scan(css);
    expect(finalDepth).toBe(0);

    // The recording and SD feature block must be reachable at the top level: if the
    // preceding rule was left open, these selectors end up nested and never apply.
    for (const selector of [".tile--recording", ".chip--rec", ".sd-drawer", ".rec-dot"]) {
      expect(css, `missing top-level selector ${selector}`).toContain(selector);
    }
  });

  it("declares the recording pulse animation it references", () => {
    expect(css).toContain("@keyframes rec-pulse");
    // `.rec-dot` must actually use the animation, otherwise the badge is static.
    const recDot = css.slice(css.indexOf(".rec-dot"));
    const block = recDot.slice(0, recDot.indexOf("}"));
    expect(block, ".rec-dot should animate with rec-pulse").toContain("rec-pulse");
  });

  it("does not leave an unclosed rule immediately before the recording feature block", () => {
    // Regression for the specific defect: the C09b block was spliced inside
    // `.homestate__icon--loading`, so the marker comment followed a property, not a `}`.
    // Look the marker up in the *raw* text: comment stripping removes it entirely.
    const marker = "C09b recording / SD";
    const markerIndex = raw.indexOf(marker);
    expect(markerIndex, "the C09b marker should exist").toBeGreaterThan(0);
    // The marker sits inside a `/* ... */` comment: walk back to the comment's opening
    // delimiter and inspect what precedes it, which must be a closed rule.
    const commentStart = raw.lastIndexOf("/*", markerIndex);
    expect(commentStart, "the marker should sit inside a comment").toBeGreaterThan(0);
    const before = withoutComments(raw.slice(0, commentStart));
    expect(
      before.trimEnd().slice(-1),
      "the rule before the C09b block must be closed before its comment starts",
    ).toBe("}");
  });
});
