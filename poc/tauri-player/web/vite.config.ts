import { defineConfig } from "vite";
import vue from "@vitejs/plugin-vue";

// Relative base keeps the same build usable from tauri://localhost/ (Tauri asset
// protocol) and from the loopback static server used by scripts/poc/c03_measure.mjs.
export default defineConfig({
  base: "./",
  plugins: [vue()],
  build: {
    target: "es2022",
    outDir: "dist",
    assetsInlineLimit: 0,
    sourcemap: false,
    emptyOutDir: true,
  },
  server: {
    host: "127.0.0.1",
  },
});
