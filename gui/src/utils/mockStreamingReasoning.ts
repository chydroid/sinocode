// 模拟流式推理响应数据（仅用于开发期本地测试思考过程折叠/展开流畅性）
//
// 生成一组贴近真实推理模型（如 GPT-5 / Claude thinking）的 AgentStreamEvent 序列：
//   - 多段思考过程（按 \n\n 分段，含短段 < 50 字与长段 > 50 字，用于测试逐段折叠）
//   - 思考结束后输出正文 token
//   - 最后 done 事件 flush 为最终 assistant item
//
// 使用方式：
//   - 单测：直接断言 generateMockReasoningEvents() 的输出形态。
//   - 手动联调：在 ChatPanel 的 DEV-only 「注入 Mock」按钮中，按固定间隔把事件
//     逐条喂给 appendEvents，即可在真实渲染管线中观察折叠/展开/光标流畅性。

import type { AgentStreamEvent } from "../hooks/useAgent";

/// 构造单个事件的辅助函数（与 chatTransformers.test.ts 中 makeEvent 一致）
function mkEvent(
  partial: Partial<AgentStreamEvent> & { type: string }
): AgentStreamEvent {
  return {
    type: partial.type,
    content: partial.content,
    tool_name: partial.tool_name,
    tool_args: partial.tool_args,
    call_id: partial.call_id,
    success: partial.success,
    tools: partial.tools,
    line: partial.line,
    model_name: partial.model_name,
  } as AgentStreamEvent;
}

/// 将一段长文本按近似 token 粒度切分，模拟流式逐块到达
function chunkText(text: string, size = 6): string[] {
  const chunks: string[] = [];
  for (let i = 0; i < text.length; i += size) {
    chunks.push(text.slice(i, i + size));
  }
  return chunks;
}

/// 一段贴近真实的思考过程（多段，含短段与长段，用于覆盖折叠分支）
const MOCK_REASONING = [
  // 短段（< 50 字）：完成态应不显示折叠箭头，直接展开
  "先理解用户需求：用户希望测试思考过程的折叠与展开。",
  // 长段（> 50 字）：完成态应显示前 50 字预览 + 折叠箭头
  "分析问题的关键在于区分流式态与完成态的渲染差异。流式态下最后一段需要保持展开并显示 streaming-cursor 光标，而完成态下超过 50 字的段落应自动折叠为预览，用户可点击箭头展开查看完整内容。这是验证折叠展开流畅性的核心场景。",
  // 中等段落（> 50 字）：再次测试折叠
  "接下来需要确认 ReasoningBlock 组件的 useEffect 依赖是否正确。当 streaming 从 true 切换到 false 时，应触发折叠；若段落较短则保持展开。这里要避免在每次 block 变化时都重置 expanded 状态，否则用户手动展开会被覆盖。",
  // 短段
  "最后输出正文 token，结束本轮推理。",
].join("\n\n");

/// 一段贴近真实的正文内容
const MOCK_CONTENT = [
  "## 测试结果\n",
  "思考过程折叠/展开已通过模拟流式注入验证：\n\n",
  "- 短段（< 50 字）：完成态直接展开，无折叠箭头\n",
  "- 长段（> 50 字）：完成态显示前 50 字预览 + 箭头，点击可展开\n",
  "- 流式态最后一段：保持展开 + streaming-cursor 光标\n\n",
  "```ts\n",
  "const ok = streaming ? \"光标可见\" : \"已折叠\";\n",
  "```\n",
].join("");

/// 生成完整的模拟流式推理事件序列（thinking → token → done）
export function generateMockReasoningEvents(): AgentStreamEvent[] {
  const events: AgentStreamEvent[] = [];

  // 1. 思考过程：逐块到达（模拟 token 粒度的流式 thinking）
  for (const chunk of chunkText(MOCK_REASONING, 8)) {
    events.push(mkEvent({ type: "thinking", content: chunk }));
  }

  // 2. 正文 token：逐块到达
  for (const chunk of chunkText(MOCK_CONTENT, 6)) {
    events.push(mkEvent({ type: "token", content: chunk }));
  }

  // 3. 结束
  events.push(mkEvent({ type: "done" }));

  return events;
}

/// 单条事件的默认注入间隔（毫秒），用于模拟真实流式速率
export const MOCK_INJECTION_INTERVAL_MS = 40;
