// =============================================================================
// SinoCode GUI - ChatPanel 子模块：权限审批卡片
// =============================================================================

import { useState, useMemo } from "react";
import { type ChatDisplayItem } from "../../utils/chatTransformers";
import { useI18n } from "../../i18n";

/**
 * v1.0.437：权限请求卡片。
 *
 * 三个选项对应用户诉求原文「不允许 / 本次允许 / 加入白名单」。
 * 其中「加入白名单」**必须做专门处理**，不能只按工具名放行 ——
 * 工具名粒度意味着「允许 read_file」会连带放开该工具触及的所有路径，
 * 远超用户意图。因此点击后展开路径模式输入框，由用户明确确认范围：
 *
 * - 留空并确认 → 等价于「对该工具永久放行」（保留旧行为）
 * - 填具体路径（如 `E:/proj/.env`）→ 只放行该文件
 * - 填目录通配（如 `E:/proj/**`）→ 放行该目录全部内容
 *
 * 默认预填从工具参数里解析出的目标路径，减少用户输入成本。
 */
export const PermissionApprovalCard = ({
  item,
  isRunning,
  onApproval,
}: {
  item: Extract<ChatDisplayItem, { type: "permission" }>;
  isRunning: boolean;
  onApproval: (approved: boolean, approveAll?: boolean, pathPattern?: string) => void;
}) => {
  const { t } = useI18n();
  const [showWhitelistInput, setShowWhitelistInput] = useState(false);
  const [pathPattern, setPathPattern] = useState("");

  // 从首个工具参数里猜出目标路径，作为输入框的默认值
  // v1.0.442：把建议的单个文件路径**提升为其所在目录的通配**。
  //
  // 【为什么要改】此前 suggestedPath 直接取工具参数里的 `file_path`，即单个文件。
  // 用户点「加入白名单」后只放行了那一个文件，Agent 读下一个文件必然再弹一次 ——
  // 表现为「点了白名单还在反复申请」，实际是授权粒度太细，不是白名单失效。
  //
  // 提升到目录后，一次授权即可覆盖该目录下后续所有读写，符合用户点「白名单」
  // 的真实意图（免去反复确认）。用户仍可手动改回具体文件或 `*.ext` 后缀匹配。
  const suggestedPath = useMemo(() => {
    for (const tool of item.tools) {
      if (!tool.args) continue;
      try {
        const parsed = JSON.parse(tool.args);
        for (const key of ["file_path", "path", "filePath", "cwd"]) {
          const v = parsed?.[key];
          if (typeof v === "string" && v.trim()) {
            const raw = v.trim();
            // 已是通配（** 或 *）则原样保留，不做提升
            if (raw.includes("*")) return raw;
            const normalized = raw.replace(/\\/g, "/");
            const lastSlash = normalized.lastIndexOf("/");
            if (lastSlash <= 0) {
              // 没有目录部分（如 "foo.txt"）：退回原值，交给用户自己填
              return raw;
            }
            const dir = normalized.slice(0, lastSlash);
            return `${dir}/**`;
          }
        }
      } catch {
        // 参数不是合法 JSON（模型偶尔会输出残缺 JSON），忽略即可
      }
    }
    return "";
  }, [item.tools]);

  // 展开时若用户没改过，预填建议路径
  const effectivePattern = pathPattern.trim() || suggestedPath;

  return (
    <div className="flex flex-col items-start">
      <div className="my-2 border border-error/30 rounded bg-error/10 p-2 w-full">
        <div className="text-xs text-text-secondary mb-2">{t("chat.permission.title")}</div>
        {item.tools.map((tool, i) => (
          <div key={i} className="mb-1 text-xs">
            <span className="font-mono text-error">{tool.tool_name}</span>
            <div className="text-text-tertiary ml-2 mt-0.5">
              {t("chat.permission.reason")}: {tool.reason}
            </div>
            <pre className="mt-0.5 whitespace-pre-wrap text-text-secondary">{tool.args}</pre>
          </div>
        ))}

        {showWhitelistInput && (
          <div className="mt-2 p-2 rounded bg-surface-active/60 border border-border">
            <label className="block text-xs text-text-secondary mb-1">
              {t("chat.approval.path_pattern_label")}
            </label>
            <input
              type="text"
              value={pathPattern}
              onChange={(e) => setPathPattern(e.target.value)}
              placeholder={suggestedPath || "E:/proj/.env"}
              disabled={!isRunning}
              className="w-full px-2 py-1 text-xs font-mono bg-surface border border-border rounded
                         text-text-primary focus:outline-none focus:border-accent
                         disabled:opacity-50"
            />
            <div className="mt-1 text-2xs text-text-tertiary leading-relaxed">
              {t("chat.approval.path_pattern_hint")}
            </div>
            <div className="flex gap-2 mt-2">
              <button
                onClick={() => {
                  setShowWhitelistInput(false);
                  setPathPattern("");
                }}
                className="px-2 py-1 text-xs bg-surface-hover text-text-secondary rounded hover:bg-surface-hover/70"
              >
                {t("chat.approval.cancel")}
              </button>
              <button
                onClick={() => {
                  setShowWhitelistInput(false);
                  // 有路径 → 按路径授权（第三参数）；无路径 → 退回旧的工具名白名单
                  if (effectivePattern) {
                    onApproval(true, false, effectivePattern);
                  } else {
                    onApproval(true, true);
                  }
                  setPathPattern("");
                }}
                disabled={!isRunning}
                className="px-2 py-1 text-xs bg-primary/20 text-primary rounded hover:bg-primary/30 disabled:opacity-50"
              >
                {t("chat.approval.confirm_whitelist")}
              </button>
            </div>
          </div>
        )}

        {!showWhitelistInput && (
          <div className="flex gap-2 mt-2">
            <button
              onClick={() => onApproval(false)}
              disabled={!isRunning}
              title={!isRunning ? t("chat.approval.not_running_reject") : undefined}
              className="px-2 py-1 text-xs bg-error/20 text-error rounded hover:bg-error/30 disabled:opacity-50"
            >
              {t("chat.approval.reject")}
            </button>
            <button
              onClick={() => onApproval(true)}
              disabled={!isRunning}
              title={!isRunning ? t("chat.approval.not_running") : undefined}
              className="px-2 py-1 text-xs bg-success/20 text-success rounded hover:bg-success/30 disabled:opacity-50"
            >
              {t("chat.approval.approve")}
            </button>
            <button
              onClick={() => setShowWhitelistInput(true)}
              disabled={!isRunning}
              title={!isRunning ? t("chat.approval.not_running") : undefined}
              className="px-2 py-1 text-xs bg-primary/20 text-primary rounded hover:bg-primary/30 disabled:opacity-50"
            >
              {t("chat.approval.whitelist")}
            </button>
          </div>
        )}
      </div>
    </div>
  );
};
