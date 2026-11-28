// =============================================================================
// 更新设置组件（Settings → "更新" Tab）
// =============================================================================

import { useState, useEffect, useCallback } from "react";
import {
  FiRefreshCw,
  FiDownload,
  FiCheck,
  FiAlertCircle,
  FiLoader,
  FiArrowDown,
} from "react-icons/fi";
import { toast } from "./Toast";
import {
  isAutoUpdateEnabled,
  setAutoUpdateEnabled,
  checkUpdate,
  downloadUpdate,
  installUpdate,
  getCurrentVersion,
  subscribeUpdate,
  getDownloadState,
  getReadyDownload,
  getLastCheckResult,
  type UpdateCheckResult,
} from "../services/update";

interface UpdateSettingsProps {
  onClose?: () => void;
}

/** 根据已下载就绪信息构造一个"可安装"状态，供页面切换后恢复 UI */
function buildReadyCheckResult(
  ready: NonNullable<ReturnType<typeof getReadyDownload>>,
  currentVersion: string,
): UpdateCheckResult {
  return {
    current_version: currentVersion,
    latest_version: ready.version,
    update_available: true,
    release_url: "",
    body: "",
    exe_url: "",
    cli_zip_url: "",
    exe_size: ready.exeSize,
    cli_zip_size: 0,
  };
}

