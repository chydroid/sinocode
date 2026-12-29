<#
.SYNOPSIS
    「实现未接线」模块门禁：检出 `pub mod X;` 声明后全仓零生产引用的模块。

.DESCRIPTION
    SinoCode 历史上多次出现「移植/实现了完整模块，却没有任何装配点调用」的
    情况（见 docs/pi-gap-analysis-2026-10.md §2：7,724 行死代码，其中两个明确
    标注「借鉴 Pi」）。这类模块能通过编译和测试，却让读代码的人误以为能力已
    启用，是最隐蔽的一类维护陷阱。

    两层机制，都是硬门禁：
    1. 接线契约：关键能力必须有真实生产调用点，写在下方 $contracts。
       docs/pi-gap-analysis-2026-10.md §12-3 的教训是「模块存在 ≠ 能力已具备，
       必须确认生产调用点」。契约断言防的是接线被误删、或被重构绕开。
    2. 零引用棘轮：扫 `pub mod X;` 声明后全仓无 `<X>::` 路径引用的模块，与
       wiring-baseline.json 比较，**新增候选直接失败**。基线里的历史项不阻断，
       但任何新模块必须先证明自己接了线，或由人工核实后显式 -UpdateBaseline
       登记为「有意暂存」。这挡的正是历史上反复出现的「移植→不接线」。

    纯文本扫描有两类已知假阳性，处理办法：
    - `pub use` 重导出不算使用（已排除该行）；
    - 注释里的自指字符串不算引用。`swarm.rs` 文件头写着「均未调用任何
      swarm:: API」，旧版扫描把它当成了引用，于是这个 957 行的孤岛模块
      根本没进台账。现在构建引用文本时排除整行注释。
    行尾注释里的 `X::` 仍可能误判，故**台账项只是待核实候选，不等于确认死代码**，
    绝不能仅凭台账删代码，必须 grep 真实调用点。

    只扫 `pub mod X;` 声明：私有 `mod tests;` 一类测试模块天然没有外部引用，
    纳入只会制造噪音。

.PARAMETER UpdateBaseline
    用当前扫描结果重写基线文件。仅在确认新增模块确实属于「有意暂存」时使用。

.EXAMPLE
    pwsh ./scripts/check-wiring.ps1
    pwsh ./scripts/check-wiring.ps1 -UpdateBaseline
#>
param(
    [switch]$UpdateBaseline,
    [string]$BaselinePath = (Join-Path $PSScriptRoot 'wiring-baseline.json')
)

$ErrorActionPreference = 'Stop'

# 只统计 git 已跟踪的源码，避免本地产物/临时文件影响结果（与 check-file-sizes.ps1 同口径）
$sourceFiles = @(
    git ls-files -- '*.rs' |
        Where-Object { $_ -match '^(crates/[^/]+/src/|gui/src-tauri/src/)' } |
        Where-Object { Test-Path $_ }
)

if ($sourceFiles.Count -eq 0) {
    throw '未找到 git 已跟踪的 .rs 源码；请在仓库根目录运行本脚本。'
}

# 预先读进内存：一次 IO，后续按模块反复扫描
$fileLines = @{}
foreach ($file in $sourceFiles) {
    $fileLines[$file] = @(Get-Content -LiteralPath $file)
}

# 模块声明本身要抓出模块名，单独保留带捕获组的版本。
$declPattern = '^\s*pub(\([^)]*\))?\s+mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*;'
# 构建「可算引用的行」时一次性跳过的行：模块声明、pub use 重导出、
# 整行注释（//、///、//!、/*、*、*/）。注释里的 `swarm:: API` 一类自指
# 字符串不是真实调用点，旧版因此漏掉了 957 行的 swarm.rs 孤岛模块。
# 合并成一条正则，避免每个源文件每行做多次匹配。
$skipPattern = '^\s*(pub(\([^)]*\))?\s+mod\s+[A-Za-z_][A-Za-z0-9_]*\s*;|pub\s+use\s+|//|/\*|\*)'

# 性能修复（v1.0.574）：原实现是「每个 pub mod 声明 × 全库每个文件 × 每一行」
# 的 PowerShell 三重循环，500+ 文件时要跑几分钟，与 cargo test 并行时极易超时
# （症状：无输出、退出码 1，看不出是门禁失败还是被杀）。
# 这里一次性把「可算引用的行」拼成单个文本，之后每个模块只做两次原生正则
# 匹配 —— 判定语义不变，耗时从分钟级降到秒级。
$referenceLines = [System.Collections.Generic.List[string]]::new()
foreach ($file in $sourceFiles) {
    foreach ($line in $fileLines[$file]) {
        if ($line -match $skipPattern) { continue }
        $referenceLines.Add($line)
    }
}
$referenceText = $referenceLines -join "`n"

$unwired = [System.Collections.Generic.List[string]]::new()
foreach ($file in $sourceFiles) {
    foreach ($line in $fileLines[$file]) {
        if ($line -notmatch $declPattern) { continue }
        $moduleName = $Matches[2]

        $pathRef = '\b' + [regex]::Escape($moduleName) + '::'
        # 大文本里做逐行 use 匹配，需 (?m) 打开多行模式（原实现按单行匹配）
        $aliasRef = '(?m)^\s*use\s+[^;]*\b' + [regex]::Escape($moduleName) + '\s*;'
        if ($referenceText -match $pathRef -or $referenceText -match $aliasRef) { continue }

        # key = 声明所在文件 + 模块名，避免跨 crate 同名模块互相遮蔽
        $unwired.Add(($file -replace '\\', '/') + '::' + $moduleName)
    }
}

$current = @($unwired | Sort-Object -Unique)

