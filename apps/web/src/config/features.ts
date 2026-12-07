/**
 * Build-time feature flags.
 *
 * ADR-0004 §3.6 freezes 16-up as **deferred**: it is behind a disabled-by-default
 * `deferred_16_grid` flag. A normal `npm run build` must expose 1/4/9 only; a dev/evidence
 * build can opt in with `VITE_DEFERRED_16_GRID=1` (`npm run build:flag16`).
 *
 * The test-only override exists so vitest can exercise both shapes without rebuilding;
 * it is not wired to any URL, storage or IPC input.
 */
let testOverride: boolean | null = null;

export function deferred16GridEnabled(): boolean {
  if (testOverride !== null) return testOverride;
  return import.meta.env.VITE_DEFERRED_16_GRID === "1";
}

/** Test-only: set the flag for subsequent store construction; `null` restores env. */
export function __setDeferred16GridForTest(value: boolean | null): void {
  testOverride = value;
}
