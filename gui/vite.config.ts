import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import path from "path";
import { readFileSync } from "fs";

const host = process.env.TAURI_DEV_HOST;

// 当前应用版本：读 self package.json（由 scripts/sync-version.ps1 与发布版本同步）
// 通过 define 注入 import.meta.env.VITE_APP_VERSION，供更新检查做真实的版本比较，
// 避免 getCurrentVersion() 回落到硬编码旧版本导致"检查不到更新"。
const pkg = JSON.parse(
  readFileSync(path.resolve(__dirname, "./package.json"), "utf-8"),
);
const appVersion = String(pkg.version ?? "");

export default defineConfig(async () => ({
  plugins: [react()],
  define: {
    "import.meta.env.VITE_APP_VERSION": JSON.stringify(appVersion),
  },
  resolve: {
    alias: {
      "@": path.resolve(__dirname, "./src"),
    },
  },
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
  build: {
    // 不清空 dist（v1.0.423）。
    // 原因：本机 node 侧存在批量删除保护（safe-delete shim，阈值 50 个文件），
    // 而 dist/assets 每次构建会产生 80+ 文件，Vite 的 emptyDir 会被拦截
    // 导致 `npm run build` 直接失败（实测阻断 Tauri 打包）。
    // 安全性等价：Tauri 按资源清单打包，不依赖"目录已清空"这一前提；
    // 且 dist 本就是纯构建产物（已在 .gitignore 中）。
    emptyOutDir: false,
    // 最大 JS 产物是 monaco 的 ts.worker（约 7MB，按需加载的语言服务，
    // 无法进一步切分）；其余业务 chunk 均远小于此。阈值设到 worker 之上
    // 以消除无意义的体积告警（R-v1.0.384）。
    chunkSizeWarningLimit: 7500,
    rollupOptions: {
      output: {
        manualChunks(id) {
          if (!id.includes("node_modules")) return undefined;
          if (id.includes("monaco-editor") || id.includes("@monaco-editor")) return "monaco";
          if (id.includes("react-syntax-highlighter") || id.includes("refractor") || id.includes("prismjs") || id.includes("highlight.js")) return "syntax";
          if (id.includes("react-markdown") || id.includes("remark") || id.includes("rehype") || id.includes("micromark") || id.includes("mdast") || id.includes("unified") || id.includes("unist")) return "markdown";
          if (id.includes("react-icons")) return "icons";
          if (id.includes("react-virtuoso")) return "virtuoso";
          if (id.includes("react") || id.includes("scheduler") || id.includes("react-dom")) return "react-vendor";
          return undefined;
        },
      },
    },
  },
}));