# ── 硬门禁：接线契约（关键能力必须有生产调用点）──────────────────────────
# 每条契约的 minFiles 是「不同生产文件」数，不是出现次数：一处函数定义 +
# 若干装配点，重构时若某个入口漏接或接线被删，数字会掉下来。
$contracts = @(
    @{
        id = 'config-put-hot-reload'; needle = 'apply_hot_reload_config('; minFiles = 2
        note = 'PUT /api/config 保存后必须直接应用派生组件（handler 内调用），不得只改内存 config；启动无配置文件时 ConfigWatcher 不会启用'
    },
    @{
        id = 'extension-sdk-tools'; needle = '.register_sdk_extension_tools('; minFiles = 6
        note = 'Extension::tools() 必须在 CLI 主/headless/provider_factory/server/GUI 接线，且 /reload 重建运行时后必须重新注册（slash/plugin.rs）；--mcp-server 同在 main.rs 内，由 mcp-server-assembled-registry 单独守'
    },
    @{
        id = 'shared-tool-finalize'; needle = 'finalize_tool_call('; minFiles = 2
        note = '串行与并行工具路径必须共用同一后处理实现，不得回退成双份手工同步'
    },
    @{
        id = 'dsh-command-parse'; needle = 'parse_dsh_command('; minFiles = 3
        note = 'DSH 命令兼容层必须在 CLI（TUI/REPL）与 GUI 聊天输入拦截，非斜杠 dsh 文本不得发给模型'
    },
    @{
        id = 'dsh-install-hot-reload'; needle = 'install_dsh_source('; minFiles = 3
        note = 'dsh plugin add 安装必须接 CLI 与 GUI 生产路径，安装后热加载运行时（装完即用）'
    },
    @{
        id = 'did-you-mean'; needle = 'format_tool_suggestion('; minFiles = 2
        note = '工具名纠错必须接到 agent 前置拦截路径，模型不能只拿到全量清单'
    },
    @{
        # 定义是 `execute_for_script<'a>(`，带泛型不带点；这里只认方法调用，
        # script/host.rs 是唯一置位点，删掉它就退回「模型同款额度」。
        id = 'script-dual-budget'; needle = '.execute_for_script('; minFiles = 1
        note = 'script 沙箱必须走 SCRIPT_FULL_RESULT 大额度，否则脚本内过滤无 token 收益'
    },
    @{
        id = 'script-budget-marker'; needle = 'SCRIPT_FULL_RESULT'; minFiles = 2
        note = 'task-local 标记的定义与置位必须同时存在（executor/mod.rs + impl_core.rs）'
    },
    @{
        id = 'followup-drain'; needle = 'drain_follow_up_soft_interrupts'; minFiles = 1
        note = '正常收尾前需消费 follow-up 插话'
    },
    @{
        id = 'soft-interrupt-restore'; needle = 'soft_interrupt::restore_persisted_soft_interrupts'; minFiles = 1
        note = '软中断崩溃恢复必须在 set_session_id（会话绑定/重建入口）接线；只有定义没有生产调用等于插话重启即丢'
    },
    @{
        id = 'soft-interrupt-inflight-settle'; needle = 'soft_interrupt::settle_taken'; minHits = 4
        note = '取走的软中断必须注入确认后 ack（in-flight 才不过期重放）：注入、follow-up 放回、手动压缩三路都要结算'
    },
    @{
        id = 'client-approval-intercept'; needle = 'if !resolve_client_approval(&ev, &approval_tx'; minHits = 2
        note = '#7 客户端审批（opt-in）必须在事件泵的两条分支先行拦截，否则又落回无条件自动批准'
    },
    @{
        id = 'exit-plan-mode-intercept'; needle = 'handle_exit_plan_mode'; minFiles = 2
        note = '#10 exit_plan_mode 必须在计划模式分支拦截并进入问答确认；只有工具定义等于模型调了没人拦'
    },
    @{
        id = 'exit-plan-mode-settle'; needle = 'settle_exit_plan_answer'; minFiles = 2
        note = '#10 计划确认答复必须在 ask_user 等待分支专用结算（批准退出计划模式 / 其余作为继续规划反馈）'
    },
    @{
        id = 'client-approval-resolver'; needle = 'self.client_approval_resolver'; minHits = 1
        note = '#7 RPC 必须在 handle_prompt 按 set_approval 开关注入裁决器，只有定义没有生产调用等于 opt-in 不生效'
    },
    @{
        id = 'client-approval-turn-wiring'; needle = 'run_turn_with_client_approval'; minFiles = 2
        note = '#7 裁决器必须真实传给 run_turn_with_client_approval（headless 定义 + rpc 调用点）'
    },
    @{
        id = 'prepare-next-turn'; needle = 'PrepareNextTurn'; minFiles = 2
        note = '轮次间扩展钩子需保留定义与触发点'
    },
    @{
        id = 'prepare-request-router-gate'; needle = 'self.prepare_request_decision()'; minHits = 3
        note = 'PrepareRequest Gate 必须覆盖三条推理路径：路由主分支 (step_infer)、直连分支 (step_infer_with_provider)、子代理单轮 (run_single)；2026-12-26 前路由主路径整体旁路'
    },
    @{
        id = 'prepare-request-model-directed'; needle = 'try_model_stream_inference'; minHits = 2
        note = 'PrepareRequest 模型改写必须走定向链路（route_and_chat* 会覆盖 request.model）：定义 (stream_inference.rs) + 路由分支调用点 (step_infer.rs)'
    },
    @{
        id = 'script-tool-catalog'; needle = '.with_tool_catalog('; minFiles = 1
        note = 'host.rs 必须注入工具目录快照，否则 tools.search/describe 在生产路径静默不可用'
    },
    @{
        # 只开启不消费等于没接：core 的 ToolCallDelta 默认关闭，TUI 已开，GUI 此前从未开启，
        # 导致「流式工具参数预览」只存在于 TUI。这里守住 GUI 宿主的开关。
        id = 'gui-tool-call-delta'; needle = 'emit_tool_call_delta = true'; minFiles = 1
        note = 'GUI 必须开启 ToolCallDelta，否则写文件类大参数工具要等整段 JSON 收完才出现卡片'
    },
    @{
        id = 'mcp-version-negotiation'; needle = 'SUPPORTED_PROTOCOL_VERSIONS'; minFiles = 2
        note = 'client (mcp/mod.rs) 与 server (mcp_server.rs) 必须共用同一份受支持版本表'
    },
    @{
        id = 'mcp-tool-change-poll'; needle = 'poll_mcp_tool_changes'; minFiles = 2
        note = 'tools/list_changed 的代次必须有定义 (mcp_tools.rs) 与轮次边界调用点 (run_loop.rs)，缺一即回到通知被吞'
    },
    @{
        id = 'mcp-generation-observer'; needle = 'observe_notification('; minFiles = 1
        note = 'stdio 通知 match 与 HTTP SSE/JSON 路径必须共用同一个通知判定，不得各自实现'
    },
    @{
        id = 'mcp-server-assembled-registry'; needle = 'McpServer::with_executor('; minFiles = 1
        note = '--mcp-server 必须用装配好的 registry/executor 构造；退回 McpServer::new() 会让扩展工具不对外暴露'
    },
    @{
        id = 'mcp-server-tool-generation'; needle = 'tool_list_generation'; minFiles = 2
        note = 'registry 必须提供活跃工具表代次 (mod.rs)，且 MCP server 真实读取它 (mcp_server.rs)'
    },
    @{
        id = 'mcp-server-list-changed-decl'; needle = '"listChanged": true'; minFiles = 1
        note = 'MCP server 必须声明 tools.listChanged，否则客户端不会按通知重新 tools/list'
    },
    @{
        id = 'trajectory-read-export'; needle = 'trajectory::read_session('; minFiles = 1
        note = 'trajectory 必须有真实读取入口（CLI session trajectory）；只写不读等于审计流不可消费'
    },
    @{
        id = 'message-feedback-write'; needle = 'message_feedback::submit('; minFiles = 3
        note = '消息级反馈必须在 CLI /feedback、RPC message_feedback、GUI submit_message_feedback 三路都接真实写入口'
    },
    @{
        id = 'message-feedback-persist'; needle = 'message_feedback::latest_per_message('; minFiles = 1
        note = 'SessionData.message_feedback 必须在保存时由轨迹派生（按 message_id 取最新），否则会话侧永远为空'
    },
    @{
        id = 'config-schema-cli'; needle = 'config_schema::config_schema_pretty('; minFiles = 1
        note = '`sinocode config schema` 必须输出 core 派生的 schema（stdout 只放 JSON）；COM 或手抄 schema 会与配置字段漂移'
    },
    @{
        id = 'config-schema-catalog'; needle = 'config_schema::render_catalog('; minFiles = 1
        note = '`sinocode config schema --catalog` 必须走同一渲染函数，否则 docs/config-catalog.md 与 CLI 输出两套口径'
    },
    @{
        id = 'credentials-resolve'; needle = 'credentials::keys_for('; minFiles = 3
        note = '凭证文件是取 key 的第一优先级来源：config 解析链 / CLI 密钥来源展示 / GUI set_config 补池三处都必须读它'
    },
    @{
        id = 'credentials-write'; needle = 'credentials::save_keys('; minFiles = 3
        note = '所有 key 写入口（CLI config set、CLI provider add/remove、GUI save_provider/set_config）必须写凭证文件，否则「改了不生效」'
    },
    @{
        id = 'credentials-sync'; needle = 'credentials::sync_after_upsert('; minFiles = 2
        note = 'provider upsert 后必须走同一同步函数（清明文/改名迁移/迁入凭证文件），CLI 与 GUI 缺一路就会出现残留旧 key'
    },
    @{
        id = 'media-tool-registration'; needle = 'register_media_tools('; minFiles = 5
        note = 'spawn_image / spawn_video 必须在 GUI / CLI 主入口 / provider_factory / headless / server 五个生产装配点注册；缺一路则该前端的文本模型无法协调生图/视频'
    },
    @{
        id = 'media-model-config'; needle = 'MediaToolConfig::from_config('; minFiles = 5
        note = '生图/视频配置快照必须从同一份 SinoCodeConfig 构造，避免配置页与工具执行体读取不同配置'
    },
    @{
        id = 'media-tool-refresh'; needle = 'refresh_media_tools('; minHits = 2
        note = '媒体工具执行体持有配置快照；配置热重载必须重注册（实现 + GUI 热重载接线），避免保存新模型后仍调用旧端点'
    },
    @{
        id = 'media-async-poll'; needle = 'poll_task_media('; minFiles = 2
        note = '异步任务轮询必须接在真实生成（media_generation.rs generate）与 GUI 测试连接（commands/media.rs）两条路径；缺一路会退回「端点可达即成功」误报或异步任务直接 NoMedia'
    },
    @{
        id = 'tool-result-chain'; needle = 'dispatch_tool_result_folded'; minFiles = 2
        note = 'ToolResult 必须有定义 (sdk.rs) 与链式折叠调用 (hooks/mod.rs)；退回批处理 execute_hooks 会让后一个 handler 看不到前一个的改写'
    },
    @{
        id = 'tool-result-fold'; needle = '.fold_tool_result('; minFiles = 2
        note = '工具结果折叠必须在同步宿主 (hooks_sandbox.rs) 与异步回填 (impl_async.rs) 两处生效，缺一路会出现改写不一致'
    },
    @{
        id = 'tool-result-host-wiring'; needle = '.apply_tool_result_hooks('; minFiles = 2
        note = 'GUI finalize_tool_call 与 CLI process_tool_calls 是两条独立主循环，结果改写必须都接在结果落地之前'
    },
    @{
        id = 'reload-command'; needle = 'SlashCommand::Reload'; minFiles = 2
        note = '/reload 需要在核心命令枚举 (slash_commands.rs) 与 CLI 分发 (slash/mod.rs) 同时存在'
    },
    @{
        id = 'reload-lifecycle-reason'; needle = 'reason=reload'; minFiles = 1
        note = '热重载必须按 SessionStop → 重建 → SessionStart 通知扩展，并带上与 startup/resume 可区分的 reason'
    },
    @{
        id = 'openai-optional-field-probe'; needle = 'send_with_optional_field_probe('; minHits = 2
        note = '400 可选字段必须逐字段独立探测（chat / chat_stream 共用）：退回「一起剥、一起永久禁用」会让网关只拒 stream_options 时会话缓存路由键被连带误杀'
    },
    @{
        id = 'session-cache-key-shared'; needle = 'session_cache_key('; minFiles = 2
        note = '会话缓存路由键必须由唯一格式化点生成：AgentLoop 主路径与压缩等辅助请求共用，避免格式漂移让同会话请求散列到不同缓存区'
    },
    @{
        id = 'gated-chat-cache-key'; needle = 'with_session_cache_key('; minHits = 4
        note = '三个 gated 一次性直连入口（lightweight/stream/direct）都必须给无键请求补会话缓存键（定义+三处调用）；缺任一处会让 /review /simplify /recap、自动标题、GUI inline_edit 重发整段历史时被网关散列到别的缓存区，前缀全 miss（2026-12-26 缓存命中率专项）'
    },
    @{
        id = 'session-route-stickiness'; needle = 'route_for_session('; minFiles = 3
        note = '同会话必须沿用已选模型：路由决策（router 定义）与两条生产调用点（step_infer 能力判定 / step_prompt 当前模型展示）缺一处就会退化成按轮复杂度切模型、逐轮换缓存命名空间'
    },
    @{
        id = 'bedrock-cache-points'; needle = 'Self::insert_cache_points('; minHits = 1
        note = 'Bedrock Converse 缓存是显式的：不带 cachePoint 命中率结构性为 0；构造器必须真正插入断点'
    },
    @{
        id = 'bedrock-cache-points-degrade'; needle = 'Self::strip_cache_points('; minHits = 1
        note = '模型/区域不支持 cachePoint 时必须剥离断点重签重试并进入冷却，不能整条请求失败'
    },
    @{
        id = 'provider-observation-request'; needle = '.observe_provider_request('; minFiles = 2
        note = 'provider 请求观测必须同时接在 stream_inference.rs（主循环）与 run_single.rs::infer_stream（子代理单轮），缺一路即插件只看到半截请求链'
    },
    @{
        id = 'provider-observation-response'; needle = '.observe_provider_response('; minFiles = 2
        note = 'provider 响应观测与请求观测成对；两条推理路径的成功/失败/流式回退分支都要接，缺一路会漏掉失败观测'
    },
    @{
        id = 'provider-observation-readonly-dispatch'; needle = 'hm.observe('; minFiles = 1
        note = '观测派发必须走 HookManager::observe（返回 ()），退回 execute_hooks 会让宿主拿到可改写的 HookResult'
    },
    @{
        id = 'provider-observation-readonly-guard'; needle = 'is_read_only_observer('; minFiles = 2
        note = '只读判定要有唯一权威源且被 SDK 分发层消费（hooks/mod.rs 定义 + sdk.rs 净化），避免「文档说只读、实现却能 deny」'
    },
    @{
        id = 'mcp-stdio-reader-assembly'; needle = 'stdio_reader::spawn_stdio_reader('; minFiles = 1
        note = 'stdio 必须在 start() 装配常驻 reader；退回「每个请求自己读 stdout」会让空闲期推送要等下一条请求才被读到'
    },
    @{
        id = 'mcp-stdio-response-router'; needle = 'router.register(id)'; minFiles = 1
        note = '请求侧必须向分发器注册 oneshot 再写 stdin；退回直读 stdout 会让并发响应重新需要「代读暂存表」。注意 needle 不能含会被 rustfmt 折行的 `self.router.register(`'
    },
    @{
        id = 'mcp-stdio-notification-handler'; needle = 'handle_stdio_notification('; minFiles = 1
        note = '常驻 reader 读到的通知必须交给宿主处理器（取消 / 进度 / 日志 / 工具表变更），空回调等于空闲期推送被吞。needle 只取函数调用名：M1 后 6 参调用被 rustfmt 折行，`(&value,` 串会静默失效；tests.rs 由生产文件过滤排除，定义带泛型 `<W` 不匹配此串'
    },
    @{
        id = 'session-message-id-migration'; needle = 'ensure_message_ids(&data.id,'; minFiles = 3
        note = '旧会话确定性回填必须在 save / save_data / load / from_data / 镜像读取都生效，缺一路就会出现同一消息在不同入口拿到不同 id'
    },
    @{
        id = 'session-message-id-persistence'; needle = 'serialize_messages_with_ids'; minFiles = 3
        note = 'SessionData / SessionSnapshot / MessageRewindSnapshot 的 messages 都必须走带 id 的持久化钩子；协议 Serialize 本身不输出 id'
    },
    @{
        id = 'session-entry-id-from-message'; needle = 'let msg_id = entry_ids[i].clone();'; minFiles = 1
        note = '导出条目 id 必须取消息稳定 id；退回位置式 m{i} 会让 context_edit / 分支摘要与运行时消息脱钩'
    },
    @{
        id = 'compaction-carries-message-ids'; needle = 'carry_over_message_ids(&self.messages,'; minFiles = 1
        note = '上下文压缩整段换消息时（LLM 摘要 / 规则压缩 / 降级三路）必须继承尾部消息的 id，否则同一条消息压缩前后拿到不同 id'
    },
    @{
        id = 'checkpoint-conversation-ids'; needle = 'conversation_snapshot_json(&self.messages)'; minFiles = 2
        note = '自动写前检查点与轮次检查点都必须走共用快照形状（含稳定 id）；各自 to_value(m) 会让 /rewind 恢复出的历史丢光 id'
    },
    @{
        # v1.0.701 BUG-A：TUI 每轮重建引擎，callback 不注入则轮次/写前检查点恒不创建
        id = 'tui-engine-checkpoint-callback'; needle = 'agent.set_checkpoint_callback(callback)'; minFiles = 1
        note = 'engine_adapter 装配引擎后必须注入检查点回调；删掉 = TUI 从不创建检查点，/rewind 只能回滚别端留下的旧检查点'
    },
    @{
        id = 'tui-checkpoint-callback-config'; needle = 'checkpoint_callback: self.checkpoint_callback.clone()'; minFiles = 1
        note = 'submit_message 必须把 App 持有的检查点回调经 EngineTurnConfig 传给每轮新引擎；删掉 = 装配了也到不了 AgentLoop'
    },
    @{
        # run_tui 装配 + switch_project_root 切根两处调用 + 定义，按命中行数计
        id = 'tui-checkpoint-callback-assembly'; needle = 'create_checkpoint_callback('; minHits = 4
        note = 'run_tui（executor 写前 + 引擎轮次）与切根必须重建检查点 manager；缺任一处该路径检查点写进错误项目目录或恒不创建'
    },
    @{
        # v1.0.701 BUG-B：MessagesSynced 与 /rewind 共用同一清洗实现
        id = 'tui-history-clean-shared'; needle = 'clean_engine_history('; minFiles = 2
        note = 'engine_adapter（定义 + MessagesSynced）与 commands（/rewind 恢复）必须共用清洗；/rewind 漏清洗 = system/fewshot/注入装配层进展示与持久化域、下一轮重复注入膨胀'
    },
    @{
        id = 'tui-rewind-session-scope'; needle = 'session_scoped_checkpoints('; minHits = 3
        note = '/checkpoints 与 /rewind 都必须按会话过滤共享目录里的检查点（定义 + cmd_checkpoints + rewind_in_session）；漏过滤 = 跨会话误回滚别端文件与历史'
    },
    @{
        # P4：四个请求构造点（step_infer 路由/直连 + tool_execution 续写 +
        # run_single 子代理单轮）都必须挂 `request_messages()`（内部先走
        # project_for_request，再做空转推理瘦身）；缺任一路该路径上的请求就带着
        # 被用户移除的消息，与其它路径看到不同上下文
        id = 'context-edit-projection'; needle = 'request_messages('; minFiles = 4
        note = 'agent/memory_accessors.rs 定义（内部链 project_for_request → context_edit + 图片卸载 + 空转推理剥离）+ step_infer.rs 两路 + tool_execution.rs 续写 + run_single.rs 子代理单轮；任意一路漏挂，编辑/卸载/瘦身在该路径静默失效'
    },
    @{
        id = 'entry-tree-branch-op'; needle = 'switch_branch('; minFiles = 3
        note = 'agent/entry_tree.rs 定义 + CLI /checkout 调用 + Session 侧回放测试；缺任一处分支切换即不可达'
    },
    @{
        # 恢复专属 needle：Session::branch 的继承点也调 set_entry_tree，通用 needle
        # 会在 from_data 漏恢复时被继承点灌水假通过
        id = 'entry-tree-restore'; needle = 'if let Some(tree) = data.entry_tree.clone()'; minFiles = 1
        note = 'from_data 必须把持久化的条目树恢复进 AgentLoop（Session::branch 继承走 set_entry_tree 另计）；漏恢复则重开应用后分支/编辑全丢'
    },
    @{
        id = 'entry-tree-persisted'; needle = '.entry_tree().clone()'; minFiles = 1
        note = 'to_data 必须携带非空条目树；漏携带则分支与 context_edit 永不落盘'
    },
    @{
        id = 'entry-tree-cli-branch'; needle = 'branch_at_entry('; minFiles = 2
        note = '/branch 分发臂 (slash/mod.rs) 与处理方法 (repl/status.rs) 必须成对存在'
    },
    @{
        id = 'entry-tree-cli-checkout'; needle = 'checkout_branch('; minFiles = 2
        note = '/checkout 分发臂与处理方法必须成对存在'
    },
    @{
        id = 'entry-tree-cli-context-edit'; needle = 'context_edit_command('; minFiles = 2
        note = '/context-edit 分发臂与处理方法必须成对存在'
    },
    @{
        # 宿主落盘：`/save` 与退出自动保存都必须带运行时树，否则 `/branch`
        # `/context-edit` 只在内存里，重启即丢
        id = 'host-session-tree-persist'; needle = 'runtime_entry_tree('; minFiles = 2
        note = 'build_session_data 的树参数由 slash/session.rs 的 runtime_entry_tree() 提供，/save 与退出自动保存两处都须传（调用点写法略有差异，按函数名计文件数）；漏一处则该路径保存后分支消失'
    },
    @{
        # 宿主恢复：`/resume` 重建引擎后必须把树装回去
        id = 'host-session-tree-restore'; needle = 'al.set_entry_tree(tree)'; minFiles = 1
        note = 'resume_session_into 重建 AgentLoop 后必须 set_entry_tree；只恢复 messages 会让分支不可切换、编辑不再投影'
    },
    @{
        # 保存守卫：空活动路径不得保留条目树（TUI /clear 后保存会留下不可达分支）。
        # 两处都在 session_store/mod.rs，按命中行数计。
        id = 'empty-session-tree-guard'; needle = 'data.entry_tree = None;'; minHits = 2
        note = 'save_data_locked 与 save_with_messages 两条落盘路径都要清空空会话的树；只清一条会让另一条写出不可达分支'
    },
    @{
        # /rewind 树化：回滚丢弃的尾部必须进条目树
        id = 'rewind-tail-to-branch'; needle = 'preserve_rewound_tail(&before_messages)'; minFiles = 1
        note = 'rewind_checkpoint 在替换/截断 messages 前 clone 快照，回滚后按公共前缀把尾部存为分支；漏了则回滚仍永久丢历史'
    },
    @{
        # 孤立分支必须对用户可见（压缩摘要掉分支点后 /checkout 才报错太晚）
        id = 'branch-reachability-visible'; needle = 'is_branch_reachable(b)'; minFiles = 1
        note = 'CLI /tree 用 is_branch_reachable 标注「分支点已不在当前路径」；只报错不标注会让用户以为分支还在'
    },
    @{
        # 打开期间周期检查 + 自动安装（2026-11-17）：TUI 与 REPL 各一个周期任务，
        # 缺任一面该前端回到「只有启动查一次」的旧行为
        id = 'update-auto-install-loop'; needle = 'check_and_auto_install('; minFiles = 3
        note = 'updater.rs 定义 + TUI 周期任务 + REPL 周期任务；两侧接线任一被删，那个前端就不再自动发现/安装新版本'
    },
    @{
        # 崩溃兜底 apply 后再查一次远端（2026-12-27）：残留旧 staging 被应用时，
        # 远端可能已有更高版本；不刷新则用户要再重启一次才能到最新版
        id = 'update-crash-apply-refresh'; needle = 'refresh_staged_update_after_crash_apply('; minFiles = 2
        note = 'updater.rs 定义 + main.rs 启动兜底调用；删掉调用点 = 崩溃遗留场景回到「691→692→693 要重启两次」'
    },
    @{
        # 自动安装的落点：exe 同目录 staging + 启动时应用
        id = 'update-stage-pending'; needle = 'stage_pending_update('; minFiles = 1
        note = '下载/校验/解包必须落到 exe 同目录 .sinocode-update-pending（apply 依赖该相对布局）；退回写系统临时目录会让重启应用找不到 staging'
    },
    @{
        # 启动应用 pending：main.rs 必须真实调用，否则自动装好的版本永不生效
        id = 'update-pending-apply'; needle = 'apply_pending_update('; minFiles = 2
        note = 'updater.rs 定义 + main.rs 启动期调用；删掉调用点 = 安装只写盘不生效，「重启可应用」变成假承诺'
    },
    @{
        # REPL 安装提示必须在提示符边界排空打印（不打断输入/推理）
        id = 'update-repl-drain'; needle = 'drain_update_notes('; minFiles = 1
        note = 'REPL 周期任务的结果只进队列；drain 被删则「新版已装，重启可应用」提示永远不会出现'
    },
    @{
        # SHA256SUMS 多行清单必须按附件名选行（2026-11-17 修复：旧口径拿首行
        # token 当期望哈希，真实发布首行是 NSIS 安装包 → zip 校验必失败，
        # v1.0.580/581 自动更新从未成功）。staging 与 --auto-update 共用此解析。
        id = 'update-sha256-per-asset'; needle = 'expected_sha256_for('; minHits = 2
        note = 'updater.rs 内定义 + stage_pending_update 取期望值两处；退回整段首 token 会让每次自动安装假失败'
    },
    @{
        # 版本选择必须按「本平台可安装」过滤（2026-11-18 用户指出）：
        # 只有 Windows 包的新版本不能提示给 macOS，反之亦然。
        # 2026-12-13：签名新增 include_prerelease（默认 false，不推预发布），
        # 平台过滤语义不变，needle 同步为四参数生产调用。
        id = 'update-cli-platform-filter'; needle = 'pick_latest_installable_release(&releases, target_os(), target_arch(), include_prerelease)'; minFiles = 1
        note = 'CLI/TUI 侧 check_for_updates 必须用平台过滤后的 release 选择；退回只按版本号挑最高会把装不上的版本提示给异平台用户'
    },
    @{
        id = 'update-gui-platform-filter'; needle = 'decide_update_for_os(current_version, &releases, os)'; minFiles = 1
        note = 'GUI 侧 check_update 必须按当前 OS 的 GUI 安装器过滤版本；否则设置页会提示没有 dmg/setup 的新版本'
    },
    @{
        # 2026-12-22 起发行版统一只发布到 GitHub（Gitee 仅同步源码与 tag）。
        # 更新检查必须真实调用 GitHub release 源；退回查询 Gitee release 或
        # 删掉调用 = 用户永远看不到新版本 / 命中已停更的旧附件。
        id = 'update-cli-github-source'; needle = 'fetch_github_releases(&client)'; minFiles = 1
        note = 'CLI/TUI check_for_updates 必须查询 GitHub release 源；删掉调用 = 自动更新静默失效'
    },
    @{
        id = 'update-gui-github-source'; needle = 'fetch_github_releases(&client)'; minFiles = 1
        note = 'GUI check_update 必须查询 GitHub release 源；删掉调用 = GUI 自动更新静默失效'
    },
    @{
        # 结构化输出：三家 provider 的两个入口（chat / chat_stream）都必须在发送前
        # 校验档位，越档请求显式报 UnsupportedFeature（不得静默丢约束）
        id = 'structured-output-gate'; needle = '.ensure_structured_output_supported(&request)?'; minFiles = 3
        note = 'openai.rs / anthropic.rs / gemini.rs 的 chat 与 chat_stream 入口都要过能力校验；缺任一家会让越档请求静默丢约束'
    },
    @{
        id = 'structured-output-openai-body'; needle = 'build_response_format('; minFiles = 2
        note = 'structured_output.rs 定义 + openai.rs build_request_body 真正写入 response_format；只定义不写体等于没接'
    },
    @{
        id = 'structured-output-gemini-body'; needle = 'build_gemini_response_config('; minFiles = 2
        note = 'structured_output.rs 定义 + gemini.rs 写入 generationConfig；缺一处 Gemini 上的约束就不会下发'
    },
    @{
        # 真实生产请求方：goal gate judge 按能力档位附约束并做只读校验
        id = 'structured-output-production-request'; needle = 'request = request.with_structured_output('; minFiles = 1
        note = 'goal_gate.rs 的 judge 调用点必须按 provider 档位附约束；只留测试调用视为未接线'
    },
    @{
        # v1.0.639：输出重定向命令的捕获缓冲恒为 0，看护必须读重定向目标文件
        id = 'background-watchdog-redirect'; needle = 'redirected_output_path(&info.command)'; minFiles = 1
        note = 'goal_gate.rs 看护循环必须把重定向文件字节数计入进展；删掉它 = 发版类命令再次被误判卡死 kill'
    },
    @{
        # 2026-12-22 用户截图：Vite/cargo 即使 stdout 是管道也输出 SGR 颜色码，
        # 捕获链路不剥离则 GUI system 消息（后台完成回执的「[输出尾部]」）出现
        # `[39m[1m[2m` 乱码。四条捕获路径都必须过 strip_ansi_escapes。
        id = 'process-output-ansi-strip'; needle = 'strip_ansi_escapes('; minFiles = 4
        note = 'run_command（非流式/流式/OS 沙箱）、impl_background（spawn/转后台续读）、impl_mcp_undo（自定义工具）的输出捕获都必须在 decode_output 后剥 ANSI；删掉任一路径该类输出会再次以 [39m 乱码进入 GUI/模型上下文'
    },
    @{
        # v1.0.587：run_single 无 WaitingApproval 分支，沙箱 Ask 项必须就地终结补
        # tool_result，否则 assistant(tool_calls) 缺配对 → provider 400，且队列跨轮累积
        id = 'single-run-approval-deny'; needle = '.deny_unapprovable_permission_requests()'; minFiles = 1
        note = 'run_single.rs 在 process_tool_calls 后必须消费审批队列；摘掉这行子代理路径会重新出现缺配对 tool_result 的 400'
    },
    @{
        # v1.0.587：Ask 分支曾直接 continue 不占 pending 下标，Phase 3 的 idx 与
        # tool_calls 错位 → 同批后续结果串位。push（占位）与 match（消费）两处都要在
        id = 'sandbox-ask-index-alignment'; needle = 'Pending::AwaitApproval'; minHits = 2
        note = 'tool_execution.rs 的 Ask 分支必须 push 占位项且 Phase 3 必须消费它；少任一处即回到结果串位/缺配对'
    },
    @{
        # v1.0.587：「步骤」是 3 字节汉字，pos + 2 切片落在字符中间直接 panic；
        # 必须按 "步骤".len() 跳过整个词
        id = 'step-name-multibyte-slice'; needle = '"步骤".len()'; minFiles = 1
        note = 'review.rs is_generic_step_name 的字节偏移必须用词长而非硬编码 2；退回 pos + 2 会在含「步骤」的长步骤名上 panic'
    },
    @{
        # v1.0.588（2026-11-19 12:35 GUI 会话）：直连分支拿到的是未经过 route() 的保存值，
        # 必须和子代理的 chat_stream_for_model 同口径剥掉自己的 provider 前缀再发 API。
        # needle 必须精确到本接线点：泛用 `effective_wire_model(` 会被 subagent/impl_loop.rs
        # 的同名调用顶成假阳性（负向实证踩过），这里只认 step_infer 直连分支的实参写法。
        id = 'direct-wire-model'; needle = 'r.effective_wire_model(&configured_model)'; minFiles = 1
        note = 'step_infer.rs 直连分支必须用 router 剥掉保存值的 provider 前缀；退回裸用 configured_model 会让带前缀的坏值直达网关触发 400 模型不存在'
    },
    @{
        # v1.0.588（2026-11-19 动态推理能力适配）：provider 层一次拉取同时解析模型名与
        # reasoning 能力声明，router 层消费该能力写入缓存。
        id = 'dynamic-reasoning-catalog'; needle = 'list_models_with_capabilities'; minFiles = 3
        note = 'transport trait 默认实现 + openai/multi_key 解析与委托 + router 缓存写入必须同时在；退回只取 data[].id 会让网关声明的 reasoning 能力丢失'
    },
    @{
        # 能力判定 = 静态目录 ∪ 网关动态声明，core 与 TUI 两处消费者都要接线
        id = 'dynamic-reasoning-effort'; needle = 'provider_supports_reasoning('; minFiles = 3
        note = 'router 提供查询，core effective_reasoning_effort 与 TUI 提示必须消费；退回只看静态 model_catalog 会让未登记但网关声明支持的模型永不收到 reasoning_effort'
    },
    @{
        # 2026-11-20（TUI/REPL 完成总结完善）：轮次完成度量必须两端共用同一口径。
        # TUI（tui.rs 事件回填 + chat_doc.rs 明细行）与 REPL（repl/run.rs 总结行）
        # 都消费 turn_metrics；任何一端退回私有实现即口径漂移（GUI 对照信息面丢失）。
        id = 'turn-metrics-shared'; needle = 'turn_metrics::'; minFiles = 3
        note = 'TUI/REPL 完成总结的文件改动/耗时/token 格式化必须共用 turn_metrics；单端私有实现会让两端总结口径漂移'
    },
    @{
        # TT-001（借鉴 HF harness adapters 的正确性门控效率分）
        id = 'harness-efficiency'; needle = 'efficiency_snapshot('; minFiles = 3
        note = '效率分必须在 harness_intel 定义、core SessionStats 与 evals 指标两处消费；退回裸数字会让正确性门控失效（零调用瞎猜拿满分）'
    },
    @{
        # TT-002（safeagents 拦截可观测）：定义 + guard 暴露必须同时存在
        id = 'audit-deny-stats'; needle = 'deny_stats('; minFiles = 3
        note = '审计拒绝统计必须在 audit 聚合、guard 暴露、CLI /capture 生产消费三处；缺消费端则「审计只写不读」的缺口并未闭上（本轮审查实测：原提交只有前两层，无任何读取方）'
    },
    @{
        # TT-004/A2（OpenEnv 真实 token 捕获）：唯一写入口 + 三条生产路径
        id = 'token-capture-write'; needle = 'settle_token_capture('; minFiles = 3
        note = '真实 token 捕获必须在 trajectory 定义唯一写入口（settle_token_capture），并由 stream_inference（主循环 + 非流式回退）与 run_single（子代理）两个推理路径真实调用；缺任一路径则该路径捕获是死代码。A2 起落盘/可训练门控只在 settle 里实现一次，避免三份口径漂移'
    },
    @{
        # TT-003（extra_body 透传）：配置注入 + provider 请求体合并两处
        id = 'extra-body-passthrough'; needle = 'extra_body_json'; minFiles = 2
        note = 'extra_body 必须经 config 注入 extra、provider 合并进请求体；缺一处则 LoRA adapter 配置静默失效'
    },
    @{
        # P0 训练数据闭环：侧车写入必须在两条推理路径上都存在
        id = 'training-trace-write'; needle = 'record_training_turn('; minFiles = 3
        note = 'trace.rs 定义 + stream_inference（主循环）与 run_single（子代理）两处真实写入；缺任一路径则该路径的训练样本静默丢失，导出时表现为「跑过但没有样本」'
    },
    @{
        # P0 导出：定义 + CLI 生产入口
        id = 'training-trace-export'; needle = 'export_training_traces('; minFiles = 2
        note = 'export.rs 定义 + CLI `sinocode trace export` 调用；只有 example 不算接线（example 不进发布产物，用户拿不到）'
    },
    @{
        # P0 可训练门控：不可训练的捕获不得落盘
        # 定义行是 `fn is_trainable(&self)`，不带括号调用形式，所以这里按 2 处调用点计。
        id = 'training-trace-trainable-gate'; needle = 'is_trainable()'; minFiles = 2
        note = 'stream_inference 与 run_single 的落盘前判定；漏判会把「无 token id / logprob 错位」的样本写进训练集'
    },
    @{
        # P1 安全判定门：定义 + 工具预检真实调用
        id = 'security-gate-wired'; needle = 'security_gate::runtime()'; minFiles = 1
        note = 'sandbox/security.rs 的判定链必须在 core 工具预检（check_sandbox_guard）里真实调用；只定义不接线等于安全能力不存在'
    },
    @{
        # E2 GRPO 组内优势：定义 + 套件归组写入
        id = 'grpo-group-advantage'; needle = 'group_advantages('; minFiles = 2
        note = 'harness_intel 定义 + runner 归组写回 CaseOutcome.advantage；只定义不接线则优势永不落盘，n_generations 只是白跑'
    },
    @{
        # E4 任务准入：定义 + 套件运行前的闸门
        id = 'eval-admission-wired'; needle = 'admit_suite('; minFiles = 2
        note = 'admission.rs 定义 + runner 在花 rollout 预算前调用（SINOCODE_EVAL_ADMISSION=1）；只定义不接线 = 准入规则形同虚设'
    },
    @{
        # E4 复筛：定义 + 报告渲染区分度
        id = 'eval-screening-wired'; needle = 'screen_scores('; minFiles = 2
        note = 'admission.rs 定义 + EvalReport::to_markdown 渲染分组区分度；不渲染则「太简单/太难」的任务永远不会被人看见'
    },
    @{
        # A1 adapter profile：注入 + 透出 + 两条推理路径记进 trace
        id = 'adapter-profile-wired'; needle = 'adapter_tag'; minFiles = 3
        note = 'config 展开 profile 写 adapter_tag + ModelProvider 默认透出 + stream_inference/run_single 写进训练样本 metadata；缺任一处则 trace 无法区分 adapter A/B'
    },
    @{
        # E4 成本预估：定义 + 套件运行前算规模
        id = 'eval-cost-estimate-wired'; needle = 'estimate_cost('; minFiles = 2
        note = 'admission.rs 定义 + runner 在起调度器前记录规模；不接线则组采样把 token 乘上世代数也没人看得见'
    },
    @{
        # A2 非流式捕获：解析入口 + 并入捕获
        id = 'nstream-capture-parsed'; needle = 'capture_engine_token_ids(&raw'; minFiles = 1
        note = 'openai 非流式 chat() 必须用与流式相同的解析器提取引擎 token id；少了这一步 ChatResponse 里永远没有 capture，非流式回退恒为 Text 档'
    },
    @{
        # A2 非流式捕获：TokenCapture 并入 + 推理路径消费
        id = 'nstream-capture-wired'; needle = 'absorb_response('; minFiles = 2
        note = 'harness_intel 定义 + stream_inference 非流式回退消费；只定义不接线则回退路径依旧拿不到训练样本'
    },
    @{
        # E4 canary 冒烟集：定义 + CLI 入口
        id = 'eval-canary-wired'; needle = 'canary_suite('; minFiles = 2
        note = 'canary.rs 定义 + CLI `sinocode eval canary` 真实调用；只定义不接线则冒烟集永远没人跑'
    },
    @{
        # P3 安全证据日志：只读门面 + GUI 仪表盘消费
        id = 'security-journal-observed'; needle = 'observe_journal('; minFiles = 2
        note = 'security_gate 定义只读摘要 + GUI get_security_summary 消费；缺消费则证据日志永远只写不读（命中规则后只能靠人翻 JSONL）'
    },
    @{
        # 官方 OpenAI 的 -9999.0 是「logprob 不可用」占位值，不是概率
        id = 'logprob-sentinel-blocked'; needle = 'LOGPROB_UNAVAILABLE_SENTINEL'; minFiles = 2
        note = 'openai 解析层跳过占位值 + harness_intel 校验层兜底；缺解析层则假 logprob 进样本，缺校验层则其他 provider/存量数据漏过'
    },
    @{
        id = 'encoded-command'; needle = '-EncodedCommand'; minFiles = 1
        note = 'D1：run_command_shell 构造点；退回 -Command 会让嵌套 powershell 的 $var 被外层展开'
    },
    @{
        id = 'extra-arg-tolerance'; needle = 'strip_undeclared_descriptive_args'; minFiles = 2
        note = 'D2：executor/mod.rs 定义 + impl_core.rs 校验前调用；缺一处 run_command 带 intent 直接失败'
    },
    @{
        id = 'new-file-encoding'; needle = 'default_encoding_for_new_file'; minFiles = 1
        note = 'D3：新建 .ps1 含中文默认 UTF-8+BOM，避免 PowerShell 5.1 乱码'
    },
    @{
        id = 'tool-result-retrievable-on-trim'; needle = 'protect_ids('; minFiles = 2
        note = 'D5：微压缩覆盖前存原文并保护 id；缺了被剪中段不可恢复'
    },
    @{
        id = 'compaction-tool-name-lookup'; needle = 'tool_name_by_call_id'; minFiles = 2
        note = 'D6：压缩摘要按 tool_call_id 回填真实工具名'
    },
    @{
        id = 'root-goal-guard'; needle = 'is_meta_feedback_message'; minFiles = 3
        note = 'D7：heuristics 定义 + run_loop 写入/回溯 + effective_task_goal'
    },
    @{
        id = 'cmdkey-placeholder-guard'; needle = 'contains_placeholder_secret'; minHits = 3
        note = 'D13：permission.rs 定义 + is_destructive_command + check_command'
    },
    @{
        id = 'mutation-ledger'; needle = 'classify_system_mutation'; minFiles = 2
        note = 'E1：tools 分类器 + core record_tool_outcome 调用'
    },
    @{
        id = 'run-command-inline-verify'; needle = 'apply_inline_verify'; minFiles = 1
        note = 'E5：run_command 两条返回路径共用内联回读'
    },
    @{
        id = 'todo-verify-gate'; needle = 'has_verification_evidence'; minHits = 2
        note = 'E2：review.rs 内定义 + todo 同步时调用'
    },
    @{
        id = 'strategy-dependency-hint'; needle = '依赖模型不完整'; minFiles = 1
        note = 'E7：第二次同族失败要求补全依赖层'
    },
    @{
        id = 'appdata-path-note'; needle = 'path_visibility_note'; minHits = 2
        note = 'D11：write_edit 内定义 + 回执调用'
    },
    @{
        id = 'runbook-render'; needle = 'render_runbook'; minFiles = 2
        note = 'E6：core 渲染 + CLI /runbook 落盘调用；缺一处命令只有定义没有产出'
    },
    @{
        id = 'runbook-slash'; needle = 'SlashCommand::Runbook'; minFiles = 2
        note = 'E6：枚举/清单定义 + CLI 本地分发；缺一处 /runbook 会被当未知命令或发给模型'
    },
    @{
        id = 'job-tools-registry'; needle = 'register_job_tools'; minHits = 2
        note = '后台作业工具：registry 内定义 + register_builtin_tools 调用；缺调用则工具永不注册'
    },
    @{
        id = 'job-tools-dispatch'; needle = 'execute_job_list'; minFiles = 2
        note = '后台作业工具：job_tools 定义 + format_helpers 分派；缺分派则调用报「未实现执行逻辑」'
    },
    @{
        id = 'approval-asked-audit'; needle = '已发起审批，等待应答者决定'; minFiles = 1
        note = '审批审计对：guard 在派发给应答者前先落 asked（崩溃后只剩这条即为未决证据）'
    },
    @{
        id = 'approval-policy-never'; needle = 'approval_policy == ApprovalPolicy::Never'; minFiles = 1
        note = '审批 fail-closed：Never 必须在应答者派发前直接拒绝；旧 needle 指向已删除的 !has_notifier() 分支 match 臂'
    },
    @{
        id = 'attachment-store-consumer'; needle = 'store_image('; minFiles = 2
        note = '附件仓库：tools 内定义 + core 图片卸载写入；缺一处则占位符没有可恢复 id'
    },
    @{
        id = 'read-attachment-dispatch'; needle = 'execute_read_attachment'; minFiles = 2
        note = '附件取回：misc_tools 实现 + format_helpers 分派；缺分派则工具调用报未实现'
    },
    @{
        id = 'read-attachment-registry'; needle = 'register_attachment_tools'; minHits = 2
        note = '附件取回：registry 定义 + register_builtin_tools 调用；缺调用则工具永不注册'
    },
    @{
        id = 'subagent-control-dispatch'; needle = 'execute_agent_control_tool'; minFiles = 2
        note = '子代理控制：subagent_control 实现 + impl_step 拦截；缺拦截会被当普通工具报未实现'
    },
    @{
        id = 'subagent-inbox-poll'; needle = 'take_inbox('; minFiles = 2
        note = '父→子消息：impl_control 定义收件端 + 内联循环取走并注入；缺一处消息永远送不到'
    },
    @{
        id = 'subagent-control-registry'; needle = 'register_subagent_control_tools'; minHits = 2
        note = '子代理控制：registry 定义 + register_builtin_tools 调用；缺调用则模型看不到 4 个工具'
    },
    @{
        id = 'goal-tool-dispatch'; needle = 'execute_goal_tool'; minFiles = 2
        note = '目标工具：goal_tools 实现 + impl_step 拦截；缺拦截会当普通工具报未实现'
    },
    @{
        id = 'goal-tool-registry'; needle = 'register_goal_tools'; minHits = 2
        note = '目标工具：registry 定义 + register_builtin_tools 调用；缺调用则模型看不到 3 个工具'
    },
    @{
        id = 'job-kill-keeps-finished'; needle = 'let (already_finished, exit_code, running_handle)'; minFiles = 1
        note = 'job_kill 必须先 try_wait 刷新并保留已结束句柄；否则误杀已退出作业且 job_output 拿不到输出'
    },
    @{
        id = 'wait-agent-distinguishes-unknown'; needle = 'AgentWaitOutcome::NotActive'; minFiles = 2
        note = 'wait_agent 必须区分「等到结束」与「id 不在活跃表」：impl_control 返回 + subagent_control 分派；缺一路会报假成功'
    },
    @{
        id = 'session-search-context-before'; needle = 'context_before_for'; minFiles = 1
        note = '检索结果的 context_before 必须由同会话前驱填充；缺调用该字段永远为 None'
    },
    @{
        id = 'instruction-budget-visibility'; needle = 'instruction_budget_marker('; minHits = 3
        note = '指令超预算必须保留更具体来源并在模型可见预算行点名路径：定义 + 丢弃/截断两条裁剪路径；缺一路会静默丢本地覆盖'
    },
    @{
        id = 'mcp-resource-list'; needle = 'execute_list_mcp_resources('; minHits = 2
        note = 'MCP 资源列举：impl_mcp_undo 实现 + impl_core 分派；缺分派则工具存在但调用不通'
    },
    @{
        id = 'mcp-resource-read'; needle = 'execute_read_mcp_resource('; minHits = 2
        note = 'MCP 资源读取：impl_mcp_undo 实现 + impl_core 分派；缺分派则 uri 能力不可用'
    },
    @{
        id = 'mcp-resource-registry'; needle = 'register_mcp_resource_tools'; minHits = 2
        note = 'MCP 资源工具：registry 定义 + register_builtin_tools 调用；缺调用则模型看不到工具'
    },
    @{
        id = 'tool-error-code'; needle = 'infer_error_code('; minHits = 2
        note = '结构化错误码：类型定义 + failure 构造函数；缺调用则失败结果没有 error_code'
    },
    @{
        id = 'ask-user-timed'; needle = 'pending_user_input_timeout'; minFiles = 4
        note = 'timed ask_user：字段声明 + 构造初始化 + 参数解析 + 超时分派；缺一路会无限阻塞或不返回 pending'
    },
    @{
        id = 'ask-user-late-answer'; needle = 'pending_timed_question'; minFiles = 4
        note = 'timed ask_user 迟到回答：字段 + 初始化 + 新提问作废旧标记 + 超时置位/迭代边界注入；缺一路则超时后用户回答丢失'
    },
    @{
        id = 'ask-user-schema'; needle = 'register_ask_user_tool'; minHits = 2
        note = 'ask_user schema 广告：registry 定义 + register_builtin_tools 调用；缺调用则模型看不到 timeout_secs 参数'
    },
    @{
        id = 'schedule-tool-dispatch'; needle = 'execute_schedule_tool('; minHits = 2
        note = '定时任务工具执行体：保留兼容/测试调用；模型侧改用 skills/scheduled-tasks 按需 Skill，不再注册 5 个常驻工具'
    },
    @{
        id = 'schedule-skill'; needle = 'builtin_scheduled_tasks_skill'; minHits = 2
        note = '定时任务按需技能：PluginRuntime 内置 scheduled-tasks Skill（定义 + new/reload 装配）；替代 5 个常驻 schedule_* 工具'
    },
    @{
        id = 'schedule-cli'; needle = 'handle_schedule'; minHits = 2
        note = '定时任务 CLI 执行端：schedule_cmd 定义 + main 分派；Skill 指导模型用已有 run_command 调用，不注册新模型工具'
    },
    @{
        id = 'schedule-shared-handle'; needle = 'SharedTaskScheduler'; minFiles = 4
        note = '共享调度句柄：core 类型 + AgentLoop 字段 + REPL 字段 + 注入接口；缺一处模型任务与执行泵会指向不同实例'
    },
    @{
        id = 'schedule-injection'; needle = 'set_scheduler('; minFiles = 3
        note = '调度器注入：AgentLoop setter + REPL 初始创建 + 重建回灌；缺一路则 /model 切换后任务失效'
    },
    @{
        id = 'schedule-hosted-runner'; needle = 'start_dynamic_hosted'; minFiles = 3
        note = '宿主感知常驻调度器：core 定义 + TUI watcher + GUI watcher；缺任一端则该宿主不再触发到点任务（此前被误删过一次，见 CHANGELOG 1.0.622）'
    },
    @{
        id = 'schedule-new-session-flag'; needle = 'new_session: task.new_session'; minHits = 2
        note = '定时任务「到点新建会话」：任务字段必须随 TaskTriggered 事件传出（core tick + 结构定义），缺则宿主永远看不到该标志，只能在旧会话里跑'
    },
    @{
        id = 'schedule-new-session-host'; needle = 'reset_conversation_for_new_session'; minFiles = 2
        note = 'REPL 泵必须真正重置会话（slash 定义 + repl/pump.rs 调用）；只把标志传下去不落地等于没实现'
    },
    @{
        id = 'schedule-channel-host'; needle = 'run_channel_scheduled_task'; minFiles = 2
        note = '渠道任务必须在渠道回合执行（session.rs 定义 + lib.rs watcher 调用）；缺则渠道建的定时任务跑到 GUI 窗口里，用户看不到'
    },
    @{
        id = 'gui-bundled-cli-path'; needle = 'install_bundled_cli_on_path'; minFiles = 1
        note = 'GUI 必须把随包 CLI 前置 PATH（否则 run_command 命中用户旧版 CLI，schedule 子命令报不存在）'
    },
    @{
        id = 'schedule-trigger-host'; needle = 'beat_or_retry'; minFiles = 2
        note = '跨进程触发权：REPL 空闲泵必须持有 TriggerHost 并在每拍 beat_or_retry（core 定义 + repl/pump.rs 调用）。缺则 REPL 与 TUI/GUI 并行时同一到期任务被多宿主各触发一次'
    },
    @{
        id = 'schedule-delivery-receipt'; needle = 'record_delivery'; minFiles = 4
        note = '投递回执：core 定义 + 三个宿主（repl/pump.rs、tui.rs watcher、gui/src-tauri/lib.rs）在消息真正入会话后回写。缺一路则该宿主触发的任务在 /tasks 与 schedule list 里永远显示 never，失败/忙碌不可见'
    },
    @{
        id = 'worktree-tool-dispatch'; needle = 'execute_worktree_tool('; minHits = 2
        note = 'worktree 工具：worktree_tools 实现 + impl_step 拦截；缺拦截会当普通工具报未实现'
    },
    @{
        id = 'worktree-tool-registry'; needle = 'register_worktree_tools'; minHits = 2
        note = 'worktree 工具：registry 定义 + register_builtin_tools 调用；缺调用则模型看不到 3 个工具'
    },
    @{
        id = 'worktree-session-state'; needle = 'worktree: None'; minFiles = 1
        note = 'worktree 状态必须在 AgentLoop 构造时初始化，否则进入/退出无法精确还原原目录'
    },
    @{
        id = 'terminal-tool-dispatch'; needle = 'execute_terminal_tool('; minHits = 2
        note = '持久终端工具：impl_terminal 实现 + impl_core 分派；缺分派则 6 个工具存在但调不通'
    },
    @{
        id = 'terminal-tool-registry'; needle = 'register_terminal_tools'; minHits = 2
        note = '持久终端工具：registry 定义 + register_builtin_tools 调用；缺调用则模型看不到工具'
    },
    @{
        id = 'terminal-registry-shared'; needle = 'terminals: Arc::clone'; minHits = 2
        note = 'PTY 会话表必须跨 clone_isolated / fork 共享，否则子任务看不到主会话终端'
    },
    @{
        id = 'task-title-shared'; needle = 'derive_task_title('; minFiles = 2
        note = '任务标题纯函数：core 定义 + terminal_title 单测消费；TUI/REPL 终端标题已改为跟随会话名（见 task-title-terminal），GUI 窗口名见 window-title-session'
    },
    @{
        id = 'window-title-session'; needle = 'sync_session_window_title('; minHits = 5
        note = '任务栏窗口名 = 当前会话名：state 定义 + send_message 首名产生 + resume/switch 切换 + /name 改名；缺一路则该场景窗口名不跟随会话'
    },
    @{
        id = 'taskbar-activity-animation'; needle = 'set_taskbar_activity'; minHits = 2
        note = '任务栏活动动画：taskbar_activity 定义 + lib.rs generate_handler 注册；缺注册则前端 invoke 报命令不存在，Agent 跑起来任务栏毫无反应'
    },
    @{
        id = 'channel-session-isolation'; needle = 'state.channel_session_view()'; minFiles = 1
        note = '渠道回合必须用独立会话视图（state.rs 定义 channel_session_view + session.rs 装配）：直接复用窗口级 current_messages/current_session_id 会把 GUI 会话历史写进渠道会话文件，并把指针永久留在渠道会话上'
    },
    @{
        id = 'session-title-ai-summary'; needle = 'maybe_auto_title_session('; minHits = 2
        note = '长首条指令 AI 概括会话名：函数定义 + send_message 首轮 Completed 保存后调用；缺调用则长指令会话名退回原文截取'
    },
    @{
        id = 'session-title-ai-sanitize'; needle = 'sanitize_ai_title('; minFiles = 2
        note = 'AI 会话名清洗兜底：core 纯函数 + GUI 命名路径调用；缺调用则模型输出的引号/超长文本直接落盘'
    },
    @{
        id = 'session-title-ai-cli'; needle = 'auto_title_after_first_turn('; minHits = 3
        note = 'CLI/TUI 会话命名与 GUI 同口径：共享编排函数定义 + REPL run.rs 首轮收尾 + TUI maybe_spawn_auto_title；缺一路则该端长指令仍用原文截取'
    },
    @{
        id = 'cli-turn-persist'; needle = 'persist_turn_to_store('; minHits = 2
        note = 'REPL 每轮收尾落盘：函数定义 + run.rs 轮次收尾调用；缺调用则回到「只在 /save 与退出时写盘」，崩溃丢整轮且 AI 命名因文件不存在跳过'
    },
    @{
        id = 'tui-turn-persist'; needle = 'persist_turn_blocking('; minHits = 2
        note = 'TUI 每轮收尾落盘：函数定义 + MessagesSynced 收口调用；缺调用则 TUI 崩溃丢整轮，且与 AI 概括的文件存在性顺序失守'
    },
    @{
        id = 'task-title-terminal'; needle = 'sync_terminal_title('; minFiles = 4
        note = '终端标题：模块定义 + TUI + REPL + 会话改名/保存收口；缺一路则交互式 CLI 的终端标签不跟随会话'
    },
    @{
        # 2026-11-27 GUI 空转（R2）：Git 快照必须按工具事件失效，否则同轮内
        # commit/编辑后快照文字永不更新，模型每轮读到「快照 vs 实测不一致」→
        # 反复 git status（实证 73 次）。置位点必须在共享后处理里（GUI/CLI 同源）。
        id = 'git-snapshot-invalidated-on-finalize'; needle = 'tool_name == "run_command" || self.is_file_edit_tool(tool_name)'; minFiles = 1
        note = 'run_loop 新用户轮次复位 + finalize_tool_call 工具成功后失效；缺后一处则退回「按用户轮次只采一次」，快照永久化石'
    },
    @{
        # R4：编辑后检查必须按**被编辑文件**所属子项目判定，不得退回整仓 run_tests
        id = 'post-edit-tests-per-file'; needle = 'run_tests_for_file('; minFiles = 2
        note = 'post_edit 定义 + failure_guard.run_post_edit_hooks 真实调用；缺调用则退回「Rust 根编辑 .tsx 跑全量 cargo test」'
    },
    @{
        # R4：无关文件的错误必须被过滤，不能原样回给模型
        id = 'post-edit-error-scoped-to-file'; needle = 'filter_errors_by_file('; minHits = 2
        note = 'run_tests_for_file 的 Rust/JS 两条分支都要用；缺则他人未提交代码的编译错误会被当成「本次编辑引入」'
    },
    @{
        # R3：只读取证命令必须计入低产出轮，否则 git status 每轮清零计数器
        id = 'readonly-probe-low-output'; needle = 'is_low_output_iteration_with('; minFiles = 2
        note = 'heuristics 定义 + run_loop 调用（传 readonly_probes）；缺则 run_command(High) 恒非只读，守卫在 26 分钟空转里全程沉默'
    },
    @{
        # R3：cd 前缀必须从命令族剥掉，否则 cd X; git status 与 git status 不同族
        id = 'readonly-probe-full-command'; needle = 'is_readonly_probe_command('; minFiles = 2
        note = 'heuristics 定义 + run_loop 用完整命令判定（不是命令族）；按命令族判定会把 git branch -D / git diff --output 误判为只读，允许模型用带副作用的命令刷掉低产出计数'
    },
    @{
        # 2026-12-26 17:55 会话：60 次 echo 占位 0 次真实调用，doom_loop/churn/低产出三层守卫全失效
        id = 'placeholder-round-fuse'; needle = 'is_placeholder_round'; minFiles = 3
        note = 'heuristics 定义 + run_loop 推理进展堵漏 + step_decide 连续占位熔断；缺任一处占位循环重新畅通（needle 不带括号：run_loop 函数引用与 heuristics 函数指针不带调用括号）'
    },
    @{
        id = 'placeholder-command-family'; needle = 'is_placeholder_command'; minFiles = 1
        minHits = 3
        note = 'heuristics 内定义 + command_family 聚合 + is_placeholder_round 判定（函数指针不带括号）；缺则 echo 变体各算新目标，churn 永不聚合'
    },
    @{
        id = 'placeholder-fuse-feedback'; needle = 'build_placeholder_fuse_feedback('; minFiles = 2
        note = 'heuristics 定义 + step_decide 熔断回执；回执必须点名宣称工具并附延迟工具参数说明，否则模型只能继续猜'
    },
    @{
        id = 'noop-subagent-reject'; needle = 'is_noop_prompt_text'; minFiles = 2
        note = 'heuristics 定义 + tool_execution 占位子代理整批拒绝/混批剔除（函数指针不带括号）；缺则 prompt=noop 的任务被真实派发空烧子代理推理'
    },
    @{
        # v1.0.631：任务明确要求落盘、却迟迟没有第一次成功写操作时，必须按墙钟升级，
        # 不能只依赖会被只读成功/todo_write 稀释的轮数计数（2026-12-05 21:26 40 分钟 0 写实证）
        id = 'mutation-stall-guard'; needle = 'mutation_stall_action('; minFiles = 2
        note = 'heuristics 阈值决策 + run_loop 真实调用；缺则首次写操作停滞重新退化成「只提示、不升级」'
    },
    @{
        # R1：摘要「本区间末尾进展」必须只取实质陈述
        id = 'collapse-substantive-progress'; needle = 'is_substantive_progress('; minHits = 3
        note = 'is_substantive_progress 定义 + 折叠分支筛选/回落两处使用；缺则摘要进展退回「我继续复核…」待办句'
    },
    @{
        # P1-3：验证型任务的完成判据必须真实注入系统提示
        id = 'verification-scope-injected'; needle = 'VERIFICATION_SCOPE_SECTION'; minFiles = 2
        note = 'prompt_sections 定义 + step_prompt 按 is_verification_task 注入；缺则验证型任务没有停止判据'
    },
    @{
        # v1.0.640：流式 idle 超时第一次自愈时必须给中性提示，不能只写日志
        # （2026-12-08 会话实证：用户盯着「思考中」6 分 53 秒才等到一条终态黄字）。
        # needle 带 `AgentStreamEvent::System(` 前缀，避免与同文件里的纯函数定义撞车。
        id = 'stream-idle-soft-notice'; needle = 'AgentStreamEvent::System(idle_timeout_soft_notice('; minFiles = 1
        note = 'collect_stream 首次 idle 超时必须以 System（灰色信息框）告知「还在等、最多再等多久」；删掉就退回全程静默'
    },
    @{
        # P0 离线 A/B：ScriptedProvider 不读 ChatRequest，提示词/Skills 改动在离线
        # 评估里不可观测；唯一能翻转结果的拦截面是 PreToolUse，所以 runner 必须在
        # agent.run 之前真实装配变体。定义与调用同在 runner.rs，按命中行数计。
        id = 'eval-harness-variant-wired'; needle = 'apply_harness_variant'; minHits = 2
        note = 'case.rs 定义 HarnessVariant + runner.rs 定义并调用装配函数；删掉调用等于变体只存在于数据结构，开/关 harness 跑出同一结果'
    },
    @{
        # 仓库内被跟踪的 harness 包必须显式加载：普通插件发现只扫 .sinocode/.claude
        # （均在 .gitignore 内），不显式走 PluginCompatLayer 则该包永远不生效。
        id = 'eval-harness-package-load'; needle = 'PluginCompatLayer::new(dir.clone())'; minFiles = 1
        note = 'HarnessVariant.package_dir 必须经 PluginCompatLayer 显式加载被跟踪插件包；退回自动发现会让 plugins/harness 的 hooks/skills 静默不生效'
    },
    @{
        # P1 验收器：定义与 goal_gate_check 的调用点必须在同一文件（goal_gate.rs）。
        # 删掉调用 = AcceptanceSpec 只存在于数据结构，验收永远不会执行。
        id = 'goal-gate-acceptance-run'; needle = 'run_acceptance'; minHits = 2
        note = 'AcceptanceSpec 必须在 Goal Gate 收尾路径被真实调用；只定义不调用等于验收器未接线'
    },
    @{
        # 供给方：core 定义公开 setter + evals runner 在 run 之前注入 case.acceptance。
        id = 'goal-gate-acceptance-supply'; needle = 'set_acceptance_spec'; minFiles = 2
        note = '宿主 API（construct.rs）与离线评估 runner 必须都能注入验收判据；少一处则对应入口的验收静默失效'
    },
    @{
        # 2026-12-19：强总结门控与规则 7.8 必须共用「总结已逐项点名未完成项」豁免。
        # 定义在 task_completion.rs，调用在 goal_gate.rs 两处；漏接任一处 = 对应收尾
        # 路径继续把已说明的未完成项当「todo 未清零」，模型被迫再跑一轮重写清单 + 重发总结。
        id = 'goal-gate-named-todos-exemption'; needle = 'summary_accounts_for_unfinished_todos'; minHits = 3
        note = 'Goal Gate 强总结检查与规则 7.8 必须共用同一豁免判定（定义 + 两处调用）；漏一处会重复总结'
    },
    @{
        # 多生态技能在线安装（2026-12-11）：聊天 /plugin install 与设置页市场安装
        # 必须共用同一落盘 + 热加载 impl；删掉 slash.rs 调用点 = 聊天安装退回「只开面板」
        id = 'chat-plugin-install-marketplace'; needle = 'install_skill_from_marketplace_impl('; minFiles = 2
        note = 'marketplace.rs 命令 wrapper + slash.rs /plugin install 两处都须调市场安装 impl；少一处则该入口安装后不热加载'
    },
    @{
        id = 'chat-plugin-install-git'; needle = 'install_skill_from_git_impl('; minFiles = 2
        note = 'marketplace.rs 命令 wrapper + slash.rs /plugin install <git URL> 共用 Git 安装 impl'
    },
    @{
        # 扁平 .md（Pi/DSH）安装归一化：定义 + 两条安装分支调用都在 marketplace.rs，按命中计
        id = 'flat-skill-materialize'; needle = 'materialize_flat_skill('; minHits = 2
        note = '扁平技能须归一化为 <name>/SKILL.md 再走统一 place/校验/回滚；只定义不调用 = Pi/DSH 扁平技能装不上'
    },
    @{
        # 多生态目录发现：compat.rs 扁平加载判定须覆盖 Dsh/Agents/Pi（Codex 目录式另走 load_plugins_from_dir）
        id = 'ecosystem-skill-discovery'; needle = 'DotDir::Dsh | DotDir::Agents | DotDir::Pi'; minFiles = 1
        note = 'compat.rs flat_ok 判定漏掉新生态 = 对应生态扁平 .md 技能不被发现'
    },
    @{
        # 聊天安装后通知前端刷新：slash.rs 发 refresh-plugins，ChatPanel.tsx 桥接为 window plugins-changed
        id = 'chat-plugin-refresh-bridge'; needle = 'refresh-plugins'; minFiles = 1
        note = 'slash.rs 安装成功须发 refresh-plugins；删掉则聊天装完插件面板不刷新（前端 ChatPanel 桥接另由 typecheck/test 守）'
    },
    @{
        # LSP 导航（#14）：执行器分派 + 延迟池注册 + 三个 create_executor 入口注入配置。
        # 删掉分派 = 工具在延迟池里可发现但调用必失败；删掉注入 = 配置永不生效。
        id = 'lsp-tool-dispatch'; needle = 'crate::lsp::execute_lsp('; minFiles = 1
        note = 'format_helpers.rs 必须把 lsp 工具分派到 lsp::execute_lsp；只定义不调用 = 调用必失败'
    },
    @{
        id = 'lsp-tool-registry'; needle = 'self.register_lsp_tool()'; minHits = 1
        note = 'register_builtin_tools 必须调用 register_lsp_tool，否则 lsp 不进延迟池、模型不可见'
    },
    @{
        id = 'lsp-config-wiring'; needle = 'lsp: lsp_config.clone()'; minFiles = 3
        note = 'CLI 三条 create_executor 路径（runtime/provider_factory/headless）都须把 [lsp] 注入 ToolContext'
    },
    @{
        id = 'lsp-config-wiring-host'; needle = 'lsp: config.lsp.clone()'; minFiles = 2
        note = 'server 与 GUI state 都须注入 [lsp]，否则对应入口 lsp 工具永远 LSP_UNAVAILABLE'
    },
    @{
        id = 'gui-window-working-root'; needle = 'window_working_root('; minFiles = 2
        note = 'GUI 工作根必须由本窗口 state.project_root 派生（state.rs 定义 + send_message / get_project_root 调用）；退回 config.general.project_root 会让另一个窗口打开项目时本窗口根漂移（2026-12-18 事故）'
    },
    @{
        id = 'tui-clipboard-open'; needle = 'get_clipboard_string()'; minHits = 1
        note = 'TUI Ctrl+V 必须用会先 OpenClipboard 的 get_clipboard_string；直接 formats::Unicode.read_clipboard 只 GetClipboardData，必然 1418「线程没有打开的剪贴板」'
    },
    @{
        id = 'repl-paste-aware-enter'; needle = 'PasteAwareEnter::new'; minHits = 1
        note = 'Windows REPL 必须把 Enter 绑到 PasteAwareEnter；删掉绑定 = 粘贴文本里的换行逐行提交'
    },
    @{
        id = 'subagent-manager-router'; needle = 'SubagentManager::with_router('; minFiles = 5
        note = '五处生产装配点（TUI/REPL setup/batch status/GUI state/fork worker）都必须 with_router 携带路由器；退回 new() = 子代理推理丢路由/前缀剥离/failover（2026-12-25 审计 A）'
    },
    @{
        id = 'subagent-fork-project-root-env'; needle = '.env("SINOCODE_PROJECT_ROOT"'; minHits = 1
        note = 'fork 派生 worker 必须把父 executor 工作目录经环境变量传给子进程；缺它 worker 会退回进程 cwd（2026-12-25 审计 B2）'
    },
    @{
        id = 'subagent-worker-project-root-resolve'; needle = 'crate::absolutize_project_dir(&crate::resolve_project_dir('; minHits = 1
        note = 'fork worker 项目根必须走主入口同款 resolve+absolutize（SINOCODE_PROJECT_ROOT > cwd）；退回 config.general.project_root 会跑去 GUI 上次打开的项目（2026-12-25 审计 B1）'
    },
    @{
        id = 'server-permission-rules-loading'; needle = 'load_server_permission_rules('; minHits = 3
        note = 'server 权限规则加载函数须同时被启动装配与热重载调用（定义+两处调用）；退回 Default::default() = CLI /permissions 与项目 settings.json 对 server 全部失效（2026-12-25 审计 C3/C4）'
    },
    @{
        id = 'gui-rewind-truncate-clean'; needle = 'rewind_truncate_len(&checkpoint.conversation_snapshot, &data.messages'; minHits = 2
        note = 'GUI 轮次回退与检查点回退两处生产调用必须走同一清洗计数；退回「快照非 system 计数-1」会被 fewshot/续跑护栏注入虚增，本轮用户消息删不掉（2026-12-26 审计 A）'
    },
    @{
        id = 'tui-clipboard-image'; needle = 'read_clipboard_image'; minHits = 3
        note = 'TUI Ctrl+V 必须先读剪贴板图片（Windows/非 Windows 两处定义 + paste_from_clipboard 调用）；删掉调用 = 粘贴图片退化成乱码文本（2026-12-26 DSH/Pi 对标 B）'
    },
    @{
        id = 'initial-images-wiring'; needle = '.set_initial_images('; minFiles = 2
        note = 'REPL run.rs 与 TUI engine_adapter.rs 两条推理路径都须把 @image: 解析出的图片注入 AgentLoop；删掉任一处 = 该入口图片静默丢失（2026-12-26 对标 B）'
    },
    @{
        id = 'image-reference-extract'; needle = 'extract_image_references('; minFiles = 2
        note = 'TUI submit_message 与 REPL run 都必须经 extract_image_references 解析 @image: 引用；TUI 不接 = 图片路径当纯文本发给模型（2026-12-26 对标 B）'
    },
    @{
        id = 'image-support-gate'; needle = '.supports_images('; minFiles = 2
        note = 'TUI 与 REPL 发送图片前都必须查 router.supports_images；删掉门控 = 纯文本模型收到多模态消息报 provider 400（2026-12-26 对标 B）'
    },
    @{
        # v1.0.693：自动创建的目标必须有持续展示位。发布点缺任一处 = 对应
        # 路径的目标快照静默丢失（GUI/TUI/REPL 展示位空转）。
        id = 'goal-updated-emit'; needle = '.emit_goal_updated()'; minFiles = 3
        note = 'GoalUpdated 发布点：goal_tools（create/update/clear）+ goal_gate（judge 结论）+ run_loop（run_turn 入口跨轮恢复后）；缺任一路径该来源的目标不再进展示位'
    },
    @{
        # needle 带 self. 前缀：裸函数名会命中 tui.rs / goal_evaluator.rs 的
        # 注释与 construct.rs 定义，删掉真实调用点仍能假通过
        id = 'goal-condition-restore'; needle = '.ensure_goal_state_restored()'; minFiles = 2
        note = '跨轮目标恢复：goal_tools 入口 + run_turn 入口两处调用（2026-12-28 批1 起统一走 ensure_goal_state_restored：宿主快照优先 + 历史折叠）；删 run_turn 调用点 = GUI/TUI 重建引擎后 Goal Gate 与展示位都看不到上一轮目标（session_202611292108397500000 回归）'
    },
    @{
        # 泛用 `AgentStreamEvent::GoalUpdated` 会命中 lib.rs 内嵌测试样例与
        # core 定义，按宿主拆成精确 needle，任一前端断链都能被单独检出
        id = 'goal-updated-tui-pump'; needle = 'tx.send(AppEvent::GoalUpdated'; minFiles = 1
        note = 'TUI 事件泵必须转发 GoalUpdated 进 App 快照；删掉 = /tasks 目标行与状态栏 🎯 永不更新'
    },
    @{
        id = 'goal-updated-repl-arms'; needle = 'events.goal = condition'; minHits = 2
        note = 'REPL 两条事件消费臂（流式 + 排空）都要回灌目标快照；缺一路该路径轮末总结的目标进度段消失'
    },
    @{
        id = 'goal-updated-gui-serialize'; needle = '"type": "goal_updated"'; minFiles = 1
        note = 'GUI 唯一权威序列化出口必须映射 goal_updated；删掉 = 前端实时/重放都收不到目标事件'
    },
    @{
        id = 'goal-updated-gui-state-writeback'; needle = 'if let AgentStreamEvent::GoalUpdated { condition, .. } = &event'; minHits = 2
        note = 'GUI 主事件循环与排空循环都必须把 GoalUpdated 回写 state.goal_condition；缺一路 /goal status 与下一轮注入看不到模型创建的目标'
    },
    @{
        id = 'goal-tui-host-inject'; needle = 'agent.set_restored_goal_snapshot(goal)'; minFiles = 2
        note = 'TUI engine_adapter 与 GUI chat.rs 都必须把宿主目标快照注入下一轮引擎（保留 id/revision/续轮数）；删掉 = 用户注册的目标只在本地快照里，Goal Gate 从未收到'
    },
    @{
        id = 'goal-tui-command'; needle = 'self.cmd_goal('; minFiles = 1
        note = 'TUI /goal 必须在目录分发前拦截为本地命令（set/clear/status）；删掉 = /goal 文本被当 Prompt 发给模型'
    },
    @{
        id = 'goal-host-action-entry'; needle = 'apply_host_goal_action('; minFiles = 2
        note = 'REPL /goal pause|resume|edit 必须走 core 权威入口（Host 可解除持久暂停）；缺调用 = 命令只是本地文案'
    },
    @{
        id = 'goal-host-snapshot-action'; needle = 'apply_host_action_to_snapshot('; minFiles = 2
        note = 'TUI 与 GUI /goal 生命周期动作必须走 core 共享折叠（快照态无常驻引擎）；本地手改相位会与执行语义漂移'
    },
    @{
        # 2026-12-28 DSH 对标批1：live 执行与历史重放必须共用同一折叠语义，
        # 否则 GUI 每轮重建后相位/revision 与执行路径漂移
        id = 'goal-lifecycle-shared-fold'; needle = 'apply_goal_operation('; minFiles = 2
        note = 'goal 生命周期折叠：goal_lifecycle 纯函数 + goal_tools live 分派 + construct 历史重放（fold_goal_operations 内部调用）；缺任一路径 = 执行与恢复语义分叉'
    },
    @{
        id = 'goal-lifecycle-replay-wired'; needle = 'goal_operations_from_messages('; minFiles = 2
        note = '历史重放必须经 goal_lifecycle 提取操作序列（construct.rs 恢复调用点）；删掉 = 生命周期动作不随会话恢复'
    },
    @{
        id = 'goal-subagent-clear-rejection'; needle = '目标工具仅主代理可用'; minFiles = 1
        note = 'executor 层 goal 工具必须给明确「仅主代理」拒绝；退回「尚未实现」误导报错会让子代理反复重试'
    },
    @{
        # 2026-12-28 DSH 对标批4：goal-round driver 的决策纯函数必须被
        # run_turn 外层真实调用；只留定义 = auto_continue 仍是摆设
        id = 'goal-round-driver-wired'; needle = 'plan_goal_round('; minFiles = 2
        note = 'goal 续轮决策：goal_lifecycle 纯函数 + run_loop 外层 driver 调用；删调用 = 目标达成前不再自动续轮'
    },
    @{
        id = 'goal-round-authority-prefix'; needle = 'GOAL_ROUND_MESSAGE_PREFIX'; minFiles = 2
        note = '续轮消息前缀契约：goal_lifecycle 定义 + run_loop 注入/让路守卫引用；改前缀 = 权威判定与让路守卫同时失效'
    },
    @{
        id = 'goal-state-persist'; needle = 'SessionGoalState::from_runtime('; minFiles = 7
        note = '显式目标状态（Active/Cleared 墓碑）必须随会话落盘：core Session + REPL + TUI 两处 + GUI 聊天增量/周期快照 + Server 聊天收尾；删任一路 = 清除后的目标重启复活或活动目标丢失'
    },
    @{
        id = 'goal-state-restore'; needle = 'SessionGoalState::from_session('; minFiles = 7
        note = '会话恢复必须读显式目标状态（旧会话回退事件流）：core Session + CLI 启动/REPL/TUI + GUI resume/switch + Server 聊天加载；删任一路 = 跨端恢复丢失或旧目标复活'
    },
    @{
        id = 'goal-tombstone-clear-wired'; needle = 'clear_goal_condition()'; minFiles = 9
        note = '清除墓碑必须在 core 定义/工具/会话、CLI 启动/命令/引擎重建、GUI 命令与 Server 加载全部接线；缺任一路 = 旧 create_goal 历史在重建后复活已清除目标'
    },
    @{
        # 2026-12-28 DSH 对标批5：@session 引用展开（run_loop 与 run_single
        # 经 expand_references_in_text 自动覆盖，此处锁 session 分支本体）
        id = 'session-reference-expand'; needle = 'expand_session_with_store('; minHits = 2
        note = '@session 引用：expand_session 委托 + with_store 实现（含前缀匹配/预算/untrusted 包装）；删掉 = @session 退回未识别文本'
    },
    @{
        id = 'job-persistence-app-entry'; needle = 'enable_job_persistence()'; minFiles = 4
        note = '作业持久化必须由全部应用入口开启（CLI runtime/headless + server + GUI state）；缺任一入口该形态重启后 job_list 又变空'
    },
    @{
        id = 'job-persistence-record-launch'; needle = 'self.record_job_metadata('; minHits = 2
        note = '两条后台启动路径（spawn_background_process + register_converted_to_background）都要登记元数据；漏一条该类作业重启后不可追溯'
    },
    @{
        id = 'job-persistence-terminal-writeback'; needle = 'self.record_job_finished('; minHits = 4
        note = '终态回写四路：check/list 轮询发现结束 + kill 已结束分支 + kill 成功终止；漏任一路重启后已终态作业被误标 missing'
    },
    @{
        id = 'job-history-output-fallback'; needle = 'historical_job_output('; minHits = 2
        note = 'job_output 活表查不到必须回退历史日志（定义 + execute_job_output 调用）；删掉 = 重启后 bg-<id>.log 有日志却读不到'
    }
)

