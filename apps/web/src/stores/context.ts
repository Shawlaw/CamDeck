/** Store injection (framework-light dependency injection for components and tests). */

import { inject, type App, type InjectionKey } from "vue";

import type { AppStore } from "./app";

export const STORE_KEY: InjectionKey<AppStore> = Symbol("camdeck-app-store");

export function installStore(app: App, store: AppStore): void {
  app.provide(STORE_KEY, store);
}

export function useAppStore(): AppStore {
  const store = inject(STORE_KEY);
  if (!store) throw new Error("CamDeck store was not provided");
  return store;
}
