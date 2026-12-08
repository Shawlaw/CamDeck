import { createApp } from "vue";

import App from "./App.vue";
import "./styles/app.css";
import { createIpcClient } from "./ipc/client";
import { createAppStore } from "./stores/app";
import { installStore } from "./stores/context";

// One typed client for the whole app: same-origin loopback control API in the Tauri
// shell, same-origin mock backend in Vite dev / the screenshot harness.
const store = createAppStore({ ipc: createIpcClient() });
const app = createApp(App);
installStore(app, store);
app.mount("#app");

// The pre-paint boot label exists only to avoid a white flash; remove it once mounted.
document.getElementById("boot")?.remove();
void store.bootstrap();

// Diagnostics-only snapshot for the C08 E2E driver (no tokens, no settings paths): lets
// the driver explain why live playback is not active without opening a debugger.
(globalThis as unknown as { __CAMDECK_E2E_STATE__?: unknown }).__CAMDECK_E2E_STATE__ = () => ({
  playbackEnabled: store.state.playbackEnabled,
  playbackEpoch: store.state.playbackEpoch,
  transport: store.state.transport,
  tauriShell: store.state.tauriShell,
  engine: store.state.engine,
  origin: store.state.origin?.origin ?? null,
  bootPhase: store.state.bootPhase,
  devicePhase: store.state.devicePhase,
  devices: store.state.devices.length,
  layoutGrid: store.state.layout.grid,
  liveControllers: store.liveDiagnostics().length,
  tiles: store.state.tiles.map((tile) => ({
    slot: tile.slot,
    phase: tile.phase,
    deviceId: tile.deviceId,
    playing: tile.playing,
    frames: tile.frames,
    errorCode: tile.errorCode,
  })),
});