$productionFiles = @($sourceFiles | Where-Object {
        $_ -notmatch '/tests?/' -and $_ -notmatch '(^|/)(tests?|[^/]*_tests|[^/]*_test)\.rs$'
    })

$contractFailures = [System.Collections.Generic.List[string]]::new()
foreach ($contract in $contracts) {
    $needle = $contract.needle
    $hits = 0
    $hitFiles = @($productionFiles | Where-Object {
            $fileHit = $false
            foreach ($line in $fileLines[$_]) {
                if ($line.Contains($needle)) { $hits++; $fileHit = $true }
            }
            $fileHit
        })
    # minHits：同一文件内的多处调用点（例如两条落盘路径都在 session_store/mod.rs），
    # 按文件计数的 minFiles 无法表达「两处都要有」；显式声明时按命中行数计。
    $byHits = $contract.ContainsKey('minHits')
    $required = if ($byHits) { $contract.minHits } else { $contract.minFiles }
    $actual = if ($byHits) { $hits } else { $hitFiles.Count }
    if ($actual -lt $required) {
        $unit = if ($byHits) { '处命中' } else { '个生产文件含' }
        $contractFailures.Add(
            "  - $($contract.id): 期望 >= $required $unit '$needle'，实测 $actual。$($contract.note)"
        )
    }
}

