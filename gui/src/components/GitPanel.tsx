import { useState, useEffect, useCallback } from "react";
import { invoke } from "@tauri-apps/api/core";
import { toast } from "./Toast";
import {
  FiX,
  FiGitBranch,
  FiRefreshCw,
  FiCheck,
  FiFile,
} from "react-icons/fi";

interface GitStatusEntry {
  status: string;
  file: string;
}

interface GitPanelProps {
  onClose: () => void;
}

export default function GitPanel({ onClose }: GitPanelProps) {
  const [branch, setBranch] = useState("");
  const [statusEntries, setStatusEntries] = useState<GitStatusEntry[]>([]);
  const [selectedFiles, setSelectedFiles] = useState<Set<string>>(new Set());
  const [diffContent, setDiffContent] = useState<string>("");
  const [diffFile, setDiffFile] = useState<string>("");
  const [commitMessage, setCommitMessage] = useState("");
  const [loading, setLoading] = useState(false);
  const [committing, setCommitting] = useState(false);

  const refresh = useCallback(async () => {
    setLoading(true);
    try {
      const [branchName, entries] = await Promise.all([
        invoke<string>("git_branch"),
        invoke<GitStatusEntry[]>("git_status"),
      ]);
      setBranch(branchName);
      setStatusEntries(entries);
    } catch (err) {
      toast("error", `Git 状态加载失败: ${err}`);
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    refresh();
  }, [refresh]);

  const viewDiff = useCallback(async (file: string) => {
    try {
      const diff = await invoke<string>("git_diff", { file });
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
      toast("success", `已提交 ${selectedFiles.size} 个文件`);
      setCommitMessage("");
      setSelectedFiles(new Set());
      refresh();
    } catch (err) {
      toast("error", `提交失败: ${err}`);
    } finally {
      setCommitting(false);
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

  return (
    <div className="flex flex-col h-full bg-surface text-text">
      {/* 头部 */}
      <div className="flex items-center justify-between px-3 py-2 border-b border-border">
        <div className="flex items-center gap-2">
          <FiGitBranch className="w-4 h-4 text-accent" />
          <span className="text-sm font-semibold">{branch || "(unknown)"}</span>
        </div>
        <div className="flex items-center gap-1">
          <button
            onClick={refresh}
            className="p-1 text-text-secondary hover:text-text rounded"
            title="刷新"
          >
            <FiRefreshCw className={`w-3.5 h-3.5 ${loading ? "animate-spin" : ""}`} />
          </button>
          <button
            onClick={onClose}
            className="p-1 text-text-secondary hover:text-text rounded"
            title="关闭"
          >
            <FiX className="w-4 h-4" />
          </button>
        </div>
      </div>

      {/* 文件列表 */}
      <div className="flex-1 overflow-auto px-2 py-1">
        {statusEntries.length === 0 ? (
          <div className="flex items-center justify-center h-full text-text-tertiary text-xs">
            工作区干净，无变更
          </div>
        ) : (
          statusEntries.map((entry, i) => {
            const { label, color } = statusLabel(entry.status);
            const isSelected = selectedFiles.has(entry.file);
            return (
              <div
                key={i}
                className={`flex items-center gap-2 px-2 py-1 rounded cursor-pointer text-xs ${
                  isSelected ? "bg-accent/20" : "hover:bg-surface-hover"
                }`}
                onClick={() => toggleFileSelect(entry.file)}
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
            className="w-full flex items-center justify-center gap-1 px-3 py-1.5 text-xs bg-accent text-white rounded hover:bg-accent-hover disabled:opacity-50"
          >
            <FiGitBranch className="w-3 h-3" />
            {committing ? "提交中..." : "提交"}
          </button>
        </div>
      )}
    </div>
  );
}
