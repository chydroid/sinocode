# 长对话性能优化 - 执行计划（阶段 2 + 3）

## Summary

延续已批准的高层方案 `long-conversation-perf-optimization.md`，本计划详细规定剩余两阶段的精确编辑步骤。阶段 1（useAgent rAF 批量 flush）已完成并验证，阶段 2 部分完成（接口 + `appendEvents` 函数已就位，但组件体未整合），阶段 3 未开始。

**目标**：完成阶段 2 的组件体整合 + 阶段 3 的 React.memo 渲染优化，将数千 token 回复从"UI 冻结数秒"降到"60fps 流式"。

## Current State Analysis

### 阶段 1：✅ 已完成
- `useAgent.ts`：`pendingRef` + `requestAnimationFrame` 已实现，token/thinking 延迟 flush，gating 事件立即 flush，cleanup 已处理。

### 阶段 2：🔄 部分完成
**已就位**：
- `ChatSession` 接口已删除 `events` 字段、新增 `streamingAssistant: { content: string } | null`（第 54-60 行）
- `appendEvents(items, streaming, toolIdx, newEvents)` 函数已添加（第 164-252 行）

**未完成（组件体未整合）**：
1. 初始 session 状态（第 260 行）：仍写 `events: []`，缺 `streamingAssistant: null`
2. activeSession 兜底（第 277 行）：仍写 `events: []`，缺 `streamingAssistant: null`
3. 历史加载（第 305、315 行）：仍写 `events` 字段
4. dispatch effect（第 341-352 行）：仍用 `rebuildDisplayItemsFromEvents(updatedEvents)` 全量重放
5. `handleNewSession`（第 471 行）：仍写 `events: []`
6. 缺 `toolCallIndexRef`
7. 渲染层（第 738 行）：未拼接 `streamingAssistant`，加载指示器（第 741-747 行）与流式内容重叠

**关键 bug（阻碍阶段 3）**：`appendEvents` 中 tool_call 状态更新采用原地 mutation（第 209、214 行），共享对象引用不变，React.memo 将无法检测变化。必须在阶段 2 中改为创建新对象。

### 阶段 3：⏳ 未开始
- `renderDisplayItem` 内联了 ReactMarkdown（第 600-631 行），每次重渲染整列表都重解析 markdown
- 无 React.memo，无流式纯文本渲染

## Proposed Changes

### 阶段 2：组件体整合（`gui/src/components/ChatPanel.tsx`）

#### 2.1 修复 `appendEvents` 的 mutation 问题（前置必要修复）

**文件**：`gui/src/components/ChatPanel.tsx` 第 204-219 行

**问题**：tool_call_finished 分支中 `(newItems[idx] as ToolCallDisplayItem).status = ...` 和 `item.status = ...` 是原地 mutation，共享对象引用不变，阶段 3 的 React.memo 无法检测变化。

**改为**：
```typescript
case "tool_call_finished": {
  flushStreaming();
  const finishedCallId = event.call_id || "";
  const idx = toolIdx.get(finishedCallId);
  if (idx !== undefined && newItems[idx]?.type === "tool_call") {
    newItems[idx] = { ...newItems[idx], status: event.success ? "success" : "error" } as ToolCallDisplayItem;
  } else {
    for (let i = newItems.length - 1; i >= 0; i--) {
      const item = newItems[i];
      if (item.type === "tool_call" && item.tool_name === event.tool_name && item.status === "running") {
        newItems[i] = { ...item, status: event.success ? "success" : "error" };
        break;
      }
    }
  }
  break;
}
```

**同样修复 `rebuildDisplayItemsFromEvents`**（第 115-116 行，用于历史加载，非热路径但保持一致性）：
```typescript
if (lastToolCall) {
  const lastIdx = items.lastIndexOf(lastToolCall);
  items[lastIdx] = { ...lastToolCall, status: event.success ? "success" : "error" };
}
```

#### 2.2 添加 `toolCallIndexRef`

**位置**：第 272 行 `processedEventCountRef` 之后