Write-Output "接线契约：$($contracts.Count) 条，失败 $($contractFailures.Count) 条。"
if ($contractFailures.Count -gt 0) {
    Write-Output ("接线契约未通过（关键能力的生产调用点缺失）：`n" + ($contractFailures -join "`n"))
    exit 1
}

# ── 发布链契约（非 Rust 文件）────────────────────────────────────────────
# `sino` 短命令要真的到达用户手里，必须同时存在于：Cargo bin 目标、发布 zip
# 打包脚本、备用打包脚本、自动更新落位逻辑。这些文件不是 .rs，不进上面的
# 零引用扫描；单独按「文件 + needle」断言，防止重构打包链时静默丢掉别名
# （用户症状：`sino` 命令从新装/更新后消失）。
$fileContracts = @(
    @{
        id = 'cli-sino-target'; path = 'crates/sinocode-cli/Cargo.toml'; needle = 'path = "src/bin/sino.rs"'
        note = 'Cargo 必须保留 sino bin 目标'
    },
    @{
        # 2026-12-22 起本地 publish.ps1 不再打包，发行包由 release.yml 的 Windows
        # job 打 zip；`sino` 短命令别名必须随包分发，改打包链时不得丢掉。
        id = 'cli-sino-release-zip'; path = '.github/workflows/release.yml'; needle = 'sinocode.exe sino.exe'
        note = 'GitHub release.yml 的 Windows CLI zip 必须同时打入 sinocode.exe 与 sino.exe（本地 publish 不再产包）'
    },
    @{
        id = 'cli-sino-pack-zip'; path = 'scripts/pack_cli_zip.py'; needle = 'find_artifact("sino.exe")'
        note = '备用 CLI 打包脚本必须包含 sino.exe'
    },
    @{
        id = 'cli-sino-auto-update'; path = 'crates/sinocode-cli/src/updater.rs'; needle = 'staged_sino.is_file()'
        note = '自动更新必须把升级包内的 sino.exe 落位（老用户升级后也能获得短命令）'
    },
    @{
        id = 'persistence-schema-manifest'; path = 'docs/persistence-schema.json'; needle = '"entries"'
        note = '持久化格式指纹清单必须存在且含 entries（删清单等于拆掉 #15 门禁）'
    },
    @{
        id = 'persistence-fingerprint-test'; path = 'crates/sinocode-core/tests/persistence_fingerprint.rs'; needle = 'persistence-schema.json'
        note = '指纹测试必须真正读取清单比对，不得退化为不读清单的自证测试'
    },
    @{
        id = 'publish-watch-actions'; path = 'scripts/publish.ps1'; needle = "watch-release.ps1') -Tag $tag"
        note = '发布后 Actions 跟踪必须真实接线到 watch-release.ps1（构建失败要能即时发现，而不是等人工开 GitHub）'
    },
    @{
        id = 'publish-repo-size-gate'; path = 'scripts/publish.ps1'; needle = 'clean-build-cache.ps1'') -Guard -LimitGB $MaxRepoSizeGB'
        note = '发布必须执行仓库体积闸门清理（≤80GB 硬约束，2026-12-27 维护者要求）；2026-12-22 发行源迁移时闸门曾被静默断线、仓库堆到 376GB'
    },
    @{
        id = 'publish-repo-size-recheck'; path = 'scripts/publish.ps1'; needle = 'clean-build-cache.ps1'') -MeasureOnly -LimitGB $MaxRepoSizeGB'
        note = '清理后必须复核体积达标（-Guard 清完仍超标时 exit 0，不复核会把超标仓库放过去发布）'
    },
    @{
        id = 'clean-cache-target-root-autodiscover'; path = 'scripts/clean-build-cache.ps1'; needle = "Name -like 'target*'"
        note = '清理脚本必须自动发现仓库根下全部 target* 目录（硬编码清单曾漏掉 target-linux-wsl 94.9GB，导致闸门清完仍超标）'
    },
    @{
        id = 'watch-release-failure-report'; path = 'scripts/watch-release.ps1'; needle = 'Show-FailedJobs -RunId'
        note = 'watch-release.ps1 必须在 run 失败时拉取失败 job/step 明细（只回读 release 会把构建失败误判为「还在进行」）'
    },
    @{
        id = 'gui-injected-message-filter'; path = 'gui/src/utils/chatTransformers.ts'; needle = 'isAgentInjectedMessage(m)'
        note = '无事件流会话恢复（displayItemsFromMessages）与时间戳回填（backfillOriginalTimestamps）都必须过滤引擎注入 user 消息，否则注入消息渲染成用户气泡且回退轮次错位（2026-12-26 审计 B）'
    },
    @{
        id = 'gui-goal-live-snapshot'; path = 'gui/src/hooks/useAgent.ts'; needle = 'snapshotFromGoalEvent(streamEvent)'
        note = 'GUI 实时 goal_updated 必须归一成目标快照；删掉 = 模型创建的目标不进任务进度卡'
    },
    @{
        id = 'gui-goal-restore'; path = 'gui/src/components/ChatPanel.tsx'; needle = 'snapshotFromGoalEvent(lastGoalUpdated)'
        note = 'GUI 会话恢复必须取事件流最后一条 goal_updated 重建目标展示；删掉 = 重开会话目标行消失'
    },
    @{
        id = 'gui-goal-row'; path = 'gui/src/components/chat/task-progress.tsx'; needle = 'task-goal-row'
        note = '目标行固定在 TODO 列表最下一行（分隔线隔开），criteria 达成态悬停展开（用户明确要求）；删掉 = 自动目标又无展示位'
    },
    @{
        id = 'tui-goal-overlay-row'; path = 'crates/sinocode-cli/src/tui/render.rs'; needle = 'goal_rows'
        note = 'TUI /tasks 弹窗底部目标区（分隔线 + 🎯 目标行 + criteria 常显）；删掉 = TUI 目标只在状态栏截断展示'
    }
)
$fileContractFailures = [System.Collections.Generic.List[string]]::new()
foreach ($c in $fileContracts) {
    if (-not (Test-Path -LiteralPath $c.path)) {
        $fileContractFailures.Add("  - $($c.id): 文件不存在 $($c.path)")
        continue
    }
    $text = Get-Content -LiteralPath $c.path -Raw
    if (-not $text.Contains($c.needle)) {
        $fileContractFailures.Add("  - $($c.id): $($c.path) 缺少 '$($c.needle)'。$($c.note)")
    }
}
Write-Output "发布链契约：$($fileContracts.Count) 条，失败 $($fileContractFailures.Count) 条。"
if ($fileContractFailures.Count -gt 0) {
    Write-Output ("发布链契约未通过：`n" + ($fileContractFailures -join "`n"))
    exit 1
}

