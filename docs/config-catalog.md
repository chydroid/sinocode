<!-- 生成文件：由 `sinocode config schema` 派生，请勿手改。 -->
<!-- 刷新：SINOCODE_UPDATE_CONFIG_SCHEMA=1 cargo test -p sinocode-cli --bins config_schema -->

# 配置目录（config.toml）

本页是 `config.toml` 的字段导读，来源于同目录的 `config-schema.json`
（JSON Schema draft 2020-12），由代码里的 `schemars` 派生自动生成。

说明：

- **类型**：JSON 类型；`对象` / `数组` 指向下表里同名小节，`枚举(...)` 列出全部合法值。
- **默认**：`config.toml` 缺省该键时的生效值；空表示无默认（`Option`，缺省即关闭）。
- **环境变量**：设置后覆盖配置文件里的对应键。
- **开放式映射**：键名由用户自定义（例如 `[api_keys."deepseek"]`），值结构见同名的值类型小节。

## 顶层字段

SinoCode 全局配置

| 字段 | 类型 | 必填 | 默认 | 环境变量 | 说明 |
|---|---|---|---|---|---|
| `agent` | [AgentLoopConfig](#agentloopconfig) | 否 | `{"agent_effort_level":"normal","agent_timeout_secs":172800,"…` |  | Agent Loop 配置 |
| `ambient` | [AmbientSettings](#ambientsettings) | 否 | `{"max_tool_calls_per_cycle":500}` |  | Ambient 后台循环默认参数（`/ambient start` 使用） |
| `api_keys` | 开放式映射 | 否 | `{}` |  | API Keys（提供商名称 → 一把或多把 Key） |
| `custom_tools` | 数组[[CustomToolConfig](#customtoolconfig)] | 否 | `[]` |  | 自定义工具配置列表 |
| `email` | [EmailConfig](#emailconfig) | 否 | `{"default_recipients":[],"enabled":false,"from_email":"","fr…` |  | 邮件通知配置 |
| `general` | [GeneralConfig](#generalconfig) | 否 | `{"accent_color":"","allowed_commands":[],"auto_fallback_mode…` |  | 通用配置 |
| `image_model` | [MediaModelConfig](#mediamodelconfig) | 否 | `{"base_url":"","endpoint":"","extra_body":null,"model":"","p…` |  | 生图模型配置（`[image_model]`） |
| `lsp` | [LspConfig](#lspconfig) | 否 | `{"enabled":false,"servers":[],"timeout_secs":30}` |  | LSP 语言服务器配置（`[lsp]`） |
| `memory` | [MemoryConfig](#memoryconfig) | 否 | `{"auto_capture":true,"recall_budget_chars":1500}` |  | 持久记忆配置（FTS5 检索预算 / 任务完成自动沉淀） |
| `sandbox` | [SandboxConfig](#sandboxconfig) | 否 | `{"approval_policy":"ask","network_enabled":true,"security_bl…` |  | 沙箱配置 |
| `server` | [ServerConfig](#serverconfig) | 否 | `{"host":"127.0.0.1","port":9876}` |  | 服务器配置 |
| `video_model` | [MediaModelConfig](#mediamodelconfig) | 否 | `{"base_url":"","endpoint":"","extra_body":null,"model":"","p…` |  | 视频模型配置（`[video_model]`） |

## AdapterProfile

命名 LoRA adapter profile（A1）。

| 字段 | 类型 | 必填 | 默认 | 环境变量 | 说明 |
|---|---|---|---|---|---|
| `body` | 任意 | 否 | `null` |  | 注入请求体的片段，必须是 JSON object |
| `name` | 字符串 | 是 |  |  | profile 名（`ProviderEntry.adapter_profile` 引用它） |
| `version` | 整数 | 否 | `1` |  | 版本号，从 1 开始；发布新 adapter 时递增，旧轨迹仍能对上旧版本 |

## AgentLoopConfig

Agent Loop 配置

| 字段 | 类型 | 必填 | 默认 | 环境变量 | 说明 |
|---|---|---|---|---|---|
| `agent_effort_level` | [EffortLevel](#effortlevel) | 否 | `"normal"` |  | Agent 努力级别（Velocity 模式） |
| `agent_timeout_secs` | 整数 | 否 | `172800` |  | 整个 Agent 运行的总超时时间（秒） |
| `auto_approve_low_risk` | 布尔 | 是 |  |  | 是否启用自动审批（低风险操作） |
| `auto_commit_after_task` | 布尔 | 否 | `false` |  | 是否在任务完成后自动提交 Git 变更（自动提交） |
| `auto_fix_after_edit` | 布尔 | 否 | `false` |  | 是否在文件编辑后自动运行 format→lint→re-lint 修复循环 |
| `auto_lint_after_edit` | 布尔 | 否 | `false` |  | 是否在文件编辑后自动运行 linter（自动 lint 修复） |
| `auto_review` | 布尔 | 否 | `false` |  | 任务完成前自动触发代码审查（子 Agent 编排，ModeAgent/PlanCheck）。 |
| `auto_switch_model` | 布尔 | 否 | `true` |  | 是否启用「模型自动切换」（默认开启） |
| `auto_test_after_edit` | 布尔 | 否 | `false` |  | 是否在文件编辑后自动运行测试（自动测试修复） |
| `autonomous_mode` | 布尔 | 否 | `false` |  | 无人值守自主模式：任务完成后自动退出循环，不等待用户输入 |
| `channel_progress_interval` | 整数 | 否 | `5` |  | 渠道任务进度回发间隔（每完成 N 次迭代向消息渠道回发一条进度报告）。 |
| `circuit_breaker_config` | [CircuitBreakerConfig](#circuitbreakerconfig) 或 空 | 否 |  |  | 断路器配置（未设置时使用默认值） |
| `command_idle_timeout_secs` | 整数 | 否 | `28800` |  | 命令"空闲超时"（秒）：仅当连续 N 秒无任何输出且进程仍存活时才判定为 |
| `compaction_model_policies` | 数组[[ModelCompactionPolicy](#modelcompactionpolicy)] | 否 |  |  | 按 provider/model 精确覆盖压缩策略（对标 DSH `modelPolicies`）。 |
| `compaction_summarization_model` | string 或 null | 否 |  |  | 摘要路由模型（provider/model，可选）。 |
| `compaction_threshold` | 整数 | 是 |  |  | 触发上下文压缩的 Token 阈值 |
| `context_window_override` | integer 或 null | 否 |  |  | 用户在设置中配置的模型上下文窗口（token 数，general.context_window）。 |
| `cost_cap` | number 或 null | 否 |  |  | 费用上限（美元），超过后自动停止推理循环 |
| `default_shell` | 字符串 | 否 | `"git_bash"` |  | Windows 上的默认命令体系：`git_bash`（默认）/ `powershell`。 |
| `emit_messages_synced` | 布尔 | 否 | `false` |  | 引擎归一 B0：是否在终态前发送 `AgentStreamEvent::MessagesSynced`（权威历史回灌）。 |
| `emit_tool_call_delta` | 布尔 | 否 | `false` |  | 引擎归一 B0：是否发送 `AgentStreamEvent::ToolCallDelta`（流式工具参数增量）。 |
| `extended_thinking` | [ExtendedThinkingConfig](#extendedthinkingconfig) | 否 | `{"effort_level":"medium","enabled":true}` |  | 扩展思考配置（控制模型的深度思考能力） |
| `goal_judge_before_stop` | 布尔 | 否 | `true` |  | 收尾仲裁开关（默认开启） |
| `goal_judge_model` | string 或 null | 否 |  |  | Goal Gate 的 LLM Judge 模型名称（可选） |
| `gui_surface` | 布尔 | 否 | `false` |  | 是否运行在桌面 GUI 宿主 |
| `inference_timeout_secs` | 整数 | 是 |  |  | 每次推理的超时时间（秒） |
| `max_consecutive_no_content_iterations` | 整数 | 否 | `64` |  | 连续无正文迭代上限：run 循环中连续多少次迭代（Inferring 步骤） |
| `max_inline_image_bytes` | 整数 | 否 | `2097152` |  | 图片卸载：单次请求保留图片的 base64 总字节上限（默认 2MB） |
| `max_inline_images` | 整数 | 否 | `4` |  | 图片卸载：单次请求最多保留的内联图片数（0 = 全部卸载） |
| `max_iterations` | 整数 | 是 |  |  | 最大迭代次数（防止无限循环） |
| `max_low_output_iterations` | 整数 | 否 | `16` |  | 连续"低产出"迭代上限：run 循环中连续多少次迭代既未调用任何文件改动/ |
| `no_content_wall_clock_timeout_secs` | 整数 | 否 | `600` |  | 跨迭代"有效产出"墙钟超时（秒）：自上次「产出正文」或「工具确实成功推进」 |
| `no_mutation_stall_secs` | 整数 | 否 | `600` |  | 「首次写操作」停滞墙钟（秒）：用户目标明确要求落盘（修改/实现/修复等） |
| `output_style` | [OutputStyle](#outputstyle) | 否 | `"default"` |  | 输出风格 |
| `permission_mode` | 字符串 | 否 | `"recommended"` |  | 权限模式：strict(严格) / recommended(推荐) / relaxed(宽松) / full(全权) |
| `plan_mode` | 布尔 | 是 |  |  | 是否启用 Plan Mode（只读探索，不修改文件） |
| `reasoning_effort_override` | [ReasoningEffort](#reasoningeffort) 或 空 | 否 |  |  | 推理强度显式覆盖（`reasoning_effort`） |
| `show_international_models` | 布尔 | 否 | `false` |  | 是否显示国际模型提供商（默认隐藏，国内无法直接访问） |
| `stream_idle_timeout_secs` | 整数 | 否 | `60` |  | 流式推理的 idle 超时（秒） |
| `strict_tool_param_validation` | 布尔 | 否 | `false` |  | P0-2：工具参数运行时校验是否采用严格的 additionalProperties 策略 |
| `thinking_only_timeout_secs` | 整数 | 否 | `600` |  | 纯思考超时（秒）：流式推理中若仅收到 thinking 增量、 |
| `token_cap` | integer 或 null | 否 |  |  | Token 总量上限（输入+输出累计），超过后自动停止推理循环 |
| `tool_permissions` | 开放式映射 | 否 | `{}` |  | 工具级权限策略（工具名 → 策略） |
| `trusted_tools` | 数组[字符串] | 否 | `[]` |  | 已信任的工具名称列表（跳过审批） |

## AmbientSettings

Ambient 后台循环的默认参数（对应 TOML 的 `[ambient]` 段）

| 字段 | 类型 | 必填 | 默认 | 环境变量 | 说明 |
|---|---|---|---|---|---|
| `max_tool_calls_per_cycle` | 整数 | 否 | `500` |  | 单轮工具调用预算。 |

## ApiKeyValues

`[api_keys]` 中一个提供商对应的凭据：**一把**（历史形态）或**按优先级排序的多把**。

字符串 或 数组[字符串]

## ApprovalPolicy

审批策略

任意

## CircuitBreakerConfig

断路器配置

| 字段 | 类型 | 必填 | 默认 | 环境变量 | 说明 |
|---|---|---|---|---|---|
| `failure_threshold` | 整数 | 是 |  |  | 失败次数阈值，超过后进入 Open 状态 |
| `half_open_max_calls` | 整数 | 是 |  |  | HalfOpen 状态下允许的最大请求数 |
| `open_duration` | 整数 | 是 |  |  | Open 状态持续时间，超过后进入 HalfOpen 状态 |
| `success_threshold` | 整数 | 是 |  |  | 成功次数阈值，超过后回到 Closed 状态 |

## CustomToolConfig

自定义工具配置

| 字段 | 类型 | 必填 | 默认 | 环境变量 | 说明 |
|---|---|---|---|---|---|
| `args` | 数组[字符串] | 否 | `[]` |  | 命令参数模板（支持 {{param}} 占位符，会从工具调用参数中替换） |
| `command` | 字符串 | 是 |  |  | 执行命令（如 "cargo", "npm", "python" 等） |
| `description` | 字符串 | 是 |  |  | 工具描述（精简为"何时使用"） |
| `name` | 字符串 | 是 |  |  | 工具名称（唯一标识） |
| `parallelizable` | 布尔 | 否 | `false` |  | 是否可并发执行 |
| `parameters` | 任意 | 否 | `null` |  | 参数 JSON Schema（定义工具接受的参数） |
| `risk_level` | 字符串 | 否 | `"medium"` |  | 风险等级（"low", "medium", "high", "dangerous"） |
| `timeout_secs` | 整数 | 否 | `120` |  | 超时时间（秒） |

## EffortLevel

Agent 努力级别 - 控制 Agent 的深度和成本

任意

## EmailConfig

Email 通知配置

| 字段 | 类型 | 必填 | 默认 | 环境变量 | 说明 |
|---|---|---|---|---|---|
| `default_recipients` | 数组[字符串] | 否 | `[]` |  | 默认收件人列表 |
| `enabled` | 布尔 | 否 | `true` |  | 是否启用通知 |
| `from_email` | 字符串 | 是 |  |  | 发件人邮箱 |
| `from_name` | 字符串 | 是 |  |  | 发件人名称 |
| `notify_on` | 数组[[NotificationType](#notificationtype)] | 否 | `[]` |  | 通知类型过滤 |
| `password` | 字符串 | 是 |  |  | SMTP 密码 |
| `smtp_host` | 字符串 | 是 |  |  | SMTP 服务器地址 |
| `smtp_port` | 整数 | 是 |  |  | SMTP 端口 |
| `use_tls` | 布尔 | 否 | `true` |  | 是否启用 TLS |
| `username` | 字符串 | 是 |  |  | SMTP 用户名 |

## ExtendedThinkingConfig

扩展思考配置

| 字段 | 类型 | 必填 | 默认 | 环境变量 | 说明 |
|---|---|---|---|---|---|
| `budget_tokens` | integer 或 null | 否 |  |  | 思考预算（Token 数） |
| `effort_level` | [ThinkingEffortLevel](#thinkingeffortlevel) | 是 |  |  | 思考级别 |
| `enabled` | 布尔 | 是 |  |  | 是否启用扩展思考 |

## GeneralConfig

通用配置

| 字段 | 类型 | 必填 | 默认 | 环境变量 | 说明 |
|---|---|---|---|---|---|
| `accent_color` | 字符串 | 否 | `""` |  | UI 自定义高亮色（#RRGGBB）；空字符串表示使用内置默认青色 #0d9488。 |
| `adapter_profiles` | 数组[[AdapterProfile](#adapterprofile)] | 否 |  |  | 命名 LoRA adapter profile（A1）；由 `ProviderEntry.adapter_profile` 引用 |
| `allowed_commands` | 数组[字符串] | 否 | `[]` |  | 命令白名单（可选），用于限制 run_command 可执行的命令 |
| `auto_fallback_model` | 字符串 | 否 | `""` |  | "让AI自行选择"模式的兜底模型：列表内所有模型都不可用时使用 |
| `auto_select_models` | 数组[字符串] | 否 | `[]` |  | "让AI自行选择"模式的模型顺序列表：从上到下依次尝试，前一个不行就换下一个 |
| `clawbot_credentials` | 字符串 | 否 | `""` |  | 微信 ClawBot 扫码登录后的凭据（JSON，来自 wechat-ilink Credentials）。 |
| `clawbot_enabled` | 布尔 | 否 | `false` |  |  |
| `clawbot_webhook` | 字符串 | 否 | `""` |  |  |
| `collapse_completed_process` | 布尔 | 否 | `true` |  | 任务完成后是否自动折叠本轮执行过程（仅保留任务完成总结）。 |
| `complex_model` | 字符串 | 否 | `""` |  | 复杂任务模型（旧版 AI 自动选择配置，仅用于迁移到 auto_select_models） |
| `context_window` | 整数 | 否 | `200000` | `SINOCODE_CONTEXT_WINDOW` | 上下文窗口大小（Token 数） |
| `default_model` | 字符串 | 否 | `""` | `SINOCODE_MODEL` | 默认模型 |
| `default_provider` | 字符串 | 否 | `""` | `SINOCODE_PROVIDER` | 默认模型提供商 |
| `dingtalk_client_id` | 字符串 | 否 | `""` |  |  |
| `dingtalk_client_secret` | 字符串 | 否 | `""` |  |  |
| `dingtalk_enabled` | 布尔 | 否 | `false` |  |  |
| `dingtalk_webhook` | 字符串 | 否 | `""` |  |  |
| `fallback_models` | 数组[字符串] | 否 | `[]` |  | 模型回退链（主模型失败时按顺序尝试） |
| `feishu_app_id` | 字符串 | 否 | `""` |  |  |
| `feishu_app_secret` | 字符串 | 否 | `""` |  |  |
| `feishu_enabled` | 布尔 | 否 | `false` |  |  |
| `feishu_target_open_id` | 字符串 | 否 | `""` |  |  |
| `feishu_timeout_minutes` | 整数 | 否 | `0` |  |  |
| `gui_hotkeys` | 字符串 | 否 | `""` |  | 全局快捷键自定义绑定（JSON 字符串，Record<action, chord>）；空串表示恢复默认。 |
| `language` | 字符串 | 否 | `"zh-CN"` |  | UI 语言（"zh-CN" / "en"） |
| `project_root` | string 或 null | 否 | `null` | `SINOCODE_PROJECT_ROOT` | 项目根目录（GUI 的「上次打开的项目」状态） |
| `providers` | 数组[[ProviderEntry](#providerentry)] | 否 | `[]` |  | 所有配置的提供商 |
| `qq_app_id` | 字符串 | 否 | `""` |  |  |
| `qq_app_secret` | 字符串 | 否 | `""` |  |  |
| `qq_enabled` | 布尔 | 否 | `false` |  |  |
| `reasoning_preview_len` | 整数 | 否 | `150` |  | 思考过程折叠预览字符数（0 表示不折叠，最大 1000） |
| `recent_projects` | 数组[字符串] | 否 | `[]` |  | 最近打开的项目列表（完整路径，按最近打开时间倒序） |
| `send_enter_mode` | 字符串 | 否 | `"enter"` |  | 聊天发送键模式：enter = Enter 发送 / Shift+Enter 换行（默认）；ctrl_enter = Ctrl/Cmd+Enter 发送 / Enter 换行。 |
| `simple_model` | 字符串 | 否 | `""` |  | 简单任务模型（旧版 AI 自动选择配置，仅用于迁移到 auto_select_models） |
| `theme` | 字符串 | 否 | `"dark"` |  | UI 主题（"dark" / "light"） |
| `wecom_bot_id` | 字符串 | 否 | `""` |  |  |
| `wecom_bot_secret` | 字符串 | 否 | `""` |  |  |
| `wecom_enabled` | 布尔 | 否 | `false` |  |  |
| `wecom_webhook` | 字符串 | 否 | `""` |  |  |

## LspConfig

`[lsp]` 配置段（对应 TOML 的 `[lsp]`）。

| 字段 | 类型 | 必填 | 默认 | 环境变量 | 说明 |
|---|---|---|---|---|---|
| `enabled` | 布尔 | 否 | `false` |  | 是否启用 `lsp` 工具。默认关闭：未配置语言服务器时调用一律返回 `LSP_UNAVAILABLE`。 |
| `servers` | 数组[[LspServerConfig](#lspserverconfig)] | 否 | `[]` |  | 语言服务器列表（每个语言一条）。 |
| `timeout_secs` | 整数 | 否 | `30` |  | 单次调用整体超时（秒），超时即终止整棵进程树。 |

## LspServerConfig

单个语言服务器的启动配置。

| 字段 | 类型 | 必填 | 默认 | 环境变量 | 说明 |
|---|---|---|---|---|---|
| `args` | 数组[字符串] | 否 | `[]` |  | 传给服务器的参数（如 `["--stdio"]`）。 |
| `command` | 字符串 | 否 | `""` |  | 可执行文件名或路径（如 `rust-analyzer`、`typescript-language-server`）。 |
| `extensions` | 数组[字符串] | 否 | `[]` |  | 该服务器负责的文件扩展名（不带点，如 `rs` / `ts`），用于按文件推断服务器。 |
| `language` | 字符串 | 否 | `""` |  | 语言标识（如 `rust` / `typescript`），也用于在报错信息中区分服务器。 |
| `root` | string 或 null | 否 | `null` |  | 工作区根目录；相对路径按 `working_dir` 解析，缺省即 `working_dir`。 |

## MediaModelConfig

生图或视频模型的连接配置。

| 字段 | 类型 | 必填 | 默认 | 环境变量 | 说明 |
|---|---|---|---|---|---|
| `base_url` | 字符串 | 否 | `""` |  | 生成端点；留空时由 GUI 根据所属 provider 的 base_url 补齐。 |
| `endpoint` | 字符串 | 否 | `""` |  | 生成端点路径；为空时按任务类型使用默认路径。 |
| `extra_body` | 任意 | 否 | `null` |  | 额外请求体字段（例如 `response_format`、`size`、`quality`）。 |
| `model` | 字符串 | 否 | `""` |  | 生图 / 视频模型名（发送给 API 的 `model` 字段） |
| `poll_body` | 任意 | 否 | `null` |  | 轮询请求体模板（仅 POST 生效），字符串值支持 `{id}` / `{model}` 占位符。 |
| `poll_endpoint` | 字符串 | 否 | `""` |  | 异步任务轮询端点：留空走 OpenAI Videos 兼容的 `GET {生成端点}/{id}`； |
| `poll_interval_secs` | 整数 | 否 | `0` |  | 轮询间隔（秒），0 回退到 5。 |
| `poll_method` | 字符串 | 否 | `""` |  | 轮询请求方法（GET / POST），留空为 GET。 |
| `poll_timeout_secs` | 整数 | 否 | `0` |  | 轮询总预算（秒），0 回退到 600。 |
| `provider` | 字符串 | 否 | `""` |  | 供应商实例名（对应 `general.providers[].name`） |
| `timeout_secs` | 整数 | 否 | `0` |  | 生成请求超时（秒）。0 时回退到 300（生图）/ 900（视频）。 |

## MemoryConfig

持久记忆配置 `[memory]`

| 字段 | 类型 | 必填 | 默认 | 环境变量 | 说明 |
|---|---|---|---|---|---|
| `auto_capture` | 布尔 | 否 | `true` |  | 任务完成自动沉淀开关（默认开启） |
| `recall_budget_chars` | 整数 | 否 | `1500` |  | 记忆检索注入字符预算（默认 1500） |

## ModelCompactionPolicy

按 provider/model 精确覆盖的压缩策略（对标 DSH `modelPolicies`）。

| 字段 | 类型 | 必填 | 默认 | 环境变量 | 说明 |
|---|---|---|---|---|---|
| `headroom_tokens` | integer 或 null | 否 |  |  | 额外压力余量（token 数）。未设置时沿用全局默认 65536。 |
| `max_tokens` | integer 或 null | 否 |  |  | 摘要输出上限（token 数）。未设置时沿用 `COMPACTION_SUMMARY_MAX_TOKENS`。 |
| `model` | 字符串 | 是 |  |  | 精确匹配 model（如 "deepseek-chat"、"gpt-4o"）。 |
| `provider` | 字符串 | 是 |  |  | 精确匹配 provider（如 "deepseek"、"openai"、"ollama"）。 |
| `retain_tokens` | integer 或 null | 否 |  |  | 保留段 token 预算（绝对值）。未设置时沿用全局 `RECENT_TAIL_*` 常量。 |
| `threshold_ratio` | number 或 null | 否 |  |  | 压缩阈值占窗口比例（0..=1）。未设置时沿用全局 `compaction_threshold`。 |

## NotificationType

通知类型

任意

## OutputStyle

输出风格

任意

## PermissionPolicy

工具权限策略

任意

## ProviderEntry

提供商配置条目

| 字段 | 类型 | 必填 | 默认 | 环境变量 | 说明 |
|---|---|---|---|---|---|
| `adapter_profile` | string 或 null | 否 |  |  | 引用 `[[general.adapter_profiles]]` 里的命名 adapter profile（A1）。 |
| `api` | string 或 null | 否 |  |  | 协议声明（"openai" / "anthropic"）：该条目走哪个协议**实现**，与 |
| `api_key_env` | string 或 null | 否 |  |  | API Key 环境变量名（如 "OPENAI_API_KEY"） |
| `api_key_envs` | 数组[字符串] | 否 |  |  | 额外的 API Key 环境变量名，按优先级排列（如 `["KEY_B", "KEY_C"]`）。 |
| `available_models` | 数组[字符串] | 否 | `[]` |  | 该提供商支持的可用模型列表 |
| `base_url` | string 或 null | 否 |  |  | 自定义 API 基础 URL |
| `cache_routing_key` | string 或 null | 否 |  |  | 缓存路由键（Anthropic → `metadata.user_id`，OpenAI → `prompt_cache_key`）。 |
| `cache_ttl` | string 或 null | 否 |  |  | Anthropic 缓存断点 TTL（仅 Anthropic 协议生效）。 |
| `compat` | 对象 | 否 |  |  | 协议兼容性开关（§8.7 第二段：请求级 compat 覆盖）。 |
| `extra_body` | 任意 | 否 |  |  | 透传到 OpenAI 兼容请求体的额外 JSON 对象（TT-003：LoRA adapter / token 捕获）。 |
| `model` | 字符串 | 是 |  |  | 默认模型名称 |
| `name` | 字符串 | 是 |  |  | 提供商名称（唯一标识，如 "openai", "anthropic"） |
| `provider_type` | 字符串 | 是 |  |  | 提供商类型（"openai", "anthropic", "ollama", "deepseek", "qwen", "zhipu", "wenxin" 等） |
| `secret_key_env` | string 或 null | 否 |  |  | Secret Key 环境变量名（文心一言需要，如 "WENXIN_SECRET_KEY"） |
| `send_stream_options` | 布尔 | 否 | `false` |  | 是否向该提供商发送 `stream_options: { include_usage: true }`。 |

## ReasoningEffort

OpenAI Responses API 的推理努力级别

任意

## SandboxConfig

沙箱配置（配置文件级别）

| 字段 | 类型 | 必填 | 默认 | 环境变量 | 说明 |
|---|---|---|---|---|---|
| `approval_policy` | [ApprovalPolicy](#approvalpolicy) | 否 | `"ask"` | `SINOCODE_APPROVAL_POLICY` | 无应答者时的审批策略 |
| `network_enabled` | 布尔 | 否 | `true` |  | 是否启用网络访问 |
| `security_block_severity` | [Severity](#severity) | 否 | `"high"` |  | 判定为阻断的最低严重级别（仅 `enforce` 模式生效） |
| `security_journal_dir` | string 或 null | 否 | `null` |  | 安全证据日志目录（缺省 `<SINOCODE_HOME>/security`） |
| `security_mode` | [SecurityMode](#securitymode) | 否 | `"log_only"` |  | 安全判定模式（safeagents 三段式判定链） |
| `strict_mode` | 布尔 | 否 | `false` |  | 是否严格模式（所有操作需显式授权） |

## SecurityMode

安全策略。

枚举(log_only / enforce)

## ServerConfig

服务器配置

| 字段 | 类型 | 必填 | 默认 | 环境变量 | 说明 |
|---|---|---|---|---|---|
| `host` | 字符串 | 否 | `"127.0.0.1"` |  | 监听地址 |
| `port` | 整数 | 否 | `9876` |  | 监听端口 |

## Severity

信号严重级别。声明顺序即大小顺序：Info < Low < Medium < High < Critical。

枚举(info / low / medium / high / critical)

## ThinkingEffortLevel

思考级别（参考 effort level）

任意

