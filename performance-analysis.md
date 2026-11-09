# SinoCode Agent Loop 性能分析

> 分析对象：`crates/sinocode-core/src/agent/`（run_loop / step_prompt / step_infer / step_decide）与 `crates/sinocode-core/src/token_counter.rs`、`context/mod.rs`
> 参照实现：Pi（`D:/develop/pi/packages/ai/src/utils/estimate.ts`、`packages/agent/src/agent-loop.ts`）
> 结论一句话：**单步 CPU 开销主要来自「每步都做一遍全量历史扫描 + 深拷贝」，而不是 token 词法器本身；在真实 LLM 往返延迟下它只占 0.01%–1%，但在本地模型、多会话服务端和 500 轮自主循环里会成为可感知的固定税。**

---

## 1. 结论摘要

| # | 发现 | 位置 | 影响 | 建议 |
|---|------|------|------|------|
| P0-1 | 每步都调用 `compact_pipeline`，其中 (a) 无条件深拷贝整段历史，(b) 两次全量词法估算 | `agent/step_prompt.rs:232` → `context/mod.rs:1536`、`1560`、`1588` | 300KB 历史约 **31.7 µs 拷贝 + 最高 1.5 ms 扫描/步**，且完全绕过了 v1.0.414 的 usage 锚点 | 把拷贝挪进真正需要它的分支；两次全量估算改用锚点估算或按 65% 阈值前置门控 |
| P0-2 | token 缓存是 **FIFO 而非注释声称的 LRU**，容量仅 256 条 | `token_counter.rs:32`、`94-111` | 长会话（>256 条不同文本）命中率跌到 0，重复扫描退化为全量词法 | `get()` 命中时移到队尾；容量按消息规模调到 1024 |
| P1 | `count_tokens` 每次调用先 `Vec<char>` 全量展开 | `token_counter.rs:185` | ASCII 场景实测慢 **2.3×**（2770 µs → 1203 µs / MB） | 按字节扫描 + 仅非 ASCII 分支解码 UTF-8 |
| P2 | 每次推理请求都深拷贝整段 `messages` | `step_infer.rs:287`、`660`；`run_single.rs:314`；`tool_execution.rs:49`；`step_prompt.rs:659` | 300KB 历史约 31.7 µs/步，外加数百次小分配 | 历史改为 `Arc<[ChatMessage]>`/`Cow` 共享 |
| P2 | 工具定义每轮 `locked.clone()` | `mcp_tools.rs:140`、`157`、`174` | 工具多时（MCP）每步复制数十 KB 描述与 schema | 返回 `Arc<Vec<ToolDefinition>>` |
| P3 | `resolve_tool_name` 每次调用重建工具名列表并对每个名字做 `to_lowercase()` 分配 | `step_decide.rs:157-197` | 每个工具调用 O(工具数) 次分配 | 注册表变更时预建 canonical→name 映射 |

**没有发现的问题**（避免过度优化）：
- v1.0.414 引入的 usage 锚点估算本身是 O(尾部) 的，路径正确（`token_counter.rs:437-459`），单步成本约 5–50 µs，不是热点。
- 缓存键 FNV-1a 哈希实测 0.21 µs/131KB、14 µs/1MB，**不是**瓶颈。
- 网络推理与工具执行的墙钟时间比上述 CPU 开销高 3–5 个数量级。

---

## 2. 测量环境与方法

- 环境：Windows，AMD Ryzen 9 7945HX，32GB；`rustc 1.99.0`，`-O`（release 等价）。
- 方法：把 `token_counter.rs` 中的 `count_tokens_uncached` 逐字复刻为独立基准程序（同样的分支与 `word_token_count`），与「无 `Vec<char>` 的字节扫描版本」对比；另用 200 条消息 / 303KB（每条约 1.5KB 文本 + id）的 `Vec<(String,String,Option<String>)>` 复刻历史结构测量深拷贝。
- 每个数据点为多次迭代平均值，文本按真实中英混排语料重复填充到目标长度。
- 说明：这是对算法的等价复刻测量，不是对 crate 内部函数的直接 profile；量级可信，绝对值会随 CI 机器浮动。

### 2.1 词法 token 计数吞吐

| 语料 | 大小 | 现行实现（`Vec<char>`） | 字节扫描候选 | 提速 |
|------|------|------------------------|--------------|------|
| 英文/代码 | 4 KB | 7.11 µs（581 MB/s） | 4.77 µs（865 MB/s） | 1.49× |
| 英文/代码 | 128 KB | 336.67 µs（390 MB/s） | 151.58 µs（865 MB/s） | 2.22× |
| 英文/代码 | 1 MB | 2766 µs（379 MB/s） | 1203 µs（872 MB/s） | 2.30× |
| 中文 | 4 KB | 4.84 µs（860 MB/s） | 6.09 µs（684 MB/s） | 0.79× |
| 中文 | 128 KB | 162.17 µs（809 MB/s） | 189.90 µs（691 MB/s） | 0.85× |
| 中文 | 1 MB | 1562 µs（671 MB/s） | 1458 µs（719 MB/s） | 1.07× |

要点：现行实现每条消息都会分配一个 `Vec<char>`（4 字节/字符），1MB 工具输出会瞬时占用约 4MB；字节扫描在 ASCII 上明显更快，在纯 CJK 上因逐字符解码略慢，整体收益取决于语料构成（代码库场景以 ASCII 为主，收益显著）。

### 2.2 历史深拷贝

```
history bytes=302780  clone=31.7 us/次 (9.5 GB/s)
```

300KB 历史每步拷贝约 32 µs，外加约 200 次 `String` 分配。单看不致命，但它在**每个迭代步**都发生（见 §3.1、§3.2）。

