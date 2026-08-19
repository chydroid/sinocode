/// 预处理 Markdown 内容：
/// - 标题 `###xxx` 无空格 → `### xxx`（CommonMark 要求 # 后必须有空格才识别为标题）
/// - 行首中文序号 "数字、" → 标准 Markdown 有序列表 "数字. "
/// - 行首 "数字." 后无空格 → 补空格
/// - 中文后紧跟编号项（如 "功能5. 测试验证"）→ 补换行，避免列表项被上一行吞并
/// - 中文后紧跟无序列表项（如 "迁移- PSR-4"）→ 补换行
/// - 行首孤立编号（如 "1" 或 "1." 独占一行）与下一行正文合并为有序列表项
export function preprocessMarkdown(text: string): string {
  text = text.replace(/^(#{1,6})(?!#)(?=\S)/gm, "$1 ");
  text = text.replace(/^(\d+)[、]/gm, "$1. ");
  text = text.replace(/^(\d+\.)(?! )/gm, "$1 ");
  text = text.replace(/([\u4e00-\u9fa5])(\d+\.\s)/g, "$1\n$2");
  text = text.replace(/([\u4e00-\u9fa5])(\d+、)/g, "$1\n$2");
  text = text.replace(/([\u4e00-\u9fa5])-\s/g, "$1\n- ");
  text = text.replace(/^(\d+)\.?[ \t]*$\n(?=\S)/gm, "$1. ");
  return text;
}

/// 判断是否为「任务完成总结」：内容中出现 `<summary-start>` 标志即判定为总结。
/// 兼容模型在标志前输出引导语（如「前三个阶段已全部完成。下面是项目总结：」）的情况，
/// 避免总结被误判为普通长消息而折叠。
export function isTaskSummaryContent(content: string): boolean {
  return content.includes("<summary-start>");
}

/// 将总结内容拆分为「引导语」与「总结正文」：
/// 引导语为 `<summary-start>` 之前的文本（如「前三个阶段已全部完成。下面是项目总结：」），
/// 总结正文为标志之后的 Markdown。无引导语时 leadIn 为空字符串。
export function splitSummaryContent(content: string): { leadIn: string; body: string } {
  const idx = content.indexOf("<summary-start>");
  if (idx < 0) return { leadIn: "", body: content };
  return {
    leadIn: content.slice(0, idx).trim(),
    body: content.slice(idx),
  };
}

/// 移除 LLM 输出包裹总结内容的确定性标志标签，仅保留内部 Markdown
/// 兼容 `<summary-end>` 与 `</summary-end>` 两种写法（部分模型省略结束斜杠），
/// 且无论标签出现在内容何处都剥离（模型可能在标签前残留引导语或多余内容）
export function stripSummaryMarkers(content: string): string {
  return content
    .replace(/<summary-start>\s*/g, "")
    .replace(/<\/?summary-end>\s*/g, "");
}

/// 移除任务步骤声明标记（[task-step]/[/task-step]/[task-current N]）。
/// 这些标记由后端解析驱动「任务进度」进度条，不应原样显示在聊天正文里。
export function stripTaskStepMarkers(content: string): string {
  return content
    .replace(/\[task-step\]/g, "")
    .replace(/\[\/task-step\]/g, "")
    .replace(/\[task-current \d+\]/g, "");
}
