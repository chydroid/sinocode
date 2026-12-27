// =============================================================================
// SinoCode 自动更新服务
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

const PREF_KEY = "sinocode.update.autoEnabled";
const READY_KEY = "sinocode.update.readyDownload";

/** 默认允许自动更新 */
export function isAutoUpdateEnabled(): boolean {
  const v = localStorage.getItem(PREF_KEY);
  if (v === null) return true; // 首次使用 → 默认开启
  return v === "true";
}

export function setAutoUpdateEnabled(enabled: boolean): void {
  localStorage.setItem(PREF_KEY, String(enabled));
}

/** 已下载就绪的安装包信息（持久化，供页面切换/重启后恢复"立即安装"） */
export interface ReadyDownloadInfo {
  version: string;
  exePath: string;
  exeSize: number;
}

/** 保存已下载就绪的安装包信息 */
export function saveReadyDownload(info: ReadyDownloadInfo): void {
  localStorage.setItem(READY_KEY, JSON.stringify(info));
}

/** 读取已下载就绪的安装包信息；无则返回 null */
export function getReadyDownload(): ReadyDownloadInfo | null {
  try {
    const raw = localStorage.getItem(READY_KEY);
    if (!raw) return null;
    return JSON.parse(raw) as ReadyDownloadInfo;
  } catch {
    return null;
  }
}

/** 清除已下载就绪信息（安装发起/清除已就绪标记时） */
export function clearReadyDownload(): void {
  localStorage.removeItem(READY_KEY);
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
  /**
   * 后端已确认「有比当前更新的版本」，但安装包尚未下载就绪。
   * 用于标题栏徽章在「仅发现（未下载）」时也能给反馈——自动更新关闭、
   * 或本轮只检测不下载时，`phase` 会一直是 idle，光看 phase 用户什么也看不到。
   */
  updateAvailable: boolean;
} = {
  phase: "idle",
  currentVersion: "",
  latestVersion: "",
  percent: 0,
  error: "",
  exePath: "",
  exeSize: 0,
  updateAvailable: false,
};

/**
 * 最近一次检查结果。周期检查与设置页「检查更新」共用它，避免周期检测到的
 * 新版本在设置页里看不到（旧实现 checkResult 只是 UpdateSettings 的局部 state）。
 */
let _lastCheckResult: UpdateCheckResult | null = null;

export function getLastCheckResult(): UpdateCheckResult | null {
  return _lastCheckResult;
}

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

/**
 * 校验本地安装包仍在（存在且大小一致）。
 *
 * 安装包下载后可能被磁盘清理工具删除（旧版曾放在 %TEMP%）；若只信 localStorage
 * 里的「已就绪」记录，用户点击「立即安装」时程序退出、引导脚本找不到安装包才失败。
 */
export async function isDownloadedFileValid(
  exePath: string,
  exeSize: number,
): Promise<boolean> {
  try {
    return Boolean(
      await invoke<boolean>("update_verify_download", { exePath, exeSize }),
    );
  } catch {
    // 旧后端没有该命令时不阻断，交给 update_install 兜底校验
    return true;
  }
}

/** 丢弃已失效的「已下载就绪」状态，回到可重新下载（保留新版本可更新提示） */
export function invalidateReadyDownload(): void {
  clearReadyDownload();
  setState({
    phase: "idle",
    exePath: "",
    exeSize: 0,
    percent: 0,
    error: "",
    updateAvailable: true,
  });
}

/** 版本号比较：remote 是否比 local 新（容忍 v 前缀；按数字段逐段比较） */
export function isNewerVersion(remote: string, local: string): boolean {
  const parse = (v: string) =>
    v
      .trim()
      .replace(/^v/i, "")
      .split(".")
      .map((s) => parseInt(s, 10) || 0);
  const remoteParts = parse(remote);
  const localParts = parse(local);
  const len = Math.max(remoteParts.length, localParts.length);
  for (let idx = 0; idx < len; idx++) {
    const remotePart = remoteParts[idx] ?? 0;
    const localPart = localParts[idx] ?? 0;
    if (remotePart !== localPart) return remotePart > localPart;
  }
  return false;
}

// =============================================================================
// 后端命令调用
// =============================================================================

/** 读取当前应用版本（从 package.json import.meta.env） */
export function getCurrentVersion(): string {
  // Vite define 注入 import.meta.env.VITE_APP_VERSION（见 vite.config.ts:19，
  // 从 self package.json 读，由 scripts/sync-version.ps1 同步）。
  // 兜底改为空串：未知版本不应硬编码"旧版本号"——一旦与后端版本脱节，
  // checkUpdate 会拿旧版本比 Gitee 最新版，永远判定"有更新"，诱导自动下载
  // 覆盖已是最新的安装。空串由后端 check_update 兜底为编译期版本
  // （CARGO_PKG_VERSION）再比较，不会静默恒报"已是最新"。
  return (import.meta as any).env?.VITE_APP_VERSION || "";
}

