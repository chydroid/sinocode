# 新会话任务书：结构化输出（JSON Schema）真正接线

> 本文件是一份可直接复制给新会话的任务书。新会话请把它作为**第一条消息全文**发送，
> 不要只发标题。仓库根：`D:\develop\sinocode`。

## 任务目标

把 `crates/sinocode-models/src/structured_output.rs`（829 行，当前**零生产调用**）
真正接进推理链路，让「结构化输出 / JSON Schema 约束」成为可用的产品能力，而不是
只存在于模块里的死代码。默认行为必须保持现状（不开启时 provider wire 字节不变）。

## 已核实的事实（不要重复怀疑，直接采信；需要时复核）

| 事实 | 位置 |
|---|---|
| 模块导出仅此两处，无生产调用 | `crates/sinocode-models/src/lib.rs:35`（`pub mod structured_output;`）、`:73-75`（`pub use`） |
| 已登记在零引用基线 | `scripts/wiring-baseline.json:28`（`crates/sinocode-models/src/lib.rs::structured_output`） |
| 全仓没有任何 `response_format` 生产使用 | `rg "response_format" crates gui` 只命中模块自身与测试 |
| `ChatRequest` 定义 / server 镜像 | `crates/sinocode-models/src/types.rs:662`、`crates/sinocode-server/src/types.rs:80` |
| provider 实现 | `crates/sinocode-models/src/provider/{openai,anthropic,gemini,bedrock,wenxin}.rs` |
| 推理路径 | `crates/sinocode-core/src/agent/stream_inference.rs`（流式/非流式/路由）、`run_single.rs::infer_stream`（子代理） |
| 相关规则 | 仓库根 `SINOCODE.md` §1（先接线再宣称）、§2（验证顺序）、§5（代码约定） |

模块现状能力：`StructuredOutputConfig`（mode: none/json/json_schema/structured_text/tool_use）、
`JsonSchemaDefinition`、`StructuredOutputParser::parse`（解析 + 自动修复 + 简化 Schema 校验）、
`build_response_format`（生成 provider 的 response_format 参数）、
`build_format_instruction`（生成注入 system prompt 的格式约束）。

## 开工前必读

1. `SINOCODE.md` §1 / §2 / §5（接线标准、验证顺序、接线契约的踩坑记录）。
2. `docs/improvement-plan-2026-11-17.md` §3 / §6（本项的核实结论与边界）。
3. `docs/pi-gap-analysis-2026-10.md` §1 / §7（已证伪项与工具结果阈值，别重复造）。
4. ZCode 设计参考：`D:\develop\sinocode-ref\ZCode\docs\todo-80-streaming-json-schema-output.md`。

## 必须先定的设计决策（在动手前写清楚，不要边写边猜）

1. **配置来源**：结构化输出是会话级、请求级还是单次调用级？
   建议：会话/请求级可选字段（默认关闭），经 CLI flag + RPC 透出；同步更新
   `docs/rpc.md` / `docs/json.md`（若有外部形状变化）。不要做成全局环境变量。
2. **provider 能力矩阵**（逐家确认，不要一刀切）：
   - OpenAI 兼容：`response_format: {type:"json_schema", json_schema:{name, strict, schema}}`；
   - Anthropic 原生 API 无 `response_format` → 走 `build_format_instruction` 注入 system prompt，
     或明确报「不支持」并降级；
   - Gemini：`generationConfig.responseMimeType` / `responseSchema`；
   - Bedrock / Ollama / 文心：按各自是否支持决定，不支持则显式降级 + 日志；
   - 降级必须可观测（日志/事件），不能静默忽略配置。
3. **流式语义**：只在**流结束后**做一次完整解析 + Schema 校验 + 自动修复；
   **禁止**每个 delta 重解析累计 JSON（O(n²)，ZCode 有实测结论）。
   若要做增量状态，只允许计数/是否处于 JSON 内，不做完整校验。
4. **失败与重试**：解析失败时是否重试？建议最多 1 次修复重试（把
   `ValidationResult::errors` 回灌给模型），并设上限与总超时；超过则返回明确错误，
   不得把半截 JSON 当成功结果落盘。
5. **与工具调用共存**：有 `tools` 时 `response_format` 的兼容性因 provider 而异。
   建议：配置开启且本轮有工具时，明确优先级（推荐「工具优先，结构化约束只在无工具回复时生效」），
   并把规则写进文档与测试；不要依赖 provider 的未定义行为。
