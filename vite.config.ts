import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

// Port 1420 is where the Tauri shell looks for the dev server. When working in a plain
// browser instead, run `opengc-dev` and point OPENGC_DEV_API at it to proxy the API.
const api = process.env.OPENGC_DEV_API;

export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    proxy: api ? { "/api": api } : undefined,
    watch: { ignored: ["**/src-tauri/**", "**/target/**", "**/crates/**"] },
  },
  build: { target: "es2022" },
});
