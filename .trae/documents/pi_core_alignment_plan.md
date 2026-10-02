# Pi 对标提升（v1.0.414）实施计划：上下文估算 / Overflow 容错 / 截断安全 / 压缩连续性

## 仓库研究结论

对照 `E:\develop\cncoder-ref\pi`（pi v1.0.0，2026-10-01 最新 main）的 agent / ai / coding-agent / durable 四个核心包，逐机制比对 CnCoder 现状：

| Pi 机制                                                                                                    | CnCoder 现状                                                                           | 差距判定                                                                |
| -------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------ | ------------------------------------------------------------------- |
| 真实 usage 锚定 + 尾部 chars/4 的上下文估算（estimate.ts）                                                             | 全量词法模拟 × 全局 EMA 因子（token\_counter.rs），每轮全量算；全局因子对压缩后新前缀不敏感                           | **真差距，高价值**                                                         |
| 24 条精确 overflow 正则 + 静默 overflow（usage.input>window）+ MiMo length 零输出 + NON\_OVERFLOW 限流排除（overflow\.ts） | 28 个宽泛 `contains` 标记（"too long" 等误报面大），无静默/length 零输出识别，无误判排除                        | **真差距，高价值（国产 provider 恰是重点）**                                       |
| length 截断时同轮全部 tool calls 失败化（failToolCallsFromTruncatedMessage）                                         | filter\_truncated\_tool\_calls 仅丢弃空参数调用，"看似完整"的照常执行——同轮关联编辑可能只执行一半                   | **真差距，安全一致性**                                                       |
| 压缩摘要结构化 + read-files/modified-files 跨压缩累积                                                                | 摘要模板已是同款 Goal/Progress/.../Critical Context（含 previous-summary 增量），但文件清单靠模型自觉，无程序化保证 | **小差距，低成本**                                                         |
| compact-and-retry 一次恢复                                                                                   | 已有 oversized\_compaction（解析错误中的 actual/max token 反推 keep\_recent）+ 自动压缩重试            | 打平                                                                  |
| SDK 对齐重试（x-should-retry / Retry-After / 60s cap / jitter / 可中断 sleep）                                    | network\_retry.rs 已全部具备，另有断网探测 wait\_until\_probably\_online                         | 打平/超越，不动                                                            |
| 工具输出错误行优先 + 头尾截断 + 全文可取回                                                                                 | E1 错误行优先截断 + tool\_result\_store（read\_tool\_result），比 Pi tail-only 更细               | 不弱，仅补"超长单行"行级硬上限                                                    |
| bash 进程树 kill、信号码 128+n、abort 清理                                                                         | process\_tree.rs 已有                                                                  | 打平                                                                  |
| edit 指南：oldText 最小且唯一、多处改动一次多 edit、各自对原文件匹配                                                              | structured\_edit 支持多块 SEARCH/REPLACE，但系统提示未明确这 3 条规则                                 | 小差距，文案级                                                             |
| durable 事件溯源 / task graph / forks / replay-safe / 后台压缩三水位                                                | PID 崩溃检测 + restart\_snapshot + approval\_queue；压缩为 80%/95% 同步触发                      | 架构级差异，本轮**不做**（形态不同、成本/风险高）                                         |
| codemode QuickJS WASM 沙箱                                                                                 | 无                                                                                    | 架构级大工程，本轮**不做**；其"错误就近引导"思想 CnCoder 已由 resolve\_tool\_name 四级模糊匹配覆盖 |

本轮聚焦 **provider 交互与上下文管理主链路**上的 4 个核心差距 + 2 个顺手小项，不引入架构变更。

## 改动文件与模块

1. `crates/cncoder-core/src/token_counter.rs`

   * 新增上下文 usage 锚定估算（锚点结构 + 锚定/回退两路径），保留现有词法估算与 EMA 校准（锚点尾部增量仍用它）。