export function UpdateSettings({ onClose: _onClose }: UpdateSettingsProps) {
  const [autoEnabled, setAutoEnabled] = useState(isAutoUpdateEnabled());
  // 初始化 from: 持久化就绪信息 → 全局最近一次检查结果。
  // 后者是周期检测的落点：没有它，后台周期检测到的新版本进设置页就看不见，
  // 用户还得自己再点一次「检查更新」。
  const [checkResult, setCheckResult] = useState<UpdateCheckResult | null>(() => {
    const ready = getReadyDownload();
    if (ready && getDownloadState().phase === "ready") {
      return buildReadyCheckResult(ready, getCurrentVersion());
    }
    return getLastCheckResult();
  });
  const [state, setState] = useState(getDownloadState());

  // 订阅全局下载状态
  useEffect(() => {
    const unsub = subscribeUpdate((s) => setState(s));
    return unsub;
  }, []);

  // 设置页打开期间可能正好被周期检测命中：只订阅下载状态的话，后台查到的
  // 新版本要退出设置页再进来才看得见。这里跟随全局结果同步刷新。
  // 用全局结果做等价比较，避免每次进度事件（percent 变化）都重置 checkResult。
  const [stateLatestVersion, setStateLatestVersion] = useState(getDownloadState().latestVersion);
  useEffect(() => {
    if (state.latestVersion === stateLatestVersion) return;
    setStateLatestVersion(state.latestVersion);
    const latest = getLastCheckResult();
    if (latest && latest.latest_version === state.latestVersion) {
      setCheckResult(latest);
    }
  }, [state.latestVersion, stateLatestVersion]);

  const [checking, setChecking] = useState(false);

  // 手动检查更新
  const handleCheck = useCallback(async () => {
    setChecking(true);
    try {
      const cv = getCurrentVersion();
      const result = await checkUpdate(cv);
      setCheckResult(result);
      if (!result.update_available) {
        toast("success", "已是最新版本", 2500);
      } else {
        toast(
          "info",
          `发现新版本 ${result.latest_version}，可升级（当前 ${result.current_version}）`,
          3500,
        );
      }
    } catch (e: any) {
      toast("error", `检查更新失败: ${e.message ?? e}`);
    } finally {
      setChecking(false);
    }
  }, []);

  // 手动开始下载
  const handleDownload = useCallback(async () => {
    if (!checkResult?.update_available) {
      toast("info", "请先检查更新");
      return;
    }
    if (!checkResult.exe_url) {
      toast("error", "未找到 GUI 安装包资源");
      return;
    }
    try {
      await downloadUpdate(
        checkResult.exe_url,
        checkResult.exe_size,
        checkResult.latest_version,
      );
      toast("success", `更新下载完成，可以安装 ${checkResult.latest_version}`, 3000);
    } catch (e: any) {
      toast("error", `下载失败: ${e.message ?? e}`);
    }
  }, [checkResult]);

  // 立即安装（触发退出 + PowerShell 脚本接管）
  const handleInstall = useCallback(async () => {
    if (state.phase !== "ready" || !state.exePath) {
      toast("info", "请先完成下载");
      return;
    }
    // 简单确认
    const confirmed = window.confirm(
      `即将退出 SinoCode 并安装 ${state.latestVersion}。\n如有正在运行的任务，建议先保存或取消。\n\n确定继续？`,
    );
    if (!confirmed) return;

    toast("info", "正在退出以安装更新...", 2000);
    try {
      await installUpdate(state.latestVersion, state.exePath, state.exeSize);
    } catch (e: any) {
      toast("error", `安装触发失败: ${e.message ?? e}`);
    }
  }, [state]);

  const bytesStr = (b: number) => {
    if (b <= 0) return "";
    if (b < 1024) return `${b} B`;
    if (b < 1024 * 1024) return `${(b / 1024).toFixed(1)} KB`;
    return `${(b / (1024 * 1024)).toFixed(1)} MB`;
  };

  return (
    <div className="space-y-5">
      {/* 标题 */}
      <div className="flex items-center gap-2">
        <FiRefreshCw className="w-4 h-4 text-accent" />
        <span className="text-sm font-medium">自动更新</span>
      </div>

      {/* 开关 */}
      <div className="flex items-start justify-between gap-3 p-3 bg-surface-hover border border-border rounded-lg">
        <div className="flex-1">
          <div className="text-sm font-medium">允许自动更新</div>
          <div className="text-xs text-text-tertiary mt-1 leading-relaxed">
            启动时自动检查 Gitee 最新版本，程序持续运行期间每 25 分钟再查一次，
            发现新版后后台下载安装包。下载完成后帮助菜单右侧会出现绿色徽章提示。
          </div>
        </div>
        <button
          type="button"
          onClick={() => {
            const next = !autoEnabled;
            setAutoEnabled(next);
            setAutoUpdateEnabled(next);
          }}
          className={`relative w-10 h-5 rounded-full transition-colors flex-shrink-0 mt-0.5 ${
            autoEnabled ? "bg-accent" : "bg-border"
          }`}
          title={autoEnabled ? "已开启自动更新" : "已关闭自动更新"}
          aria-pressed={autoEnabled}
        >
          <span
            className={`absolute left-0.5 top-0.5 w-4 h-4 bg-white rounded-full shadow-sm transition-transform duration-200 ${
              autoEnabled ? "translate-x-5" : ""
            }`}
          />
        </button>
      </div>

      {/* 当前版本 */}
      <div className="flex items-center justify-between p-3 border border-border rounded-lg">
        <div className="flex items-center gap-2">
          <span className="text-xs text-text-tertiary">当前版本</span>
          <span className="text-sm font-medium">{getCurrentVersion()}</span>
        </div>
        <button
          type="button"
          onClick={handleCheck}
          disabled={checking || state.phase === "downloading"}
          className="flex items-center gap-1.5 px-3 py-1.5 text-xs rounded bg-accent/15 text-accent hover:bg-accent/25 transition-colors disabled:opacity-50 disabled:cursor-not-allowed"
        >
          {checking ? (
            <FiLoader className="w-3.5 h-3.5 animate-spin" />
          ) : (
            <FiRefreshCw className="w-3.5 h-3.5" />
          )}
          {checking ? "检查中..." : "检查更新"}
        </button>
      </div>

      {/* 检查结果 */}
      {checkResult && !checking && (
        <div
          className={`p-3 border rounded-lg ${
            checkResult.update_available
              ? "border-accent/40 bg-accent/5"
              : "border-border bg-surface-hover"
          }`}
        >
          {checkResult.update_available ? (
            <div className="space-y-2">
              <div className="flex items-center gap-2">
                <FiArrowDown className="w-4 h-4 text-accent" />
                <span className="text-sm font-medium">
                  发现新版本 {checkResult.latest_version}
                </span>
                {checkResult.exe_size > 0 && (
                  <span className="text-xs text-text-tertiary">
                    ({bytesStr(checkResult.exe_size)})
                  </span>
                )}
              </div>

              {/* 下载进度 */}
              {state.phase === "downloading" && (
                <div className="mt-2">
                  <div className="flex items-center justify-between text-xs text-text-tertiary mb-1">
                    <span className="flex items-center gap-1">
                      <FiLoader className="w-3 h-3 animate-spin" />
                      下载中...
                    </span>
                    <span>{state.percent.toFixed(0)}%</span>
                  </div>
                  <div className="w-full h-1.5 bg-border rounded-full overflow-hidden">
                    <div
                      className="h-full bg-accent rounded-full transition-all"
                      style={{ width: `${state.percent}%` }}
                    />
                  </div>
                </div>
              )}

              {/* 下载完成 */}
              {state.phase === "ready" && (
                <div className="flex items-center gap-2 mt-2">
                  <FiCheck className="w-4 h-4 text-success" />
                  <span className="text-xs text-text-tertiary">
                    安装包已就绪：{state.exePath}
                  </span>
                </div>
              )}

              {/* 操作按钮 */}
              <div className="flex gap-2 pt-1">
                {state.phase === "idle" && (
                  <button
                    type="button"
                    onClick={handleDownload}
                    className="flex items-center gap-1.5 px-3 py-1.5 text-xs rounded bg-accent/15 text-accent hover:bg-accent/25 transition-colors"
                  >
                    <FiDownload className="w-3.5 h-3.5" />
                    下载
                  </button>
                )}
                {state.phase === "ready" && (
                  <button
                    type="button"
                    onClick={handleInstall}
                    className="flex items-center gap-1.5 px-3 py-1.5 text-xs rounded bg-success/20 text-success hover:bg-success/30 transition-colors"
                  >
                    <FiCheck className="w-3.5 h-3.5" />
                    立即安装并重启
                  </button>
                )}
                {state.phase === "error" && (
                  <div className="flex items-center gap-1.5 text-xs text-error">
                    <FiAlertCircle className="w-3.5 h-3.5" />
                    {state.error}
                  </div>
                )}
                {checkResult.release_url && (
                  <a
                    href={checkResult.release_url}
                    target="_blank"
                    rel="noopener noreferrer"
                    className="flex items-center gap-1.5 px-3 py-1.5 text-xs rounded border border-border text-text-secondary hover:bg-surface-hover transition-colors"
                  >
                    查看发布记录
                  </a>
                )}
              </div>
            </div>
          ) : (
            <div className="flex items-center gap-2 text-sm">
              <FiCheck className="w-4 h-4 text-success" />
              <span>已是最新版本 {checkResult.latest_version}</span>
            </div>
          )}
        </div>
      )}

      {/* 说明 */}
      <div className="text-xs text-text-tertiary leading-relaxed border-t border-border pt-3">
        更新流程：下载安装包 → 关闭当前程序 → 静默卸载旧版 → 安装新版 → 自动重启。
        用户数据（配置、记忆、插件）会自动保留。
      </div>
    </div>
  );
}
