// 构建 GUI 外部退出码看门狗，并放到 Tauri bundle.resources 引用的位置。
//
// 为什么必须在 tauri build 之前执行：tauri.conf.json 的 bundle.resources 指向
// gui/src-tauri/watchdog/sinocode-watchdog.exe（cargo 产物，不进 git），
// 干净的 checkout 直接 `npm run tauri build` 时该文件不存在，makensis 打包会失败。
// 因此挂在 beforeBuildCommand 上，README/CI 的构建命令无需额外步骤。
//
// 用 cargo 的 JSON 输出定位产物，不猜测 CARGO_TARGET_DIR（各构建脚本取值不同）。
// 独立 --target-dir：避免与 tauri 的构建产物共用 target 目录导致 feature 集合
// 反复变化（会让 sinocode-core 在每次 tauri build 前白重编一遍）。
//
// target 可覆盖：本机（维护机无 MSVC 工具链）默认 x86_64-pc-windows-gnu；
// GitHub windows-latest runner 自带 MSVC 而无 MinGW，CI 用
// SINOCODE_SIDECAR_TARGET=x86_64-pc-windows-msvc。target-dir 名随 target 派生，
// GNU 仍命中既有 target-gnu-* 缓存目录，避免无谓重编。

import { spawnSync } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const guiDir = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const repoRoot = resolve(guiDir, "..");
const destDir = join(guiDir, "src-tauri", "watchdog");

if (process.platform !== "win32") {
  console.log("[watchdog] 跳过：sidecar 仅用于 Windows 安装包");
  process.exit(0);
}

const target = process.env.SINOCODE_SIDECAR_TARGET || "x86_64-pc-windows-gnu";
const targetSlug = target.includes("windows-gnu") ? "gnu" : "msvc";

const cargo = process.env.CARGO || "cargo";
const result = spawnSync(
  cargo,
  [
    "build",
    "--release",
    "-p",
    "sinocode-watchdog",
    "--target",
    target,
    "--target-dir",
    join(repoRoot, `target-${targetSlug}-watchdog`),
    "--message-format=json-render-diagnostics",
  ],
  {
    cwd: repoRoot,
    stdio: ["ignore", "pipe", "inherit"],
    windowsHide: true,
    maxBuffer: 32 * 1024 * 1024,
  },
);

if (result.error) {
  console.error(`[watchdog] 无法执行 cargo: ${result.error.message}`);
  process.exit(1);
}
if (result.status !== 0) {
  console.error(`[watchdog] cargo build 失败，exit code = ${result.status}`);
  process.exit(1);
}

const artifact = result.stdout
  .toString("utf8")
  .split(/\r?\n/)
  .filter(Boolean)
  .map((line) => {
    try {
      return JSON.parse(line);
    } catch {
      return null;
    }
  })
  .find(
    (msg) =>
      msg &&
      msg.reason === "compiler-artifact" &&
      msg.target &&
      msg.target.name === "sinocode-watchdog" &&
      msg.executable,
  );

if (!artifact || !existsSync(artifact.executable)) {
  console.error("[watchdog] 未找到 sinocode-watchdog 可执行文件");
  process.exit(1);
}

mkdirSync(destDir, { recursive: true });
const dest = join(destDir, "sinocode-watchdog.exe");
copyFileSync(artifact.executable, dest);
console.log(`[watchdog] ${artifact.executable} -> ${dest}`);