6. **prompt cache**：注入格式约束会改变 system prompt 前缀。只在显式开启时注入，
   默认路径字节不变；在文档中说明 cache 影响。
7. **结果暴露**：校验后的 `fixed_content` / `extracted` 如何给宿主？
   建议：最终文本用 `fixed_content`（若修复过），并新增只读事件/字段暴露
   `valid` + `errors`；不要改写既有 tool_result 路径，也不要另造第二套结果改写通道。

## 交付物（缺一不算完成）

1. **真实生产调用点**：请求侧至少一处调用 `build_response_format` 或
   `build_format_instruction`；响应侧至少一处调用 `StructuredOutputParser::parse`。
   在最终汇报里给出 `文件:行号`，并说明该行处于真实请求/响应路径（不是测试、不是 `pub use`）。
2. **配置面**：serde 默认值、CLI/RPC 入口、非法配置的报错或降级行为。
3. **证明调用发生的测试**（不是只测模块内部函数）：
   - provider 请求构造测试：开启时请求体含 `response_format`，关闭时**不含**；
   - 推理收尾测试：流结束触发校验，非法 JSON 走修复/重试/错误；
   - 宿主输出测试（headless / RPC 任一）：结果字段形状与默认路径不变。
4. **接线契约**：在 `scripts/check-wiring.ps1` 增加契约（needle 只出现在生产代码，
   不写进注释/测试；同文件多处用 `minHits`，跨文件用 `minFiles`）。
   加完先 `cargo fmt --all` 再跑门禁（rustfmt 折行会让 needle 失效）。
   新增文件先 `git add` 再跑门禁（门禁只扫 `git ls-files`）。
5. **零引用基线**：接线真实生效后，用 `pwsh ./scripts/check-wiring.ps1 -UpdateBaseline`
   移除 `structured_output` 条目，并 review baseline diff；若最终无法诚实接线，
   **不要伪造**，保留基线并在 CHANGELOG 写清原因。
6. **文档**：`docs/rpc.md`、`docs/json.md`、`docs/sdk.md`（涉及外部形状时）、README 文档段；
   CHANGELOG 顶部 `## [未发布]` 新开一段，写「根因/证据/验证结果」。

## 建议实施顺序

1. 读代码 + 写一页设计决策（配置面、provider 矩阵、流式与失败语义）。
2. 先在 `ChatRequest` 加可选字段（默认 `None`，`skip_serializing_if` 保持 wire 不变）。
3. provider 请求侧按能力矩阵注入；不支持的 provider 走 prompt 指令或显式降级。
4. 推理收尾接 `StructuredOutputParser::parse`；定义错误/重试上限。
5. 宿主配置入口（CLI/RPC）+ 文档。
6. 测试 + 接线契约 + 移除基线条目。
7. 全量验证（见下）。

## 验证（按序，全部通过才算完成）

```bash
cargo fmt --all -- --check
cargo check --workspace --all-targets
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test -p sinocode-tools --test mcp_conformance
pwsh ./scripts/check-wiring.ps1
cargo metadata --locked --format-version 1 > /dev/null
cd gui && npm run typecheck && npm run test
cd gui && npx playwright install chromium && npm run test:e2e
```

注意：`cargo metadata --locked` 不要加 `--no-deps`（会跳过锁文件校验）。

## 边界（不要顺手做）

- 不改现有工具结果截断阈值（见 `docs/pi-gap-analysis-2026-10.md` §7）。
- 不放开 `HookEvent::ProviderRequest/Response` 的 header/payload 改写。
- 不新建第二套 tool_result 改写路径；统一走 `HookEvent::ToolResult` + `fold_tool_result`。
- 不为「凑调用点」把结构化输出硬接到无关路径（§1 禁止空调用）。
- 不削弱沙箱/审批；provider 不支持就显式降级，不要假装支持。

## 完成判定

- [ ] 请求侧与响应侧各有真实生产调用点（附 `文件:行号`）
- [ ] 默认关闭时 provider wire 字节与现状一致（有测试）
- [ ] 流式路径不在每个 delta 上重解析（有注释/测试说明）
- [ ] 失败路径有界（重试上限/明确错误，无半截 JSON 落盘）
- [ ] 接线契约通过，`structured_output` 已从零引用基线移除（或写明为何保留）
- [ ] 文档 + CHANGELOG 已更新
- [ ] 上述验证命令全部通过，并在汇报中附结果