/** 检查 Gitee 上是否有新版本 */
export async function checkUpdate(
  currentVersion: string,
): Promise<UpdateCheckResult> {
  // 下载进行中时直接返回上次结果：周期检查不该把「下载中 45%」打回 checking，
  // 否则设置页的进度条会消失、下载结束前的进度无从显示。
  if (_downloadState.phase === "downloading") {
    if (_lastCheckResult) return _lastCheckResult;
  }

  // 请求级去重：周期检测与用户在设置页点「检查更新」可能撞在同一时刻。
  // 共用同一个 Promise，避免对 Gitee 发两次同样的请求（匿名限流很敏感）。
  if (_checkInFlightPromise) return _checkInFlightPromise;

  setState({ phase: "checking", currentVersion, error: "" });
  // 先建 task 再赋值：若 runCheckRequest 在首个 await 之前同步抛出，
  // 上面的 catch 会先把 phase 置成 error，随后再赋值就等于用一个已 rejected
  // 的 Promise 覆盖掉错误态（后续调用还会从它读到同一个错误）。
  const task = runCheckRequest(currentVersion);
  _checkInFlightPromise = task;
  try {
    return await task;
  } finally {
    if (_checkInFlightPromise === task) _checkInFlightPromise = null;
  }
}

async function runCheckRequest(
  currentVersion: string,
): Promise<UpdateCheckResult> {
  try {
    const result = await invoke<UpdateCheckResult>("update_check", {
      currentVersion,
    });
    _lastCheckResult = result;

    // 若该版本安装包已在本地就绪（持久化），则保持 ready，避免页面切换后
    // 再次"检查更新"把状态重置回 idle、让用户误以为要重新下载。
    // 但必须确认文件还在：可能已被磁盘清理/手动删除，此时清掉就绪记录，
    // 让 UI 回到可重新下载的状态。
    let ready = getReadyDownload();
    let alreadyReady = false;
    if (ready && ready.version === result.latest_version) {
      alreadyReady = await isDownloadedFileValid(ready.exePath, ready.exeSize);
      if (!alreadyReady) {
        clearReadyDownload();
        ready = null;
      }
    } else if (
      ready &&
      result.update_available &&
      isNewerVersion(result.latest_version, ready.version)
    ) {
      // 已就绪的是旧版安装包（691 时下了 692，远端又发了 693）：
      // 作废它，让本次检查后自动改下最新包，一次安装直达最新版。
      clearReadyDownload();
      ready = null;
    }

    setState({
      ..._downloadState,
      phase: alreadyReady ? "ready" : "idle",
      latestVersion: result.latest_version,
      currentVersion: result.current_version,
      exePath: alreadyReady ? ready!.exePath : "",
      exeSize: alreadyReady ? ready!.exeSize : 0,
      updateAvailable: result.update_available,
    });
    return result;
  } catch (e: any) {
    setState({ phase: "error", error: String(e) });
    throw e;
  }
}

/**
 * 进行中的下载 Promise。周期检测与用户手动点「下载」可能并发进入，
 * 共享同一个 Promise 既避免重复下载，又让两个调用方都 await 到真实路径。
 * 旧实现在 downloading 时直接返回 `_downloadState.exePath`（此刻仍为空串），
 * 调用方据此误报「下载完成」。
 */
let _inflightDownload: Promise<string> | null = null;

/** 下载更新（带进度事件） */
export async function downloadUpdate(
  url: string,
  expectedSize: number,
  latestVersion: string,
): Promise<string> {
  // 并发守卫：已有下载在飞时返回同一个 Promise，调用方 await 后拿到真实路径。
  if (_inflightDownload) {
    return _inflightDownload;
  }

  const task = (async (): Promise<string> => {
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
        exeSize: expectedSize,
      });
      // 持久化"已下载就绪"信息，供页面切换后恢复"立即安装"、避免重新下载
      saveReadyDownload({
        version: latestVersion,
        exePath: filePath,
        exeSize: expectedSize,
      });
    } catch (e: any) {
      setState({ phase: "error", error: String(e) });
      throw e;
    } finally {
      onProgress(); // 清理进度监听
    }

    return filePath;
  })();

  _inflightDownload = task;
  try {
    return await task;
  } finally {
    _inflightDownload = null;
  }
}

