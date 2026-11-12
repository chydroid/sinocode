// 会话标签右键导出：把 ChatDisplayItem[] 转换为 Markdown / HTML 文本。
// 纯函数，便于单元测试；不依赖 React 与后端，仅读取内存中当前打开会话的显示项。

import type { ChatDisplayItem, ToolCallDisplayItem } from "./chatTransformers";
import { toolArgsObject } from "./chatTransformers";

/**
 * 工具参数 → 导出文本。
 *
 * `tool_args` 可能是已解析对象，也可能是 JSON 字符串（后端两种形态都发）。
 * 此前直接 `Object.keys(item.tool_args)` 判空：字符串会得到字符下标数组，
 * 判空通过后 `JSON.stringify` 把字符串**二次编码**，导出里变成一行转义串。
 * 这里与卡片渲染共用 `toolArgsObject` 同一口径；解析不出对象时保留原文，
 * 不在导出里丢信息。
 */
function formatToolArgs(item: ToolCallDisplayItem): string {
  const obj = toolArgsObject(item);
  if (obj && Object.keys(obj).length > 0) {
    return JSON.stringify(obj, null, 2);
  }
  return typeof item.tool_args === "string" ? item.tool_args : "";
}

/// HTML 转义（防止消息内容破坏导出页面结构）
export function escapeHtml(s: string): string {
  return s
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

/// Markdown 转义标题锚点等，仅做基础保护
function mdEscape(s: string): string {
  return s.replace(/</g, "&lt;").replace(/>/g, "&gt;");
}

function mdBlock(text: string): string {
  const trimmed = text.trim();
  if (!trimmed) return "";
  return "\n```\n" + trimmed + "\n```\n";
}

/// 单个显示项 → Markdown 段（含空行分隔），返回数组以便合并
function itemToMarkdown(item: ChatDisplayItem): string[] {
  switch (item.type) {
    case "user":
      return ["> #### 🧑 用户\n\n" + item.content.trim()];
    case "assistant": {
      const parts: string[] = ["#### 🤖 助手\n\n" + item.content.trim()];
      if (item.reasoning && item.reasoning.trim()) {
        parts.push(
          "\n<details>\n<summary>💭 思考过程</summary>\n\n" +
            item.reasoning.trim() +
            "\n</details>"
        );
      }
      return parts;
    }
    case "tool_call": {
      const title = `🛠️ 工具调用：${item.tool_name}（${item.status}）`;
      const args = formatToolArgs(item);
      return [title + mdBlock(args)];
    }
    case "ask_user":
      return [`❓ 提问：${item.question}`];
    case "approval":
      return [
        `🔐 权限审批：${item.tools
          .map((t) => t.tool_name + (t.risk_level ? `（${t.risk_level}）` : ""))
          .join("、")}`,
      ];
    case "permission":
      return [
        `🔒 权限申请：${item.tools
          .map((t) => t.tool_name)
          .join("、")}`,
      ];
    case "system":
      return ["ℹ️ " + mdEscape(item.content.trim())];
    case "error":
      return ["⛔ 错误：\n\n" + item.content.trim()];
    case "warning":
      return ["⚠️ 警告：\n\n" + item.content.trim()];
    case "task_summary":
      return ["---\n\n📋 任务总结"];
    case "iteration_progress":
      return [`⏱️ 迭代进度：${item.current}/${item.max}`];
    default:
      return [];
  }
}

/// 将显示项转换为 Markdown 文本
export function sessionToMarkdown(title: string, items: ChatDisplayItem[]): string {
  const head = [`# ${title || "会话导出"}` + "\n\n"];
  const body = items
    .flatMap(itemToMarkdown)
    .filter((s) => s.trim().length > 0)
    .join("\n\n---\n\n");
  return head.join("") + "\n\n" + body + "\n";
}

/// 单个显示项 → HTML 段（含文章语义），返回数组
function itemToHtml(item: ChatDisplayItem): string[] {
  switch (item.type) {
    case "user":
      return [
        `<section class="msg user"><div class="who">🧑 用户</div><div class="content">${escapeHtml(
          item.content.trim()
        )}</div></section>`,
      ];
    case "assistant": {
      const blocks = [
        `<section class="msg assistant"><div class="who">🤖 助手</div><div class="content">${escapeHtml(
          item.content.trim()
        )}</div>`,
      ];
      if (item.reasoning && item.reasoning.trim()) {
        blocks.push(
          `<details class="reasoning"><summary>💭 思考过程</summary><pre>${escapeHtml(
            item.reasoning.trim()
          )}</pre></details>`
        );
      }
      blocks.push(`</section>`);
      return blocks;
    }
    case "tool_call":
      return [
        `<section class="msg tool"><div class="who">🛠️ 工具调用：${escapeHtml(
          item.tool_name
        )}<span class="tag">${escapeHtml(item.status)}</span></div><pre class="args">${escapeHtml(
          formatToolArgs(item)
        )}</pre></section>`,
      ];
    case "ask_user":
      return [
        `<section class="msg tool"><div class="who">❓ 提问</div><div class="content">${escapeHtml(
          item.question
        )}</div></section>`,
      ];
    case "approval":
      return [
        `<section class="msg tool"><div class="who">🔐 权限审批</div><div class="content">${escapeHtml(
          item.tools
            .map((t) => t.tool_name + (t.risk_level ? `（${t.risk_level}）` : ""))
            .join("、")
        )}</div></section>`,
      ];
    case "permission":
      return [
        `<section class="msg tool"><div class="who">🔒 权限申请</div><div class="content">${escapeHtml(
          item.tools.map((t) => t.tool_name).join("、")
        )}</div></section>`,
      ];
    case "system":
      return [
        `<section class="msg system"><div class="who">ℹ️ 系统</div><div class="content">${escapeHtml(
          item.content.trim()
        )}</div></section>`,
      ];
    case "error":
      return [
        `<section class="msg error"><div class="who">⛔ 错误</div><div class="content">${escapeHtml(
          item.content.trim()
        )}</div></section>`,
      ];
    case "warning":
      return [
        `<section class="msg warning"><div class="who">⚠️ 警告</div><div class="content">${escapeHtml(
          item.content.trim()
        )}</div></section>`,
      ];
    case "task_summary":
      return [`<section class="msg summary"><div class="who">📋 任务总结</div></section>`];
    case "iteration_progress":
      return [
        `<section class="msg iteration"><div class="who">⏱️ 迭代进度：${item.current}/${item.max}</div></section>`,
      ];
    default:
      return [];
  }
}

/// 将显示项转换为自包含 HTML 页面
export function sessionToHtml(title: string, items: ChatDisplayItem[]): string {
  const body = items.flatMap(itemToHtml).filter((s) => s.trim().length > 0).join("\n");
  const safeTitle = escapeHtml(title || "会话导出");
  return `<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="UTF-8">
<meta name="viewport" content="width=device-width, initial-scale=1.0">
<title>${safeTitle}</title>
<style>
  * { box-sizing: border-box; }
  body { margin: 0; background: #0f1419; color: #e6e6e6; font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", "PingFang SC", "Microsoft YaHei", sans-serif; line-height: 1.7; }
  .wrap { max-width: 820px; margin: 0 auto; padding: 32px 20px 80px; }
  h1 { font-size: 22px; border-bottom: 1px solid #2a2f3a; padding-bottom: 12px; margin-bottom: 24px; }
  section.msg { border: 1px solid #262c38; border-radius: 8px; padding: 12px 16px; margin-bottom: 14px; background: #171c24; }
  section.msg .who { font-size: 13px; font-weight: 600; margin-bottom: 6px; }
  section.msg .tag { display: inline-block; font-size: 11px; padding: 1px 8px; border-radius: 999px; background: #2a3140; margin-left: 8px; }
  section.msg .content { white-space: pre-wrap; word-break: break-word; font-size: 14px; }
  section.user { border-left: 4px solid #3b82f6; }
  section.user .who { color: #60a5fa; }
  section.assistant { border-left: 4px solid #10b981; }
  section.assistant .who { color: #34d399; }
  section.tool { border-left: 4px solid #f59e0b; }
  section.tool .who { color: #fbbf24; }
  pre.args, pre { background: #0b0e13; border: 1px solid #262c38; border-radius: 6px; padding: 10px 12px; overflow: auto; font-size: 12px; font-family: ui-monospace, SFMono-Regular, Consolas, monospace; }
  details.reasoning { margin-top: 10px; }
  details.reasoning summary { cursor: pointer; font-size: 13px; color: #9ca3af; margin-bottom: 6px; }
  section.system .who { color: #9ca3af; }
  section.error { border-left: 4px solid #ef4444; }
  section.error .who { color: #f87171; }
  section.warning { border-left: 4px solid #f59e0b; }
  section.warning .who { color: #fbbf24; }
  section.summary { border-left: 4px solid #a78bfa; }
  section.summary .who { color: #c4b5fd; }
  section.iteration { background: transparent; border: 0; color: #9ca3af; font-size: 13px; padding: 2px 0; }
  footer { margin-top: 40px; text-align: center; font-size: 12px; color: #6b7280; }
</style>
</head>
<body>
<div class="wrap">
<h1>${safeTitle}</h1>
${body}
<footer>由 SinoCode 会话导出</footer>
</div>
</body>
</html>`;
}

/// 触发浏览器下载（同步惰性调用：避免在事件处理中因异步导致的用户手势失效）
export function downloadSession(
  title: string,
  content: string,
  ext: "html" | "md"
): void {
  const blob = new Blob([content], {
    type: ext === "html" ? "text/html;charset=utf-8" : "text/markdown;charset=utf-8",
  });
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  const safeName = (title || "会话").replace(/[\\/:*?"<>|]/g, "_").slice(0, 60);
  a.href = url;
  a.download = `${safeName}.${ext}`;
  document.body.appendChild(a);
  a.click();
  document.body.removeChild(a);
  URL.revokeObjectURL(url);
}