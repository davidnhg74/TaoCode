import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// Tauri drives this dev server, so the port is fixed and must match
// `build.devUrl` in tauri.conf.json. Failing loudly on a busy port is right:
// silently moving to 1421 would leave the app pointed at nothing.
export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
  },
  build: {
    // Safari 16 ships with macOS 13; the app supports 11+, so stay conservative.
    target: "safari15",
    sourcemap: false,
  },
});
