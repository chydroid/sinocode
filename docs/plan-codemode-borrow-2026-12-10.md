# Pi codemode 借鉴方案（2026-12-10）

目标：吃透 Pi（`D:\develop\pi\packages\codemode`）的 codemode 设计，把**仍未覆盖的实质差距**
借鉴到本项目 `script` 工具上。本方案先对照现状、核实可行性，再分阶段实施。

## 1. Pi codemode 全貌（源码锚点）

| 能力 | Pi 落点 | 说明 |
|---|---|---|
| 脚本沙箱 | `packages/codemode/src/runtime/{vm,worker,execution}.ts` | QuickJS wasm，async 函数体，top-level await/return；无 Node/fs/网络/定时器 |
| 工具桥接 | `runtime/{host,protocol,remote}.ts` | `tools.<name>(args)`，真实执行、失败 reject Error |
| 标识符容错 | `src/identifier.ts`（12 行）+ `docs/codemode.md:40` | 非法字符→`_`；**与恰好一个工具仅大小写/标点之差的名字直接调用该工具**（`tools.Bash` = `tools.bash`） |
| 工具声明生成 | `src/declarations.ts`（422 行） | JSON Schema → 紧凑 TypeScript 类型：`schemaToType`（const/enum/anyOf/oneOf/allOf/$ref/约束标签/描述注释/maxChars 降级）、`renderToolSignature`、`renderToolSample` |
| 工具检索 | `src/{discovery,ranking}.ts` | BM25 排序 `searchTools`、`describeTool`、`describeNamespace`、`ALL_TOOLS`、`api()` 统一查询 |
| 跨调用存储 | `docs/codemode.md:67-71` | `store/load`，差量提交、仅成功时写入会话事件流（`codemode-store` 条目）、分支隔离 |
| 输出协议 | `docs/codemode.md:15-18` | `text()/image()/console`、`==> text N/M <==`、超限首尾保留+全文落盘 |
| 非 LLM 模型 | `docs/codemode.md:73-246` | `models.classify/generateImages`（decision/image 模型） |
| 资源限制 | `docs/codemode.md:248-254` | 256MB VM、worker 池上限 2、死锁 promise 立即失败、禁嵌套 |

## 2. 本项目现状对照（script 工具，rhai 实现栈）

CHANGELOG 锚点：1.0.423 首次移植（「移植思想，不移植 QuickJS」）、1.0.424 并发化+store 落盘、
§9.54/§9.55（2026-10-24 审计 S1–S8 全部修完）。

| Pi 能力 | 本项目状态 | 锚点 |
|---|---|---|
| 沙箱求值+资源上限 | **等价**（rhai + max_operations/累计额度/硬超时/总预算/看门狗） | `script/engine.rs`、`host.rs` |
| 工具桥接（真实执行、同一审批链） | **等价且更强**（双额度 1MiB、并发分段保序、白名单+子代理隔离） | `script/bridge.rs`、`host.rs::run_pending_calls` |
| 禁嵌套 | **等价**（task-local 调用链深度） | `host.rs:57-97` |
| 多趟数据依赖循环 | **等价**（Pi 用 promise，本项目用多趟重放，停机条件明确） | `host.rs:241-325` |
| store 差量提交+仅成功时写入+项目隔离+落盘 | **等价**（会话级隔离除外，见 §5） | `script/store.rs` |
| 工具检索 search/describe | **已落地**（加权命中打分，口径与 MCP `search_tools` 一致） | `bridge.rs:732-808` |
| 输出封顶首尾保留 | **等价**（全文落盘有意不做，S6 已把假承诺改为如实文案） | `engine.rs::finalize_output` |
| **JSON Schema → 工具声明** | **缺口①**（describe 只回原始 schema，无紧凑声明） | 审计登记：CHANGELOG §9.54 末尾「两项实质差距仍未做」 |
| **近似工具名容错/建议** | **缺口②**（invoke 精确匹配，拒绝文案无建议；主对话路径已有 `format_tool_suggestion` 但脚本路径没复用） | 同上 |
| image()/models/console/exit | 有意不做/延期（见 §5） | — |

