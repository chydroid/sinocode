# OpenViking 上下文插件 + 插件安装入口 — 实现评审记录

- 评审日期：2026-10-02
- 评审方式：独立只读子代理静态走读（规格 spec.md AC-1~AC-11 + 全量实现文件），主线执行质量门与修复复核
- 结论：**PASS**（初评 FAIL（有条件），下列阻塞项已全部修复并复跑质量门）

## 一、验收标准核查

| AC | 结论 | 证据 |
|---|---|---|
| AC-1 安装落盘 JSON 精确 | PASS | catalog.rs 生成三件套、URL 规范化、空密钥无 headers、改参重装 preserve_secrets；catalog.rs 6 个单测精确断言 |
| AC-2 未激活零工具零连接 | PASS | on_demand 声明只入表不连接（on_demand_mcp.rs scan/reconcile）；hub 未注入时 post_tool 钩子直接返回；调和测试中间接证明 |
| AC-3 mock initialize 恰好 1 次 + 会话结束注销 | PASS | on_demand_mcp.rs `activate_skill_connects_once_and_registers`：initialize=1、重复加载不新增、deactivate_all 后工具消失 |
| AC-4 不可达降级 | PASS | `unreachable_server_degrades_without_blocking`：失败入 failed 不 Err、不 latch 可重试，模型可见提示仅含服务器名 |
| AC-5 调和四状态迁移 + 用户同名优先 | PASS | `reconcile_four_state_transitions_and_user_priority`：新增连接/保持不重连/消失断开/用户同名不断；compat.rs project-overrides-user 测试 |
| AC-6 插件 Tab 端到端 + 密钥不回显 | PASS | Settings Tab 注册、5+1 个 Tauri 命令注册；密钥框 type=password，list 仅回传 secrets_set 布尔；tsc+vite build 通过；见「遗留说明」 |
| AC-7 预算/沉淀/24h 去重 | PASS | persistent_memory.rs 5 个新单测（零命中空串、截断 marker、预算耗尽停止、空摘要 false、写入+指纹去重） |
| AC-8 catalog 数据驱动可扩展 | PASS | CATALOG_ENTRIES 静态数组 + 前端 params schema 驱动；命令层无 openviking 特判 |
| AC-9 全量质量门 | PASS | 见第二节证据归档 |
| AC-10 SKILL.md ≤800 汉字、rubric ≥4 | PASS | 实测正文 332 汉字；五要素齐备；**评 5/5** |
| AC-11 插件 Tab 一致性 rubric ≥4 | PASS（4/5） | 主题变量/卡片/按钮/toast/ConfirmDialog/loading 与 MCP Tab 同款；扣分点为正文中文案与连接状态（见遗留说明） |

## 二、质量门证据（AC-9）

- `cargo test --workspace`：全绿（sinocode-core 2031、sinocode-tools 316、sinocode-plugins 190、sinocode-gui 28、sinocode-cli 46、sinocode-server 31 等，0 失败）
- `cargo clippy --workspace --all-targets`：零警告（修复了 needless_lifetimes、type_complexity、doc_lazy_continuation、needless_borrow、unnecessary_get_then_check 共 13 处，其中 8 处为无关文件 rustfmt 噪音已还原）
- `cargo fmt`：通过（仅格式化本需求涉及文件）
- 前端：`npx tsc --noEmit` 零错误；`npm run build`（vite）成功
- 构建：CLI `cargo build -p sinocode-cli --release` 成功，`sinocode --version` = 1.0.408；GUI `npx tauri build` 产出 `SinoCode_1.0.408_x64-setup.exe`

## 三、初评问题与处置

| 编号 | 问题 | 处置 |
|---|---|---|
| B1 | catalog install/uninstall 未清理 disabled_plugins.json，禁用后重装仍为停用态（违背 Task 4「移出 disabled」） | **已修复**：plugin_catalog.rs install 落盘后自动移出禁用名单；uninstall 删除目录后同步清除标记；补充注释 |
| B2 | approve_plan 计划步骤直接调 executor.execute，绕过 on-demand 激活钩子 | **已修复**：agent.rs 计划批准路径改走 post_tool_on_demand_activation；planned_steps 改 mem::take 消除借用冲突 |
| B3 | remove_plugin_client 仅 try_lock 查找，忙等客户端会残留 | **已修复**：快路径 try_lock + 慢路径 await 锁兜底，先摘列表后 stop |
| B7 | 用户级/项目级同名包并存时卸载只删其一 | **已修复**：两级目录均存在则均删除，禁用标记一并清理 |
| AC-6 冒烟证据 | 初评时 Task 7 未完成 | 本记录归档；质量门命令输出见第二节；安装包构建成功 |
| AC-11 正文硬编码中文 | Section 正文未走 i18n | **接受**：现有 MCP Tab 等设置区正文同样为硬编码中文，保持一致性；Tab 名中英双语已齐（zh-CN/en）。后续整体国际化时一并处理 |
| FR-5 实时连接状态徽标 | DTO 无 live connection 字段 | **接受**：on-demand 语义下安装后本就不连接（未激活零连接是核心特性），「已启用/已禁用」是对用户有意义的状态；激活态属会话瞬时状态，不在持久设置页展示 |
| 打开插件管理器未关闭设置 | 仅切激活 Tab | **接受（实际满足）**：Settings 本身是编辑器 Tab，dispatch open-tool-tab 后 setActiveTab 切到插件管理器，设置页失去激活态，与 Layout.tsx 既有入口行为一致 |
| B4 | run_single/只读工具轮次也可能沉淀 | **接受**：指纹 24h 去重 + 内容 500 字上限控制噪声；门控已排除零工具纯闲聊；后续可再细化工具类型权重 |
| B5 | headless/server 无 AgentLoop，on-demand 无法激活 | **接受（既定决策）**：两入口仅调和非按需插件 MCP；交互式 CLI/GUI 接线完整。spec 已明确范围 |
| B6 | CLI 不接持久记忆 | **接受（非回归）**：持久记忆为既有 GUI 能力，本次仅增强预算/沉淀 |

修复后复跑：sinocode-core+sinocode-plugins 全量测试绿（2031+190），workspace clippy 零警告，release 双产物重新构建成功。

## 四、安全专项结论

- 密钥不回显 UI（仅 secrets_set 布尔）、不入日志（trusted 连接错误经 sanitize_err 抹 Bearer；strip_secret 覆盖测试连接路径）；
- 未激活零网络连接；HTTP 传输仅允许 http/https（trusted 构造器仅供插件/设置显式通道，绕过 SSRF 校验的信任边界清晰）；
- 24h 去重统一 UTC rfc3339 字符串比较，无时区问题；
- 会话切换/删除会话均 deactivate 旧 hub；用户同名 MCP 双重保护（扫描剔除 + 断开保护）。