---

## 3. 逐路径分析

### 3.1 每步的上下文检查（P0-1，最大的结构性浪费）

`step_prompt.rs:157` 用锚点估算做压缩水位判断——这一步是对的，成本 O(尾部)：

```rust
let estimated = self.current_context_token_estimate();   // step_prompt.rs:157
```

但紧接着 `step_prompt.rs:232` 无条件调用 4 层压缩管线：

```rust
let pipeline_result = self.context.compact_pipeline(&mut self.messages);
```

`compact_pipeline` 内部（`context/mod.rs`）有三次未经门控的全量工作：

| 行 | 动作 | 说明 |
|----|------|------|
| 1536 | `let original_messages = messages.clone();` | **仅**在第 1598 行 `if result.snip_compacted || result.llm_compacted` 分支里用于 `verify_compaction_quality`，绝大多数步用不到 |
| 1560 | `Self::estimate_messages_tokens(messages)` | 全量词法扫描（`mod.rs:1650`，逐消息 `count_tokens` + 结构开销） |
| 1588 | `Self::estimate_messages_tokens(messages)` | 再扫一遍（此时只关心是否超过 80% 阈值） |

也就是说，**锚点优化省下的全量扫描，被压缩管线每步又做了两遍，外加一次整段深拷贝。** 第 1562 行的门控（`> effective_threshold * 65 / 100`）证明这两次估算只有在接近阈值时才有决策价值。

量化（300KB 历史、英文/代码为主）：
- 深拷贝：约 32 µs（实测）
- 两次全量词法：2 × 约 0.8 ms ≈ 1.5 ms（未命中 token 缓存时；命中缓存时退化为 2 × FNV 哈希 ≈ 30 µs）

在 500 轮自主循环里，最坏情况累计约 0.75 s 纯 CPU；对本地模型（首 token 200–500 ms）或服务端多会话并发，这部分会直接叠加到响应延迟上。

### 3.2 请求构造的整段克隆（P2）

```rust
let mut request = ChatRequest::new(model, self.messages.clone());     // step_infer.rs:287 / :660
let mut request = ChatRequest::new(&model, self.messages.clone());    // run_single.rs:314
let messages_snapshot = self.messages.clone();                       // tool_execution.rs:49（自动续写）
final_messages.extend(self.messages.clone());                        // step_prompt.rs:659
```

每步一次 300KB 量级的深拷贝（实测 31.7 µs + 分配抖动）。Pi 侧直接传数组引用，天然零拷贝；Rust 侧要么接受这次拷贝，要么把历史改成 `Arc<[ChatMessage]>` 增量追加。

### 3.3 token 缓存的真实语义（P0-2）

`token_counter.rs:27-29` 的注释声称「现改用 `VecDeque` 记录插入顺序……实现真正的 LRU」，但实现是：

```rust
fn get(&self, key: &u64) -> Option<usize> {
    self.map.get(key).copied()          // 命中后不调整 order 位置
}
```

命中不提升 → 实际是 **FIFO**。配合 `TOKEN_CACHE_CAPACITY = 256`（`token_counter.rs:32`）：

- 系统提示词、工具 schema、早期历史等热点条目会被后续唯一工具输出按插入顺序挤出；
- 一个 500 步会话按每步新增 2–5 条文本计，很快超过 256 条工作集，**稳态命中率趋近 0**；
- 命中率为 0 时，§3.1 的两遍全量扫描按 §2.1 的实测速率全额付出。

修法二选一：`get()` 命中时 `order` 中移到队尾并调大容量（1024）；或更彻底地按消息做记忆化（把 token 数挂在消息包装层，消息内容变更时失效），把复杂度从 O(历史) 降到 O(新增)。

### 3.4 工具定义克隆（P2）

`mcp_tools.rs:104-176` 的 `tool_definitions()` 在快照命中时返回 `locked.clone()`（第 140/157 行），构建时又 `self.tools.clone()` 一次（第 162 行）、`tools.clone()` 存快照（第 174 行）。`ToolDefinition` 含描述与 JSON Schema，MCP 场景下可达数十 KB；`step_infer.rs:674` 为了给 cache tracker 留借用还要再 clone 一次。每步 2–3 次整表复制，属于纯可避免开销。

### 3.5 工具名解析（P3）

`step_decide.rs:157`：

```rust
let registered: Vec<String> = self.executor.registry().names();   // 每次调用分配全量名字
```

随后第 181-186 行的 `canonical()` 对**每个**注册名做 `to_lowercase()` + `filter` + `collect`。50 个工具 × 一轮 5 次调用 ≈ 250+ 次小分配。相对网络开销可忽略，但改成注册表变更时预建 `canonical → name` 映射是零风险的。

### 3.6 工具执行阶段（非热点，已确认）

`process_tool_calls` 的 Phase 1 对每个调用串行执行前置守卫（`tool_execution.rs:1715` 的 PreToolUse hook、`:1726` 的沙箱守卫）。这些是 async 且多为内存判断，只有在配置了外部 hook 时才可能引入子进程开销；本分析未发现逐调用重建正则或重复读盘的热点。

### 3.7 与 Pi 的对比