```typescript
const toolCallIndexRef = useRef<Map<string, number>>(new Map());
```

**说明**：单层 Map<call_id, index>（非嵌套 sessionId），因为同一时刻只有一个 session 在运行。在 `clearEvents`/`handleNewSession`/会话切换/`handleSend` 时重置。

#### 2.3 修改初始 session 状态（第 255-263 行）

```typescript
const [sessions, setSessions] = useState<ChatSession[]>([
  {
    id: "default",
    title: "新对话",
    displayItems: [],
    streamingAssistant: null,
    isLoading: false,
  },
]);
```

#### 2.4 修改 activeSession 兜底（第 274-280 行）

```typescript
const activeSession = sessions.find((s) => s.id === activeSessionId) || sessions[0] || {
  id: "empty",
  title: "新会话",
  displayItems: [],
  streamingAssistant: null,
  isLoading: false,
};
```

#### 2.5 修改历史加载（第 291-318 行）

删除所有 `events` 字段写入，新增 `streamingAssistant: null`：

```typescript
const loadSession = (session: SessionDetail) => {
  const events = (session.events || []) as AgentStreamEvent[];
  let displayItems: ChatDisplayItem[];
  if (events.length > 0) {
    displayItems = rebuildDisplayItemsFromEvents(events);
  } else {
    displayItems = displayItemsFromMessages(session.messages || []);
  }

  setSessions((prev) => {
    const existing = prev.find((s) => s.id === session.id);
    if (existing) {
      return prev.map((s) =>
        s.id === session.id
          ? { ...s, displayItems, streamingAssistant: null, title: session.title || s.title }
          : s
      );
    }
    return [
      ...prev,
      {
        id: session.id,
        title: session.title || "恢复会话",
        displayItems,
        streamingAssistant: null,
        isLoading: false,
      },
    ];
  });
  setActiveSessionId(session.id);
  agent.clearEvents();
  processedEventCountRef.current = 0;
  runningSessionIdRef.current = null;
  toolCallIndexRef.current = new Map();
};
```

#### 2.6 修改 dispatch effect（第 332-358 行）— 核心

用 `appendEvents` 替代 `rebuildDisplayItemsFromEvents`：

```typescript
useEffect(() => {
  if (agent.events.length <= processedEventCountRef.current) return;

  const newEvents = agent.events.slice(processedEventCountRef.current);
  processedEventCountRef.current = agent.events.length;

  const targetSessionId = runningSessionIdRef.current || activeSessionId;
  if (!targetSessionId) return;

  setSessions((prev) =>
    prev.map((session) => {
      if (session.id !== targetSessionId) return session;
      const result = appendEvents(
        session.displayItems,
        session.streamingAssistant,
        toolCallIndexRef.current,
        newEvents
      );
      return {
        ...session,
        displayItems: result.items,
        streamingAssistant: result.streaming,
        isLoading: agent.isRunning,
      };
    })
  );

  if (!agent.isRunning) {
    runningSessionIdRef.current = null;
  }
}, [agent.events, agent.isRunning, activeSessionId]);
```

#### 2.7 修改 `handleNewSession`（第 467-473 行）

```typescript
const newSession: ChatSession = {
  id: Date.now().toString(),
  title: "新对话",
  displayItems: [],
  streamingAssistant: null,
  isLoading: false,
};
```

并在 `agent.clearEvents()` 后添加 `toolCallIndexRef.current = new Map();`。

#### 2.8 修改 `handleSend`（第 367-369 行附近）

在 `agent.clearEvents()` 后添加 `toolCallIndexRef.current = new Map();`，确保每次发送重置 tool call 索引。

#### 2.9 会话切换重置（第 694-701 行附近）

在会话标签点击切换时，`agent.clearEvents()` 后添加 `toolCallIndexRef.current = new Map();`。

#### 2.10 修改渲染层（第 727-750 行）

计算 `renderItems`：将 `streamingAssistant` 拼到末尾作为虚拟 assistant 项；"思考中..."指示器仅在 `isLoading && !streamingAssistant?.content` 时显示。

