# Changelog

本文件记录 CnCoder 的版本变更历史。

格式基于 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，版本号遵循 [Semantic Versioning](https://semver.org/lang/zh-CN/)。

> CLI 独立版本（`cncoder` 命令行工具，安装包位于项目 `dist_cli/`，与 GUI 主程序版本号解耦；每次修改都会递增包版本号以便识别是否新版，本次发布 CLI 1.0.168）。

## [GUI & CLI 1.0.168] - 2026-08-29

### CLI 修复
- **`cncoder-server` 编译失败**：`handlers/session.rs` 中 `SessionData` 构造器遗漏 `iteration_count` 和 `tool_call_decisions` 字段，release build 报 `E0063`。补齐后全 crate 链编译通过。

### 通用
- **会话 ID 由 UUID 改为可读格式**：`generate_session_id()` 取代 `Uuid::new_v4().to_string()` 成为持久化会话 ID 的标准生成器，格式为 `{项目文件夹名}_{YYYYMMDDHHMMSS}`（本地时间，精确到秒），项目文件夹名取 `root_path` 的最后一段并过滤 Windows 非法文件名字符（`/\:*?"<>|` → `_`）。同一秒内同项目不会生成重复 ID；root_path 为空时退化为 `session_YYYYMMDDHHMMSS`。函数在 `cncoder-core::session_store` 模块公开，并导出到 crate 根 `cncoder_core::generate_session_id(Option<&Path>)`。**已替换的调用点**：CLI main.rs 全部 5 处、GUI lib.rs 全部 4 处、cncoder-server session handler 1 处、session_store.rs 测试 3 处。

### GUI 新增
- **设置窗口改为 Tab 页打开**：设置面板不再以独立模态窗口弹出，改为在 Editor Tab 栏以工具 Tab 形式打开（类似子智能体视图），与文件编辑区同层浏览。打开方式：`Ctrl+,` 快捷键、标题栏齿轮按钮、命令面板（`Ctrl+Shift+P` → "打开设置"）。实现：`Settings.tsx` 从右侧模态覆盖层改为普通容器组件，外层改为 `h-full w-full flex flex-col` 以填满 Tab 容器；`Editor.tsx` 新增 `toolComponent === "Settings"` 分支；`Layout.tsx` 移除 `Settings` 模态挂载，统一派发 `open-tool-tab` 事件；Tab 持久化逻辑过滤工具 Tab，避免下次启动恢复时出现空路径。
- **语音输入主动申请麦克风权限**：点击输入框右侧麦克风按钮时，先通过 `navigator.mediaDevices.getUserMedia({ audio: true })` 主动触发系统原生权限弹窗，授权成功后再启动 Web Speech API 的 SpeechRecognition 识别会话，停止录音/识别结束/报错时正确释放 MediaStream（`getTracks().forEach(t => t.stop())`）归还资源。拒绝权限时 Toast 提示"麦克风权限被拒绝，请在系统隐私设置中允许本应用使用麦克风后重试"。
- **系统通知主动申请权限**：每次发送系统通知（任务完成、等待用户交互）前，主动调用 `ensureNotificationPermission()` 向 Windows 请求通知权限，确保首次遇到通知场景时自动触发系统授权弹窗，而非只在应用启动时静默检查一次。权限授予后继续发送 `notification:notify`，被拒绝时静默降级为应用内右下角 Toast 弹窗。

### GUI 调整
- **任务进度条分割线细化**：聊天内容区底部 TaskProgressBar 上边线由 `border-border/60` 改为 `border-border/40`，同时下方输入区上边线也统一为 `border-border/40`，两条边线现在等细等灰，视觉更低调。

## [GUI & CLI 1.0.167] - 2026-08-29

### CLI 新增
- **终端 Markdown 美化渲染**：CLI 输出不再直接打印 markdown 源码，而是实时渲染为终端友好格式——标题加粗高亮、列表转为 `•` 项目符号、有序列表彩色序号、引用加灰色竖线前缀、分割线化为一条横线、代码块整段变暗、代码围栏（```` ``` ````）本身隐藏，并剥离行内 `**`、`` ` ``、`[]` 等标记符。**实现**：新增 `MarkdownFormatter` 按行缓冲渲染器，接入交互模式的事件流（`process_agent_events`）、简化循环的流式收集（`collect_stream`）、兜底答案打印与 `-p`/`--headless` 模式输出。渲染器感知终端：**在真实终端输出 ANSI 彩色**，在管道/重定向时输出**纯净文本**（不混入转义序列）。同时修复 `-p` 模式结果**重复打印两次**的缺陷（headless 内部与主流程各打印一次，现统一由主流程输出一次）。

## [GUI & CLI 1.0.166] - 2026-08-29

### CLI 新增
- **交互模式流式输出**：CLI 交互模式现在会**边推理边实时打印输出**，不再等任务结束后一次性显示答案。**实现**：`run_single()` 所用的推理路径 `infer_stream` 在收到内容 Token 时，实时通过事件通道转发 `Token` 事件（与 GUI `run()` 的 `collect_stream` 行为一致）；CLI 的事件消费循环收到即打印。同时成功分支仅在**未流式输出内容**时兜底打印 `run_result.message`，避免与流式内容重复。实测：输入"检查当前项目是否是一个PHP项目"后，结论与判断过程实时逐字出现，随后正常显示工具调用统计并退出。

## [GUI & CLI 1.0.165] - 2026-08-29

### CLI 修复
- **交互模式在路由提示后无任何输出**：输入内容（如"检查当前项目是否是一个PHP项目"）后只输出 `[路由] 提供商: mimo, 模型: mimo-v2.5`，之后一直无响应、看不到任何回答。**根因**：交互模式复用 `run_single()`，而 `run_single` 的推理路径 `infer_stream` 全程**不通过事件通道输出内容**，答案只保存在返回的 `RunSingleResult.message` 中；同时事件通道因 ToolExecutor 持有 Sender 克隆而永不会关闭。CLI 的 `process_agent_events` 在 `rx.recv().await` 上无限阻塞，永远走不到打印答案的那一步。**修复**：① 新增 `oneshot` 完成信号并在 `tokio::select!` 中监听，`run_single` 结束后进入带 2 秒超时的"排空"阶段再退出，彻底解除无限阻塞；② 成功分支显式打印 `run_result.message`（即最终回答）。实测：CLI 能完整输出"任务已达成，当前项目 /csip-php 确实是一个 PHP 项目"的总结，不再卡死。

## [GUI & CLI 1.0.164] - 2026-08-29

### CLI 修复
- **`/models` 命令不显示模型名**：仅输出模型提供商，缺失可用模型列表与切换命令示例。根因：`ProviderConfig` 创建后未回填 `available_models`，导致默认模型无法在 Provider 的可用列表中找到。修复：在 `config.rs` 与 `headless.rs` 各 branch 中回填 `provider_config.available_models`。现在 `/models` 与 `models` 子命令会按提供商分组列出全部可用模型，并输出 `/model <名称>` 与 `/set model <名称>` 切换示例。
- **CLI 路由后卡死无输出**：无论输入什么，只输出 `[路由] 提供商: Ecloud, 模型: minimax-m2.5` 后无下文。根因：路由器的 `available_models` 为空，模型与提供商映射失败，退化为固定默认路由。修复后的默认模型能正确路由到对应提供商（冒烟测试实测：正确路由 SCNet/DeepSeek-V4-Flash、读取文件并输出摘要，无卡死）。
- **`/diagnostics` 报"未知命令"**：导入内置 `SlashCommand` 分发逻辑，`/diagnostics`、`/verify`、`/security`、`/refactor`、`/explain`、`/optimize`、`/tests`、`/docs`、`/fix`、`/commit` 等此前未被 CLI 分发、会误报"未知命令"的命令现在会被渲染为自然语言指令交由完整 AgentLoop 执行。
- **`/progress` 也报"未知命令"**：`/progress` 与 `/status` 归为同一 `SlashCommand::Progress`，但 CLI 只有 `/status` 原生实现。修复：为 `/progress` 增加 `/status` 别名，走原生状态展示。
- **自定义命令被误杀**：未内置识别的 `/xxx` 会被 `SlashCommand::parse` 归为 `Custom`，此前落入"未知命令"分支并被吞掉，导致用户配置的自定义命令无法执行。修复：`Custom` 改为优先走已注册自定义命令的渲染与执行逻辑，未注册才提示未知。
- **启动确认**：交互模式下未显式指定项目根目录（未用 `--project` 或 config 未设 `project_root`）时，弹出启动确认——询问是否将当前目录作为项目根目录（可输入新路径），并展示安全沙箱网络/严格模式配置。仅标准终端交互会话触发，不影响 headless/单次任务/子命令。

### GUI 修复
- **ask_user 内容重开后选项消失**：任务中的"需要你确认"卡片在实时流中正常，但关闭 App 重开后卡片显示为空、无可用选项。根因：后端 `get_session`/`resume_session` 反序列化事件时只输出 `arguments` 字段，而前端 `rebuildDisplayItemsFromEvents` 只读取 `tool_args`。修复：后端两处 `ToolCallStarted` 序列化同时输出 `tool_args`；前端改为读取 `tool_args ?? arguments`，保证重开重放时 question 与 options 完整还原。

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