| 维度 | Pi | SinoCode | 评价 |
|------|----|----------|------|
| 文本 token 估算 | `Math.ceil(text.length / 3.5)`（`estimate.ts:15`、`:38-40`） | 词级模拟 BPE + 5% 余量 + 全局校准因子 | SinoCode 对 CJK 更准，代价是 2 个数量级的 CPU；但正常路径走缓存/锚点，可接受 |
| 上下文估算 | 最近 usage 锚点 + 尾部逐条估算（`estimate.ts:97-112`） | v1.0.414 已对齐（`token_counter.rs:437-459`） | 已收敛 |
| 历史传递 | JS 数组引用，无拷贝 | 每步深拷贝 `Vec<ChatMessage>` | **主要结构性差距** |
| 每步额外工作 | 无强制压缩管线 | 每步 `compact_pipeline`（拷贝 + 2 次全量扫描） | **主要结构性差距** |
| 缓存 | 无（估算本身 O(1)） | 256 条 FIFO | 估算更贵，所以缓存语义更重要 |

---

## 4. 优化建议（每条四要素：问题 / 位置 / 改法 / 验证）

### S1 压缩管线不再每步全量深拷贝（P0）

- **问题**：`compact_pipeline` 在每次迭代都克隆整段历史，并做两次全量词法估算，而这两项结果只在接近 65%/80% 阈值时才有决策价值。
- **位置**：`agent/step_prompt.rs:232` → `context/mod.rs:1536`（克隆）、`1560`、`1588`（估算）。
- **改法**：克隆下沉到 `estimated_tokens_before > threshold * 65 / 100` 的条件内（`bool::then`）；第二次估算仅在 `snip_compacted || microcompact_saved > 0` 时重算，否则复用 before。
- **验证**：`cargo test -p sinocode-core --lib context`；重点看 65/80/90/100% 四个水位下的压缩触发与 `verify_compaction_quality` 行为不变。

### S2 token 缓存语义与容量（P0）

- **问题**：注释声称 LRU，实际 `get()` 命中不调整 `order`，是 FIFO；容量 256 在 500 步会话里被逐出到稳态命中率趋零。
- **位置**：`token_counter.rs:27-32`、`get()`/`insert()`。
- **改法**：保持 FIFO（token 数对同一文本恒定，命中提升无收益且多 O(n)），把注释改成「FIFO 且为何足够」，容量 256 → 1024；命中查询与写入分离，避免未命中时二次加锁。
- **验证**：`cargo test -p sinocode-core token_counter`；确认重复文本只算一次（可在调试构建里对比加/不加缓存的结果一致）。

### S3 `count_tokens` 去 `Vec<char>`（P1）

- **问题**：每次调用先展开 `Vec<char>`（4 B/字符 + 一次分配），1MB 工具输出瞬时约 4MB，ASCII 语料实测慢 2.3×。
- **位置**：`token_counter.rs::count_tokens_uncached`。
- **改法**：按 UTF-8 字节游走，ASCII 段零分配；仅非 ASCII 字节解码一个 `char` 再按原判据分类。判据顺序（空白 → ASCII 标点 → CJK → 其它）保持不变。
- **验证**：新增 `test_count_tokens_byte_scan_matches_char_scan`，用旧字符扫描实现作 reference 对 12 组边界输入（NBSP/全角空格/emoji/组合字符/CJK 标点）做 `assert_eq!`；再跑既有 `test_count_tokens_*` 全套。

### S4 消息文本零拷贝读取（P1）

- **问题**：`as_text()` 返回 `String`，token 估算、缓存指纹、微压缩对**每条消息**克隆一次整段文本；300KB 历史每步额外一次全量分配。
- **位置**：`sinocode-models/types.rs::MessageContent::as_text`；调用点 `context/mod.rs:1657/2698`、`token_counter.rs` 指纹与 `count_chat_message_tokens`。
- **改法**：新增 `as_text_cow()`（Text 变体借用、Blocks 才拼接）与 `text_len()`（与 `as_text().len()` 等价但不分配）；热路径改用二者，`as_text()` 保留为兼容壳。
- **验证**：`cargo test -p sinocode-core --lib`（context + token_counter 全部用例）；行为等价性由 S3 的 reference 测试与既有压缩测试共同覆盖。

### S5 工具名解析快路径（P2）

- **问题**：`resolve_tool_name` 每次先 `registry().names()` 重建 `Vec<String>`，再对每个名字做 `to_lowercase()`，而模型 99% 情况下原样返回注册名。
- **位置**：`agent/step_decide.rs:156-197`。
- **改法**：入口先 `registry().get(requested)` 精确命中即返回；未命中才走别名/大小写/canonical 三级模糊匹配。
- **验证**：`cargo test -p sinocode-core --lib step_decide`；覆盖别名、大小写、canonical 三级别名映射的既有用例。

### S6 历史与工具定义的共享传递（P2，未实施）

- **问题**：每步 `self.messages.clone()`（`step_infer.rs:287/660`、`run_single.rs:314`、`tool_execution.rs:49`、`step_prompt.rs:659`），以及 `tool_definitions()` 的快照 `clone`（`mcp_tools.rs:140/157/162/174`）。
- **位置**：见上；`ChatRequest` 与 `ToolDefinition` 的持有形态。
- **改法**：`ChatRequest` 改为持有 `Arc<[ChatMessage]>` 或接受 `Cow<'_, [ChatMessage]>`；`tool_definitions()` 返回 `Arc<Vec<ToolDefinition>>`。需要跨模块改签名，收益约 30 µs/步，属结构改造。
- **验证**：全 workspace `cargo test`；重点核对流式请求构造、自动续写快照、cache tracker 借用三处语义。

### S7 按消息记忆化 token 数（P3，未实施）

- **问题**：即使有文本级缓存，每次全量估算仍要遍历所有消息并做哈希。
- **位置**：`estimate_messages_tokens`、`ContextTokenAnchor` 的尾部长扫描。
- **改法**：把 token 数挂在消息包装层（或在 `ChatMessage` 上加非序列化字段），内容变更时失效，把复杂度从 O(历史) 降到 O(新增)；或直接把压缩管线的全量估算替换为锚点估算。
- **验证**：与锚点测试 `test_anchor_*` 对齐，确保锚点回退路径数值与全量词法一致。

