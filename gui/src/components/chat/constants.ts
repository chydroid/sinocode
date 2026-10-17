// =============================================================================
// SinoCode GUI - ChatPanel 子模块：共享常量
// =============================================================================

/// 会修改文件的工具集合（用于显示 Accept/Reject 按钮）
export const FILE_EDITING_TOOLS = new Set<string>([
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
