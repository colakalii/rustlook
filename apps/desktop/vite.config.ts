import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import { viteSingleFile } from "vite-plugin-singlefile";

// `--mode demo`: sahte köprüyle tek dosyalık tarayıcı demosu (Tauri gerekmez).
export default defineConfig(({ mode }) => ({
  plugins: mode === "demo" ? [react(), viteSingleFile()] : [react()],
  define: { __DEMO__: JSON.stringify(mode === "demo") },
  clearScreen: false,
  server: { port: 1420, strictPort: true },
  build: { target: "es2022", outDir: mode === "demo" ? "dist-demo" : "dist" },
}));
