import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// Tauri loads the dev server from a fixed URL (tauri.conf.json -> devUrl) and
// embeds the output of `vite build` (frontendDist: ../dist) for release builds.
export default defineConfig({
  plugins: [react()],
  // Keep Vite's own output visible inside the Tauri CLI terminal.
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    watch: {
      // Rust sources are watched by Cargo/Tauri, not by Vite.
      ignored: ["**/src-tauri/**"],
    },
  },
  build: {
    target: "es2021",
    sourcemap: false,
  },
});
