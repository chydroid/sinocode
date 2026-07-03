// Settings 输出风格解析工具（从 Settings.tsx 抽取的纯函数）
//
// 这些函数原本内联在 Settings.tsx 中，为便于单元测试而抽取到此模块。

/// 解析后端 output_style 字符串为下拉框值 + 可选自定义指令
export function parseOutputStyle(raw: string): {
  dropdown: string;
  customText: string;
} {
  if (!raw) return { dropdown: "Default", customText: "" };
  if (raw.startsWith("Default")) return { dropdown: "Default", customText: "" };
  if (raw.startsWith("Explanatory"))
    return { dropdown: "Explanatory", customText: "" };
  if (raw.startsWith("Learning")) return { dropdown: "Learning", customText: "" };
  // Custom format: "Custom { instructions: \"...\" }"
  const match = raw.match(/^Custom\s*\{\s*instructions\s*:\s*"(.*)"\s*\}$/s);
  if (match) {
    return { dropdown: "Custom", customText: match[1] };
  }
  // Fallback: treat entire string as custom instructions
  return { dropdown: "Custom", customText: raw };
}
