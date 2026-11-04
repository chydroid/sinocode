// =============================================================================
// SinoCode GUI - 工具展示注册表
// =============================================================================
// 把此前散落在 ChatPanel / chatTransformers / message-item 的「按 tool_name
// 特判」集中到一处：是否文件编辑类、是否显示 Diff 提示、running 卡片的超时阈值。
// 卡片内的工具专属详情（子代理明细、多文件列表）见 chat/tool-details.tsx。
//
// 新增工具时只需在此注册一条，不再需要同时改三个文件里的多处名单/条件；
// 未注册的工具自动落到「普通工具」默认行为（无特殊卡片能力）。

export type ToolArgsObject = Record<string, unknown> | null;

export interface ToolRegistryEntry {
  /** 会修改文件内容/结构：显示 Accept/Reject、编辑态边框 */
  fileEditing?: boolean;
  /** 成功后显示「Diff 预览已在编辑器中打开」提示（默认跟随 fileEditing） */
  diffHint?: boolean;
  /**
   * running 卡片的最长存活时长（毫秒）。返回 `undefined` 表示沿用
   * 调用方默认阈值（MCP 默认 120s → 150s）。
   */
  runningTimeoutMs?: (args: ToolArgsObject, defaultMaxAgeMs: number) => number | undefined;
}

/** 长耗时工具的超时阈值：后端批级墙钟 1200s，留 300s 收尾余量。 */
export const LONG_RUNNING_TOOL_MAX_AGE_MS = 1_500_000;

/** run_command 收尾余量：工具自身 timeout_ms 之外再给 60s，避免临界点误判。 */
export const RUN_COMMAND_TIMEOUT_MARGIN_MS = 60_000;

const registry = new Map<string, ToolRegistryEntry>();

/// 注册（或增量补充）某个工具的展示能力
export function registerTool(name: string, entry: ToolRegistryEntry): void {
  registry.set(name, { ...(registry.get(name) ?? {}), ...entry });
}

/// 工具是否登记为「文件编辑类」
export function isFileEditingTool(name: string): boolean {
  return registry.get(name)?.fileEditing === true;
}

/// 成功后是否显示「Diff 预览」提示（未单独声明时跟随 fileEditing）
export function showsDiffHint(name: string): boolean {
  const entry = registry.get(name);
  if (!entry) return false;
  return entry.diffHint ?? entry.fileEditing === true;
}

/// 该工具 running 状态的超时阈值（`undefined` → 用调用方默认值）
export function toolRunningTimeoutMs(
  name: string,
  args: ToolArgsObject,
  defaultMaxAgeMs: number
): number | undefined {
  return registry.get(name)?.runningTimeoutMs?.(args, defaultMaxAgeMs);
}

// -----------------------------------------------------------------------------
// 内置注册表
// -----------------------------------------------------------------------------

/// 会修改文件内容/结构的工具（Accept/Reject 与冲突检测共用）
export const FILE_EDITING_TOOL_NAMES: ReadonlySet<string> = new Set([
  "write_file",
  "edit_file",
  "multi_edit",
  "multi_file_edit",
  "hash_edit",
  "syntax_aware_edit",
  "insert_at_line",
  "replace_lines",
  "delete_file",
]);

for (const name of FILE_EDITING_TOOL_NAMES) {
  registerTool(name, { fileEditing: true });
}
// 删除没有 diff 可看，不显示「Diff 预览」提示
registerTool("delete_file", { diffHint: false });
// `multi_file_edit` 的改动文件列表属于卡片详情，见 chat/tool-details.tsx 的 expanded 插槽

// 子代理整批实测耗时 336~400s，远超通用阈值，必须给足时间
for (const name of ["run_subagents_parallel", "task"]) {
  registerTool(name, {
    runningTimeoutMs: () => LONG_RUNNING_TOOL_MAX_AGE_MS,
  });
}

// run_command 自己声明了 timeout_ms 时，后端会合法地跑到该时限
registerTool("run_command", {
  runningTimeoutMs: (args, defaultMaxAgeMs) => {
    const declared = Number(args?.timeout_ms);
    if (Number.isFinite(declared) && declared > 0) {
      return Math.max(defaultMaxAgeMs, declared + RUN_COMMAND_TIMEOUT_MARGIN_MS);
    }
    return undefined;
  },
});
