/**
 * @ 引用上下文补全检测
 *
 * 支持 @file / @symbol / @docs / @url / @skill / @problems / @selection / @open-files
 * 八种引用类型。
 * 本模块仅负责检测用户输入光标处是否处于引用补全上下文，
 * 实际的候选项获取与展开由 ChatPanel 组件和后端 context_reference.rs 处理。
 */

/** 引用补全模式 */
export type RefMode =
  | "type"
  | "file"
  | "symbol"
  | "skill"
  | "problems"
  | "selection"
  | "open-files"
  | null;

/** 检测结果 */
export interface RefDetection {
  /** 补全模式 */
  mode: RefMode;
  /** 当前查询字符串（类型模式为类型前缀，file/symbol 模式为过滤词） */
  query: string;
  /** @ 符号在原始输入中的起始索引 */
  atPos: number;
}

/** 支持的引用类型前缀 */
const REF_TYPES = [
  "file",
  "symbol",
  "docs",
  "url",
  "skill",
  "problems",
  "selection",
  "open-files",
] as const;

/**
 * 检测用户输入光标处是否处于 @ 引用补全上下文。
 *
 * 检测规则：
 * - `@file:query` → file 模式（query 为过滤词）
 * - `@symbol:query` → symbol 模式（query 为搜索词）
 * - `@partial`（partial 为空或 file/symbol/docs/url 的前缀）→ type 模式
 * - `@problems` / `@selection` / `@open-files` 是无参数的上下文引用，整词匹配后触发；
 * - `@docs:` / `@url:` 后不触发补全（自由文本，无候选列表）
 * - 邮箱、代码中的 @ 不触发（@ 前必须为行首或空白字符）
 *
 * @param value textarea 完整输入文本
 * @param cursorPos 光标位置（selectionStart）
 * @returns 检测结果，null 表示不在引用补全上下文
 */
export function detectAtReference(
  value: string,
  cursorPos: number,
): RefDetection | null {
  const before = value.slice(0, cursorPos);

  // 1. 检测 @file:query 模式
  const fileMatch = before.match(/(?:^|\s)@file:([^\s]*)$/);
  if (fileMatch && fileMatch.index !== undefined) {
    // 使用正则匹配的索引精确定位 @，而非 lastIndexOf，避免多个 @ 时定位错误
    const atIdx = fileMatch.index + (fileMatch[0].startsWith('@') ? 0 : 1);
    return { mode: "file", query: fileMatch[1], atPos: atIdx };
  }

  // 2. 检测 @symbol:query 模式
  const symbolMatch = before.match(/(?:^|\s)@symbol:([^\s]*)$/);
  if (symbolMatch && symbolMatch.index !== undefined) {
    const atIdx = symbolMatch.index + (symbolMatch[0].startsWith('@') ? 0 : 1);
    return { mode: "symbol", query: symbolMatch[1], atPos: atIdx };
  }

  // 2.5 检测 @skill:query 模式（R-FIX-2026-10-12：显式引用已安装技能）
  const skillMatch = before.match(/(?:^|\s)@skill:([^\s]*)$/);
  if (skillMatch && skillMatch.index !== undefined) {
    const atIdx = skillMatch.index + (skillMatch[0].startsWith('@') ? 0 : 1);
    return { mode: "skill", query: skillMatch[1], atPos: atIdx };
  }

  // 2.6 编辑器上下文引用：@problems / @selection / @open-files
  // 这类引用没有 `:query` 参数；只有完整词或唯一前缀才触发候选，
  // 避免用户刚输入 @s 就被两个 s 开头的上下文项抢占。
  const contextMatch = before.match(/(?:^|\s)@([a-z][a-z-]*)$/);
  if (contextMatch && contextMatch.index !== undefined) {
    const partial = contextMatch[1];
    const contexts = ["problems", "selection", "open-files"] as const;
    if ((contexts as readonly string[]).includes(partial)) {
      const atIdx = contextMatch.index + (contextMatch[0].startsWith('@') ? 0 : 1);
      return {
        mode: partial as Exclude<RefMode, "type" | "file" | "symbol" | "skill" | null>,
        query: "",
        atPos: atIdx,
      };
    }
  }

  // 3. 检测 @docs: / @url: 模式 — 这些是自由文本，不触发补全
  //    需在类型前缀检测之前排除，否则 @docs: 会匹配 @d → type 模式
  if (/(?:^|\s)@docs:([^\s]*)$/.test(before) || /(?:^|\s)@url:([^\s]*)$/.test(before)) {
    return null;
  }

  // 4. 检测 @ 后跟类型前缀（如 @、@f、@fi、@sym 等）
  const typeMatch = before.match(/(?:^|\s)@([a-z]*)$/);
  if (typeMatch) {
    const partial = typeMatch[1];
    // partial 为空，或匹配某个引用类型的前缀时触发类型选择
    const isPrefix =
      partial === "" || REF_TYPES.some((t) => t.startsWith(partial));
    if (isPrefix) {
      const atIdx = typeMatch.index !== undefined
        ? typeMatch.index + (typeMatch[0].startsWith('@') ? 0 : 1)
        : before.lastIndexOf("@", cursorPos);
      return { mode: "type", query: partial, atPos: atIdx };
    }
  }

  return null;
}

/**
 * 获取类型选择模式的候选项。
 *
 * 根据已输入的前缀过滤可用的引用类型。
 */
export function getTypeCandidates(query: string): Array<{
  label: string;
  detail: string;
  prefix: string;
}> {
  const types = [
    { label: "文件", detail: "引用文件内容", prefix: "file" },
    { label: "符号", detail: "引用符号定义", prefix: "symbol" },
    { label: "文档", detail: "引用文档段落", prefix: "docs" },
    { label: "URL", detail: "引用网页内容", prefix: "url" },
    { label: "技能", detail: "引用已安装的技能（点击显示）", prefix: "skill" },
    { label: "问题", detail: "引用当前项目的错误与警告", prefix: "problems" },
    { label: "选区", detail: "引用编辑器当前选中的代码", prefix: "selection" },
    { label: "打开文件", detail: "引用当前打开的文件路径", prefix: "open-files" },
  ];
  return types.filter((t) => query === "" || t.prefix.startsWith(query));
}
