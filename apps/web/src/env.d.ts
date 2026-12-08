/// <reference types="vite/client" />

interface ImportMetaEnv {
  readonly VITE_DEFERRED_16_GRID?: string;
}

declare const __CAMDECK_E2E_SEAMS__: boolean;

interface ImportMeta {
  readonly env: ImportMetaEnv;
}

declare module "*.vue" {
  import type { DefineComponent } from "vue";
  const component: DefineComponent<Record<string, unknown>, Record<string, unknown>, unknown>;
  export default component;
}