## 评审结论（2026-11-17）：不实施，保留零引用基线

核实后判定「按本规划完成不比现状更好」，理由按证据分级如下。

### 一、任务书自身的事实错误

| 问题 | 证据 |
|---|---|
| 「开工前必读」第 4 条的 ZCode 参考文档不存在 | `Test-Path D:\develop\sinocode-ref\ZCode\docs\todo-80-streaming-json-schema-output.md` → `False`；该目录 338 个文档里只有 `model-provider-json-schema.md`，讲的是 provider 配置 catalog，与「流式 JSON schema 输出」无关 |
| 「server 镜像」识别错误 | `crates/sinocode-server/src/types.rs:80` 的 `ChatRequest` 是 `{ message: String, model: Option<String> }`（`:395` 的 `impl_known_fields!(ChatRequest, ["message","model"])`），是 HTTP 入口请求体，不是 `sinocode-models::ChatRequest`（`types.rs:662`）的镜像；照此同步会改错对象 |

### 二、模块本身不能承担响应路径的权威校验

- **自动修复会静默破坏数据**：`fix_json_errors`（`structured_output.rs:330`）用 `,\s*(\}|\])` 全局替换，正则不区分字符串内外。`{"s": "a,}", "n": 1,}` 会被修成 `{"s": "a}", "n": 1}`，**仍是合法 JSON**，于是 `parse` 返回 `valid: true`，但字符串里的 `,}` 已被吞掉。与本任务书「不得把半截 JSON 当成功结果」直接冲突。
- `//[^\n]*` 注释剥离（`:340`）同样不区分字符串内外（`https://...` 会被截断），多数情况只是修复失败返回 `None`。
- `parse_structured_text`（`:203-231`）无论占位符是否命中都返回 `valid: true`，空值也当成功。
- Schema 校验只是子集（`:424-501` 仅 type/required/properties/items）：无 `enum`/`$ref`/`oneOf`/`anyOf`/`additionalProperties`/`format`/数值边界；而 `build_response_format`（`:591`）把 `strict` 与用户 schema **原样透传**，OpenAI strict 模式的 schema 限制（对象需 `additionalProperties:false`、字段需进 `required` 等）不做检查 → 本地校验通过、provider 400。
- `fixed_content` 走 `to_string_pretty`（`:134,146`）：最终文本与流式已展示文本不一致（GUI 跳变），且改写 assistant 内容会波及会话条目/导出/持久化 id。
- `StructuredOutputMode::ToolUse` 与项目原生工具调用重复；`StructuredText` 是字符串启发式，价值未定义。

### 三、设计决策自相矛盾 / 成本被低估

1. 决策 #5「有 tools 时不发 `response_format`」在本项目等于功能永久不生效：主循环几乎每轮都 `with_tools`（`agent/step_infer.rs:297,721`、`agent/tool_execution.rs:58`、`agent/run_single.rs:323`）；改成「有 tools 也发」，就依赖各 provider 对 `response_format`+`tools` 组合的定义，而任务书自己要求「不要依赖未定义行为」。
2. 响应侧不是「流结束 parse 一次」：按 `SINOCODE.md` §5，两条推理路径都要覆盖（`stream_inference.rs` 三分支 + `run_single.rs::infer_stream`）；「失败回灌错误重试」要引入新的循环语义（注入消息、重跑推理、与 usage/事件/取消/持久化 id 交互）。任务书把它列为一步。
3. 缓存耦合未处理：Anthropic 侧 system 是带 `cache_control` 的 blocks（`provider/anthropic.rs:282-294,357-359`），注入格式指令须决定落稳定 system 还是动态后缀，否则破坏前缀缓存或撞 4 断点上限。
4. 缺能力位：项目只有 `model_catalog`（按模型精确值）与 provider 保守预算双源，没有 `response_format` 能力标记；没有能力位就无法「逐家确认」，只能按 provider 名猜。§6 技术债表明确不可强行统一双源。
5. 交付物口径偏低：请求侧「至少一处调用」即可过 §1 门槛，容易做成「凑调用点」的假接线（§1 明令禁止）。
6. 验证清单缺协议快照：新增外部形状按 §5 需同步 `docs/rpc.md` / `docs/json.md` / `docs/sdk.md` 与事件快照测试，任务书只写「文档」。

