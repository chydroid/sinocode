# OpenViking 上下文插件 + 可扩展插件安装入口 - 实施计划

## Task 1: 内置插件目录模块（catalog）与 OpenViking 包生成器
- **Status**: `completed`
- **Priority**: `high`
- **Depends On**: None
- **Description**:
  - 新增 `crates/sinocode-plugins/src/catalog.rs`：定义 `CatalogParamField{id,label,required,secret,default,placeholder}`、`CatalogEntry{id,name,description,version,homepage,params,generate}`（generate: `&HashMap<String,String> -> Vec<(String相对路径, String内容)>`）、`list_entries()/get_entry(id)`、URL 规范化 helper（去尾 `/`、空路径补 `/mcp`、已含 `/mcp` 不重复追加、仅 http/https）。
  - 实现 openviking 条目：生成 `.claude-plugin/plugin.json`、`mcp/servers.json`（顶层 `x-sinocode-on-demand:true`；api_key 空→无 headers；非空→`Authorization: Bearer`）、`skills/openviking-memory/SKILL.md`（YAML front matter + 精简中文正文 ≤800 汉字，覆盖触发时机/search→read/L0L1L2/remember 沉淀/不可达降级/禁止滥用）。
  - 提供 `install_builtin(entry, params, scope, project_root)`：落盘到 `~/.sinocode/plugins/<id>/`（复用 marketplace.rs 既有安装目录约定，保证含 `.claude-plugin/plugin.json`，原子写文件），返回安装路径；已存在时整体覆盖重生成（改参重装）。
  - lib.rs 导出 catalog 模块。
- **Acceptance Criteria Addressed**: AC-1, AC-8, AC-10
- **Test Requirements**:
  - `rule` TR-1.1: 临时 HOME 下安装 openviking 条目，断言三类文件存在；url 规范化四组用例（尾斜杠、含 /mcp、http://127.0.0.1:1933、非 http scheme 报错）
  - `rule` TR-1.2: api_key 空 → servers.json 无 headers 字段；非空 → Bearer 值精确匹配；JSON 含 `x-sinocode-on-demand:true`
  - `rule` TR-1.3: SKILL.md front matter 可被现有 parse_skill_metadata 解析出 name=openviking-memory；正文汉字计数 ≤800
  - `rubric` TR-1.4: SKILL.md 质量；1-5；锚点同 AC-10；阈值 ≥4；证据：review 评阅
- **Notes**: 密钥写入文件属既定信任边界；安装器不做任何网络请求。

## Task 2: 插件 MCP 声明解析增强（on-demand 标记 + 归属映射）
- **Status**: `completed`
- **Priority**: `high`
- **Depends On**: Task 1
- **Description**:
  - compat.rs：`McpServersFile` 增加 `#[serde(default, rename="x-sinocode-on-demand")] on_demand: bool`（缺省 false，兼容旧包）；加载插件包时把「包名 → (on_demand, mcp_servers map)」带出，新增公开 API（如 runtime `plugin_mcp_servers() -> Vec<PluginMcpDeclaration{pkg,name,on_demand,raw}>`），合并项目级/用户级插件目录与 disabled 过滤（沿用 load_installed_plugins 优先级）。
  - 提供 `skill_package_of(skill_md_path) -> Option<String>`：按路径组件 `plugins/<pkg>/skills/...` 反推包名。
  - raw JSON → `sinocode_tools::mcp::McpTransportConfig` 的解析 helper（复用其 `type` tag 枚举；非法项 warn 跳过）。
- **Acceptance Criteria Addressed**: AC-2, AC-5
- **Test Requirements**:
  - `rule` TR-2.1: 构造两个临时插件包（on-demand http 包 / 普通 stdio 包），API 返回声明数、on_demand 标志、transport 类型正确；disabled 包不出现
  - `rule` TR-2.2: skill_package_of 对 `.../plugins/openviking/skills/openviking-memory/SKILL.md` 返回 Some("openviking")；全局技能路径返回 None
  - `rule` TR-2.3: 非法 transport JSON 被跳过且不影响其他声明
- **Notes**: 不新增连接行为，本任务只产出数据。