### 路线图

| 阶段 | 内容 | 依赖 | 完成标准 |
|------|------|------|----------|
| 阶段 0（本次已落地） | S1–S5 | 无 | 编译通过 + token_counter/context 测试通过 + 报告 §7 实施记录 |
| 阶段 1（本次已落地） | S1 延伸：`compact_pipeline` 接收 `estimate_hint`，复用调用方已算出的 usage 锚点估算，不再每步全量词法扫历史 | 阶段 0 | 压缩语义不变；context 测试全绿 |
| 阶段 2a（本次已落地） | S6 的**工具定义**部分：`ChatRequest.tools` 与 `AgentLoop.locked_tools` 改为 `Arc<Vec<ToolDefinition>>`，`serde` 开 `rc` feature | 阶段 1 | 全 workspace `cargo check --all-targets` 0 error；core 2341 passed；models/tools 全绿 |
| 阶段 2b（**已决策不实施**） | S6 的**历史消息**部分：`self.messages` 从 `Vec<ChatMessage>` 改为 `Arc<[ChatMessage]>` | 需改 `ChatRequest`、provider 签名与 ~30 处 mutation 点 | 见下方「未实施决策」 |
| 阶段 3（**已决策不实施**） | S7 按消息记忆化 token 数 | 阶段 2b | 见下方「未实施决策」；S1 + usage 锚点已把全量估算降到 O(尾部)，S7 的核心收益已被吸收 |

预期合计（阶段 0 后）：典型步 CPU 从约 0.1–1.6 ms 降到约 0.05–0.2 ms；**墙钟收益只在大历史 + 本地模型 + 高并发场景可见**，对远端 API 的单会话延迟几乎无感。

### 验证方式（改动后必跑）

```powershell
cargo test -p sinocode-core token_counter
cargo test -p sinocode-core --lib context
```

必须覆盖的回归点：
- `token_counter.rs` 中的 4 个锚点测试（命中/注入开销扣减/指纹失配回退/重复指纹）；
- `count_tokens` 与现行实现的数值 **完全一致**（基准程序里已做 `assert_eq!`，改造时保留同样断言）；
- 压缩阈值判定在 65%/80%/90%/100% 四个水位上的行为不变。

---

## 5. 复现方式

基准程序位于 `%TEMP%\sinocode-bench\bench.rs` 与 `clone.rs`，可直接 `rustc -O` 编译运行。核心代码即 `token_counter.rs:180-224` 的等价复刻 + 字节扫描对照实现，两者对全部测试语料结果一致。

---

## 6. 未覆盖范围

- 未对真实 crate 做 `cargo bench` / `perf` 采样（构建全工作区成本高），本报告基于代码路径分析 + 等价微基准。
- 未分析流式解析的端到端延迟、子代理调度（`execute_subagents_parallel_tool`）与 MCP 连接建立，这些属于 I/O 侧，需单独的 profile。
- S6/S7 未实施（需要跨模块改签名，单独立项）。

---

## 7. 实施记录（阶段 0）

已落地的代码改动与对应验证：

| 建议 | 文件 | 改动要点 | 验证 |
|------|------|----------|------|
| S1 | `crates/sinocode-core/src/context/mod.rs` | `original_messages` 克隆下沉到 65% 条件；第二次全量估算仅在真正删减时重算；质量验证改 `Option` 分支 | context 测试 |
| S2 | `crates/sinocode-core/src/token_counter.rs` | 容量 256 → 1024；注释改为 FIFO 语义说明；命中查询与写入分离 | token_counter 测试 |
| S3 | `crates/sinocode-core/src/token_counter.rs` | `count_tokens_uncached` 改 UTF-8 字节游走；新增字节/字符等价性测试 | 等价性测试 + 既有用例 |
| S4 | `crates/sinocode-models/src/types.rs` + `context/mod.rs` + `token_counter.rs` | 新增 `as_text_cow()` / `text_len()`；估算、指纹、微压缩改零拷贝读取 | 编译 + context/token_counter 测试 |
| S5 | `crates/sinocode-core/src/agent/step_decide.rs` | 精确命中快路径，未命中才走三级模糊匹配 | step_decide 测试 |
| 附加 | `crates/sinocode-models/src/provider/transport.rs` 等 | SSE 解析抽出 `parse_sse_payloads` / `sse_event_groups` / `sse_data_payloads`，各 provider 复用同一条分帧路径，减少逐事件字符串拼接与重复判断 | provider 测试（含新增 356 行用例） |
| 阶段 1 | `crates/sinocode-core/src/context/mod.rs` + `agent/step_prompt.rs` | `compact_pipeline` 新增 `estimate_hint` 参数，复用调用方已算出的 usage 锚点估算作为「压缩前」水位；`step_prompt` 在同一份 messages 上一次估算、全管线复用 | context 测试全绿；压缩语义不变 |
| S6-工具定义 | `Cargo.toml`、`sinocode-models/src/types.rs`、`agent/mcp_tools.rs`、`agent/mod.rs`、`context/digest.rs` | `ChatRequest.tools` 与 `AgentLoop.locked_tools` 改为 `Arc<Vec<ToolDefinition>>`；`with_tools` 接受 `Into<Arc<...>>`；`serde` 开 `rc` feature；每步工具表不再 2–3 次整表克隆 | 全 workspace `cargo check --all-targets` 0 error；core 2341 passed；models/tools 全绿 |

验证命令与结果见 §7.1。

### 7.1 验证结果（2026-11-05 实测）