if ($UpdateBaseline) {
    $current | ConvertTo-Json -Depth 3 | Set-Content -LiteralPath $BaselinePath -Encoding utf8
    Write-Output "已更新基线：$BaselinePath（$($current.Count) 项）"
    foreach ($item in $current) { Write-Output "  $item" }
    exit 0
}

if (-not (Test-Path -LiteralPath $BaselinePath)) {
    throw "缺少基线文件 $BaselinePath；先运行 -UpdateBaseline 生成。"
}

$baselineRaw = Get-Content -LiteralPath $BaselinePath -Raw | ConvertFrom-Json
$baseline = @($baselineRaw | ForEach-Object { $_ } | Sort-Object -Unique)

$added = @($current | Where-Object { $baseline -notcontains $_ })
$fixed = @($baseline | Where-Object { $current -notcontains $_ })

Write-Output "扫描 $($sourceFiles.Count) 个 Rust 源文件，当前零引用模块 $($current.Count) 项，基线 $($baseline.Count) 项。"
if ($fixed.Count -gt 0) {
    Write-Output "已接线/已删除（可从基线移除）："
    foreach ($item in $fixed) { Write-Output "  - $item" }
}

if ($added.Count -gt 0) {
    Write-Output @"

门禁失败：新增 $($added.Count) 个「零引用模块候选」（实现未接线，或需人工登记）：
$(($added | ForEach-Object { "  - $_" }) -join "`n")

注意：纯文本扫描有误判可能，必须人工核实再下结论。处理顺序：
  1. 先确认是否真的没有生产调用点（grep 实际调用，不要只看 `pub use` 或注释）；
  2. 若确属「实现未接线」：在真实装配点接线并补一条证明调用发生的测试；
  3. 若确属假阳性或有意暂存：在模块文件头写明状态与原因，再运行
     `pwsh ./scripts/check-wiring.ps1 -UpdateBaseline` 显式登记进台账并 review diff；
  4. 禁止用空调用、假调用、仅供测试调用，或在注释里写 `X::` 的方式"骗过"检查。
"@
    exit 1
}

Write-Output '门禁通过：接线契约全部满足；无新增零引用模块。'
exit 0