/** 触发安装流程：写 pending 标记 + 启动安装引导脚本 + 自杀退出（脚本装完自动重启新版本） */
export async function installUpdate(
  version: string,
  exePath: string,
  exeSize: number,
): Promise<void> {
  // 点安装前再确认安装包仍在：可能下载后隔了很久，文件已被系统清理。
  // 失效时不要退出进程，清掉就绪状态让用户可以直接重新下载。
  const valid = await isDownloadedFileValid(exePath, exeSize);
  if (!valid) {
    invalidateReadyDownload();
    throw new Error("安装包不存在或已被系统清理，请重新下载更新");
  }
  // 安装前最后核对远端：已就绪包可能已过期（下载后远端又发了更高版本）。
  // 过期时作废并改下最新包，不退出进程安装旧版；网络失败不阻塞安装。
  try {
    const latest = await checkUpdate(getCurrentVersion());
    if (
      latest.update_available &&
      isNewerVersion(latest.latest_version, version) &&
      latest.exe_url
    ) {
      clearReadyDownload();
      downloadUpdate(
        latest.exe_url,
        latest.exe_size,
        latest.latest_version,
      ).catch((e) => {
        console.warn("[Update] Refresh download failed:", e);
        // 旧包已作废、新包又没下成：回到 idle，让周期检查下一轮自动重试；
        // 停在 error 会让 checkAndMaybeDownload 永远不再发起检查。
        setState({ phase: "idle", error: "" });
      });
      throw new Error(
        `发现更高版本 ${latest.latest_version}，已作废过期安装包并开始下载最新版，完成后请再点安装`,
      );
    }
  } catch (e) {
    if (e instanceof Error && e.message.includes("发现更高版本")) throw e;
    // 检查失败（离线/限流）→ 不阻塞，按已就绪包安装
  }
  // 安装已发起：一并清掉「可用」标记，否则标题栏徽章会在退出前闪回「可下载」
  setState({ phase: "idle", updateAvailable: false });
  clearReadyDownload(); // 安装已发起，清除就绪标记
  try {
    await invoke("update_install", { version, exePath, exeSize });
  } catch (e: any) {
    const msg = String(e?.message ?? e);
    // 后端兜底校验发现安装包已失效：恢复可更新状态，避免界面卡在「不可更新」
    if (msg.includes("安装包")) {
      invalidateReadyDownload();
    }
    throw e;
  }
}

/** 读取 pending 标记（应用启动时调用） */
export async function readPending(): Promise<UpdatePending | null> {
  return invoke<UpdatePending | null>("update_pending_status");
}

/** 清除 pending 标记（处理完成后调用；残留=上次更新未完成） */
export async function clearPending(): Promise<void> {
  await invoke("update_clear_pending");
}

/** 读取安装成功标记（仅安装引导脚本在真正装完并启动新版后写入） */
export async function readSuccess(): Promise<string | null> {
  return invoke<string | null>("update_success_status");
}

/** 清除安装成功标记（成功提示展示后调用） */
export async function clearSuccess(): Promise<void> {
  await invoke("update_clear_success");
}

/** 读取安装失败标记（引导脚本确认 exit 非 0 或文件未替换时写入，JSON 原文） */
export async function readFailed(): Promise<string | null> {
  return invoke<string | null>("update_failed_status");
}

/** 清除安装失败标记（失败提示展示后调用） */
export async function clearFailed(): Promise<void> {
  await invoke("update_clear_failed");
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
 * 一次「检查 → 按需下载」的组合。启动流程与周期检测共用它，
 * 避免两条路径在「要不要下载」「已就绪就不再下」上出现分叉。
 *
 * 返回是否发现有可用新版（无论最终有没有下载）。
 */
async function checkAndMaybeDownload(): Promise<boolean> {
  // 开关关闭 → 完全不做后台检查（开关语义是「自动检查 + 自动下载」，
  // 只关一半会让用户以为关了却仍在联网请求 Gitee）。
  // 手动「检查更新」走 checkUpdate，不受此开关影响。
  if (!isAutoUpdateEnabled()) return false;

  // 安装包已就绪或正在下载：本周期无事可做。重复检查会把「下载中 45%」
  // 打回 checking，进度条直接消失。
  if (_downloadState.phase === "downloading") {
    return false;
  }
  if (_downloadState.phase === "ready") {
    const ready = getReadyDownload();
    // 已就绪也要周期核对远端：就绪后远端可能又发了更高版本（692 就绪、
    // 693 已发布），作废旧包改下最新版，一次安装直达最新。仅在确认有
    // 更高版本时作废；无更新/检查失败保持就绪不动。
    if (!ready) return false;
    const result = await checkUpdate(getCurrentVersion());
    // checkUpdate 内部已把「就绪版本落后于远端最新」的记录作废；
    // 仍是最新就绪包则保持不动（文件被清理时它也已回落到可下载态）。
    if (getReadyDownload()) return result.update_available;
    if (!result.update_available || !result.exe_url) {
      return result.update_available;
    }
    downloadUpdate(result.exe_url, result.exe_size, result.latest_version).catch(
      (e) => {
        console.warn("[Update] Refresh download failed:", e);
        setState({ phase: "idle", error: "" });
      },
    );
    return true;
  }

  const result = await checkUpdate(getCurrentVersion());
  if (!result.update_available) return false;

  if (!result.exe_url) {
    // 没有 GUI 安装包 → 跳过（可能只是 CLI 更新）
    console.log("[Update] New version but no GUI EXE asset, skip");
    return true;
  }

  // 后台自动下载（不阻塞调用方）
  downloadUpdate(result.exe_url, result.exe_size, result.latest_version).catch(
    (e) => {
      console.warn("[Update] Auto-download failed:", e);
    },
  );
  return true;
}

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

  // ── 第二步 + 第三步：检查并按需下载 ──
  try {
    await checkAndMaybeDownload();
  } catch (e) {
    // 检查失败不影响主流程
    console.warn("[Update] Check failed:", e);
  }
}

