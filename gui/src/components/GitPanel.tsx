import { useState, useEffect, useCallback, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { toast, toastApi, TOAST_DURATION } from "./Toast";
import { ConfirmDialog } from "./ConfirmDialog";
import { accessibleClick } from "../utils/a11y";
import {
  FiX,
  FiGitBranch,
  FiRefreshCw,
  FiCheck,
  FiFile,
  FiUpload,
  FiDownload,
  FiArchive,
  FiClock,
  FiChevronDown,
  FiChevronRight,
} from "react-icons/fi";

interface GitStatusEntry {
  status: string;
  file: string;
}

interface GitLogEntry {
  hash: string;
  author: string;
  date: string;
  message: string;
}

interface GitPanelProps {
  onClose: () => void;
}

type ConfirmAction =
  | { type: "push" }
  | { type: "pull" }
  | { type: "checkout"; branch: string }
  | { type: "stashDrop" };

export default function GitPanel({ onClose }: GitPanelProps) {
  const [isRepo, setIsRepo] = useState<boolean | null>(null); // null = 正在检查, true/false = 结果
  const [branch, setBranch] = useState("");
  const [branches, setBranches] = useState<string[]>([]);
  const [statusEntries, setStatusEntries] = useState<GitStatusEntry[]>([]);
  const [selectedFiles, setSelectedFiles] = useState<Set<string>>(new Set());
  const [diffContent, setDiffContent] = useState<string>("");
  const [diffFile, setDiffFile] = useState<string>("");
  const [commitMessage, setCommitMessage] = useState("");
  const [loading, setLoading] = useState(false);
  const [committing, setCommitting] = useState(false);
  const [pushing, setPushing] = useState(false);
  const [pulling, setPulling] = useState(false);
  const [confirmAction, setConfirmAction] = useState<ConfirmAction | null>(null);
  const [showBranchList, setShowBranchList] = useState(false);
  const [showStash, setShowStash] = useState(false);
  const [stashList, setStashList] = useState<string>("");
  const [initLoading, setInitLoading] = useState(false);

  // 提交历史
  const [logEntries, setLogEntries] = useState<GitLogEntry[]>([]);
  const [showLog, setShowLog] = useState(false);
  const [loadingLog, setLoadingLog] = useState(false);

  // 组件挂载状态，防止卸载后 setState
  const isMountedRef = useRef(true);
  useEffect(() => {
    isMountedRef.current = true;
    return () => {
      isMountedRef.current = false;
    };
  }, []);

  const refresh = useCallback(async () => {
    setLoading(true);
    try {
      // 先检查是否为 Git 仓库
      const repo = await invoke<boolean>("git_is_repo");
      if (!isMountedRef.current) return;
      if (!repo) {
        setIsRepo(false);
        setBranch("");
        setStatusEntries([]);
        setBranches([]);
        return;
      }
      setIsRepo(true);
      // R12-F18: 使用 allSettled 避免单点失败导致全部状态无法加载
      const [branchResult, entriesResult, branchListResult] = await Promise.allSettled([
        invoke<string>("git_branch"),
        invoke<GitStatusEntry[]>("git_status"),
        invoke<string[]>("git_branch_list"),
      ]);
      if (!isMountedRef.current) return;
      // 部分成功时设置对应状态
      if (branchResult.status === "fulfilled") setBranch(branchResult.value);
      if (entriesResult.status === "fulfilled") setStatusEntries(entriesResult.value);
      if (branchListResult.status === "fulfilled") setBranches(branchListResult.value);
      // 全部失败时显示错误提示
      if (
        branchResult.status === "rejected" &&
        entriesResult.status === "rejected" &&
        branchListResult.status === "rejected"
      ) {
        const errMsg = String(branchResult.reason);
        if (errMsg.includes("No such file or directory") || errMsg.includes("系统找不到指定的文件") || errMsg.includes("not found") || errMsg.includes("无法找到")) {
          toastApi.git("未检测到 Git，请安装 Git 后重启应用", TOAST_DURATION.extended);
        } else if (errMsg.includes("timeout") || errMsg.includes("超时")) {
          toastApi.git("Git 操作超时，请检查仓库大小或网络连接", TOAST_DURATION.action);
        } else {
          toastApi.git(`Git 状态加载失败：${errMsg}`, TOAST_DURATION.action);
        }
      }
    } finally {
      if (isMountedRef.current) {
        setLoading(false);
      }
    }
  }, []);

  // 初始化 Git 仓库
  const initRepo = useCallback(async () => {
    setInitLoading(true);
    try {
      await invoke("git_init");
      toast("success", "Git 仓库初始化成功");
      // 重新检查并加载状态
      await refresh();
    } catch (e) {
      toast("error", `初始化 Git 仓库失败: ${e}`);
    } finally {
      if (isMountedRef.current) {
        setInitLoading(false);
      }
    }
  }, [refresh]);

  useEffect(() => {
    refresh();
  }, [refresh]);

  const viewDiff = useCallback(async (file: string) => {
    try {
      const diff = await invoke<string>("git_diff", { file });
      if (!isMountedRef.current) return;
      setDiffContent(diff);
      setDiffFile(file);
    } catch (err) {
      toast("error", `获取 diff 失败: ${err}`);
    }
  }, []);

  const toggleFileSelect = (file: string) => {
    setSelectedFiles((prev) => {
      const next = new Set(prev);
      if (next.has(file)) next.delete(file);
      else next.add(file);
      return next;
    });
  };

  const handleCommit = async () => {
    if (selectedFiles.size === 0) {
      toast("error", "请选择至少一个文件");
      return;
    }
    if (!commitMessage.trim()) {
      toast("error", "请输入提交信息");
      return;
    }
    setCommitting(true);
    try {
      await invoke("git_commit", {
        files: Array.from(selectedFiles),
        message: commitMessage.trim(),
      });
      if (!isMountedRef.current) return;
      toast("success", `已提交 ${selectedFiles.size} 个文件`);
      setCommitMessage("");
      setSelectedFiles(new Set());
      refresh();
    } catch (err) {
      toast("error", `提交失败: ${err}`);
    } finally {
      if (isMountedRef.current) {
        setCommitting(false);
      }
    }
  };

  // 执行确认操作
  const executeConfirmedAction = async () => {
    if (!confirmAction) return;
    const action = confirmAction;
    setConfirmAction(null);

    try {
      switch (action.type) {
        case "push":
          setPushing(true);
          await invoke<string>("git_push");
          if (!isMountedRef.current) return;
          toast("success", "已推送到远程仓库");
          break;
        case "pull":
          setPulling(true);
          const pullResult = await invoke<string>("git_pull");
          if (!isMountedRef.current) return;
          toast("success", pullResult || "拉取完成");
          refresh();
          break;
        case "checkout":
          await invoke("git_checkout", { branch: action.branch });
          if (!isMountedRef.current) return;
          toast("success", `已切换到分支: ${action.branch}`);
          setShowBranchList(false);
          refresh();
          break;
        case "stashDrop":
          await invoke<string>("git_stash", { action: "drop" });
          if (!isMountedRef.current) return;
          toast("success", "已丢弃最近的 stash");
          loadStashList();
          break;
      }
    } catch (err) {
      toast("error", `操作失败: ${err}`);
    } finally {
      if (isMountedRef.current) {
        setPushing(false);
        setPulling(false);
      }
    }
  };

  const loadStashList = async () => {
    try {
      const result = await invoke<string>("git_stash", { action: "list" });
      if (!isMountedRef.current) return;
      setStashList(result || "暂无 stash 记录");
    } catch (err) {
      if (!isMountedRef.current) return;
      setStashList(`加载失败: ${err}`);
    }
  };

  const handleStashAction = async (action: "push" | "pop") => {
    try {
      const result = await invoke<string>("git_stash", { action });
      if (!isMountedRef.current) return;
      toast("success", result || `${action} 完成`);
      if (action === "pop") {
        refresh();
      }
      loadStashList();
    } catch (err) {
      toast("error", `stash ${action} 失败: ${err}`);
    }
  };

  const loadLog = async () => {
    setLoadingLog(true);
    try {
      const entries = await invoke<GitLogEntry[]>("git_log", { max_count: 30 });
      if (!isMountedRef.current) return;
      setLogEntries(entries);
    } catch (err) {
      toast("error", `加载提交历史失败: ${err}`);
    } finally {
      if (isMountedRef.current) {
        setLoadingLog(false);
      }
    }
  };

  const toggleLog = () => {
    const newShow = !showLog;
    setShowLog(newShow);
    if (newShow && logEntries.length === 0) {
      loadLog();
    }
  };

  const toggleStash = () => {
    const newShow = !showStash;
    setShowStash(newShow);
    if (newShow && !stashList) {
      loadStashList();
    }
  };

  const statusLabel = (status: string): { label: string; color: string } => {
    const s = status.trim();
    if (s === "M" || s === "MM" || s === "AM") return { label: "修改", color: "text-warning" };
    if (s === "A" || s === "??") return { label: "新增", color: "text-success" };
    if (s === "D") return { label: "删除", color: "text-error" };
    if (s === "R") return { label: "重命名", color: "text-info" };
    return { label: s, color: "text-text-secondary" };
  };

  const confirmTitle = confirmAction?.type === "push"
    ? "确认推送"
    : confirmAction?.type === "pull"
    ? "确认拉取"
    : confirmAction?.type === "checkout"
    ? "确认切换分支"
    : "确认丢弃 stash";

  const confirmMessage = (() => {
    if (!confirmAction) return "";
    switch (confirmAction.type) {
      case "push": return "推送本地提交到远程仓库？";
      case "pull": return "从远程仓库拉取并合并？";
      case "checkout": return `切换到分支 "${confirmAction.branch}"？未提交的变更可能导致冲突。`;
      case "stashDrop": return "丢弃最近的 stash 条目？此操作不可撤销。";
    }
  })();

  return (
    <div className="flex flex-col h-full bg-surface text-text">
      {/* 头部 */}
      <div className="flex items-center justify-between px-3 py-2 border-b border-border">
        <div className="flex items-center gap-2 min-w-0">
          <FiGitBranch className="w-4 h-4 text-accent flex-shrink-0" />
          <span className="text-sm font-semibold truncate">{branch || "(unknown)"}</span>
          {branches.length > 0 && (
            <button
            onClick={() => setShowBranchList(!showBranchList)}
            className="text-text-tertiary hover:text-text"
            title="切换分支"
            aria-label="切换分支"
          >
            {showBranchList ? <FiChevronDown className="w-3 h-3" /> : <FiChevronRight className="w-3 h-3" />}
          </button>
          )}
        </div>
        <div className="flex items-center gap-1">
          <button
            onClick={() => setConfirmAction({ type: "push" })}
            disabled={pushing}
            title={pushing ? "推送中..." : "推送 (git push)"}
            aria-label={pushing ? "推送中" : "推送到远程仓库"}
            className="p-1 text-text-secondary hover:text-success rounded disabled:opacity-50"
          >
            <FiUpload className="w-3.5 h-3.5" />
          </button>
          <button
            onClick={() => setConfirmAction({ type: "pull" })}
            disabled={pulling}
            title={pulling ? "拉取中..." : "拉取 (git pull)"}
            aria-label={pulling ? "拉取中" : "从远程仓库拉取"}
            className="p-1 text-text-secondary hover:text-info rounded disabled:opacity-50"
          >
            <FiDownload className="w-3.5 h-3.5" />
          </button>
          <button
            onClick={refresh}
            className="p-1 text-text-secondary hover:text-text rounded"
            title="刷新"
            aria-label="刷新 Git 状态"
          >
            <FiRefreshCw className={`w-3.5 h-3.5 ${loading ? "animate-spin" : ""}`} />
          </button>
          <button
            onClick={onClose}
            className="p-1 text-text-secondary hover:text-text rounded"
            title="关闭"
            aria-label="关闭 Git 面板"
          >
            <FiX className="w-4 h-4" />
          </button>
        </div>
      </div>

      {/* 非 Git 仓库状态：显示初始化引导 */}
      {isRepo === false && (
        <div className="flex flex-col items-center justify-center flex-1 gap-4 px-6 text-center">
          <FiGitBranch className="w-12 h-12 text-text-tertiary" />
          <p className="text-sm text-text-secondary">当前目录不是 Git 仓库</p>
          <p className="text-xs text-text-tertiary">初始化 Git 仓库后即可使用版本管理功能</p>
          <button
            onClick={initRepo}
            disabled={initLoading}
            className="px-4 py-2 text-sm font-medium text-white bg-accent rounded hover:bg-accent-hover disabled:opacity-50 disabled:cursor-not-allowed"
          >
            {initLoading ? "初始化中..." : "初始化 Git 仓库"}
          </button>
        </div>
      )}

      {/* Git 仓库内容 */}
      {isRepo === true && (
        <div className="border-b border-border max-h-40 overflow-auto bg-surface-active/50">
          {branches.map((b) => (
            <div
              key={b}
              className={`flex items-center gap-2 px-3 py-1 cursor-pointer text-xs hover:bg-surface-hover ${
                b === branch ? "text-accent font-medium" : "text-text-secondary"
              }`}
              aria-selected={b === branch}
              {...accessibleClick(() => {
                if (b !== branch) {
                  setConfirmAction({ type: "checkout", branch: b });
                } else {
                  setShowBranchList(false);
                }
              })}
            >
              <FiGitBranch className="w-3 h-3" />
              {b}
              {b === branch && <span className="text-text-tertiary ml-auto">当前</span>}
            </div>
          ))}
        </div>
      )}

      {/* 文件列表 */}
      <div className="flex-1 overflow-auto px-2 py-1">
        {statusEntries.length === 0 ? (
          <div className="flex items-center justify-center h-full text-text-tertiary text-xs">
            工作区干净，无变更
          </div>
        ) : (
          statusEntries.map((entry) => {
            const { label, color } = statusLabel(entry.status);
            const isSelected = selectedFiles.has(entry.file);
            return (
              <div
                key={entry.file}
                className={`flex items-center gap-2 px-2 py-1 rounded cursor-pointer text-xs ${
                  isSelected ? "bg-accent/20" : "hover:bg-surface-hover"
                }`}
                onClick={() => toggleFileSelect(entry.file)}
                onKeyDown={(e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); toggleFileSelect(entry.file); } }}
                tabIndex={0}
                role="button"
              >
                <input
                  type="checkbox"
                  checked={isSelected}
                  onChange={() => {}}
                  className="w-3 h-3"
                  onClick={(e) => e.stopPropagation()}
                />
                <span className={`font-mono ${color} min-w-[40px]`}>{label}</span>
                <span className="flex-1 truncate font-mono text-text-secondary">
                  {entry.file}
                </span>
                <button
                  onClick={(e) => {
                    e.stopPropagation();
                    viewDiff(entry.file);
                  }}
                  className="text-text-tertiary hover:text-text"
                  title="查看 diff"
                  aria-label={`查看 ${entry.file} 的 diff`}
                >
                  <FiFile className="w-3 h-3" />
                </button>
              </div>
            );
          })
        )}
      </div>

      {/* Diff 预览 */}
      {diffFile && (
        <div className="border-t border-border max-h-[30%] overflow-auto">
          <div className="flex items-center justify-between px-2 py-1 bg-surface-active">
            <span className="text-xs font-mono text-text-secondary truncate">
              {diffFile}
            </span>
            <button
              onClick={() => {
                setDiffFile("");
                setDiffContent("");
              }}
              className="text-text-tertiary hover:text-text"
              aria-label="关闭 diff 预览"
              title="关闭 diff 预览"
            >
              <FiX className="w-3 h-3" />
            </button>
          </div>
          <pre className="text-xs font-mono px-2 py-1 overflow-auto">
            {diffContent.split("\n").map((line, i) => (
              <div
                key={i}
                className={
                  line.startsWith("+")
                    ? "text-success bg-success/10"
                    : line.startsWith("-")
                    ? "text-error bg-error/10"
                    : "text-text-secondary"
                }
              >
                {line || " "}
              </div>
            ))}
          </pre>
        </div>
      )}

      {/* Stash 管理 */}
      {showStash && (
        <div className="border-t border-border p-2 space-y-2 bg-surface-active/30">
          <div className="flex items-center justify-between">
            <span className="text-xs font-medium text-text-secondary flex items-center gap-1">
              <FiArchive className="w-3 h-3" /> Stash 管理
            </span>
            <div className="flex gap-1">
              <button
                onClick={() => handleStashAction("push")}
                className="px-2 py-0.5 text-[10px] bg-accent/20 text-accent rounded hover:bg-accent/30"
              >
                暂存
              </button>
              <button
                onClick={() => handleStashAction("pop")}
                className="px-2 py-0.5 text-[10px] bg-success/20 text-success rounded hover:bg-success/30"
              >
                恢复
              </button>
              <button
                onClick={() => setConfirmAction({ type: "stashDrop" })}
                className="px-2 py-0.5 text-[10px] bg-error/20 text-error rounded hover:bg-error/30"
              >
                丢弃
              </button>
            </div>
          </div>
          <pre className="text-[10px] font-mono text-text-tertiary max-h-20 overflow-auto whitespace-pre-wrap">
            {stashList}
          </pre>
        </div>
      )}

      {/* 提交历史 */}
      {showLog && (
        <div className="border-t border-border max-h-[35%] overflow-auto bg-surface-active/30">
          <div className="flex items-center justify-between px-2 py-1 sticky top-0 bg-surface-active">
            <span className="text-xs font-medium text-text-secondary flex items-center gap-1">
              <FiClock className="w-3 h-3" /> 提交历史
            </span>
            <button
              onClick={loadLog}
              className="text-text-tertiary hover:text-text text-[10px]"
            >
              刷新
            </button>
          </div>
          {loadingLog ? (
            <div className="px-2 py-3 text-center text-xs text-text-tertiary">加载中...</div>
          ) : logEntries.length === 0 ? (
            <div className="px-2 py-3 text-center text-xs text-text-tertiary">暂无提交记录</div>
          ) : (
            logEntries.map((entry) => (
              <div key={entry.hash} className="px-2 py-1 border-b border-border/30 text-xs">
                <div className="flex items-center gap-2">
                  <span className="font-mono text-accent text-[10px]">
                    {entry.hash.slice(0, 7)}
                  </span>
                  <span className="text-text-tertiary text-[10px]">{entry.date}</span>
                  <span className="text-text-tertiary text-[10px] truncate">{entry.author}</span>
                </div>
                <div className="text-text-secondary truncate mt-0.5">{entry.message}</div>
              </div>
            ))
          )}
        </div>
      )}

      {/* 底部工具栏 */}
      {isRepo === true && (
      <div className="border-t border-border flex items-center gap-1 px-2 py-1">
        <button
          onClick={toggleStash}
          className={`flex items-center gap-1 px-2 py-1 text-[10px] rounded ${
            showStash ? "bg-accent/20 text-accent" : "text-text-tertiary hover:bg-surface-hover"
          }`}
        >
          <FiArchive className="w-3 h-3" /> Stash
        </button>
        <button
          onClick={toggleLog}
          className={`flex items-center gap-1 px-2 py-1 text-[10px] rounded ${
            showLog ? "bg-accent/20 text-accent" : "text-text-tertiary hover:bg-surface-hover"
          }`}
        >
          <FiClock className="w-3 h-3" /> 历史
        </button>
      </div>
      )}

      {/* 提交区 */}
      {statusEntries.length > 0 && (
        <div className="border-t border-border p-2 space-y-2">
          <div className="flex items-center gap-2 text-xs text-text-tertiary">
            <FiCheck className="w-3 h-3" />
            已选 {selectedFiles.size} 个文件
          </div>
          <textarea
            value={commitMessage}
            onChange={(e) => setCommitMessage(e.target.value)}
            placeholder="提交信息..."
            rows={2}
            className="input w-full text-xs resize-none"
          />
          <button
            onClick={handleCommit}
            disabled={committing || selectedFiles.size === 0 || !commitMessage.trim()}
            title={committing ? "正在提交..." : selectedFiles.size === 0 ? "未选择文件" : !commitMessage.trim() ? "请输入提交信息" : undefined}
            className="w-full flex items-center justify-center gap-1 px-3 py-1.5 text-xs bg-accent text-white rounded hover:bg-accent-hover disabled:opacity-50"
          >
            <FiGitBranch className="w-3 h-3" />
            {committing ? "提交中..." : "提交"}
          </button>
        </div>
      )}

      {/* 确认对话框 */}
      <ConfirmDialog
        open={confirmAction !== null}
        title={confirmTitle}
        message={confirmMessage}
        confirmLabel="确认"
        cancelLabel="取消"
        variant={confirmAction?.type === "stashDrop" ? "danger" : "warning"}
        onConfirm={executeConfirmedAction}
        onCancel={() => setConfirmAction(null)}
      />
    </div>
  );
}
