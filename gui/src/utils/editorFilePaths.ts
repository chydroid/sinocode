// 从工具参数中提取文件路径（支持单文件和多文件编辑/文件操作）
// 独立成轻量工具模块，Editor 与 FileTree 共用，避免 FileTree 为复用而引入 Monaco。

export function extractFilePaths(args: unknown): string[] {
  let obj: Record<string, unknown>;
  if (typeof args === "string") {
    try {
      obj = JSON.parse(args);
    } catch {
      return [];
    }
  } else if (args && typeof args === "object") {
    obj = args as Record<string, unknown>;
  } else {
    return [];
  }

  // Case 1: 顶层 file_path 或 path（write_file/edit_file/multi_edit 等）
  const singlePath = (obj.file_path as string) || (obj.path as string);
  if (singlePath) return [singlePath];

  // Case 2: edits 数组（multi_file_edit，每个 edit 有独立 file_path）
  if (Array.isArray(obj.edits)) {
    const paths = obj.edits
      .map((e: Record<string, unknown>) => (e?.file_path as string) || (e?.path as string))
      .filter((p): p is string => typeof p === "string");
    if (paths.length > 0) return [...new Set(paths)]; // 去重
  }

  // Case 3: source/destination（move_file/copy_file 使用此参数格式）
  const source = obj.source as string | undefined;
  const destination = obj.destination as string | undefined;
  if (source || destination) {
    return [source, destination].filter((p): p is string => typeof p === "string");
  }

  return [];
}
