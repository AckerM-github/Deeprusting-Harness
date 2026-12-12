import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// The desktop bundle is embedded by Tauri (`frontendDist`), so all asset
// URLs must stay relative; the same build also opens from file:// in mock mode.
export default defineConfig({
  base: "./",
  plugins: [react()],
  build: { outDir: "dist", assetsDir: "assets", sourcemap: false },
  server: { port: 5273, strictPort: true },
});