**结论**：核心控制流与安全模型已等价或更强；本次只做审计明确登记、至今未做的两项实质差距。
不重复立项已否决/已等价项（项目规则 §6）。

## 3. 缺口①：JSON Schema → 紧凑工具声明（移植 declarations.ts）

### 设计
- 新增 `crates/sinocode-tools/src/script/declarations.rs`，移植 Pi `schemaToType` 核心：
  - `schema_to_type(schema: &Value, max_chars) -> String`：
    - const → JSON 字面量；enum → 字面量联合；anyOf/oneOf → `|`；allOf → `&`；type 数组 → 联合；
    - string/number/integer/boolean/null 直映；array → `Array<T>`/元组/`unknown[]`；
    - object → 属性按名排序、required 决定 `?`、additionalProperties → 索引签名；
      属性描述/约束转 `//` 注释行（有注释多行、无注释单行）；
    - 约束标签：`@integer @minimum @maximum @minLength @maxLength @pattern @format @minItems
      @maxItems @multipleOf @uniqueItems @default @deprecated`；下界取最大/上界取最小；
      draft-04 布尔 exclusiveMinimum/Maximum 折算；anyOf/oneOf 非 null 分支约束合并；
    - 本地 `$ref`（`#`、`#/$defs/...`、`#/definitions/...`）解析：URI 解码 + JSON Pointer
      转义（~1→/、~0→~），环保护 + 32 次展开上限，远端/缺失 → `unknown`；
    - 超 max_chars：先去掉约束标签重渲染，仍超 → `unknown`（Pi 同口径）。
  - `render_tool_signature(name, parameters) -> String`：`name(args: <type>): string;`
    输出恒 `string`——本项目工具无 output schema，脚本经 `tools.result(i)` 读到的就是文本，
    如实渲染（Pi 的 outputSchema 分支不臆造）。
- `tools.describe(name)` 结果**新增** `declaration` 字段（保留 `name/description/parameters`，
  纯增量，不破坏既有脚本与测试）。
- 更新 `host.rs::build_tool` 的 code_desc / usage_guidelines：告知 declaration 字段与
  「输出声明比原始 schema 省 token，优先 sink.text(d.declaration)」。

### 接线（第一原则）
生产调用点：`bridge.rs::describe` → `declarations::render_tool_signature`。
describe 由 `register_api` 注册进 rhai、宿主 `execute_script_inner` 装配 catalog，
是真实生产路径（非 re-export/仅测试）。新 `pub mod declarations` 有真实引用，过零引用棘轮。

## 4. 缺口②：工具名容错解析 + 拒绝时定向建议

### 设计（两层，对齐 Pi 语义）
1. **唯一匹配容错解析**（Pi `docs/codemode.md:40` 的 case/punctuation 规则）：
   - 归一化 = 小写 + 仅保留 ASCII 字母数字（`read-file`/`Read_File`/`read_file` → `readfile`）。
   - `ScriptTools::record` 登记前：精确命中 catalog → 原名；否则归一化后**恰好一个**
     catalog 条目匹配 → 用规范名登记；0 个或多个 → 保留原名（走拒绝+建议）。
   - 在 record 层解析（而非宿主执行层）：同参去重键用规范名，跨写法幂等
     （Pi 的 `tools.Bash` 与 `tools.bash` 是同一个方法）。
   - `tools.describe` 用同一解析（Pi describeTool 接受多种写法）。
   - 无 catalog（未装配）→ 不解析，行为与现状完全一致。
2. **拒绝时复用 `format_tool_suggestion`**（审计点名的既有函数，`executor/args_truncate.rs:1186`）：
   - `host.rs::run_pending_calls` 白名单拒绝分支：候选 = `build_tool_catalog(executor)` 名字
     （懒构造一次），错误文案追加「（你是否想调用: …？）」；无建议时文案不变。
   - 与主对话 InvalidTool 路径同口径（含别名映射 create_file→write_file 等）。

### 安全不变量（逐条核实）
- 解析目标**只能是 catalog 条目**——catalog 由 `is_tool_allowed` 过滤（可见+未隐藏+调用方白名单），
  故不可能解析到隐藏工具/白名单外工具；fail-closed 不变。
