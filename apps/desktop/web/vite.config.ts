import path from "node:path";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import { defineConfig } from "vitest/config";

// The window is built into ../dist, which Tauri embeds in the app.
export default defineConfig({
  plugins: [react(), tailwindcss()],
  base: "./",
  resolve: { alias: { "@": path.resolve(import.meta.dirname, "src") } },
  build: { outDir: "../dist", emptyOutDir: true, target: "es2022" },
  server: { port: 5199, strictPort: true },
  test: { environment: "jsdom", setupFiles: ["src/test/setup.ts"] },
});