2. `crates/cncoder-core/src/agent.rs`

   * AgentState/AgentLoop 持有 token 锚点；三个 usage 观测点（约 L6298/L11051/L11482）设置锚点；压缩、历史重写/重建、message\_rewind 等前缀变更路径显式失效锚点。

   * 压缩阈值判定点（约 L9991-10040 WINDOW\_RESERVE 区域）及 80% 常规压缩判定改用锚定估算。

   * length/max\_tokens 截断轮：在 L12436 注入点之后新增"同批工具调用全部失败化"分支。

   * `is_context_limit_error` 升级为精确模式识别（委托新模块），保留中文标记与既有测试。
3. `crates/cncoder-models/src/overflow_detect.rs`（新文件，lib.rs 导出）

   * 精确正则集（移植 Pi OVERFLOW\_PATTERNS，含 MiniMax/Kimi/z.ai/Qwen/DS4/Cerebras 等国产模式）+ NON\_OVERFLOW 排除；

   * `is_silent_overflow(usage, context_window)`、`is_length_zero_output(finish_reason, usage, context_window)`、`is_recoverable_length(output_tokens, desired_max_output)`。

   * failover.rs 中旧的 `is_context_length_exceeded` 标记收敛为调用新模块（保留别名）。
4. `crates/cncoder-core/src/context.rs`

   * 压缩摘要落盘前：从被压缩段工具调用程序化提取读/写文件清单，与旧摘要已有 `<read-files>`/`<modified-files>` 段合并去重，追加到新摘要尾部；无文件操作时不加段。

   * 工具结果序列化/guard\_context\_overflow 增加行级硬上限维度（防 minified 单行巨物）。
5. edit 工具系统提示（structured\_edit 工具描述所在处，执行时定位）：补 Pi 同款 3 条规则。
6. `Cargo.toml` 版本 1.0.413 → 1.0.414；`CHANGELOG.md` 顶部新增 1.0.414 段；跑 `scripts/sync-version.ps1`。

## 实施步骤（依赖序）

1. **overflow 检测升级**（独立性最强，先做）：新建 overflow\_detect.rs + 单测（Pi 真实错误文案语料 + 中文用例 + 限流排除 + 静默/length 用例）；agent.rs/failover.rs 接入，旧测试全绿。
2. **token usage 锚定估算**：

   * token\_counter.rs 新增 `ContextTokenAnchor { after_len: usize, total_tokens: usize }` 与 `estimate_context_tokens(messages, anchor, window)`：锚点有效（len≥after\_len 且未被显式失效）→ `total_tokens + 锚点之后消息词法估算`；否则回退现有全量路径。

   * agent.rs 三个 usage 落点写入锚点（口径：prompt\_tokens 含 cache\_read + completion\_tokens，after\_len = 该 assistant 消息加入后的消息总长）。

   * 前缀变更点（step\_compact 成功后、context\_rebuilder/message\_rewind、历史裁剪/500 条强制压缩）统一调 `invalidate_token_anchor()`，宁错杀不误用。

   * 压缩阈值判定切换到新估算；保留旧全量函数为回退路径。

   * 单测：锚点命中、压缩后失效回退、尾部增量正确、无 usage 首轮回退。
3. **length 截断批失败化**：截断 finish\_reason（length/max\_tokens/max\_output\_tokens/stream\_interrupted）且本轮 tool\_calls 非空时，全部不执行；保留 assistant 消息上的 tool\_calls，为每个 id 推入配对的 `role=tool` 错误结果（文案：响应因输出上限被截断、本批调用**均未执行**、请以更小参数/更少调用重新发起，勿假设任何调用已生效），随后进入 BuildingPrompt 正常续轮。filter\_truncated\_tool\_calls 的空参数清洗保留给非截断场景。单测：截断轮零执行 + 配对消息完整 + 正常轮行为不变。
4. **压缩文件清单累积**：在压缩序列化消息处（已有工具调用紧凑序列化 `工具名(k=v)` 附近）提取 read\_file/grep/search\_files/glob→读清单，write\_file/edit 系列/patch/delete\_file→写清单（run\_command 不臆测，不列入）；解析旧摘要同名段合并去重排序；摘要生成后程序追加。单测：提取、跨压缩合并、无操作不加段、旧格式摘要兼容。
5. **两个小项**：edit 指南 3 条；guard\_context\_overflow 行级硬上限（与现有字节限独立、先到先得，不返回半行）。
6. **版本与发布**：升 1.0.414、CHANGELOG、sync-version；质量门（见下）；构建 CLI zip + NSIS setup；commit/tag/推送；执行 Gitee 发布（删旧 release+tag→建新 release→传双附件），用后删除临时脚本。