## Task 3: Agent 按需激活/懒连接/会话注销链路
- **Status**: `completed`
- **Priority**: `high`
- **Depends On**: Task 2
- **Description**:
  - AgentLoop 增加宿主注入的按需服务器表 `HashMap<pkg, Vec<(server_name, McpTransportConfig)>>`（setter，GUI/CLI/server 构建会话时传入）与「本会话已激活集合」。
  - 在 load_skill 工具执行成功后的 agent 后置处理点：解析 SkillLoadedContent 的 SKILL.md 路径 → skill_package_of → 查表 → 对每个声明：已激活跳过；否则 `McpClient::from_transport_config` + set_server_name + `start()`（tokio timeout 30s）→ list_tools → executor registry `register_mcp_tools` + 推入共享 mcp_clients；成功后加入激活集。
  - 失败：不阻断，向该次工具结果追加固定中性提示（含「OpenViking 服务不可达」与「设置→插件检查 URL/API Key」语义，文案 token 计入测试断言）。
  - 会话重置/切换/项目切换现有清理点：对本会话激活的服务器名 unregister_mcp_tools + client.stop() + 从共享列表移除，清空激活集。
  - SkillLoadedContent 若无 file_path 字段则补字段并贯通 plugins→tools→core。
- **Acceptance Criteria Addressed**: AC-2, AC-3, AC-4
- **Test Requirements**:
  - `rule` TR-3.1: 复用/仿照 mcp.rs 既有 HTTP mock 设施起本地 mock streamable-HTTP MCP；构造含 openviking 按需包的临时插件目录与 AgentLoop；load_skill 后 registry 含 `mcp__openviking__*` 且工具可调用；mock 收到 initialize 恰好 1 次（再激活一次不新增连接）
  - `rule` TR-3.2: 激活前 tools 集合无 `mcp__openviking__*` 且 mock 零连接
  - `rule` TR-3.3: URL 指向不可达端口：load_skill 成功返回正文、结果含不可达提示一次、无错误中断
  - `rule` TR-3.4: 调会话重置路径后 registry 无前缀工具、client stop 被调用（mock 侧连接关闭或 stop mock 断言）
- **Notes**: 若 mcp.rs 现有 HTTP mock 不足以跑 initialize 全流程，则在 sinocode-tools 测试模块补最小 mock（仅 initialize/tools/list 三个 JSON-RPC 响应）。

## Task 4: GUI/宿主 MCP 调和与 catalog Tauri 命令
- **Status**: `completed`
- **Priority**: `high`
- **Depends On**: Task 2, Task 3
- **Description**:
  - lib.rs 新增 `reconcile_plugin_mcp(state)`：从 plugin_runtime 取 PluginMcpDeclaration；用户 mcp_servers.json 同名项优先；非按需声明走与启动期相同的异步连接注册流程（抽出现有 11967-12027 段为可复用 async fn，连接参数支持 McpTransportConfig：stdio 走 McpClient::new，http 走 from_transport_config）；按需声明只写入 AppState 新增的 `on_demand_mcp: RwLock<Vec<...>>` 并在会话构建时注入 AgentLoop。
  - 启动加载插件后调用 reconcile；install/toggle/uninstall_plugin 与 reload_plugin_runtime 后重新调和（先停本插件拥有的客户端再连新的）。
  - 新命令：`plugin_catalog_list`（条目 + 安装/启用状态 + 是否已激活/连接状态）、`plugin_catalog_install{id,params}`（调 catalog::install_builtin + 移出 disabled + reload + reconcile）、`plugin_catalog_uninstall{id}`（停客户端/注销/删目录/reload）、`plugin_catalog_set_enabled{id,enabled}`（复用 disabled_plugins 持久化 + reconcile）、`plugin_catalog_test_connection{url,api_key}`（10s 超时对 `/mcp` 发 MCP initialize；返回 `{ok,message}`，禁止回显 key）。
  - CLI（sinocode-cli）与 sinocode-server 构建 AgentLoop 处同样注入按需服务器表；非按需插件 MCP 启动连接按 CLI 现有 MCP 加载点接入（先定位现状再补线）。
- **Acceptance Criteria Addressed**: AC-5, AC-8, NFR-1, NFR-3
- **Test Requirements**:
  - `rule` TR-4.1: 调和逻辑纯函数/可测部分单测：用户同名优先、on-demand 不进入连接列表、停用/卸载使拥有客户端被列入停止名单（用事件记录 fake 覆盖四状态迁移）
  - `rule` TR-4.2: test_connection 对本地 mock `/mcp` 返回 ok；对不可达地址 10s 内返回结构化 error；error 文案不含 key
  - `rule` TR-4.3: grep/代码核查 CLI 与 server 两入口均调用按需表注入；`cargo check --workspace` 零警告
- **Notes**: GUI MCP 存储结构保持 stdio 不动，插件 HTTP 连接走独立 AppState 通道，避免改 mcp_servers.json schema。

