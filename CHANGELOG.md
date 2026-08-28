# Changelog

本文件记录 CnCoder 的版本变更历史。

格式基于 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，版本号遵循 [Semantic Versioning](https://semver.org/lang/zh-CN/)。

> CLI 独立版本（`cncoder` 命令行工具，安装包位于项目 `dist_cli/`，与 GUI 主程序版本号解耦；每次修改都会递增包版本号以便识别是否新版，本次发布 CLI 1.0.163）。

## [GUI & CLI 1.0.163] - 2026-08-29

### 界面修复
- **ask_user 确认卡片 Markdown 渲染**：需要用户确认的内容（如项目审计报告）在 GUI 中以纯文本显示，Markdown 格式（标题、粗体、列表、emoji）均未渲染。根因：`AskUserCard` 组件的 question 字段用普通 `<p>` 标签渲染，未走 `MarkdownRenderer`。修复：改为使用 `<MarkdownRenderer content={item.question} preprocess />`。
- **上下文压缩提示重复**：压缩触发时连续输出两句提示（"上下文接近/超过限制..." 和 "正在执行上下文压缩..."）。根因：`agent.rs` 有两处 Warning 事件发送。修复：移除第一处，保留第二处并精简为"正在执行上下文压缩，请稍候..."。
- **任务总结实时显示不完整，重开后才显示完整内容**：任务正常完成时 GUI 只显示部分内容（如"等一下..."），关闭重开后才看到完整的任务总结（如"完成。Lint 提示..."）。**根因**：Agent 的 Token 事件用 	ry_send 发送，通道满时会被丢弃（后端日志有 "Token 事件因通道满被丢弃"），导致前端实时累积的 Token 内容被截断。而 InferenceComplete.content 是后端完整收集的最终文本，被持久化到 event 文件中。前端 inference_complete 处理逻辑有 !hasPendingContent 条件——只有在没有累积 Token 时才用 InferenceComplete.content 补全。实时运行时 Token 已累积 → 跳过 → flush 出截断内容；重开后 Token 事件已被持久化剔除 → 没有累积 → 用完整 content。**修复**：两处（
ebuildDisplayItemsFromEvents 和 ppendEvents）都移除 !hasPendingContent 条件，只要 InferenceComplete.content 有效就替换 Token 累积内容，因为 InferenceComplete.content 是权威的完整输出。
- **无意义任务进度步骤**：当 Agent 未输出明确的任务步骤标记（如 StepMarker）时，代码会基于迭代次数生成无意义的兜底步骤（"步骤 1、步骤 2...步骤 13"），严重误导用户。修复：移除兜底步骤生成逻辑，前端正确显示真实状态。
- **Tokens 数字千分位格式化**：`📊 本轮对话` 统计行中的 tokens 数字（如 2458071）没有千分位分隔符，不直观。修复：后端 `lib.rs` 新增 `fmt_num()` 辅助函数，两处 session_stats 格式化改为使用千分位；前端 `chatTransformers.ts` 已使用 `toLocaleString()` 无需修改。

### 修复汇总（v1.0.162 延续）
- CLI headless 模式运行时无响应（SessionData 缺少新字段导致编译失败）
- CLI `/models` 命令只显示提供商名，缺失可用模型列表和切换命令示例

## [GUI & CLI 1.0.162] - 2026-08-30

### 重大修复
- **write_file 接受/拒绝状态持久化**：关闭 App 后重新打开，之前点击"全部接受"或"拒绝"的工具调用又恢复为未接受状态。根因是前端 accept/reject 只修改内存 state，未持久化到后端。修复：新增 `save_tool_call_decisions` Tauri 命令，前端每次 accept/reject 操作后立即调用后端保存到 session 文件；后端 `resume_session` 返回值新增 `toolCallDecisions` 和 `iterationCount` 字段；前端恢复会话时读取并恢复这两个状态。
- **模型连接状态显示"未连接"误报**：minimax-m2.5、GLM-5-Base 等能正常工作的模型在右下角状态栏显示"未连接"。根因是 health_check 使用 `max_tokens=1` 对某些 provider 不兼容（返回空响应或错误）。修复：改为 `max_tokens=10`（与 provider_doctor.rs 测试一致），并验证响应内容非空才算连接成功。
- **上下文压缩后任务突然结束**：Agent 在上下文压缩后直接终止，未继续执行剩余任务。根因：压缩后 Agent 的 state machine 可能误判任务完成。修复：在 `agent.rs` 的 `step_compact` 后注入强制继续提醒（`forced_continue_msg`），显式指示模型根据压缩摘要继续执行。
- **切换 Session 后状态栏数据未恢复**：从 D1 切换到 D2 再切回 D1 时，Tokens/Ctx/Iter 数据清零未恢复。根因：后端 `resume_session` 未恢复 `current_iteration_count` 和 `current_tool_call_decisions` 到 AppState；`useAgent` hook 未导出 `setCurrentIteration`。修复：`resume_session` 中恢复这两个字段到 AppState，返回值中包含 iterationCount 和 toolCallDecisions；useAgent 导出 setCurrentIteration；前端 ChatPanel 恢复会话时调用 agent.setCurrentIteration 和 setToolCallDecisions。

### 架构改进
- **SessionData 扩展**：`SessionData` 新增 `iteration_count: usize` 和 `tool_call_decisions: HashMap<String, String>` 字段（均带 `#[serde(default)]` 向后兼容）。
- **AppState 扩展**：新增 `current_iteration_count: Arc<RwLock<usize>>` 和 `current_tool_call_decisions: Arc<RwLock<HashMap<String, String>>>` 运行时状态。
- **持久化点覆盖**：所有 session 保存路径（周期保存、中断保存、Agent 完成/失败保存、分支保存、窗口关闭保存、增量保存）均已包含 iteration_count 和 tool_call_decisions。
