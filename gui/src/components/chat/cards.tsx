// =============================================================================
// SinoCode GUI - ChatPanel 子模块：文件变更与摘要卡片
// =============================================================================

import { memo, useState, useRef, useEffect, useCallback } from "react";
import {
  FiChevronDown,
  FiChevronUp,
  FiChevronRight,
  FiFile,
  FiRotateCcw,
  FiCheck,
  FiX,
  FiLayers,
} from "react-icons/fi";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { type AgentApi } from "../../hooks/useAgent";
import { type ChatDisplayItem } from "../../utils/chatTransformers";
import { DiffPatchView } from "../DiffViewer";
import { toast } from "../Toast";
import { useI18n } from "../../i18n";
import { MarkdownContent } from "./markdown";

// =============================================================================
// 任务完成总结卡片
// =============================================================================
// 展示本次会话中被修改的文件列表，支持逐一查看 diff、
// 一键接受所有修改、一键撤销所有修改或单独撤销某个文件。
// 数据来自后端会话文件变更跟踪（checkpoint 基线对比）。

interface SessionFileChangeDto {
  filePath: string;
  baselineCheckpointId: string;
  diffType: string;
  linesAdded: number;
  linesRemoved: number;
}
export interface SessionChangesDto {
  files: SessionFileChangeDto[];
  modifiedCount: number;
  addedCount: number;
  deletedCount: number;
}
interface SessionFileDiffDto {
  filePath: string;
  diffType: string;
  patch: string;
  linesAdded: number;
  linesRemoved: number;
}

const DIFF_TYPE_STYLE: Record<string, { label: string; cls: string }> = {
  Added: { label: "新增", cls: "bg-success/15 text-success" },
  Modified: { label: "修改", cls: "bg-warning/15 text-warning" },
  Deleted: { label: "删除", cls: "bg-error/15 text-error" },
};

/// 增删行数徽标：`+32 -14`，+ 绿色、- 红色；无变动（均为 0）时不显示
const LineCountBadge = memo(function LineCountBadge({
  added,
  removed,
}: {
  added: number;
  removed: number;
}) {
  if (!added && !removed) return null;
  return (
    <span className="shrink-0 whitespace-nowrap font-mono text-2xs tabular-nums text-text-tertiary">
      <span className="text-success">+{added}</span>
      <span> </span>
      <span className="text-error">-{removed}</span>
    </span>
  );
});

/// 单个文件变动行（内联列表与全量模态框共用）
const FileChangeRow = memo(function FileChangeRow({
  file,
  isOpen,
  diff,
  busy,
  onToggle,
  onRevert,
}: {
  file: SessionFileChangeDto;
  isOpen: boolean;
  diff?: SessionFileDiffDto;
  busy: boolean;
  onToggle: () => void;
  onRevert: () => void;
}) {
  const { t } = useI18n();
  const style = DIFF_TYPE_STYLE[file.diffType] || DIFF_TYPE_STYLE.Modified;
  return (
    <div className="border border-border rounded-lg overflow-hidden">
      <div className="flex items-center gap-2 px-2 py-1.5 text-xs hover:bg-surface-hover/50 transition-colors">
        <button
          type="button"
          className="flex items-center gap-1 flex-1 min-w-0 text-left"
          onClick={onToggle}
          aria-expanded={isOpen}
        >
          {isOpen ? (
            <FiChevronDown className="w-3 h-3 text-text-tertiary shrink-0" />
          ) : (
            <FiChevronRight className="w-3 h-3 text-text-tertiary shrink-0" />
          )}
          <FiFile className="w-3 h-3 shrink-0 text-text-secondary" />
          <span className="font-mono truncate text-text">{file.filePath}</span>
        </button>
        <span className={`px-1.5 py-0.5 rounded text-2xs shrink-0 ${style.cls}`}>{style.label}</span>
        <LineCountBadge
          added={diff?.linesAdded ?? file.linesAdded}
          removed={diff?.linesRemoved ?? file.linesRemoved}
        />
        <button
          onClick={onRevert}
          disabled={busy}
          className="flex items-center justify-center w-5 h-5 rounded bg-error/15 text-error hover:bg-error/25 transition-colors shrink-0 disabled:opacity-50"
          title={t("chat.summary.revertFileTip")}
        >
          <FiRotateCcw className="w-3 h-3" />
        </button>
      </div>
      {isOpen && diff && (
        <div className="border-t border-border max-h-80 overflow-auto">
          <DiffPatchView patch={diff.patch} />
        </div>
      )}
    </div>
  );
});

