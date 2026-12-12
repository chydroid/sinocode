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
 * v1.0.507：按钮门控改由**执行器判定**（后端随事件下发的 `can_grant` /
 * `path_target`），不再只看 `isRunning`，也不再从工具参数里猜路径：
 *
 * - 「允许」在执行器说这次拒绝解不开时（危险命令 / 受保护文件 / 沙箱越界 /
 *   deny 规则）不再亮出——点了也是白点，亮出来就是假承诺；
 * - 「按路径放行」只在执行器给出真实目标路径时提供，目标路径由后端给，
 *   前端不再猜 `file_path` / `path` / `filePath` / `cwd`；
 * - 提交后本卡片标记为「已处理」，避免同一张卡重复提交（第二次提交的决定
 *   会被 Agent 当成下一次审批的答复）。
 */
export const PermissionApprovalCard = ({
  item,
  isRunning,
  resolved,
  onApproval,
}: {
  item: Extract<ChatDisplayItem, { type: "permission" }>;
  isRunning: boolean;
  /** 用户是否已就这张卡提交过审批决定（父组件维护，跨虚拟化卸载保留） */
  resolved?: boolean;
  onApproval: (approved: boolean, approveAll?: boolean, pathPattern?: string, permissionId?: string) => void;
}) => {
  const { t } = useI18n();
  const [showWhitelistInput, setShowWhitelistInput] = useState(false);
  const [pathPattern, setPathPattern] = useState("");
  const [submitted, setSubmitted] = useState(false);
  const [ack, setAck] = useState(false);

  // 受保护类型文件（.env 等）：后端拒绝原因带稳定前缀。这类拒绝必须走
  // 「客观告知可能含敏感信息 → 用户勾选确认 → 再确认按路径授权」两步，
  // 不能点一下「允许」就整工具放行。
  const sensitive = item.tools.some((tool) =>
    /受保护(类型文件|目录|文件)/.test(tool.reason),
  );

  // ── 放行能力：判定权在执行器 ──
  // 老事件没有 can_grant / path_target 字段 → 按旧行为处理（按钮可点、不猜路径）
  const canGrant = item.tools.some((tool) => tool.can_grant !== false);
  const pathTarget = useMemo(
    () => item.tools.find((tool) => tool.path_target)?.path_target ?? null,
    [item.tools],
  );

  // 建议路径：执行器给出的权威目标路径（受保护文件的绝对路径），
  // 提升为其所在目录的通配（v1.0.442 语义：一次授权覆盖该目录下后续读写，
  // 避免「点了白名单还在反复申请」）。用户仍可手动改回具体文件或 `*.ext`。
  const suggestedPath = useMemo(() => {
    if (!pathTarget) return "";
    const raw = pathTarget.trim();
    if (!raw) return "";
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
  }, [pathTarget]);

  // 展开时若用户没改过，预填建议路径
  const effectivePattern = pathPattern.trim() || suggestedPath;

  const done = resolved === true || submitted;
  const blocked = !isRunning || done;
  // 「允许」（本次/本会话放行）能不能解开这次拒绝：执行器说不行就是不行
  // 受保护文件不允许「整工具允许」这种粗粒度放行，只能按精确路径授权
  const approveDisabled = blocked || !canGrant || sensitive;
  // 「加入白名单」有两条路：给了目标路径 → 按路径放行（路径授权独立于 can_grant，
  // 受保护文件这类拒绝正是靠它解开）；没给目标路径 → 退化为工具名白名单，
  // 那条路与「允许」同源，需要 can_grant。
  const whitelistDisabled = blocked || (pathTarget ? false : !canGrant);
  const approveTitle = !isRunning
    ? t("chat.approval.not_running")
    : done
      ? t("chat.approval.submitted")
      : !canGrant
        ? t("chat.approval.cannot_unblock")
        : undefined;

  return (
    <div className="flex flex-col items-start">
      <div className="my-2 border border-error/30 rounded-xl bg-error/10 p-2 w-full">
        <div className="text-xs text-text-secondary mb-2">{t("chat.permission.title")}</div>
        {item.tools.map((tool, i) => (
          <div key={i} className="mb-1 text-xs">
            <span className="font-mono text-error">{tool.tool_name}</span>
            <div className="text-text-tertiary ml-2 mt-0.5">
              {t("chat.permission.reason")}: {tool.reason}
            </div>
            {tool.can_grant === false && (
              <div className="text-text-tertiary ml-2 mt-0.5">
                {t("chat.permission.cannot_unblock")}
              </div>
            )}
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
              disabled={blocked}
              className="w-full px-2 py-1 text-xs font-mono bg-surface border border-border rounded
                         text-text-primary focus:outline-none focus:border-accent
                         disabled:opacity-50"
            />
            <div className="mt-1 text-2xs text-text-tertiary leading-relaxed">
              {t("chat.approval.path_pattern_hint")}
            </div>
            {sensitive && (
              <div className="mt-2 p-2 rounded bg-warning/10 border border-warning/30 text-2xs text-warning leading-relaxed">
                {t("chat.permission.sensitive_warning")}
                <label className="flex items-center gap-1.5 mt-2 cursor-pointer">
                  <input
                    type="checkbox"
                    checked={ack}
                    onChange={(e) => setAck(e.target.checked)}
                    disabled={blocked}
                    className="accent-warning"
                  />
                  {t("chat.permission.sensitive_ack")}
                </label>
              </div>
            )}
            <div className="flex gap-2 mt-2">
              <button
                onClick={() => {
                  setShowWhitelistInput(false);
                  setPathPattern("");
                  setAck(false);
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
                    onApproval(true, false, effectivePattern, item.id);
                  } else {
                    onApproval(true, true, undefined, item.id);
                  }
                  setPathPattern("");
                  setAck(false);
                  setSubmitted(true);
                }}
                disabled={blocked || (sensitive && !ack)}
                className="px-2 py-1 text-xs bg-primary/20 text-primary rounded hover:bg-primary/30 disabled:opacity-50"
              >
                {sensitive
                  ? t("chat.permission.confirm_sensitive")
                  : t("chat.approval.confirm_whitelist")}
              </button>
            </div>
          </div>
        )}

        {done ? (
          <div className="mt-2 text-2xs text-text-tertiary">{t("chat.approval.submitted")}</div>
        ) : (
          !showWhitelistInput && (
            <div className="flex gap-2 mt-2">
              <button
                onClick={() => {
                  onApproval(false, undefined, undefined, item.id);
                  setSubmitted(true);
                }}
                disabled={blocked}
                title={!isRunning ? t("chat.approval.not_running_reject") : undefined}
                className="px-2 py-1 text-xs bg-error/20 text-error rounded hover:bg-error/30 disabled:opacity-50"
              >
                {t("chat.approval.reject")}
              </button>
              <button
                onClick={() => {
                  onApproval(true, undefined, undefined, item.id);
                  setSubmitted(true);
                }}
                disabled={approveDisabled}
                title={approveTitle}
                className="px-2 py-1 text-xs bg-success/20 text-success rounded hover:bg-success/30 disabled:opacity-50"
              >
                {t("chat.approval.approve")}
              </button>
              <button
                onClick={() => {
                  // 执行器给了真实目标路径 → 让用户确认授权范围（路径粒度）；
                  // 没有目标路径 → 路径授权解不开这次拒绝，直接走工具名白名单。
                  if (pathTarget) {
                    setShowWhitelistInput(true);
                    return;
                  }
                  // 受保护文件没有精确目标路径时绝不退化成整工具放行
                  if (sensitive) return;
                  onApproval(true, true, undefined, item.id);
                  setSubmitted(true);
                }}
                disabled={whitelistDisabled}
                title={whitelistDisabled && !canGrant ? t("chat.approval.cannot_unblock") : approveTitle}
                className="px-2 py-1 text-xs bg-primary/20 text-primary rounded hover:bg-primary/30 disabled:opacity-50"
              >
                {t("chat.approval.whitelist")}
              </button>
            </div>
          )
        )}
      </div>
    </div>
  );
};
