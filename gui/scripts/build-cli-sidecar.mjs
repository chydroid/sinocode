// 把 CLI 产物放到 Tauri bundle.resources 引用的位置。
//
// 为什么必须在 tauri build 之前执行：tauri.conf.json 的 bundle.resources 指向
// gui/src-tauri/cli-sidecar/sinocode.exe（cargo 产物，不进 git），干净的
// checkout 直接 `npm run tauri build` 时该文件不存在，打包会直接失败。
// 与 build-watchdog.mjs 同一套理由与做法：挂在 beforeBuildCommand 上，
// README/CI 的构建命令无需额外步骤。
//
// 为什么 GUI 要随包 CLI：GUI 里的模型用 `run_command` 调 `sinocode schedule`
// 建定时任务；若命中用户 PATH 上碰巧存在的旧版 CLI，会报
// 「unrecognized subcommand 'schedule'」，任务实际没有创建。随包 CLI 由
// lib.rs::install_bundled_cli_on_path 前置到进程 PATH，保证版本一致。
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
const destDir = join(guiDir, "src-tauri", "cli-sidecar");

if (process.platform !== "win32") {
  console.log("[cli-sidecar] 跳过：sidecar 仅用于 Windows 安装包");
  process.exit(0);
}

// 允许发布脚本用显式路径覆盖（publish.ps1 会先把精确版本的 CLI 构出来）。
const override = process.env.SINOCODE_CLI_SIDECAR_SRC;
const cargo = process.env.CARGO || "cargo";

const target = process.env.SINOCODE_SIDECAR_TARGET || "x86_64-pc-windows-gnu";
const targetSlug = target.includes("windows-gnu") ? "gnu" : "msvc";

let executable = override;
if (!override) {
  const result = spawnSync(
    cargo,
    [
      "build",
      "--release",
      "-p",
      "sinocode-cli",
      "--target",
      target,
      "--target-dir",
      join(repoRoot, `target-${targetSlug}-cli-sidecar`),
      "--message-format=json-render-diagnostics",
    ],
    {
      cwd: repoRoot,
      stdio: ["ignore", "pipe", "inherit"],
      windowsHide: true,
      maxBuffer: 64 * 1024 * 1024,
    },
  );

  if (result.error) {
    console.error(`[cli-sidecar] 无法执行 cargo: ${result.error.message}`);
    process.exit(1);
  }
  if (result.status !== 0) {
    console.error(`[cli-sidecar] cargo build 失败，exit code = ${result.status}`);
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
        msg.target.name === "sinocode" &&
        msg.executable,
    );

  if (!artifact) {
    console.error("[cli-sidecar] 未找到 sinocode 可执行文件");
    process.exit(1);
  }
  executable = artifact.executable;
}

if (!existsSync(executable)) {
  console.error(`[cli-sidecar] 指定的 CLI 不存在: ${executable}`);
  process.exit(1);
}

mkdirSync(destDir, { recursive: true });
const dest = join(destDir, "sinocode.exe");
copyFileSync(executable, dest);
console.log(`[cli-sidecar] ${executable} -> ${dest}`);
