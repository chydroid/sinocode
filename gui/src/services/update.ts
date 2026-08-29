// =============================================================================
// CnCoder 自动更新服务
// =============================================================================
// 封装后端 update_* 命令 + 事件订阅 + 偏好管理
//
// 单一状态源：
//   localStorage 里只存"偏好设置"（是否允许自动更新），
//   真正的更新状态（pending/下载中）由后端 update_pending.json 文件决定。
//   前端启动时先读 pending 标记 → 有则提示"更新成功" → 清除标记。
// =============================================================================

import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

// =============================================================================
// 类型定义（与后端 update.rs 对齐）
// =============================================================================

export interface UpdateCheckResult {
  current_version: string;
  latest_version: string;
  update_available: boolean;
  release_url: string;
  body: string;
  exe_url: string;
  cli_zip_url: string;
  exe_size: number;
  cli_zip_size: number;
}

export interface DownloadProgress {
  total_bytes: number;
  downloaded_bytes: number;
  percent: number; // 0.0 ~ 100.0
}

export interface UpdatePending {
  version: string;
  exe_path: string;
  exe_size: number;
  install_dir: string;
  need_gui: boolean;
  need_cli: boolean;
  cli_zip_path: string;
  cli_zip_size: number;
  created_at: number;
}

// =============================================================================
// 偏好设置（localStorage）
// =============================================================================

const PREF_KEY = "cncoder.update.autoEnabled";

/** 默认允许自动更新 */
export function isAutoUpdateEnabled(): boolean {
  const v = localStorage.getItem(PREF_KEY);
  if (v === null) return true; // 首次使用 → 默认开启
  return v === "true";
}

export function setAutoUpdateEnabled(enabled: boolean): void {
  localStorage.setItem(PREF_KEY, String(enabled));
}

// =============================================================================
// 下载状态（内存，进程生命周期）
// =============================================================================

/** 全局下载状态（供 UI 订阅） */
let _downloadState: {
  phase: "idle" | "checking" | "downloading" | "ready" | "error";
  currentVersion: string;
  latestVersion: string;
  percent: number;
  error: string;
  exePath: string;
  exeSize: number;
} = {
  phase: "idle",
  currentVersion: "",
  latestVersion: "",
  percent: 0,
  error: "",
  exePath: "",
  exeSize: 0,
};

type Listener = (s: typeof _downloadState) => void;
const _listeners = new Set<Listener>();

export function getDownloadState() {
  return _downloadState;
}

export function subscribeUpdate(listener: Listener): () => void {
  _listeners.add(listener);
  return () => _listeners.delete(listener);
}

function setState(partial: Partial<typeof _downloadState>) {
  _downloadState = { ..._downloadState, ...partial };
  _listeners.forEach((l) => l(_downloadState));
}

// =============================================================================
// 后端命令调用
// =============================================================================

/** 读取当前应用版本（从 package.json import.meta.env） */
export function getCurrentVersion(): string {
  // Tauri Vite 构建时可以通过 import.meta.env.VITE_APP_VERSION 读取
  // 也可以在运行时从 window.__TAURI__ 读取
  // 这里用兜底：先试 env，再试硬编码
  return (
    (import.meta as any).env?.VITE_APP_VERSION ||
    "1.0.168"
  );
}

/** 检查 Gitee 上是否有新版本 */
export async function checkUpdate(
  currentVersion: string,
): Promise<UpdateCheckResult> {
  setState({ phase: "checking", currentVersion, error: "" });
  try {
    const result = await invoke<UpdateCheckResult>("update_check", {
      currentVersion,
    });
    setState({
      ..._downloadState,
      phase: "idle",
      latestVersion: result.latest_version,
      currentVersion: result.current_version,
    });
    return result;
  } catch (e: any) {
    setState({ phase: "error", error: String(e) });
    throw e;
  }
}

/** 下载更新（带进度事件） */
export async function downloadUpdate(
  url: string,
  expectedSize: number,
  latestVersion: string,
): Promise<string> {
  setState({
    phase: "downloading",
    latestVersion,
    percent: 0,
    error: "",
  });

  const onProgress = await listen<DownloadProgress>(
    "update://download-progress",
    (evt) => {
      const p = evt.payload;
      setState({
        phase: "downloading",
        percent: p.percent,
        exeSize: p.total_bytes,
      });
    },
  );

  let filePath = "";
  try {
    filePath = await invoke<string>("update_download", {
      url,
      expectedSize,
    });

    setState({
      phase: "ready",
      percent: 100,
      exePath: filePath,
    });
  } catch (e: any) {
    setState({ phase: "error", error: String(e) });
    throw e;
  } finally {
    onProgress(); // 清理进度监听
  }

  return filePath;
}

/** 触发安装流程：写 pending 标记 + 启动 PowerShell 脚本 + 自杀退出 */
export async function installUpdate(
  version: string,
  exePath: string,
  exeSize: number,
): Promise<void> {
  setState({ phase: "idle" });
  await invoke("update_install", { version, exePath, exeSize });
}

/** 读取 pending 标记（应用启动时调用） */
export async function readPending(): Promise<UpdatePending | null> {
  return invoke<UpdatePending | null>("update_pending_status");
}

/** 清除 pending 标记（成功提示后调用） */
export async function clearPending(): Promise<void> {
  await invoke("update_clear_pending");
}

// =============================================================================
// 事件监听：subscribe 后端事件
// =============================================================================

export async function setupUpdateEventListeners(): Promise<UnlistenFn[]> {
  const unlisteners: UnlistenFn[] = [];

  // 下载完成
  unlisteners.push(
    await listen("update://download-complete", () => {
      setState({ phase: "ready", percent: 100 });
    }),
  );

  // 即将退出（主进程自杀前最后一个事件）
  unlisteners.push(
    await listen("update://about-to-exit", () => {
      setState({ phase: "idle" });
    }),
  );

  return unlisteners;
}

// =============================================================================
// 自动检查 + 下载流程（应用启动时调用）
// =============================================================================

/**
 * 应用启动时的完整自动更新流程：
 * 1. 读 pending 标记 → 有则提示"更新成功" → 清除标记
 * 2. 检查 Gitee 最新版本
 * 3. 如果有更新 + 用户允许 → 后台自动下载
 */
export async function runAutoUpdateFlow(): Promise<void> {
  // ── 第一步：检查 pending 标记（如果有，说明上次更新刚完成）──
  try {
    const pending = await readPending();
    if (pending) {
      // 更新脚本应该已经清理了这个标记，保留到这里说明脚本没跑成功
      // 保守起见先清理掉，避免每次启动都提示
      await clearPending();
    }
  } catch {
    // 忽略（后端可能还没 build）
  }

  // ── 第二步：用户是否允许自动更新 ──
  if (!isAutoUpdateEnabled()) return;

  // ── 第三步：检查 Gitee 最新版本 ──
  try {
    const currentVersion = getCurrentVersion();
    const result = await checkUpdate(currentVersion);

    if (!result.update_available) {
      // 已是最新
      return;
    }

    if (!result.exe_url) {
      // 没有 GUI 安装包 → 跳过（可能只是 CLI 更新）
      console.log("[Update] New version but no GUI EXE asset, skip");
      return;
    }

    // ── 第四步：后台自动下载（不阻塞启动）──
    // 用 fire-and-forget，让 UI 继续初始化
    downloadUpdate(
      result.exe_url,
      result.exe_size,
      result.latest_version,
    ).catch((e) => {
      console.warn("[Update] Auto-download failed:", e);
    });
  } catch (e) {
    // 检查失败不影响主流程
    console.warn("[Update] Check failed:", e);
  }
}
