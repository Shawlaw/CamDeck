// C08-R05: the fault-injection seam is compiled in only for the explicit `e2e` build mode
// (vite `--mode e2e`, `__CAMDECK_E2E_SEAMS__ = true`). Production bundles tree-shake it out,
// so a page cannot enable synthetic transport failures via localStorage.
declare const __CAMDECK_E2E_SEAMS__: boolean;

export const E2E_SEAMS_ENABLED =
  typeof __CAMDECK_E2E_SEAMS__ !== "undefined" && __CAMDECK_E2E_SEAMS__ === true;