- `Script` → 解析为 `script` → 仍被递归防护拒绝（`call.name == SCRIPT_TOOL_NAME` 判定在解析后）。
- catalog 是值快照、解析是纯函数 → 多趟重放确定性不破坏。
- 拒绝文案只**追加**建议，既有断言（contains "不可用"/"递归"）不受影响。

## 5. 有意不做/延期项（如实登记，不重复立项）

| 项 | 理由 |
|---|---|
| store 会话级/分支隔离 | 审计明确「属独立设计项」：需把会话身份带进执行器（GUI 全局单 executor）+ Pi 式 storeWrites 写进会话事件流，触碰 core 持久化与 entry_tree，风险/工作量独立成项（`store.rs:78-81`、CHANGELOG §9.54 S3 剩余边界） |
| models（classify/generateImages） | 技术债表「Virtual Models 需独立立项」；且依赖 decision/image 模型目录，非本次差距 |
| image() 多模态输出 | 需工具结果多模态通道，独立设计 |
| BM25 排序 | 现打分口径**有意**与 MCP `search_tools` 元工具一致（bridge.rs:729-731），改它破坏一致性；非审计登记差距 |
| api()/ALL_TOOLS/describeNamespace | search/describe 已覆盖等价用途（审计确认已落地）；namespace 信息可由 mcp__ 前缀派生 |
| console/exit/选项行/worker 池/死锁检测 | rhai 多趟模型下各有等价物或不适用（sink.text、自然停机、JSON 参数、spawn_blocking、无 promise） |

## 6. 可行性核实（已对照真实代码/测试）

- `ToolCatalogEntry.parameters` 是原始 JSON Schema `Value`（bridge.rs:56-60）→ 声明渲染输入就绪。
- `format_tool_suggestion` 已 `pub` 且经 `executor/mod.rs:906` 重导出 → host.rs 直接
  `crate::executor::format_tool_suggestion` 可用。
- 既有测试不破坏（逐一核对）：
  - `describe_returns_schema_and_unknown_is_empty`（bridge_tests.rs:806）：断言 parameters 字段
    与 unknown 空 map——declaration 纯增量、`does_not_exist` 归一化后无匹配仍空。
  - sample_catalog（file_read/file_write/run_command）归一化后互不相同 → 无歧义误解析。
  - host_tests 白名单用例（legacy/no_such_tool/script）：均无唯一归一化匹配或精确命中，
    拒绝路径不变；文案只追加。
  - 无 catalog 的 invoke 用例：解析跳过，行为不变。
- 依赖方向不变：declarations 只依赖 serde_json，不引入新 crate、不依赖 core。

## 7. 分阶段实施与验证

1. **Phase A**（缺口②）：bridge.rs 解析 + host.rs 建议 + 测试（解析/去重/歧义/无 catalog/
   端到端容错执行/建议文案）。
2. **Phase B**（缺口①）：declarations.rs + describe 增量字段 + 工具描述 + 测试
   （类型渲染全分支 + $ref 环/上限 + maxChars 降级 + describe 集成）。
3. 靶向验证：`cargo check -p sinocode-tools` → `cargo test -p sinocode-tools --lib script`
   → `cargo test -p sinocode-tools` → clippy `-D warnings` → 改动文件 rustfmt。
4. 收尾全量：`pwsh ./scripts/preflight.ps1`（CI 同参 + Linux cfg）、`cargo test --workspace`、
   `pwsh ./scripts/check-wiring.ps1`、`cargo metadata --locked`。
5. 自查：git diff 逐 hunk 复核 + 变异测试（临时改坏解析/渲染，确认新用例真红）。
6. 发布：CHANGELOG 1.0.645 段 + `pwsh scripts/publish.ps1 -Version 1.0.645`（先 -WhatIf）。

## 8. 验收标准

- `tools.invoke("Read_File", …)` 与 `tools.invoke("read_file", …)` 等价且同参去重；
  歧义/未知名字被拒且带定向建议（与主对话同口径）。
- `tools.describe(name).declaration` 输出紧凑 TS 声明；大 schema 按 Pi 口径降级；
  隐藏/白名单外工具不可解析、不可调用（安全不变量有测试钉死）。
- 既有 script 模块测试零回归；零引用棘轮/接线契约通过；发布产物冒烟通过。
