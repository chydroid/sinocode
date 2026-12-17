// =============================================================================
// SinoCode GUI - 工具卡片详情渲染注册表
// =============================================================================
// 工具卡片里「按 tool_name 特判」的详情区块（子代理明细、多文件跳转列表）统一
// 注册到这里：新增工具详情时只需 registerToolDetailRenderer，不必在
// message-item 里再加一层条件分支。
//
// 两个插槽：
//   body     —— 卡片头部下方、参数区之上的独立区块（如子代理执行明细）
//   expanded —— 展开后的参数区内部（如多文件编辑的改动文件列表）

import React, { memo } from "react";
import { FiCheck, FiFile, FiLoader, FiX } from "react-icons/fi";
import { emit } from "@tauri-apps/api/event";
import { useI18n } from "../../i18n";
import { type ToolCallDisplayItem } from "../../utils/chatTransformers";
import { extractFilePaths } from "../../utils/editorFilePaths";

export type ToolDetailSlot = "body" | "expanded";

export interface ToolDetailProps {
  item: ToolCallDisplayItem;
}

export type ToolDetailComponent = React.ComponentType<ToolDetailProps>;

const bodyRenderers = new Map<string, ToolDetailComponent>();
const expandedRenderers = new Map<string, ToolDetailComponent>();

/// 为某工具注册详情渲染器（按插槽）
export function registerToolDetailRenderer(
  slot: ToolDetailSlot,
  toolName: string,
  renderer: ToolDetailComponent
): void {
  (slot === "body" ? bodyRenderers : expandedRenderers).set(toolName, renderer);
}

/// 渲染某工具在该插槽注册的详情；未注册则什么都不渲染
export const ToolDetailSlotView = memo(function ToolDetailSlotView({
  slot,
  item,
}: {
  slot: ToolDetailSlot;
  item: ToolCallDisplayItem;
}) {
  const renderer = (slot === "body" ? bodyRenderers : expandedRenderers).get(item.tool_name);
  if (!renderer) return null;
  const Renderer = renderer;
  return <Renderer item={item} />;
});

// -----------------------------------------------------------------------------
// 内置详情渲染器
// -----------------------------------------------------------------------------

/**
 * 子代理执行明细（run_subagents_parallel / task）。
 *
 * 只要有明细就展示：批次结束后用户最需要知道「哪个失败了、为什么」，
 * 因此工具完成后作为「执行明细」保留在卡片里，而不是随 running 结束消失。
 */
const SubagentProgressDetail = memo(function SubagentProgressDetail({
  item,
}: ToolDetailProps) {
  const { t } = useI18n();
  const progress = item.subagentProgress;
  if (!progress) return null;
  if (!progress.action?.action && progress.entries.length === 0) return null;
  return (
    <div className="px-3 py-1.5 border-t border-border text-xs space-y-0.5">
      {item.status === "running" && progress.action && progress.action.action && (
        <div className="text-text-tertiary truncate flex items-center gap-1">
          <FiLoader className="w-3 h-3 shrink-0 animate-spin" />
          <span>{progress.action.name}</span>
          <span className="truncate">{progress.action.action}</span>
        </div>
      )}
      {progress.entries.length > 0 && (
        <div className="space-y-0.5">
          <div className="text-text-tertiary">
            {item.status === "running" ? t("chat.tool.subagent_done") : t("chat.tool.subagent_summary")}：
            {/* 明确「成功几个 / 失败几个」，不让用户自己数 */}
            {(() => {
              const ok = progress.entries.filter((e) => e.success).length;
              const bad = progress.entries.length - ok;
              if (bad === 0) return ` ${ok} 成功`;
              if (ok === 0) return ` ${bad} 失败`;
              return ` ${ok} 成功 / ${bad} 失败`;
            })()}
          </div>
          {progress.entries.map((e, i) => (
            <div key={`${e.name}-${i}`} className="flex items-start gap-1 min-w-0">
              {e.success ? (
                <FiCheck className="w-3 h-3 shrink-0 mt-0.5 text-success" />
              ) : (
                <FiX className="w-3 h-3 shrink-0 mt-0.5 text-error" />
              )}
              <span className={e.success ? "text-text-secondary" : "text-error/90"}>{e.name}</span>
              {e.detail && (
                <span className="text-text-tertiary truncate min-w-0" title={e.detail}>
                  {e.detail}
                </span>
              )}
            </div>
          ))}
        </div>
      )}
    </div>
  );
});

/** 多文件编辑的改动文件列表：点击文件跳转到编辑器的 diff 标签 */
const MultiFileListDetail = memo(function MultiFileListDetail({ item }: ToolDetailProps) {
  const files = item.status === "success" ? extractFilePaths(item.tool_args) : [];
  if (files.length <= 1) return null;
  return (
    <div className="mt-2 pt-2 border-t border-border">
      <span className="text-text-tertiary">修改的文件 ({files.length}):</span>
      <div className="mt-1 space-y-0.5">
        {files.map((fp) => {
          const fn = fp.split(/[/\\]/).pop() || fp;
          return (
            <button
              key={fp}
              onClick={() => emit("focus-editor-tab", { filePath: fp })}
              className="flex items-center gap-1 text-text-secondary hover:text-text hover:bg-surface-hover rounded px-1 py-0.5 w-full text-left"
            >
              <FiFile className="w-3 h-3 shrink-0" />
              <span>{fn}</span>
              <span className="text-text-tertiary truncate ml-1 text-2xs">{fp}</span>
            </button>
          );
        })}
      </div>
    </div>
  );
});

for (const name of ["run_subagents_parallel", "task"]) {
  registerToolDetailRenderer("body", name, SubagentProgressDetail);
}
registerToolDetailRenderer("expanded", "multi_file_edit", MultiFileListDetail);