```tsx
{/* 消息列表 */}
<div className="flex-1 overflow-auto px-3 py-2 space-y-3">
  {activeSession.displayItems.length === 0 && !activeSession.streamingAssistant?.content && (
    <div className="flex items-center justify-center h-full text-text-tertiary text-sm">
      <div className="text-center">
        <FiMessageSquare className="w-8 h-8 mx-auto mb-2 text-text-tertiary" />
        <p>向 AI 助手提问</p>
        <p className="text-xs mt-1 text-text-tertiary">Ctrl+Enter 发送消息</p>
      </div>
    </div>
  )}

  {(() => {
    const renderItems: ChatDisplayItem[] = activeSession.streamingAssistant?.content
      ? [...activeSession.displayItems, { type: "assistant" as const, content: activeSession.streamingAssistant.content }]
      : activeSession.displayItems;
    return renderItems.map((item, index) => renderDisplayItem(item, index));
  })()}

  {/* 加载指示器：仅在加载中且无流式内容时显示 */}
  {activeSession.isLoading && !activeSession.streamingAssistant?.content && (
    <div className="flex items-start">
      <div className="bg-surface-hover rounded-lg px-3 py-2 text-sm text-text-secondary">
        <span className="animate-pulse">思考中...</span>
      </div>
    </div>
  )}

  <div ref={messagesEndRef} />
</div>
```

**阶段 2 验证**：`cd gui && npx tsc --noEmit`，手测发长消息 + tool call + 切换会话 + 加载历史。

---

### 阶段 3：React.memo + 流式纯文本（`gui/src/components/ChatPanel.tsx`）

#### 3.1 抽取 `MarkdownContent` 组件

**位置**：`ChatPanel` 组件之前（第 254 行之前）

```tsx
const MarkdownContent = React.memo(({ content }: { content: string }) => (
  <div className="prose prose-invert prose-sm max-w-none">
    <ReactMarkdown
      components={{
        code({ className, children, ...props }) {
          const match = /language-(\w+)/.exec(className || "");
          return match ? (
            <SyntaxHighlighter
              style={oneDark}
              language={match[1]}
              PreTag="div"
              {...props}
            >
              {String(children).replace(/\n$/, "")}
            </SyntaxHighlighter>
          ) : (
            <code className={className} {...props}>
              {children}
            </code>
          );
        },
      }}
    >
      {content}
    </ReactMarkdown>
  </div>
));
```

需要在文件顶部添加 `import React, { useState, useRef, useEffect } from "react";`（引入 React 命名空间用于 `React.memo`）。

#### 3.2 抽取 `MessageItem` 组件

**位置**：`MarkdownContent` 之后

