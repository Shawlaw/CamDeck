import { defineConfig } from "vitest/config";
import vue from "@vitejs/plugin-vue";
import { createMockBackend, mockMiddleware } from "./mock/ipc-server.mjs";

// The mock backend lives only in the dev/preview middleware; it is never part of the
// production bundle. The production UI is served by the Rust loopback server, which
// implements the same `POST /api/ipc` contract.
const mockBackend = createMockBackend();

export default defineConfig({
  plugins: [
    vue(),
    {
      name: "camdeck-mock-backend",
      configureServer(server) {
        server.middlewares.use(mockMiddleware(mockBackend));
      },
      configurePreviewServer(server) {
        server.middlewares.use(mockMiddleware(mockBackend));
      },
    },
  ],
  build: {
    target: "es2022",
    sourcemap: false,
    assetsDir: "assets",
  },
  server: {
    host: "127.0.0.1",
    port: 5173,
    strictPort: true,
  },
  test: {
    environment: "jsdom",
    include: ["tests/**/*.spec.ts"],
    setupFiles: ["./tests/setup.ts"],
    restoreMocks: true,
    clearMocks: true,
  },
});