// =============================================================================
// 周期检测（GUI 长期开着时，启动那一次检查早就过期了）
// =============================================================================

/**
 * 周期检测间隔：25 分钟。
 *
 * 为什么不是更短：GUI 与 TUI/REPL 共用同一口径（`UPDATE_CHECK_INTERVAL_SECS`），
 * 用户在不同入口感知新版本的时效必须一致。Gitee 匿名请求有限流（见后端
 * update.rs 的 403 兜底），25 分钟约合每小时 2.4 次，是「发布当天想升级」
 * 与「别把匿名额度耗光」之间的折中。
 */
export const UPDATE_CHECK_INTERVAL_MS = 25 * 60 * 1000;

/** 周期检测的停止函数（防止重复启动多个定时器） */
let _periodicStop: (() => void) | null = null;

/** 正在飞行的检查请求；周期检测与手动点击共用它做请求级去重 */
let _checkInFlightPromise: Promise<UpdateCheckResult> | null = null;

/**
 * 启动周期检测，返回停止函数。
 *
 * 用「跑完再排下一次」的链式 setTimeout，而不是 setInterval：
 * 单次检查最长 15s（后端超时），setInterval 在慢网络下会让请求堆叠，
 * 且上一轮没回来时又发下一轮，状态互相覆盖。链式调度还有一层好处——
 * 机器休眠/挂起导致的定时器漂移只表现为「这一轮晚到」，不会像 setInterval
 * 那样唤醒后一次性补跑积压的多轮。
 *
 * 窗口长时间在后台时不空转：靠 document.visibilityState，切回前台立刻
 * 检查一次而不是干等下一个整点（用户回来时最想知道有没有新版本）。
 *
 * 重复调用是幂等的：已有定时器时先停掉再起新的，不会出现两个循环。
 */
export function startPeriodicUpdateCheck(
  intervalMs: number = UPDATE_CHECK_INTERVAL_MS,
): () => void {
  _periodicStop?.();

  let stopped = false;
  let timer: ReturnType<typeof setTimeout> | null = null;

  const schedule = () => {
    if (stopped) return;
    timer = setTimeout(runOnce, intervalMs);
  };

  const runOnce = async () => {
    if (stopped) return;
    timer = null;
    try {
      // 与手动检查撞车时由 checkUpdate 的请求级去重合并成一次请求，
      // 这里不需要再判「是否正在检查」。
      await checkAndMaybeDownload();
    } catch (e) {
      // 周期检测失败必须静默：这是后台行为，弹错误只会制造噪音。
      // 网络恢复后下一轮自然成功。
      console.warn("[Update] Periodic check failed:", e);
    } finally {
      schedule();
    }
  };

  const stop = () => {
    stopped = true;
    if (timer !== null) {
      clearTimeout(timer);
      timer = null;
    }
    if (typeof document !== "undefined" && document.removeEventListener) {
      document.removeEventListener("visibilitychange", onVisibility);
    }
  };

  // 切回前台：把等待中的定时器换成「立即检查」。
  // 只在真正有定时器在等的时候换（正在下载/检查时不打断）；
  // `document.hidden` 为 false 才是回到前台。
  const onVisibility = () => {
    if (stopped || document.visibilityState !== "visible") return;
    if (timer === null) return; // 已经在一轮里跑，不加塞
    clearTimeout(timer);
    timer = setTimeout(runOnce, 0);
  };

  if (typeof document !== "undefined" && document.addEventListener) {
    document.addEventListener("visibilitychange", onVisibility);
  }

  const wrappedStop = () => {
    stop();
    if (_periodicStop === wrappedStop) _periodicStop = null;
  };
  _periodicStop = wrappedStop;
  schedule();
  return wrappedStop;
}

/** 停止周期检测（应用卸载时调用） */
export function stopPeriodicUpdateCheck(): void {
  _periodicStop?.();
  _periodicStop = null;
}