```tsx
interface MessageItemProps {
  item: ChatDisplayItem;
  index: number;
  isStreaming: boolean;
  isExpanded: boolean;
  onToggleExpand: (id: string) => void;
  onApproval: (approved: boolean) => void;
  isRunning: boolean;
}

const MessageItem = React.memo(
  ({ item, index, isStreaming, isExpanded, onToggleExpand, onApproval, isRunning }: MessageItemProps) => {
    switch (item.type) {
      case "user":
        return (
          <div key={`user-${index}`} className="flex flex-col items-end">
            <div className="max-w-[90%] rounded-lg px-3 py-2 text-sm bg-accent text-white">
              <p className="whitespace-pre-wrap">{item.content}</p>
            </div>
          </div>
        );
      case "assistant":
        return (
          <div key={`assistant-${index}`} className="flex flex-col items-start">
            <div className="max-w-[90%] rounded-lg px-3 py-2 text-sm bg-surface-hover text-text">
              {isStreaming ? (
                <p className="whitespace-pre-wrap">{item.content}</p>
              ) : (
                <MarkdownContent content={item.content} />
              )}
            </div>
          </div>
        );
      case "tool_call": {
        const toolCall = item;
        const toggleId = toolCall.call_id || String(index);
        return (
          <div key={`tool-${index}`} className="flex flex-col items-start">
            <div
              className="my-1 border border-border rounded bg-surface-active/50"
            >
              <div
                className="flex items-center gap-2 px-2 py-1.5 cursor-pointer text-xs"
                onClick={() => onToggleExpand(toggleId)}
              >
                {isExpanded ? <FiChevronDown className="w-3 h-3" /> : <FiChevronRight className="w-3 h-3" />}
                <FiCpu className="w-3 h-3 text-warning" />
                <span className="font-mono text-warning">{toolCall.tool_name}</span>
                {toolCall.status === "running" && <span className="text-warning animate-pulse">运行中...</span>}
                {toolCall.status === "success" && <span className="text-success">完成</span>}
                {toolCall.status === "error" && <span className="text-error">失败</span>}
              </div>
              {isExpanded && (
                <div className="px-3 pb-2 text-xs font-mono text-text-secondary border-t border-border">
                  <div className="mt-1">
                    <span className="text-text-tertiary">输入:</span>
                    <pre className="mt-0.5 whitespace-pre-wrap">
                      {typeof toolCall.tool_args === "string"
                        ? toolCall.tool_args
                        : JSON.stringify(toolCall.tool_args, null, 2)}
                    </pre>
                  </div>
                </div>
              )}
            </div>
          </div>
        );
      }
      case "approval":
        return (
          <div key={`approval-${index}`} className="flex flex-col items-start">
            <div className="my-2 border border-warning/30 rounded bg-warning/10 p-2">
              <div className="text-xs text-text-secondary mb-2">需要审批的操作：</div>
              {item.tools.map((tool, i) => (
                <div key={i} className="mb-1 text-xs">
                  <span className="font-mono text-warning">{tool.tool_name}</span>
                  <span className="text-text-tertiary ml-2">({tool.risk_level})</span>
                  <pre className="mt-0.5 whitespace-pre-wrap text-text-secondary">{tool.args}</pre>
                </div>
              ))}
              <div className="flex gap-2 mt-2">
                <button
                  onClick={() => onApproval(true)}
                  disabled={!isRunning}
                  className="px-2 py-1 text-xs bg-success/20 text-success rounded hover:bg-success/30 disabled:opacity-50"
                >
                  批准
                </button>
                <button
                  onClick={() => onApproval(false)}
                  disabled={!isRunning}
                  className="px-2 py-1 text-xs bg-error/20 text-error rounded hover:bg-error/30 disabled:opacity-50"
                >
                  拒绝
                </button>
              </div>
            </div>
          </div>
        );
      case "system":
        return (
          <div key={`system-${index}`} className="flex flex-col items-start">
            <div className="max-w-[90%] rounded-lg px-3 py-1.5 text-xs bg-surface-active text-text-tertiary">
              <p className="whitespace-pre-wrap">{item.content}</p>
            </div>
          </div>
        );
      case "error":
        return (
          <div key={`error-${index}`} className="flex flex-col items-start">
            <div className="max-w-[90%] rounded-lg px-3 py-2 text-sm bg-error/15 text-error border border-error/30">
              <p className="whitespace-pre-wrap">{item.content}</p>
            </div>
          </div>
        );
      default:
        return null;
    }
  },
  (prevProps, nextProps) => {
    // 引用相等 + 流式状态 + 展开状态 + 运行状态 相同时跳过重渲染
    return (
      prevProps.item === nextProps.item &&
      prevProps.isStreaming === nextProps.isStreaming &&
      prevProps.isExpanded === nextProps.isExpanded &&
      prevProps.isRunning === nextProps.isRunning
    );
  }
);
```

#### 3.3 稳定化 `onToggleExpand` 和 `onApproval` 回调

**位置**：组件体内

将 `toggleToolExpand` 和 `handleApproval` 改为 `useCallback`：

```typescript
const toggleToolExpand = useCallback((id: string) => {
  setExpandedTools((prev) => {
    const next = new Set(prev);
    if (next.has(id)) next.delete(id);
    else next.add(id);
    return next;
  });
}, []);

const handleApproval = useCallback(async (approved: boolean) => {
  try {
    await agent.submitApproval(approved);
  } catch (e) {
    console.error("提交审批失败:", e);
  }
}, [agent]);
```

