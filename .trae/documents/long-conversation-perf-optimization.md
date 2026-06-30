# 长对话性能优化计划

## Context

当前长对话（数千 token 回复）存在 2×O(n²) 性能瓶颈，导致 UI 冻结数秒：
1. `useAgent.ts` 每 token 事件 `setEvents(prev => [...prev, ev])` 全数组复制 → O(n²) 累计
2. `ChatPanel.tsx` dispatch effect 每 token 全量 `rebuildDisplayItemsFromEvents` → O(n²) 累计
3. 渲染层无 React.memo、无虚拟滚动，每批重渲染整列表 + ReactMarkdown 整体重解析

参考 MiMo-Code 的批量处理思路，将 O(n²) 降到近 O(n)，渲染频率从"每 token"降到"每帧"。

## 优化方案（3 阶段，按 ROI 排序）

### 阶段 1：useAgent rAF 批量 flush（最高 ROI）

**文件**：`gui/src/hooks/useAgent.ts`

**目标**：把"每 token 一次 setEvents + 一次渲染"降到"每帧一次"。

**实现**：
- 引入 `pendingRef` 缓冲区 + `requestAnimationFrame` 调度
- `token`/`thinking` 事件走延迟 flush（rAF）
- `done`/`error`/`approval_required`/`tool_call_started`/`tool_call_finished` 等 gating 事件走立即 flush（保证顺序）
- `clearEvents`/`sendMessage` 重置时同步清空 `pendingRef` 并 cancel rAF
- 组件卸载时 cancel + flush 兜底

**预期**：第一处 O(n²) → O(n)，渲染频率 ≤60fps

### 阶段 2：ChatPanel 增量 rebuild + 删除 session.events（高 ROI）

**文件**：`gui/src/components/ChatPanel.tsx`

**目标**：把第二处 O(n²)（全量重放 events）降到 O(每批新事件数)。

**实现**：
1. **删除 `ChatSession.events` 字段**（经确认是死写入，增量 rebuild 后不需要全量 events）
2. **新增 `streamingAssistant: { content: string } | null`** 到 ChatSession，流式 assistant 作为独立单元素状态
3. **新增 `appendEvents(items, session, newEvents)` 函数**：增量处理 newEvents 追加到 displayItems
   - `token`/`thinking`：追加到 `streamingAssistant.content`
   - 非 token 事件：先折叠 `streamingAssistant` 进 displayItems，再处理该事件
   - `tool_call_started`：用 `toolCallIndexRef`（Map<sessionId, Map<call_id, index>>）O(1) 记录位置
   - `tool_call_finished`：O(1) 定位替换，不再 `[...items].reverse().find`
4. **dispatch effect 改为增量**：`appendEvents(items, session, newEvents)` 替代 `rebuildDisplayItemsFromEvents(updatedEvents)`
5. **渲染层**：`streamingAssistant` 拼到 displayItems 末尾渲染
6. **历史加载**：保留 `rebuildDisplayItemsFromEvents` 一次性全量重建（仅加载时，非热路径）

**预期**：第二处 O(n²) → 近 O(n)，token 批次为 O(1) 字符串拼接

### 阶段 3：渲染优化 React.memo + 流式期间纯文本（中 ROI）

**文件**：`gui/src/components/ChatPanel.tsx`

**目标**：已 finalize 的 item 零重渲染、零 markdown 重解析。

**实现**：
1. 抽取 `MessageItem = React.memo(...)`，`areEqual` 比较 item 引用 + isStreaming + expanded
2. 抽取 `MarkdownContent = React.memo(({ content }) => <ReactMarkdown>...)`
3. **流式期间纯文本**：`isStreaming=true` 时渲染 `<p className="whitespace-pre-wrap">{content}</p>`，`isStreaming=false` 时渲染 `<MarkdownContent>`
4. `expandedTools` Set 不直接作为 prop，改传布尔 `isExpanded` + `onToggle` 回调（useCallback 稳定）

**预期**：每批重渲染从 O(D×解析) 降到 O(1 item × 纯文本)

## 关键文件

- `e:\develop\cncoder\gui\src\hooks\useAgent.ts` — 阶段 1
- `e:\develop\cncoder\gui\src\components\ChatPanel.tsx` — 阶段 2 + 3
- `e:\develop\cncoder\gui\src\types\index.ts` — 类型定义（如需调整）

## 风险控制

- 阶段 1 独立、低风险，先做单独验证
- 阶段 2 依赖阶段 1 的批量语义，需验证多会话切换、tool call 状态、审批流、历史加载、done/error 折叠
- 阶段 3 在阶段 2 稳定引用基础上才有效，必须后做
- 每阶段后跑 `tsc --noEmit` + 手测一轮

## 验证方法

1. `cd gui && npx tsc --noEmit` — 类型检查
2. `cargo clippy --workspace -- -D warnings` — Rust 不受影响，确认无回归
3. 手测：发长消息 → tool call → 审批 → 停止 → 切换会话 → 加载历史
4. 预期效果：数千 token 回复从"UI 冻结数秒"降到"60fps 流式、主线程 <5ms/帧"