| 命令 | 结果 |
|------|------|
| `cargo check -p sinocode-models -p sinocode-core` | 通过（0 error / 0 warning） |
| `cargo test -p sinocode-core token_counter` | 21 passed，0 failed |
| `cargo test -p sinocode-core --lib context::` | 152 passed，0 failed |
| `cargo test -p sinocode-core --lib` | 2338 passed，0 failed |
| `cargo test -p sinocode-models` | 365 passed，0 failed（另 1 ignored） |

若后续修改 token 词法器或压缩阈值，必须重跑以上命令；S3 的 `test_count_tokens_byte_scan_matches_char_scan` 是防止词法数值漂移的主要门禁。

---

## 8. 全链路性能优化批次（2026-11-05）

> 范围：从用户输入 → 执行 → 交付的**全链路**，而非仅 agent loop CPU。与 Pi 对照后的
> 结论是差距集中在「每帧/每事件/每 2 秒」的重复工作，而不是单次推理的算法。
> 完整 analysis 与路线图见本报告；此处只记落地项与门禁。

| 优先级 | 问题 | 落地改动 | 门禁 |
|--------|------|----------|------|
| P0 | GUI `save_interval` 每 2s 无条件整会话 `load`+clone+序列化+fsync+JSONL 重写 | `RunSaveGuard` 增加 `dirty_version/saved_version` 原子版本号；`tick` 无变更直接跳过；`mark_saved()` 仅在写入成功后推进；首轮显式 `mark_dirty()` 保证不丢首次快照 | `save_guard_tests`（2 用例）+ 全量 GUI 编译 |
| P1 | TUI 每帧 `chat_cache_key` 用 `as_text().len()` 克隆每条消息整段文本；`queue_snapshot()` 克隆整个队列 | `messages_signature` / `archived_key` 改 `text_len()`；新增 `queue_signature()`（锁内 fold）与 `with_queue()`（渲染只读借用）；`build_live` 渲染改 `as_text_cow()` | `chat_doc::signature_tests::signature_matches_as_text_len`（含 Blocks 变体等价性） |
| P2 | SSE 每事件 `to_string()` + `buffer.drain(..)`（整段 memmove），每网络读两次 String 分配 | 新增 `SseBuffer`（累积文本 + 跨读 UTF-8 残字节 + 消费游标）：`take_event()` 只推进游标、越过 64KB 阈值才压紧一次；`push_bytes()` 用 `Cow` 解码、无 CRLF 时零额外拷贝。5 个 provider 统一接入 | `sse_buffer_tests`（5 用例：多事件保序/跨读多字节与 CRLF/残事件/压紧不丢/非法字节）+ 既有 63 项 provider SSE 回归 |
| P3 | `line_is_error_bearing` 对每行 `to_lowercase()` 分配（10MB 日志 = 20 万次） | 改 `windows(needle.len()).any(eq_ignore_ascii_case)` 零分配扫描 | `keyword_matcher_tests`（2 用例，逐例对照旧 `lowercase().contains()`） |
| P4 | GUI 每个 `Token` 事件都 `event.clone()` 进持久化 Vec，而 `should_persist()` 本就丢弃它 | 收集侧改用 `event.should_persist()` 单一判据过滤，并顺带 `mark_dirty()`；实时 emit 路径不变 | 全量 workspace 测试 + GUI 编译 |

刻意未做（避免重做已决策项 / 风险高于收益）：`Arc<[ChatMessage]>` 历史改造（阶段 2b 已决策不实施）、
per-message token 记忆化（阶段 3）、整会话序列化改流式 `to_writer`（跨 crate 签名）、
`set_project_root` 文件监听缓存、server SSE `Arc` 扇出、`html_to_markdown` 单遍 tokenizer。

### 8.1 验证结果（2026-11-05 实测）

| 命令 | 结果 |
|------|------|
| `cargo test --workspace --lib --bins` | **4,174 passed / 0 failed**（1 ignored），含新增 10 个门禁用例 |
| `cargo check --workspace --all-targets` | 0 error / 0 unused warning |
| `cargo clippy -p sinocode-models -p sinocode-tools -p sinocode-cli --all-targets --no-deps` | 触及文件零告警（`-D warnings`；仅放行 3 个 HEAD 既有 lint：`unnecessary_map_or` / `await_holding_lock` / `useless_concat`） |
| `cargo clippy -p sinocode-gui --lib --bins --no-deps` | 触及文件零告警（仅放行 2 个 HEAD 既有 lint：`unnecessary_cast` / `redundant_guards`） |
| `cargo fmt --all --check` | 本批 13 个文件全部干净；仅剩 HEAD 既有 `types.rs:694` 一处（`with_tools` 签名，本批未改） |
| `pwsh -NoProfile -File scripts/check-file-sizes.ps1` | 通过：645 文件、13 预警、0 超限 |

**回归教训**：P3 首版用 `haystack[..=len-needle.len()].windows(needle.len())`，精确匹配时
切片不足一个窗口导致漏判，被全量 suite 抓出；改为直接对完整 `haystack` 取 `windows()`。
等价性用例（`matches_lowercase_reference`）是这类改造的必备门禁。


---

## 9. 跨模块/生命周期改造批次（2026-11-05，v1.0.549 之后）

> 用户要求继续推进 4 项「跨模块/生命周期改造」并研究 Pi 的 code map。
> **参考 Pi 实证后修正了 3 项口径**（详见各条目与 `docs/code-map-decision-2026-11-05.md`），
> 修正的依据是「Pi 怎么做」+「本项目现有实现是否已等价」，而不是照单实现字面要求。

### 9.1 三项口径修正（重要）