#### 3.4 修改渲染层调用（第 738 行）

用 `MessageItem` 替代 `renderDisplayItem`，传入稳定 props：

```tsx
{(() => {
  const renderItems: ChatDisplayItem[] = activeSession.streamingAssistant?.content
    ? [...activeSession.displayItems, { type: "assistant" as const, content: activeSession.streamingAssistant.content }]
    : activeSession.displayItems;
  const streamingIdx = activeSession.streamingAssistant?.content
    ? renderItems.length - 1
    : -1;
  return renderItems.map((item, index) => (
    <MessageItem
      key={`${item.type}-${index}`}
      item={item}
      index={index}
      isStreaming={index === streamingIdx}
      isExpanded={expandedTools.has(
        item.type === "tool_call" ? (item.call_id || String(index)) : ""
      )}
      onToggleExpand={toggleToolExpand}
      onApproval={handleApproval}
      isRunning={agent.isRunning}
    />
  ));
})()}
```

#### 3.5 清理旧的 `renderDisplayItem` / `renderToolCall` / `renderApproval` 函数

删除组件体内的 `renderToolCall`（第 505-547 行）、`renderApproval`（第 550-587 行）、`renderDisplayItem`（第 590-663 行），因为它们已被 `MessageItem` 取代。

**阶段 3 验证**：`cd gui && npx tsc --noEmit`，手测流式期间无 markdown 闪烁、finalize 后 markdown 正确解析、tool call 展开折叠正常。

---

## Assumptions & Decisions

1. **保留 `rebuildDisplayItemsFromEvents`**：仅用于历史加载（一次性，非热路径），不删除。
2. **`toolCallIndexRef` 用单层 Map**：`Map<call_id, number>`，因为同一时刻只有一个 session 在运行；在 clearEvents/newSession/switchSession/send 时重置。
3. **streamingAssistant 不写入 displayItems 状态**：在 render 时拼接为虚拟 assistant 项，避免每次 token 都产生新 displayItems 数组（streamingAssistant 是独立状态，token 批次只更新它）。
4. **mutation → 新对象**：`appendEvents` 中 tool_call 状态更新必须创建新对象（`{...item, status}`），否则 React.memo 失效。
5. **`isStreaming` 判定**：仅最后一项（streamingAssistant 拼接的虚拟项）isStreaming=true，其他项 isStreaming=false。
6. **React 引入**：需在 import 中加入 `React`（用于 `React.memo`），或改用 `memo` 命名导入。
7. **key 稳定性**：用 `${item.type}-${index}` 作为 key，流式期间最后一项 index 不变，避免 key 抖动。

## Verification Steps

1. **类型检查**：`cd gui && npx tsc --noEmit` — 0 错误
2. **Clippy 回归**：`cargo clippy --workspace --all-targets -- -D warnings` — 0 警告（前端改动不影响 Rust，确认无回归）
3. **手测清单**：
   - 发送长消息（数千 token）：流式 60fps，无冻结
   - 流式期间纯文本渲染，完成后 markdown 正确解析
   - tool call 展开/折叠正常，状态更新即时
   - 审批流：approval 项显示，批准/拒绝按钮可用
   - 停止生成：流式正确折叠为 assistant 项
   - 切换会话：displayItems 正确，无串台
   - 加载历史：一次性全量重建正常
   - 新建会话：空状态正确
4. **性能预期**：数千 token 回复主线程 <5ms/帧，finalize 项零重渲染

## 执行顺序

1. 阶段 2.1（mutation 修复）→ 2.2（toolCallIndexRef）→ 2.3-2.9（状态/effect/回调整合）→ 2.10（渲染层）→ tsc 验证
2. 阶段 3.1（MarkdownContent）→ 3.2（MessageItem）→ 3.3（useCallback）→ 3.4（渲染调用）→ 3.5（清理旧函数）→ tsc 验证
3. 全量手测 → 提交
