// 会话标签的即时标题：新会话首条消息发出后，标签从「新对话」立即换成输入摘要。
//
// 口径（2026-12-10 用户要求）：最多 27 个汉字或 52 个英文字母。
// 混合文本按「1 汉字 : 1 字母 = 52 : 27」折算（宽字符 52 份、其余 27 份，
// 预算 27×52 = 1404）：纯汉字恰好 27 个、纯英文恰好 52 个。超长补省略号。
// 这里只负责前端展示，落盘标题仍由后端 `title_from_messages` 生成，后续
// AI 概括出更准确的名字时经 `rename-session` 覆盖本值。
const TITLE_MAX_CJK_CHARS = 27;
const TITLE_MAX_ASCII_CHARS = 52;
// 宽字符（CJK）权重取英文字母上限、窄字符（ASCII）权重取汉字上限，
// 使两种上限在同一个预算下同时成立。
const WIDTH_WIDE = TITLE_MAX_ASCII_CHARS;
const WIDTH_NARROW = TITLE_MAX_CJK_CHARS;
const WIDTH_BUDGET = TITLE_MAX_CJK_CHARS * TITLE_MAX_ASCII_CHARS;

// 宽字符（CJK 统一表意文字、假名、谚文、全角符号等）：按汉字计
function isWideChar(cp: number): boolean {
  return (
    (cp >= 0x1100 && cp <= 0x115f) || // Hangul Jamo
    (cp >= 0x2e80 && cp <= 0xa4cf) || // CJK 部首/假名/统一表意文字
    (cp >= 0xac00 && cp <= 0xd7a3) || // Hangul 音节
    (cp >= 0xf900 && cp <= 0xfaff) || // CJK 兼容表意文字
    (cp >= 0xfe30 && cp <= 0xfe4f) || // CJK 兼容形式
    (cp >= 0xff00 && cp <= 0xff60) || // 全角形式
    (cp >= 0xffe0 && cp <= 0xffe6) || // 全角符号
    (cp >= 0x20000 && cp <= 0x3fffd) // CJK 扩展平面
  );
}

/// 从用户首条输入派生标签标题。空白折叠为单个空格；空文本返回空串。
export function deriveSessionTitle(text: string): string {
  const oneLine = text.replace(/\s+/g, " ").trim();
  if (!oneLine) return "";
  let used = 0;
  let out = "";
  for (const ch of oneLine) {
    const width = isWideChar(ch.codePointAt(0) ?? 0) ? WIDTH_WIDE : WIDTH_NARROW;
    if (used + width > WIDTH_BUDGET) return `${out}…`;
    out += ch;
    used += width;
  }
  return out;
}