## 依赖与注意事项

* usage 口径必须与现有账单口径一致（agent.rs L1319 注释：OpenAI prompt\_tokens 已含 cache 命中；Anthropic 需 input+cache\_read+cache\_creation+output），锚点 total\_tokens 复用既有归一化函数，不另造口径。

* 锚点失效是安全绳：任何动历史前缀的路径漏挂失效，最坏后果是估算偏小导致压缩滞后——而 overflow 检测升级（步骤 1）正好兜底，形成双保险。

* overflow 正则替换不得删除现有中文标记与 28 标记中仍有效的部分；新模块采用"精确正则 OR 现有中文标记"，`"too long"` 等过宽的英文裸词收窄为 Pi 的正则形态。

* length 失败化分支必须在 recover\_text\_wrapped\_tool\_call **之前或之后**明确顺序：先做截断批失败化（截断轮不再做文本包裹恢复，避免恢复出同样被截断的调用）。

* 静默 overflow / length 零输出判定需要 context\_window：从现有压缩容量配置（total\_capacity 同源）取，未知窗口时跳过该两项（不误判）。

* 遵守既有铁律：中文回复与文案、PowerShell 7、保留参数冗余别名、每改递增版本、不全仓 cargo fmt。

## 验证

* `cargo test -p cncoder-models`（overflow 新单测）、`cargo test -p cncoder-core`（锚点/失败化/文件清单，当前基线 2031 项全过）、`cargo test -p cncoder-tools`（194 项基线全过）。

* `cargo clippy` 对 tools/core/gui `--all-targets` 零警告；gui 下 `npm run build`。

* 关键回归断言：

  * 旧 `is_context_limit_error` 用例（context\_length\_exceeded / Anthropic / reduce the length / 中文）全部仍为 true；新增"rate limit / too many requests / audio too long"为 false。

  * z.ai 静默 overflow（200 + input>window）触发一次 compact-and-retry；普通成功响应不触发。

  * length 轮：3 个 tool\_call 0 个执行、3 条配对错误结果；下一轮模型重试成功。

  * 锚点：构造"usage=1000 的响应 + 200 词法 token 新消息"→ 估算 ≈1200；压缩后估算回退全量。

  * 压缩摘要尾部出现合并后的 `<read-files>`/`<modified-files>`，二次压缩后清单只增不丢、去重。

* CLI 冒烟：`cncoder --version` = 1.0.414；安装包产物大小与 413 量级一致。

## 风险

* **锚点在某条冷门前缀变更路径漏失效** → 缓解：统一失效入口 + grep 全仓 `self.messages` 的截断/重建操作逐一挂接；overflow 兜底；单测模拟压缩/rewind。

* **length 失败化改变模型行为导致多一轮重试** → 本就是正确语义（Pi 同款），错误文案明确指引缩小参数；可接受。

* **文件清单误归类（如自定义 MCP 工具名含 read）** → 只认内置工具白名单，MCP/自定义工具不列入，零臆测。

* **发布脚本 ADAS/编码坑** → 复用 413 已验证模式：pwsh 7、HttpClient、单引号 here-string、旧 release 全删；临时脚本 `_publish_414.ps1` 用后即删。