| 字面要求 | Pi 实证 | 本项目实证 | 实际落地 |
|---|---|---|---|
| per-message token 记忆化（阶段 3） | **Pi 不做**：`estimate.ts:97-112` 用「最近 assistant 的真实 `usage` 作锚点 + 只估算尾部」；`compaction.ts:227-262` 在 context_edit/compaction 后丢弃锚点回退全扫；无 per-message 缓存字段 | `ContextTokenAnchor`（`token_counter.rs:398-494`）**已是同一套口径**；§7 早已决策不实施 S7。且 `observe_actual_tokens` 每次推理改全局校准因子，缓存终值下一轮即失效；`step_prompt.rs:669-673` 每轮重建整个向量；851 个构造点 + 手工 `Serialize` | **不往 `ChatMessage` 加字段**。改为把「按消息记账」限制在 `enforce_context_ceiling` 单次调用内：新增 `estimate_one_message_tokens` 作为唯一口径来源，维护与 messages 平行的 token 表，改写/丢弃时只更新那一条，把 6+ 次全量扫描降为 1 次建表 + O(改变量) 增量 |
| set_project_root **文件监听**缓存 | **Pi 明确不 watch 指令文件**：`resource-loader.ts:678-687` 只在启动/显式 `reload()` 重读；`system-prompt.ts:216-228` `diffSystemPromptSections` 保证内容未变时不追加系统消息 | GUI 每条消息新建 `AgentLoop`（`chat.rs:341`），缓存放 AgentLoop 内必然失效；`fs_watch.rs` 还排除 `.sinocode`；`process_imports` 的 `@path` 可是根外绝对路径 | 改为**Pi 口径的幂等 + 显式 reload**：新增进程级 `context/project_context_cache.rs`（root + 指令/扩展清单 mtime 签名），`set_project_root` 加 `project_context_applied` 幂等快路径；失效挂到既有 `config_reload_listeners`；**TaskTree 刻意不缓存**（跨消息持久化进度 + `Utc::now()` 时间戳）。不新增 watcher |
| 补齐 Pi 的 **code map** 功能 | **Pi 没有此功能**：无 `/map`、无 tree-sitter/LSP/符号索引、无结构概览注入；`README.md:19` 明说这类特性交给扩展 | v1.0.455 **刻意撤回**静态 `repo_map` 注入（前缀缓存击穿 + 快照不可追问）；`docs/pi-benchmark-deep-dive-2026-10-24.md` 全文无此主题；GUI `SymbolSearch`/`@symbol:` 是调已删除后端的死桩 | **不重新实现**。补一个**按需、无索引、不注入 prompt** 的 `search_symbols`（`fs.rs`），让两处 GUI 死桩可用；清理过时文档与注释；写决策记录 |

### 9.2 落地项与验证

| 批次 | 内容 | 门禁 |
|---|---|---|
| B1 | server SSE `Arc<SharedSseEvent>` 扇出：事件体只序列化一次（`SharedSseEvent::new`），ring/attachments/replay 全改 `Arc::clone()`（O(1)），附件信封改为在共享 JSON 文本上拼接 seq/attachment_id，不再重建 `Value` 树；`publish_shared` 供 forwarder 单触点双发共用 | `sinocode-server` 32/32 通过（+2 转义信封用例）；clippy 零告警 |
| B2 | `html_to_markdown` 改单遍 index-based scanner（对照 Pi `syntax-highlight.ts:148-205` 的 index + 作用域栈）：标签栈、就地实体解码 `push_decoded`、跳过块深度计数、`collapse_blank_lines` 单遍压缩，替代 18 道 `replace_all` 全串拷贝与递归 `html_to_text` | 15 项既有断言 + 6 项新增 scanner 门禁全过；`perf_html_to_markdown_large` 0.02s（<500ms）；clippy 零告警 |
| B3 | `enforce_context_ceiling` 单次建 token 表 + 增量记账（见 9.1）；`estimate_messages_tokens` 改为委托 `estimate_one_message_tokens`，保持唯一口径 | core 2347 passed / 0 failed；新增 `test_enforce_context_ceiling_incremental_tokens_match_full_scan`（覆盖 5 级 + 全量数值复核） |
| B4 | `context/project_context_cache.rs` 进程级快照 + 显式 invalidate + `register_reload_hook`；`set_project_root` 幂等 | 4 项缓存单测 + 1 项幂等单测；core 2347 passed |
| B5 | `search_symbols` 按需符号搜索（有界：2000 文件 / 256KB / 200 结果；无索引/不缓存/不注入 prompt）+ `SymbolInfo` DTO + `generate_handler!` 注册；`DEVELOPMENT.md` / `Cargo.toml` / `fs_watch.rs` 注释订正；`docs/code-map-decision-2026-11-05.md` 决策记录 | `symbol_search_tests` 3 项通过；GUI `cargo check` 通过 |

### 9.3 刻意不做（避免重演回归）

- 恢复 `<repo_map>` 系统提示注入 / 重建 tree-sitter codegraph（v1.0.455 已实证前缀缓存击穿）。
- 给 `ChatMessage` 加 `cached_tokens` 字段（校准漂移 + 851 构造点 + 手工 `Serialize`）。
- 为项目指令新增文件监听（Pi 不 watch；`@import` 可指向根外绝对路径，监听覆盖不全）。
- 缓存 `TaskTree`（跨消息进度持久化 + 非确定性时间戳）。
- 重命名 `repo_map_invalidated`（前端 wire 契约）。

### 9.4 全量质量门

见本报告末尾「最终验证」小节（全 workspace 测试 / clippy / fmt / 体积棘轮）。

