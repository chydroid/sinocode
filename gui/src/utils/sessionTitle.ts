// 会话标签的即时标题：新会话首条消息发出后，标签从「新对话」立即换成输入摘要。
//
// 口径（用户建议）：前 20 个汉字或 40 个英文字母。汉字按 2 个宽度单位计、
// 其余字符按 1 个计，总额 40 单位，正好等价于「20 汉字 / 40 英文字母」；
// 超长补省略号。这里只负责前端展示，落盘标题仍由后端 `title_from_messages`
// 生成，后续 AI 概括出更准确的名字时经 `rename-session` 覆盖本值。
const MAX_TITLE_UNITS = 40;

/// 宽字符（CJK 统一表意文字、假名、谚文、全角符号等）：占 2 个宽度单位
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
  let units = 0;
  let out = "";
  for (const ch of oneLine) {
    const width = isWideChar(ch.codePointAt(0) ?? 0) ? 2 : 1;
    if (units + width > MAX_TITLE_UNITS) return `${out}…`;
    out += ch;
    units += width;
  }
  return out;
}
