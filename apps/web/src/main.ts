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