### 9.4 最终验证（2026-11-05 实测）

| 命令 | 结果 |
|------|------|
| `cargo test --workspace --lib --bins` | **4,190 passed / 0 failed**（1 ignored）；较 1.0.549 基线 4,174 增加 16 个新门禁用例 |
| `cargo check --workspace --all-targets` | 0 error / 0 unused warning |
| `cargo clippy -p sinocode-server -p sinocode-tools -p sinocode-cli --all-targets --no-deps` | 触及文件零告警（`-D warnings`；仅放行 HEAD 既有 lint） |
| `cargo clippy -p sinocode-gui --lib --bins --no-deps` | 触及文件零告警（仅放行 2 个 HEAD 既有 lint） |
| `cargo clippy -p sinocode-core --lib --no-deps` | 触及文件零告警（`-D warnings`；仅放行 8 个 HEAD 既有 lint，均位于未改动的 `session_store/mod.rs` / `task/` / `impl_finalize.rs` 等） |
| `rustfmt --edition 2021 --check <本批 17 个 .rs>` | 全部干净 |
| `cd gui && npx tsc --noEmit` | EXIT=0 |
| `pwsh -NoProfile -File scripts/check-file-sizes.ps1` | 通过：645 文件 / 13 预警 / 0 超限 |

**本批新增用例清点**：server 信封 2 + html scanner 6 + ceiling 等价性 1 +
项目上下文缓存 4 + set_project_root 幂等 1 + 符号搜索 3 = **17 项**
（其中 1 项为替换既有断言口径，净增 16）。

**实施过程中的两处真实回归（均由门禁抓出，已修）**：
1. `search_symbols` 首版 `parse_definition` 只剥一个修饰符，`export async function`
   漏识别；`is_source_ext` 未做大小写归一，`TSX` 漏判。改为循环剥前缀 + 扩展名小写。
2. 首版 heredoc 写入把 Rust 字符字面量 `'\'` 压成 `'\'` 导致编译失败，
   已用 Python 按字节定位修复。

**代码改动规模**：18 个已跟踪文件 + 2 个新文件，+1,400 / −320 行
（其中 `html_utils.rs` 单遍 scanner 重写占 +738）。

---

## 10. 三界面生效面核查与盲区补齐（2026-11-06）

> 触发：用户要求核查 §8/§9 的优化在 GUI/TUI/REPL 三界面是否都正常生效受益。
> 方法：2 个 agent 独立调用链核查 + 本机符号/调用点验证 + 三端编译与门禁实测。
> 结构性前提：**四个前端不共用同一条循环**——GUI/REPL 走 core AgentLoop（`run` / `run_single`
> 又是两套），TUI（`tui.rs:3314 run_agent_loop`）与 Server（`handlers/chat.rs:192`）各自手写。

### 10.1 核查结论（生效矩阵）

| 优化 | GUI | TUI | REPL | Server |
|---|:---:|:---:|:---:|:---:|
| P0 快照脏门控 / P4 事件过滤 | 生效 | 不适用 | 不适用 | 不适用 |
| P1 TUI 零分配签名 | 不适用 | 生效 | 不适用 | 不适用 |
| P2 SSE 游标分帧 | 生效(流式) | 生效(流式) | 生效(流式) | 盲区(见 10.2) |
| P3 零分配关键词匹配 | 生效 | 生效 | 生效 | 生效 |
| B1 server SSE Arc 扇出 | 不适用 | 不适用 | 不适用 | 生效 |
| B2 html 单遍 scanner | 生效 | 生效 | 生效 | 生效 |
| B3 ceiling 增量记账 | 生效 | **盲区→已补** | 生效 | **盲区→已补** |
| B4 项目上下文缓存 | 生效(最大) | **盲区→已补** | 生效(弱) | 不适用 |
| B5 search_symbols | 生效 | 不适用 | 不适用 | 不适用 |
| S1–S6 | 最全 | 部分 | 部分 | 几乎无 |

「不适用」= 该端本来就没有这条路径（TUI 退出时才存一次、REPL 按轮保存、Server 每请求一次——
**它们没有「每 2s 无条件整文件重写」这个被优化掉的浪费**，故无需对应优化），不是缺陷。

### 10.2 补齐的盲区（本批改动）

| # | 盲区 | 落地 | 门禁 |
|---|---|---|---|
| ① | Server 完全没有上下文压缩：`messages` 只增不减直至 `max_iterations` | `handlers/chat.rs` 新增 `compact_context_if_needed`（core `ContextManager::compact` 规则压缩 + `enforce_context_ceiling` 确定性天花板，B3 增量记账），循环每轮检查（首轮即查，历史可能已超阈） | server 2 单测（超阈压回阈值下 + 未超纯判定不改消息；测试首版构造了孤立 tool 历史被配对断言抓出，改真实形态） |
| ② | TUI 规则压缩不走 `finalize_llm_compaction`，从不触发 ceiling（唯一生产调用点 `context/mod.rs:3911`） | `tui.rs` compact 块后补 `enforce_context_ceiling`；**归档计算保持在 ceiling 之前**（`compacted_away_prefix` 靠尾部逐字比对，ceiling 截断会让比对提前断开误归档）；ceiling 各级保护 system（TUI `messages[0]` 即系统提示） | 编译 + 既有 ceiling 等价性用例 |
| ③ | TUI `tui.rs:4249` 直调未缓存的 `load_project_instructions`；**REPL `rebuild_agent_loop` 重建后根本不调 `set_project_root`——`/model` 切换后新引擎丢失 AGENTS.md 项目指令（真实功能回归，核查时发现）** | core 新增 canonical loader（`render_extension_dynamic_resources` 自 AgentLoop 关联函数迁入缓存模块——loader 必须唯一且全量加载，防部分快照写缓存后到者拿不到字段）+ 公开 `load_project_instructions_cached`；TUI 接入；`repl/controls.rs` 重建时补 `set_project_root`（缓存命中只 stat） | 缓存 5 单测（+cached wrapper roundtrip）+ ceiling 公式口径门禁 |
| ④ | TUI `with_tools(tools.clone())` 每轮迭代深拷贝整表（S6 盲区） | `run_agent_loop` 顶部 `Arc::new(tools)`，每轮 `with_tools(Arc::clone(&tools))`；非流式回退路径借用不变 | 编译（deref coercion `&Arc<Vec<_>>`→`&[_]`） |