/// v1.0.410：自动代码审查小结卡片（auto_review 回写）。
/// 默认展开——用户主动开启该功能，结论应直接可见；可折叠收起。
export const ReviewSummaryCard = memo(function ReviewSummaryCard({
  item,
}: {
  item: ChatDisplayItem & { type: "review_summary" };
}) {
  const [open, setOpen] = useState(true);
  return (
    <div className="flex flex-col items-start max-w-[92%]">
      <div className="w-full border border-accent/40 rounded-xl bg-accent/5">
        <button
          type="button"
          onClick={() => setOpen((v) => !v)}
          className="w-full flex items-center gap-2 px-3 py-2 text-xs text-accent hover:bg-accent/10 rounded-t-xl"
          aria-expanded={open}
        >
          <span
            className={`inline-block transition-transform text-2xs ${open ? "rotate-90" : ""}`}
            aria-hidden
          >
            ▶
          </span>
          <span className="font-medium">自动代码审查小结（交付前只读校验）</span>
        </button>
        {open && (
          <div className="border-t border-accent/30 px-3 py-2">
            <div className="text-xs text-text-secondary max-h-96 overflow-auto">
              <MarkdownContent content={item.body} />
            </div>
          </div>
        )}
      </div>
    </div>
  );
});

export const CompactionSummaryCard = memo(function CompactionSummaryCard({
  item,
}: {
  item: ChatDisplayItem & { type: "compaction_summary" };
}) {
  const [open, setOpen] = useState(false);
  const [srcOpen, setSrcOpen] = useState(false);
  const { readFiles, modifiedFiles, source } = item;
  const hasFiles = readFiles.length + modifiedFiles.length > 0;
  const hasSource = Array.isArray(source) && source.length > 0;

  // 角色标签文案（与 ChatPanel 其他消息一致）
  const roleLabel = (role: string) =>
    role === "user" ? "你" : role === "assistant" ? "助手" : `[工具结果]`;

  // v1.0.479：视觉改为聊天流中的「一行分隔提示」，去掉原先的卡片外框
  // （背景/边框/圆角），用两侧横线与居中文字呈现「—— 会话上下文已自动压缩。 ——」。
  // 整行仍是 button（热区不缩小），展开/收起详情交互保持不变；
  // 线条与文字颜色全部走主题 CSS 变量，浅色/深色主题自动适配。
  return (
    <div className="w-full">
      <button
        type="button"
        onClick={() => setOpen((v) => !v)}
        className="group w-full flex items-center gap-3 py-1 text-xs text-text-tertiary hover:text-text-secondary transition-colors"
        aria-expanded={open}
      >
        <span
          className="h-px flex-1 bg-border opacity-60 transition-opacity group-hover:opacity-90"
          aria-hidden
        />
        <span className="shrink-0 inline-flex items-center gap-1.5">
          <FiChevronRight
            className={`w-3 h-3 transition-transform ${open ? "rotate-90" : ""}`}
            aria-hidden
          />
          <span className="font-medium">{item.header}</span>
        </span>
        <span
          className="h-px flex-1 bg-border opacity-60 transition-opacity group-hover:opacity-90"
          aria-hidden
        />
      </button>
      {open && (
        <div className="px-3 pb-1 pt-1.5">
          <div className="text-xs text-text-secondary max-h-64 overflow-auto">
            <MarkdownContent content={item.body} />
          </div>
          {hasSource && (
            <div className="mt-3">
              <button
                type="button"
                onClick={() => setSrcOpen((v) => !v)}
                className="text-2xs text-primary underline decoration-dotted underline-offset-2 hover:text-primary/80"
                aria-expanded={srcOpen}
              >
                {srcOpen
                  ? `收起被压缩的原始消息（${source.length} 条）`
                  : "查看被压缩的原始消息"}
              </button>
              {srcOpen && (
                <div className="mt-2 space-y-2 border border-border/40 rounded p-2 max-h-72 overflow-auto text-2xs">
                  {source.map((m, i) => (
                    <div key={i} className="flex flex-col gap-0.5">
                      <span className="text-2xs text-text-tertiary">{roleLabel(m.role)}</span>
                      <pre className="whitespace-pre-wrap font-mono text-text-secondary bg-border/10 p-1.5 rounded">
                        {m.content}
                      </pre>
                    </div>
                  ))}
                </div>
              )}
            </div>
          )}
          {hasFiles && (
            <div className="mt-2 space-y-2">
              {modifiedFiles.length > 0 && (
                <div>
                  <div className="text-2xs text-text-tertiary mb-1">
                    已修改 / 新增文件（{modifiedFiles.length}）
                  </div>
                  <div className="flex flex-wrap gap-1">
                    {modifiedFiles.map((f) => (
                      <code
                        key={f}
                        className="px-1 py-0.5 rounded bg-border/20 text-primary text-2xs"
                      >
                        {f}
                      </code>
                    ))}
                  </div>
                </div>
              )}
              {readFiles.length > 0 && (
                <div>
                  <div className="text-2xs text-text-tertiary mb-1">
                    已读取文件（{readFiles.length}）
                  </div>
                  <div className="flex flex-wrap gap-1">
                    {readFiles.map((f) => (
                      <code
                        key={f}
                        className="px-1 py-0.5 rounded bg-border/20 text-text-secondary text-2xs"
                      >
                        {f}
                      </code>
                    ))}
                  </div>
                </div>
              )}
            </div>
          )}
        </div>
      )}
    </div>
  );
});