## Task 5: 持久记忆检索预算 + 任务完成自动沉淀
- **Status**: `completed`
- **Priority**: `medium`
- **Depends On**: None
- **Description**:
  - persistent_memory.rs：`inject_context` 增加字符预算（默认 1500，可从 config 读 `memory.recall_budget_chars`），按 rank 装填、单条截断加 `…[截断]`；零命中返回空。
  - agent.rs：任务正常完成收尾处（已有任务摘要生成的位置；先定位摘要变量）在 `memory.auto_capture`（默认 true）开启时，把摘要裁剪为 ≤500 字符写入 MemoryCategory::Decision：标题取摘要首行/前 30 字做指纹（normalize 后 hash），24h 同指纹不重复写；任何失败仅 warn；不新增 LLM 调用。
  - config 结构（config.toml 模板 + GUI config 读取结构）增加 `[memory] auto_capture=true, recall_budget_chars=1500`；set_config 支持两个键。
- **Acceptance Criteria Addressed**: AC-7
- **Test Requirements**:
  - `rule` TR-5.1: 构造 6 条 FTS 命中长条目，budget=200 时输出 ≤200 字符且含截断标记；budget 充足时条目数=5（现状 top-5 不变）
  - `rule` TR-5.2: 模拟完成收尾写入 1 条 decision（≤500 字符、标题指纹字段存在）；连续两次同指纹调用仅 1 条；开关关闭写入 0 条；store 故障路径不 panic
- **Notes**: 自动沉淀只复用现成摘要；若某收尾路径拿不到摘要则跳过，不反向触发摘要生成。

## Task 6: 前端设置「插件」Tab
- **Status**: `completed`
- **Priority**: `high`
- **Depends On**: Task 4, Task 5
- **Description**:
  - Settings.tsx 增加 TabId `plugins`（FiPackage，labelKey `settings.tab.plugins`）；i18n 补全全部文案（至少中英；按现有 i18n 文件结构）。
  - 新建 `PluginSettingsSection.tsx`：
    1. 官方插件区：`plugin_catalog_list` 渲染卡片；未安装→内联参数表单（字段由条目 params schema 驱动，secret 用 password 输入）、「测试连接」（调 catalog_test_connection，成功/失败 toast + 内联状态）、「安装」；已安装→状态徽标（已启用/已停用 + 连接状态）、停用/启用、卸载（ConfirmDialog）、修改参数（重开表单，密钥框留空占位 `••••`，留空提交表示不修改？——约定：修改参数时密钥留空则保留原值，需在 UI 明示）；
    2. 本地持久记忆区：只读路径 + 条目数（可复用现有命令或新增只读命令；若无后端统计命令则用最小新命令 `memory_stats`）、自动沉淀开关（set_config memory.auto_capture）；
    3. 高级安装：本地目录（dialog 选择）+ Git URL 输入 → 既有 install_plugin；「打开完整插件管理器」按钮（通过既有事件/回调打开 PluginManager 浮窗并关闭设置）。
  - 复用现有主题变量、toast、accessibleClick 等规范；isMounted 防护。
- **Acceptance Criteria Addressed**: AC-6, AC-11, NFR-4
- **Test Requirements**:
  - `rule` TR-6.1: `tsc` + vite build 零错误；若前端测试设施便利则补 1 个卡片渲染测试（未安装/已安装两态快照级断言），否则以手工冒烟替代并记录
  - `rule` TR-6.2: 密钥输入框 type=password；已安装状态回显不含明文 key（DOM 断言或手工检查）
  - `rubric` TR-6.3: 与 MCP Tab 一致性；1-5；锚点同 AC-11；阈值 ≥4；证据：review 截图
- **Notes**: 密钥留空保留原值的约定同样落在 catalog_install 后端（params 缺 key 且已存在 servers.json 时保留旧值）——在 Task 4 实现。

## Task 7: 全量验证、版本与发布
- **Status**: `in_progress`
- **Priority**: `high`
- **Depends On**: Task 1-6
- **Description**:
  - `cargo test --workspace`、`cargo clippy --workspace --all-targets`（零警告）、`cargo fmt` 涉及 crate；前端 tsc/vite build；GUI 冒烟：安装→测试连接→（有/无服务器两态）激活技能（可用 mock 或真实云 key 二选一，记录方式）→停用/卸载→高级安装 Git 包；CLI 启动确认插件声明不报错。
  - 版本 1.0.407→1.0.408：根 Cargo.toml 改一处 + scripts/sync-version.ps1；CHANGELOG 顶部条目（插件 Tab、OpenViking 按需插件、记忆预算/自动沉淀、插件 MCP 接线）。
  - release-gitee 全流程：CLI zip + GUI setup、commit/push/tag、Gitee Release 上传。
- **Acceptance Criteria Addressed**: AC-9
- **Test Requirements**:
  - `rule` TR-7.1: 全量测试/clippy/tsc/build 输出归档且全绿
  - `rule` TR-7.2: 四文件版本号一致=1.0.408，Gitee Release 可访问且两附件 HTTP 201
- **Notes**: 冒烟若无 OpenViking 真实服务，至少用本地 mock 跑通激活；不把任何 key 写入仓库。