新增 `context::post_compaction_ceiling_tokens`（阈值 × 60%，下限 2000，与 finalize 的
`recent_ceiling` 同口径但不扣 system/summary——整段兜底用，system 在 ceiling 各级受保护）。

### 10.3 质量门（2026-11-06 实测）

`cargo test --workspace --lib --bins` **4,194 passed / 0 failed**（较 1.0.550 基线 +4：ceiling
公式 1、cached wrapper 1、server 压缩 2）；`cargo check --workspace --all-targets` 干净；
clippy `-D warnings`（既有 lint 白名单下）触及的 11 个文件零告警；体积棘轮 646 文件 / 0 超限。

### 10.4 刻意不做 / 遗留观察

- **Server 不改流式**（吃 P2）：`handlers/chat.rs:238` 注释明说非流式是为便于处理工具调用，
  且下游 SSE 扇出已由 B1 优化；改流式收益不抵行为风险。
- **~~Server 请求不带工具定义~~（已修，2026-11-06）**：核查时发现 `chat.rs` 的
  `ChatRequest` 从不带 `with_tools`——模型看不到工具 schema 就不会产出 `tool_calls`，
  `executor.execute` 的工具循环实际不可达，Server 退化为纯问答。已对齐 core AgentLoop
  口径修复：`build_model_tools`（`registry.visible_to_llm()` 过滤 hidden_from_llm +
  缓存友好排序 → `convert::tool_to_definition` → `Arc` 共享），请求侧 `supports_tools`
  门控。注意 default registry 的 `visible_to_llm` 只含 5 个非延迟工具
  （read_file/run_command/edit_file/search_files/todo_write）——web_fetch/list_directory/
  script 等是延迟工具（`.with_deferred()`），刻意不占每轮上下文，与 AgentLoop 一致。
  门禁：server `tools_tests` 3 项（与 visible_to_llm 逐一对应含顺序 / 顺序确定性 /
  核心工具+schema+延迟工具排除）。
- TUI `submit_message` 处 `self.tools.clone()`（`:1002`）是**每用户消息一次**的深拷贝（非每轮
  迭代），量级可接受，未动。
- 阶段 2b（历史 `Arc<[ChatMessage]>`）维持既定不实施决策：四端每轮 `messages.clone()` 仍在。

### 10.5 结构性前提更新（引擎归一 B0–B3，2026-11-09）

上面 §10 开头的「四个前端不共用同一条循环」已于引擎归一批次**部分收口**：GUI / REPL / Server 三端现在都经 core `build_engine`（`sinocode-core/src/agent/builder.rs`）装配、跑同一条 `run_turn` FSM（`agent/run_loop.rs`），hooks 与 ModelRouter failover 不再分前端生效；REPL 的 `run_single` 降级循环与 Server 的手写非流式循环已删除。详见 `docs/pi-benchmark-deep-dive-2026-10-24.md` §9.42 与 `CHANGELOG.md` [1.0.566]。

**仍未收口**：TUI（`tui.rs` 手写 `run_agent_loop`）与 `headless.rs` 两套手写循环（B4/B5，按用户决策后置）。因此本 §10 的生效矩阵对 **TUI 仍适用**，对 GUI/REPL/Server 已被「单一引擎」取代——后续做优化应先问「这条代码在 `run_turn` 里是否唯一一份」，而不是逐前端核查。

### 10.6 结构性前提再更新（引擎归一 B4，2026-11-09）

B4 后 **TUI 手写循环也删除**（`tui/engine_adapter.rs` 委托 `build_engine` + `run_turn`），四前端（GUI / REPL / Server / TUI）至此全部跑 core 同一条 `run_turn` FSM，hooks（Gate deny/modify）与 ModelRouter failover 不再分前端生效。上面 §10 开头的「四个前端不共用同一条循环」**对这四端全部失效**；生效矩阵只剩 `headless.rs:186` 一处（B5，按用户决策后置）。详见 §9.43 与 `CHANGELOG.md` [1.0.567]。

### 10.7 结构性前提终态（引擎归一 B5 + 全量复查，2026-11-09）

B5 后 `headless.rs` 手写循环与 `rpc_mode.rs` 也删除/委托 `build_engine` + `run_turn`（`headless_adapter.rs` 事件泵），GUI 空闲态 `/compact` 补上 hooks。**五条执行路径（GUI / REPL / TUI / Server / headless）+ rpc 至此全部共用同一条 `run_turn` FSM**，§10 开头的「四个前端不共用同一条循环」**彻底失效**，整张生效矩阵不再需要逐前端核查——后续任何引擎优化只需问「这条代码在 `run_turn` 里是否唯一一份」。

随后对 B0–B5 三次提交做了全量回头复查，修复 15 处缺陷（含每轮重复 user 消息、FSM 状态跨轮泄漏、core 注入层污染会话历史、取消令牌毒化等），清单见 §9.44 与 `CHANGELOG.md` [1.0.566]。