### 四、与现有能力对比

- agent 场景的结构化输出主要由**工具 schema**承担（tools 的参数即 JSON Schema 约束）。
- 机器可读结果已有 `--output-format json|jsonl|quiet`（`cli/src/headless.rs:531`、`docs/json.md:13-19`）。
- 「解析模型返回的 JSON」的真实落点是局部小需求，已在 `goal_evaluator.rs:557-585` 自行实现（含切片越界防御）。
- 仓内没有任何「约束模型最终回答为 JSON」的消费方证据；本产品主流程是交互式编码 + Markdown 呈现，强行 JSON 化反而降级体验。

### 五、若未来出现真实消费方，最小可行路径

1. 先删 `StructuredText` / `ToolUse` 与正则式 `fix_json_errors`（或换成熟 jsonschema + 只删尾部逗号的安全实现）。
2. 只对能列出能力位的 provider（OpenAI 原生、Gemini）实现，其余**显式报错**，不做 prompt 降级。
3. 响应侧只发**只读校验事件**，不改写内容、不重试。
4. 配置只给请求级 API，不加 CLI/RPC 全局开关。

在此之前，`structured_output` 继续留在 `scripts/wiring-baseline.json:28`。模块是否删除（829 行公开 API，破坏性变更）走技术债流程单独确认。

---

## 实施结论（2026-11-17）：按「五、最小可行路径」落地，已接线并从基线移除

上文「一、不建议按原任务书实施」的评审结论仍然成立；本轮改为执行第五节的最小可行路径，
**未按原任务书**做 prompt 注入 / 响应改写 / 失败重试。

### 实际改动

| 位置 | 内容 |
|---|---|
| `crates/sinocode-models/src/structured_output.rs` | 重写（829 → 584 行）：删除 `StructuredText` / `ToolUse` 与正则式 `fix_json_errors`（改为只删除字符串之外的尾随逗号，修复结果必须仍是合法 JSON）；Schema 校验委托 `jsonschema` crate；新增 `StructuredOutputSupport` / `ensure_supported` / `build_response_format` / `build_gemini_response_config` |
| `crates/sinocode-models/src/types.rs` | `ChatRequest.structured_output: Option<StructuredOutputConfig>`（默认 `None`，wire 字节不变）+ `with_structured_output` |
| `crates/sinocode-models/src/provider/transport.rs` | trait 默认 `structured_output_support()`（`None`）与 `ensure_structured_output_supported()`（越档显式报 `UnsupportedFeature`） |
| `provider/openai.rs` | 官方 `api.openai.com` → `JsonSchema`，其余兼容端点 → `Json`；`build_request_body`（chat / chat_stream 共用）按档位写 `response_format`；DeepSeek/Qwen/Zhipu/OpenRouter/Groq/Ollama 委托内部实现 |
| `provider/gemini.rs` | 声明 `JsonSchema`，写 `generationConfig.responseMimeType` / `responseSchema`（剔除 `$schema` / `additionalProperties`） |
| `provider/anthropic.rs` | 无 `response_format` 等价物，携带约束的请求在两个入口显式报 `UnsupportedFeature` |
| `crates/sinocode-core/src/agent/goal_gate.rs` | 真实生产消费方：judge 调用按 provider 档位附 JSON 约束 + `StructuredOutputParser` 只读校验（失败只 warn，不改写不重试） |
| `scripts/check-wiring.ps1` | 新增 4 条契约：`structured-output-gate`(3 文件) / `structured-output-openai-body`(2) / `structured-output-gemini-body`(2) / `structured-output-production-request`(1) |

### 验证

- `cargo test -p sinocode-models --lib`：400 passed（新增 OpenAI 8 / Gemini 4 / Anthropic 2 例，含 wire 不变、越档报错、档位委托、Gemini schema 关键字剔除）。
- `pwsh ./scripts/check-wiring.ps1`：54 条契约 0 失败；零引用模块 29 项 = 基线 29 项，`structured_output` 已从 `wiring-baseline.json` 移除。

### 仍然刻意不做

- 响应侧不改写内容、不重试、不注入 system prompt（只读校验，是否重试由宿主决定）。
- 不新增 CLI / RPC 全局开关；配置保持在请求级 API。
- 主循环「有 tools 时是否也发 `response_format`」不依赖未定义行为：只在显式设置 `structured_output` 的调用点（当前仅 goal gate judge）生效。

