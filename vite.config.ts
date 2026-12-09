import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// Tauri 开发时需要用固定端口，且忽略 src-tauri 的文件监听。
const host = process.env.TAURI_DEV_HOST;

export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    host: host || false,
    hmr: host
      ? {
          protocol: "ws",
          host,
          port: 1421,
        }
      : undefined,
    watch: {
      ignored: ["**/src-tauri/**"],
    },
  },
  envPrefix: ["VITE_", "TAURI_ENV_*"],
  build: {
    // Windows 上 Tauri 使用 WebView2（Chromium 内核）
    target: process.env.TAURI_ENV_PLATFORM === "windows" ? "chrome120" : "safari15",
    sourcemap: Boolean(process.env.TAURI_ENV_DEBUG),
  },
});