/**
 * v1.0.324：文件变更卡片由「吸附聊天框底部固定」改为「消息流内联」——
 * 渲染在每轮任务完成总结（task_summary 锚点）之后，下一轮任务输入后随消息流自然上移。
 *
 * 两种模式：
 * - interactive=true（最新一轮的卡片）：实时拉取、可展开看 diff、可接受/还原，
 *   行为与历史上固定在底部的 TaskSummaryCard 完全一致；
 * - interactive=false（历史轮次留痕）：挂载时拉取一次并冻结为只读快照（由父级缓存，
 *   虚拟化卸载重挂不重复拉取、不随后续任务跳变），仅展示标题与统计，无操作按钮。
 */
export const SummaryChangesCard = memo(function SummaryChangesCard({
  agent,
  interactive,
  cachedSnapshot,
  onSnapshotCached,
  onAcceptAllChanges,
}: {
  agent: AgentApi;
  interactive: boolean;
  cachedSnapshot?: SessionChangesDto | null;
  onSnapshotCached?: (s: SessionChangesDto) => void;
  onAcceptAllChanges?: () => void;
}) {
  const { t } = useI18n();
  const [changes, setChanges] = useState<SessionChangesDto | null>(
    // 历史留痕卡片直接用父级冻结的快写照常渲染，避免任何加载闪烁
    interactive ? null : (cachedSnapshot ?? null)
  );
  const [diffs, setDiffs] = useState<Record<string, SessionFileDiffDto>>({});
  const [expanded, setExpanded] = useState<Set<string>>(new Set());
  const [showAllFiles, setShowAllFiles] = useState(false);
  const [loading, setLoading] = useState(interactive && !cachedSnapshot);
  const [busy, setBusy] = useState(false);
  const [isFileListExpanded, setIsFileListExpanded] = useState(false);

  const refresh = useCallback(async () => {
    try {
      const data = await invoke<SessionChangesDto>("get_session_changes");
      // 文件去重：对每个 filePath 做正斜杠规范化；用完整相对路径作 key（而非仅 basename），
      // 避免不同目录下同名文件被误合并；key 再统一小写以兼容 Windows 大小写不敏感文件系统。
      if (data.files.length > 1) {
        const seen = new Map<string, SessionFileChangeDto>();
        for (const f of data.files) {
          const normalized = f.filePath.replace(/\\/g, "/");
          const key = normalized.toLowerCase();
          const existing = seen.get(key);
          if (!existing) {
            seen.set(key, { ...f, filePath: normalized });
          } else {
            // 两个 path 键落到同一文件 → 保留 filePath 更"干净"的那条（优先相对路径）
            const keep = /^[A-Za-z]:\//.test(existing.filePath) && !/^[A-Za-z]:\//.test(normalized)
              ? { ...f, filePath: normalized }
              : existing;
            seen.set(key, keep);
          }
        }
        data.files = [...seen.values()];
        // 重新统计文件变更类型（因为合并了条目）
        data.modifiedCount = 0;
        data.addedCount = 0;
        data.deletedCount = 0;
        for (const f of data.files) {
          if (f.diffType === "Added") data.addedCount++;
          else if (f.diffType === "Deleted") data.deletedCount++;
          else data.modifiedCount++;
        }
      }
      setChanges(data);
      // 历史留痕卡片：首次拉取到数据后冻结到父级快照，后续不再变化
      if (!interactive) {
        onSnapshotCached?.(data);
      }
    } catch (e) {
      console.error("加载会话文件变更失败:", e);
    } finally {
      setLoading(false);
    }
  }, [interactive, onSnapshotCached]);

  useEffect(() => {
    // 历史留痕卡片：父级已有冻结快照时直接渲染，不再拉取/监听/刷新
    if (!interactive) {
      if (cachedSnapshot) {
        setChanges(cachedSnapshot);
        setLoading(false);
      } else {
        refresh();
      }
      return;
    }
    refresh();
    // 监听后端广播：会话文件变更发生变化时刷新（联动编辑器/其他入口的接受/还原操作）
    let unlisten: (() => void) | null = null;
    let cancelled = false;
    const setup = async () => {
      const un = await listen("session-changes-updated", () => {
        refresh();
      });
      // 12-09 bug：await 期间 effect 可能已被 cleanup / 依赖变化重跑；此时
      // cleanup 读到的 unlisten 仍为 null，若不在这里自注销，监听器会泄漏并
      // 持有过期的 refresh 闭包。
      if (cancelled) {
        un();
        return;
      }
      unlisten = un;
    };
    setup().catch(() => {});
    return () => {
      cancelled = true;
      if (unlisten) unlisten();
    };
  }, [refresh, interactive, cachedSnapshot]);

  // R47-修复：后端只在「接受/还原」动作时才广播 session-changes-updated，
  // 而 Agent 正常运行中写入文件并不会触发该事件，导致文件变动框在任务跑了只写文件的
  // 对话里一直拿不到数据、显示不出来。这里在每一轮 Agent 运行结束（isRunning 变为
  // false）时主动重新拉取会话文件变更，确保任务完成瞬间框内即为最新文件列表。
  // 仅最新一轮（interactive）卡片需要，历史留痕卡片保持快照不变。
  const wasRunning = useRef(agent.isRunning);
  useEffect(() => {
    if (!interactive) return;
    const nowRunning = agent.isRunning;
    if (wasRunning.current && !nowRunning) {
      refresh();
    }
    wasRunning.current = nowRunning;
  }, [agent.isRunning, refresh, interactive]);

  const toggleFile = useCallback(async (filePath: string) => {
    setExpanded((prev) => {
      const next = new Set(prev);
      if (next.has(filePath)) next.delete(filePath);
      else next.add(filePath);
      return next;
    });
    if (!diffs[filePath]) {
      try {
        const d = await invoke<SessionFileDiffDto>("diff_session_file", { filePath });
        setDiffs((prev) => ({ ...prev, [filePath]: d }));
      } catch (e) {
        console.error("加载文件 diff 失败:", e);
      }
    }
  }, [diffs]);

  const handleRevertFile = useCallback(async (filePath: string) => {
    setBusy(true);
    try {
      await invoke("revert_session_file", { filePath });
      toast("success", t("chat.summary.revertedFile"));
      await refresh();
    } catch (e) {
      toast("error", `${t("chat.summary.revertFailed")}: ${e}`);
    } finally {
      setBusy(false);
    }
  }, [refresh, t]);

  const handleAcceptAll = useCallback(async () => {
    setBusy(true);
    try {
      await invoke("accept_all_session_changes");
      toast("success", t("chat.summary.acceptedAll"));
      // 通知外部更新 toolCallDecisions 状态
      if (onAcceptAllChanges) {
        onAcceptAllChanges();
      }
      await refresh();
    } catch (e) {
      toast("error", `${t("chat.summary.acceptFailed")}: ${e}`);
    } finally {
      setBusy(false);
    }
  }, [refresh, t, onAcceptAllChanges]);

  const handleRevertAll = useCallback(async () => {
    setBusy(true);
    try {
      const reverted = await invoke<string[]>("revert_all_session_changes");
      toast("success", t("chat.summary.revertedAll", { count: reverted.length }));
      await refresh();
    } catch (e) {
      toast("error", `${t("chat.summary.revertFailed")}: ${e}`);
    } finally {
      setBusy(false);
    }
  }, [refresh, t]);

  if (loading) {
    return null;
  }
  if (!changes || changes.files.length === 0) {
    return null;
  }
  // 全部文件累计的增删行数（用于头部"文件变动条"汇总）
  const totalLinesAdded = changes.files.reduce((s, f) => s + (f.linesAdded || 0), 0);
  const totalLinesRemoved = changes.files.reduce((s, f) => s + (f.linesRemoved || 0), 0);

  // 历史轮次留痕：只读精简条（标题 + 统计 + 行数），无展开/接受/还原操作。
  // 它只记录"该轮任务完成时的变更概况"，交互操作统一由最新一轮的卡片承担。
  if (!interactive) {
    const segs: string[] = [];
    if (changes.modifiedCount > 0) segs.push(`${t("chat.summary.countModified")} ${changes.modifiedCount}`);
    if (changes.addedCount > 0) segs.push(`${t("chat.summary.countAdded")} ${changes.addedCount}`);
    if (changes.deletedCount > 0) segs.push(`${t("chat.summary.countDeleted")} ${changes.deletedCount}`);
    return (
      <div className="my-2 border rounded-xl border-border/70 bg-surface/40 fade-in">
        <div className="px-3 py-2 flex items-center gap-2 text-xs">
          <FiLayers className="w-3.5 h-3.5 text-text-tertiary shrink-0" />
          <span className="font-medium text-text-secondary whitespace-nowrap">{t("chat.summary.title")}</span>
          <span className="text-text-tertiary whitespace-nowrap">
            {t("chat.summary.countsTotal", { total: changes.files.length })}
            {segs.length ? `（${segs.join(" · ")}）` : ""}
          </span>
          <LineCountBadge added={totalLinesAdded} removed={totalLinesRemoved} />
        </div>
      </div>
    );
  }

  return (
    <>
    <div className="my-2 border rounded-xl border-border fade-in">
      {/* 头部：标题 + 统计 + 一键操作 */}
      <div className="px-3 py-2 border-b border-border flex items-center justify-between gap-2">
        <div className="flex items-center gap-2 text-xs min-w-0">
          <FiLayers className="w-3.5 h-3.5 text-accent shrink-0" />
          <span className="font-medium text-text whitespace-nowrap">{t("chat.summary.title")}</span>
          <span className="text-text-tertiary whitespace-nowrap">
            {(() => {
              // 为 0 的统计项不显示，只保留不为零的类别（如：共 1 个文件（修改 1））
              const segs: string[] = [];
              if (changes.modifiedCount > 0) segs.push(`${t("chat.summary.countModified")} ${changes.modifiedCount}`);
              if (changes.addedCount > 0) segs.push(`${t("chat.summary.countAdded")} ${changes.addedCount}`);
              if (changes.deletedCount > 0) segs.push(`${t("chat.summary.countDeleted")} ${changes.deletedCount}`);
              const totalText = t("chat.summary.countsTotal", { total: changes.files.length });
              const segText = segs.length ? `（${segs.join(" · ")}）` : "";
              // 文件过多时，「共 XX 个文件」变为链接，点击弹出全量列表
              if (changes.files.length > 3) {
                return (
                  <>
                    <button
                      type="button"
                      onClick={() => setShowAllFiles(true)}
                      className="text-accent hover:underline underline-offset-2 font-medium"
                      title={t("chat.summary.viewAll")}
                    >
                      {totalText}
                    </button>
                    {segText}
                  </>
                );
              }
              return totalText + segText;
            })()}
          </span>
          <LineCountBadge added={totalLinesAdded} removed={totalLinesRemoved} />
        </div>
        <div className="flex gap-2 text-xs shrink-0">
          <button
            onClick={() => setIsFileListExpanded(!isFileListExpanded)}
            title={isFileListExpanded ? t("chat.summary.collapse") : t("chat.summary.expand")}
            className="flex items-center justify-center px-2 h-6 rounded bg-surface-hover text-text-secondary hover:text-text transition-colors"
          >
            {isFileListExpanded ? (
              <FiChevronUp className="w-3.5 h-3.5" />
            ) : (
              <FiChevronDown className="w-3.5 h-3.5" />
            )}
          </button>
          <button
            onClick={handleAcceptAll}
            disabled={busy}
            title={t("chat.summary.acceptAll")}
            className="flex items-center justify-center w-6 h-6 rounded bg-success/20 text-success hover:bg-success/30 transition-colors disabled:opacity-50"
          >
            <FiCheck className="w-3.5 h-3.5" />
          </button>
          <button
            onClick={handleRevertAll}
            disabled={busy}
            title={t("chat.summary.revertAll")}
            className="flex items-center justify-center w-6 h-6 rounded bg-error/20 text-error hover:bg-error/30 transition-colors disabled:opacity-50"
          >
            <FiRotateCcw className="w-3.5 h-3.5" />
          </button>
        </div>
      </div>

      {/* 文件列表：默认折叠，点击展开按钮后显示 */}
      {isFileListExpanded && (
        <div className="px-3 py-2 border-t border-border">
          <div className="space-y-1">
            {changes.files.map((f) => (
              <FileChangeRow
                key={f.filePath}
                file={f}
                isOpen={expanded.has(f.filePath)}
                diff={diffs[f.filePath]}
                busy={busy}
                onToggle={() => toggleFile(f.filePath)}
                onRevert={() => handleRevertFile(f.filePath)}
              />
            ))}
          </div>
        </div>
      )}
    </div>

    {/* 全量文件变动模态框 */}
    {showAllFiles && (
      <div
        className="fixed inset-0 z-50 flex items-center justify-center bg-black/50 animate-fade-in"
        onClick={() => setShowAllFiles(false)}
      >
        <div
          role="dialog"
          aria-modal="true"
          className="bg-surface border border-border rounded-xl shadow-2xl flex flex-col animate-slide-up"
          style={{
            width: 500,
            height: 800,
            maxWidth: "calc(100vw - 32px)",
            maxHeight: "calc(100vh - 64px)",
          }}
          onClick={(e) => e.stopPropagation()}
        >
          <div className="flex items-center justify-between px-4 py-3 border-b border-border shrink-0">
            <div className="flex items-center gap-2 text-sm min-w-0">
              <FiLayers className="w-4 h-4 text-accent shrink-0" />
              <span className="font-medium text-text whitespace-nowrap">{t("chat.summary.allChangesTitle")}</span>
              <span className="text-text-tertiary text-xs whitespace-nowrap">
                {t("chat.summary.countsTotal", { total: changes.files.length })}
              </span>
            </div>
            <button
              type="button"
              onClick={() => setShowAllFiles(false)}
              className="flex items-center justify-center w-7 h-7 rounded hover:bg-surface-hover text-text-secondary transition-colors shrink-0"
              title={t("settings.close")}
            >
              <FiX className="w-4 h-4" />
            </button>
          </div>
          <div className="flex-1 overflow-y-auto px-3 py-2">
            <div className="space-y-1">
              {changes.files.map((f) => (
                <FileChangeRow
                  key={f.filePath}
                  file={f}
                  isOpen={expanded.has(f.filePath)}
                  diff={diffs[f.filePath]}
                  busy={busy}
                  onToggle={() => toggleFile(f.filePath)}
                  onRevert={() => handleRevertFile(f.filePath)}
                />
              ))}
            </div>
          </div>
        </div>
      </div>
    )}
  </>
  );
});
