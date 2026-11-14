# script 工具设计方案（移植 pi codemode 思想）

> 状态：**设计已定稿，可执行**
> 参照：`E:\develop\sinocode-ref\pi\packages\codemode`（1689 行 TS）
> 原则：让 SinoCode 更优秀，而非更花哨

---

## 一、为什么要做（问题陈述）

### 1.1 现状痛点（有代码证据）

本项目已有单条输出的**事后**封顶：

- `agent.rs:16187` `guard_context_overflow` —— 执行期单条输出预算控制
- `agent.rs:16195` `cap_tool_output_for_history` —— 512KB 硬上限兜底

但这两个都是**事后截断**：模型先看到 50KB `grep` 结果，然后被告知"已截断"，真正的信息在截断处丢失。

pi codemode 的第 2 个设计恰恰解决这一点：

> 脚本内 `bash.output` 拿到 **1 MiB**，而模型只看到 **2000 行/50KB**。
> **过滤/聚合发生在沙箱内，模型只接收结果。**

### 1.2 三个可量化的目标

| 指标 | 现状 | 目标 |
|---|---|---|
| N 次工具调用的模型可见 token | 累加，O(N × 输出大小) | **O(1)**：脚本内聚合，模型只见摘要 |
| 模型需自行处理的大输出 | 全部 | 0（在沙箱内过滤） |
| 多工具并发 | 模型需发 N 轮 tool_call | 脚本内 `Promise.all` 等价物，一轮 |

---

## 二、为什么不移植 pi codemode（架构前提不匹配）

pi codemode 依赖三个我们**没有**的前提：

| pi 的前提 | 我们的情况 | 结论 |
|---|---|---|
| `quickjs-wasi` 沙箱（无 Node/无 fs/无网络） | 无 JS 运行时；GUI 是 Tauri+Node | 引入第二套运行时 = 净负担 |
| `tools.<name>()` 动态注入 JS 对象 | 工具是 Rust `Tool` 结构 + `dispatch` match | 需重造一层绑定 |
| TS 工具生态 | Rust | 不匹配 |

**但它的三个思想可以直接移植**：

1. **输出预算内联声明**（3000 token，MCP 连接时不变）→ 避免上下文抖动
2. **沙箱内过滤，只让摘要见模型** → 核心价值
3. **`store`/`load` 跨调用持久化，仅成功时提交** → 分支隔离天然正确

---

## 三、架构决策：求值器选型（最关键的一步）

### 3.1 三种候选

| 方案 | 隔离强度 | 引入依赖 | 表达式能力 | 决策 |
|---|---|---|---|---|
| A. `rhai` 脚本引擎 | 语言级沙箱（无 I/O，除非显式注入） | 1 crate，~2MB | 完整语言（闭包/循环/集合） | ✅ **选定** |
| B. `quickjs-wasi` | 最强 | 大 + WASM 运行时 | 完整 JS | ❌ 与 Rust 工具系统割裂 |
| C. 自研表达式求值器 | 依赖 0 | 无 | 弱（无循环/无闭包） | ❌ 能力不足，模型会退化 |

### 3.2 选定 A：`rhai` 的理由

1. **专为嵌入式脚本设计**：本身就是给 Rust 宿主用的，无 I/O、无网络、无文件系统的默认封闭世界
2. **与 pi 的 QuickJS 定位完全对应**：pi 用 QuickJS 得到"只能调注入工具"，rhai 得到同样的性质
3. **纯 Rust，无新增运行时**，不与 Tauri/Node 生态冲突
4. **可精确裁剪能力**：通过 `Engine::register_fn` 白名单制暴露 API，不注册即不可达
5. **体积可控**：默认 feature 下约 2MB，可 `no_std` 进一步裁剪

**关键安全性质**：rhai 默认**没有** I/O。要让脚本调工具，必须**显式**把 `ToolExecutor` 包装后注入 —— 这与 pi 注入 `tools.*` 的做法一致，安全性由"注入什么"决定，而非"沙箱能不能逃逸"。

---

## 四、详细设计

### 4.1 工具签名

```json
{
  "name": "script",
  "description": "执行一段受限脚本，可并行调用其他工具并在脚本内过滤结果，只把摘要返回给模型。适合：需要调用同一工具多次、批量处理、或对大输出做筛选聚合的场景。",
  "parameters": {
    "type": "object",
    "properties": {
      "code": {
        "type": "string",
        "description": "rhai 脚本源码。可用全局：tools.call(name, args) / text(v) / store(k,v) / load(k)"
      },
      "timeout_ms": { "type": "integer", "description": "硬超时，默认 60000" },
      "max_output_tokens": { "type": "integer", "description": "输出预算，默认 10000" }
    },
    "required": ["code"]
  },
  "category": "Custom",
  "risk_level": "High",          // 因为能调其他工具，风险等同被调工具
  "parallelizable": false,       // 脚本内已能并发，无需外层并发
  "requires_approval": true
}
```

### 4.2 注入的全局 API（rhai 白名单）

> **落地更名（2026-11-12 审计 S8）**：下面是设计期草名。实际注册的是
> `tools.invoke(name, args_json)` / `tools.result(i)` / `sink.text(v)` /
> `store.set(k,v)` / `store.load(k)`，另有 `tools.grep_lines` / `tools.read_all`。
> 设计期的 `tools.call` / 裸 `text()` / `ALL_TOOLS()` **均未实现**，
> 读代码或写脚本请以 `host.rs::build_tool` 的 `code_desc` 为准。

```
tools.call(name: &str, args: Document) -> Dynamic   // 唯一出口，等价 pi 的 tools.xxx()
text(value: Dynamic)                                // 追加输出项
store(key: &str, value: Dynamic)                    // 跨调用存储
load(key: &str) -> Dynamic
ALL_TOOLS() -> Array                                // 元数据，不含可调用引用
```

**不暴露**：文件系统、网络、进程、环境变量、时间、随机数。

### 4.3 关键设计：全量结果 vs 模型可见结果

这是移植 codemode 思想的核心。对每个工具调用保留两份：

```rust
struct CallOutcome {
    /// 完整结果（脚本内可见，上限 1 MiB）
    full: String,
    /// 是否因超限被截断
    truncated: bool,
}
```

> **更正（2026-11-12 审计 S6，已修）**：原设计还有 `full_path: Option<PathBuf>`
> （「超限全文落盘仅回路径」），**从未实现** —— 全仓只有 `None` 赋值。
> 该字段与 `ScriptOutcome.full_path` 已删除，截断文案也不再指向取不回内容的
> `read_tool_result`。被省略的中间字节就地丢弃，要全量数据只能在脚本内聚合。

`tools.invoke` 的结果在脚本内可见（`full`，可继续处理）；**只有脚本最终 `sink.text()`/返回值的内容**经过 `max_output_tokens` 封顶后进入模型上下文。

> 这正是 pi 的 `bash.output` 1MiB / 模型 50KB 语义。

### 4.4 安全边界

| 威胁 | 防护 |
|---|---|
| 脚本调高危工具 | `tools.invoke` 走**与模型直调相同**的权限判定入口。**更正（2026-11-12 审计 S1，已修）**：审批条在前端、于 `execute` **之前**弹出，脚本内嵌套调用不经它。原实现只按 `requires_approval`（仅 High/Dangerous 为 true）判定，于是 Medium 工具（`write_file`/`edit_file`）在 strict 或关掉「低风险自动放行」时**不审批直接执行**——真实审批绕过，已用红测试实证。现改为按宿主同一阈值（`sinocode_tools::executor::approval_threshold`，core 委托复用）判定，需审批则**直接拒绝**并提示改在主对话发起 |
| 脚本死循环 | `timeout_ms` 硬超时（经 `on_progress` 实现）+ rhai 指令数上限（`set_max_operations`）。**更正（2026-11-12 审计 S4/S7，已修）**：① 看门狗超时只中止**等待**，线程无法强杀，故把整次调用的 deadline 注入 `ScriptTools::with_deadline`，`grep_lines` 的扫描回调逐行自查并提前退出（返回 `timed_out=true`，与行数上限的 `stopped_early` 分开报）；② `max_operations` 原是**每趟**额度，`MAX_PASSES = 33` 最坏 3300 万操作。现新增 `max_total_operations`（默认 800 万）+ `ScriptLimits.ops_used`（`Clone` 共享的 `Arc<AtomicU64>`），`on_progress` 按增量累计，跨趟封顶 |
| 脚本内存爆炸 | `set_max_array_size` / `set_max_string_size` / `set_max_map_size` |
| 脚本调用栈过深 | `set_max_call_levels` |
| 输出撑爆上下文 | `max_output_tokens` 封顶。**更正（审计 S6，已修）**：「超限全文落盘仅回路径」**从未实现**，`full_path` 字段已删除；截断文案改为「省略 N 字节；超出输出预算，中间内容已丢弃」，不再谎称可用 `read_tool_result` 取回（它暂存的是本函数的产物，即同一份截断文本） |
| 副作用工具被意外并发 | 沿用现有 `file_mutation_queue` 串行化机制 |

### 4.5 `store` 的分支正确性

借鉴 pi：`store` 的值随会话事件流持久化，**仅在脚本成功时提交**。这样：
- 脚本失败 → 写入丢弃，不污染后续
- 会话分支 → 各分支只见自己路径上写入的值

本项目已有 `session_log` 事件流可挂载，无需新存储层。

> **更正（2026-11-12 审计 S3）**：上面是**设计意图**，落地并未做到。
> 「仅成功时提交」已实现且正确；但 store 挂在 ToolExecutor 上是**全局单文件**
> `~/.sinocode/script_store.json`，既不会话级也不项目级，多进程 `commit` 整表
> 写回互相清空，「分支隔离天然正确」不成立。
> 现已改为**按项目隔离**（`~/.sinocode/script_store/<项目指纹>.json`，SHA-256
> 前 8 字节，跨工具链稳定）。**同一项目内的会话级隔离仍未实现**——那需要把会话
> 身份带进执行器并按会话选 store（GUI 全局只有一个 executor），或按 pi 的做法把
> storeWrites 交回调用方写进会话事件流。
>
> **更正（2026-11-12 审计 S5，已修）**：持久化原先只在 CLI `runtime.rs` 与 GUI
> `state.rs` 启用。现已补上 headless（`create_headless_executor`，rpc 经
> `AgentCore::assemble` 复用同一函数）与 server（`main.rs`）。
> **故意不接**的是 `provider_factory.rs` / `subagent_worker`：那是并行子代理的
> 临时执行器，多个 worker 共享同一项目文件会整表写回互相清空。

---

## 五、实施计划（分 4 阶段，每阶段独立可验证）

### Phase 1：求值器内核（无工具注入）

**新增** `crates/sinocode-tools/src/script/`：
- `mod.rs` — `ScriptEngine` 封装、配置
- `eval.rs` — rhai 引擎构建 + 资源上限
- `output.rs` — `CallOutcome` + 输出封顶（**不落盘**，见 §4.3 更正）

**先只支持** `text()` / 纯计算（无 `tools.invoke`），验证：
- 沙箱确实封闭（尝试 `import`/fs/网络 → **求值期**失败，非编译期；见 §六更正）
- 超时生效（死循环脚本被截断）
- 资源上限生效

> 这一步不碰任何现有工具，零回归风险。

### Phase 2：接入 `tools.call`

- 在 `executor.rs` 的 dispatch `match` 加 `"script" => execute_script(...)`
- 实现 `tools.call` → 回调 `ToolExecutor::execute`（复用现有 dispatch，不新建旁路）
- 补齐权限/审批链

**关键**：`tools.call` 必须走**同一个** `execute` 入口，否则会绕过权限检查——这是安全底线。

### Phase 3：并发与 store

- 脚本内批量调用：rhai 引擎本身是同步的，用 `spawn_blocking` + 内部 tokio handle 驱动
  （**注意**：不能让 rhai 直接 `.await`，需在 `spawn_blocking` 内用 `block_on` 或改用同步收集）
- `store`/`load` 挂到 session 事件流

### Phase 4：输出预算与系统提示词接入

- 工具描述写入系统提示词（`system_prompt_snippet` / `usage_guidelines` 字段已存在）
- 与 `guard_context_overflow` 协同：script 输出同样走封顶

---

## 六、风险与缓解

| 风险 | 缓解 |
|---|---|
| rhai 引入新依赖，供应链风险 | 单一 crate，锁定版本，评估后写 ADR |
| rhai 同步模型与 tokio 冲突 | `spawn_blocking` 隔离，绝不在 async 上下文直接跑 |
| 沙箱逃逸 | rhai 默认无 I/O；注入面用白名单；`tools.call` 复用权限链 |
| 性能开销 | 引擎复用（rhai `Engine` 可 `Arc` 共享），仅在脚本执行时 evaluate |
| 模型滥用（无谓写脚本） | 工具描述明确"简单场景直接调工具"；`risk_level: High` + 需审批 |

---

## 七、验收标准

1. 死循环脚本在 `timeout_ms` 内被终止，进程不崩
2. 尝试 `std::fs`/`System`/网络 → **求值必然失败**（`VariableNotFound`/`FunctionNotFound`）
   > 实测修正：rhai 把未知标识符解析为「未定义变量 + 属性链」，`std::fs::read_to_string(...)`
   > 这类写法**编译会通过**，失败发生在求值阶段。安全性由「求值必然失败」保证 ——
   > 这已足够，但**不要误记为编译期拒绝**。（`engine_tests.rs` 已按真实行为写测试）
3. `tools.call` 高危工具 → 触发与直调相同的审批流程
4. 1 MiB 工具输出在脚本内可完整读取，模型只见到封顶后的摘要
5. 全量 Rust 测试无回归（当前基线 1910 passed / 1 环境失败）
6. `cargo check` 零警告

---

## 八、与 pi codemode 的对照

| 维度 | pi codemode | 本方案 |
|---|---|---|
| 沙箱 | QuickJS-WASM | rhai（语言级封闭） |
| 依赖 | `quickjs-wasi` | `rhai` |
| 工具绑定 | 动态注入 JS 对象 | 白名单注入 `tools.call` |
| 输出双份语义 | 1MiB / 50KB | ✅ 同样 |
| 跨调用存储 | `store`/`load` + 成功提交 | ✅ 同样（挂 session 事件流） |
| 内联预算声明 | `--options` 首行注释 | JSON 参数（更适合本项目结构化入参） |
| 并发模型调用 | `Promise.all` | `spawn_blocking` + tokio handle |

**结论：思想完整移植，实现栈按 Rust 生态重构。**

---

## 九、Phase 1 实施记录（已完成，实测修正 3 处）

### 已交付

- `crates/sinocode-tools/src/script/engine.rs` — 沙箱内核
- `crates/sinocode-tools/src/script/engine_tests.rs` — **20 个测试全绿**
- `crates/sinocode-tools/src/script/mod.rs` — 模块入口
- 依赖：`rhai = { version = "1.26.1", default-features = false, features = ["std"] }`
  （刻意关闭默认 feature，最小化攻击面；`std` 只是标准库互操作，**不含**文件/网络）

### 实测修正的 3 处「想当然」（重要）

1. **rhai 1.x 没有超时 API**。原设计写「`timeout_ms` 硬超时」时假设存在
   `set_max_time` —— 实际不存在。正规途径是 `Engine::on_progress` 回调：
   返回 `Some(token)` 立即终止脚本。已按此实现，并让 `ScriptError::Timeout`
   与 `ScriptError::OperationLimit` 可区分。

2. **封闭性是「求值失败」而非「编译期拒绝」**。实测 `std::fs::read_to_string(...)`
   **编译通过**——rhai 解析为「未定义变量 + 属性链」，报错发生在求值阶段。
   安全性依然成立（`VariableNotFound`），但设计文档的表述必须更正，
   否则后人会对安全强度产生错误预期。

3. **rhai 自带 `timestamp()`**（来自 `time_basic` 包）。它不构成逃逸，
   但会诱导模型写出依赖当前时间的逻辑。已加测试显式记录当前行为，
   未来若要禁用，改动点明确。

### 顺带记录（避免后人踩坑）

- rhai 的 `set_max_call_levels` / `set_max_array_size` / `set_max_map_size` /
  `set_max_string_size` 全部收 `usize`，**只有** `set_max_operations` 收 `u64`。
- `eval_ast_with_scope` 在 1.x 只收 2 个参数（无超时参数）。
- rhai 的 `0..100` 是**右开**区间。
- 数组 `reduce` 的初值需显式给类型（`0` 而非隐式 `()`）。

### Phase 1 验证结论

- 死循环被 `max_operations` 熔断，耗时 < 5s
- 超时经 `on_progress` 生效
- 文件/进程/网络/环境变量四类访问**全部求值失败**
- 输出封顶保留首尾、**不切碎多字节字符**（中文实测）
- 零回归：未触碰任何现有工具路径

### 下一步（Phase 2）

接入 `tools.call` → 回调 `ToolExecutor::execute`。
**安全底线**：必须走同一个 `execute` 入口，不得新建旁路，否则成为权限绕过通道。


---

## 十、Phase 2 实施记录（桥接层已完成）

### 交付

- `crates/sinocode-tools/src/script/bridge.rs`
- `crates/sinocode-tools/src/script/bridge_tests.rs`
- script 模块共 **37 测试全绿**（engine 20 + bridge 17）

### 关键设计：反向控制流（避开 sync/async 桥接）

rhai 是**同步**引擎，`ToolExecutor::execute` 是 `async fn`。

**直觉做法（错误）**：在 rhai 回调里 `block_on`。
这会**死锁** —— `block_on` 阻塞当前线程，而 `execute` 需要 tokio worker 推进。
即便改用 `Handle::block_on` 能跑通，也会让脚本同步占用 worker、浪费并发槽。

**本方案**：

| 阶段 | 动作 |
|---|---|
| 第一轮求值 | `tools.invoke(name, args_json)` **只登记、返回序号**，不执行任何工具 |
| 宿主 | 按登记顺序 `await` 真实工具（可并发） |
| 第二轮求值 | `tools.result(i)` 读结果，产出最终输出 |

语义等价 pi 的 `Promise.all`（都是「先描述、后执行」），但完全避开同步/异步互操作。

**附带收益**：所有 `invoke` 均无副作用，故不存在「脚本中途部分执行」的中间态 ——
失败可回滚，副作用语义清晰。

### 脚本 API（实测确定，勿轻易改动）

```rhai
let i = tools.invoke("read_file", "{"path":"a.txt"}");  // 登记，返回序号
// ... 第一轮结束 ...
let t = tools.result(i);        // 第二轮才可读
if tools.ok(i) { sink.text_line(t); }   // 输出必须写 sink.
```

> **实测坑 1**：rhai **不会**自动把 scope 常量当接收者。
> 注册「首参为该类型」的函数后，脚本必须写 `sink.text(...)`；
> 写裸 `text(...)` 报 `Function not found`。
> （曾错误假设「同名常量会自动注入首参」，由穷举探针证伪。）

> **实测坑 2**：`call` 是 rhai **保留语法关键字**，不能作方法名
> （报 `Data type incorrect: string (expecting Fn)`）。故用 `invoke`。

> **实测坑 3**：`register_fn` 要求 `SendSync + 'static`，**闭包不能捕获外部状态**；
> 而 `Variant` 被 `private::Sealed` 封闭，**无法手工实现** `CustomType`。
> → 状态必须用「`Arc<Mutex<..>>` + scope 常量注入」；args 因此走 **JSON 字符串**
> （`serde_json` 是既有依赖，无需启用 rhai 的 serde feature）。

### 安全设计要点

`is_tool_allowed` 双重校验，两条都必要：

1. **存在性** —— 否则模型可探测未文档化的内部工具名
2. **`hidden_from_llm`** —— 隐藏工具是「保留兼容但模型看不到」，
   脚本能看到它们就等于绕过了该设计（如已废弃的 `search_content`/`git_status`）

已有测试覆盖这三点。

### 下一步（Phase 3）

写宿主函数 `execute_script`，串起「两阶段求值 + 白名单校验 + 输出封顶 + 超时」，
并接入 `executor.rs` 的 dispatch。

**安全底线不变**：`tools.invoke` 必须回调**同一个** `ToolExecutor::execute` 入口，
不得新建旁路 —— 否则就成了权限绕过通道。

---

## 十一、Phase 3 实施记录（宿主函数 + 接入 dispatch）—— 已完成

### 交付

- `crates/sinocode-tools/src/script/host.rs` — `execute_script` + `build_tool` + `run_pass`
- `crates/sinocode-tools/src/script/host_tests.rs` — 端到端测试
- `executor.rs` — 三处 `Box::pin`（类型递归所需）+ `"script"` dispatch 分支
- `registry.rs` — `register_builtin_tools` 末尾注册 `script`
- **script 模块 61 测试全绿**

### 卡了两轮的 STATUS_STACK_OVERFLOW：根因**不在** script

上一轮遗留的「`single_tool_call_round_trip` 稳定爆栈」看似是 script 的栈问题，
实测证明是**项目里一个独立的既有缺陷**，只是被两阶段流程第一个踩到。

**结论：`script` 工具本身完全无辜。**

> 爆栈的真正位置：`executor.rs::resolve_path` 对 `working_dir = "."` 递归调用自己。
> 这与 rhai 无关，与两阶段无关，与 `Box::pin` 无关，任何走 `read_file` 的
> **绝对**路径都会触发 —— 直接 `ex.execute("read_file", ...)` 一样崩。

### 定位过程（方法论价值最高的部分）

| 步骤 | 实测结果 | 排除了什么 |
|---|---|---|
| 测 `execute_inner` 的 `size_of` | **3,664 字节**（0.0035 MiB） | ❌「future 状态机太大撑爆 2MiB 栈」 |
| 自建 **64MiB** 线程 | **仍然溢出** | ❌「栈不够大」 |
| 入口递归深度计数 | `depth=1`，只进入 1 次 | ❌「execute ↔ script 无限互调」 |
| 栈水位逐点打点（落盘） | 最后一个点是 `read_file:get_path_arg后` | 把范围缩到 `try_resolve_uri` / `resolve_path` |
| 在 `resolve_path` 入口计数 | `depth=1..9` **路径完全相同** | ✅ 定位无限自递归 |
| 抽出成 40 行独立复现程序 | 复现成功 | 排除「与本项目代码纠缠」 |

**崩溃链条**（`working_dir` 退化为空时）：

```text
working_dir = "."                    ← ToolContext::default() 的默认值
  → normalize_path(".")              ← 过滤掉 CurDir 分量
  → root = ""                        ← 空路径
  → path_lexically_within(abs, "")   ← 空真：root_comps 为空，zip 循环零次执行 → true
  → abs.strip_prefix("")             ← 成功，且结果仍是「同一个绝对路径」（无组件可剥）
  → resolve_path(&same_abs_path)     ← 自递归，参数逐次完全相同
  → 永不终止 → 爆栈 → 整个进程死
```

**为什么 `working_dir` 会是 `"."`**（这是生产可达路径，不是测试造出来的问题）：

- `ToolContext::default()` 的 `working_dir` 就是 `"."`；
- `gui/src-tauri/src/lib.rs:1062`：`project_root` 未配置时
  `unwrap_or_else(|| ".".to_string())` —— **首启状态**即可触发。

### 修复（R13-DEEP-004）

1. **主修复**：`resolve_path` 的自递归加终止条件 —— strip 后若仍是绝对路径
   则直接报错。空 root 场景下「放行绝对路径」本来就是安全问题。
2. **文档化**：`path_lexically_within` 的空真行为**刻意保留**（不是 bug）。
   我一开始顺手把它改成「空 root 返 false」，结果自己的测试
   `test_resolve_path_with_dot_working_dir_allows_relative_path` 挂了 ——
   那会误伤「未配置项目根时用相对路径」这一首启正常路径。
   **教训：安全收紧必须先确认不会打断合法路径。**

3 个新回归测试钉死行为（修前会爆栈杀进程，修后快速返回 `Err`）。

### 崩溃掩盖下暴露的两个 script 真 bug

爆栈一修，两阶段流程立刻暴露出两个**独立缺陷**（此前根本没跑到那一步）：

1. **`take_calls` 是 clone 而非 drain**（`bridge.rs`）
   两轮对**同一段脚本**求值两次，第二轮的 `tools.invoke` 会追加到第一轮之后：

   ```text
   第一轮：invoke → 序号 0              → 宿主执行 → results.len()=1
   第二轮：invoke → 序号 1（错！应为 0）→ tools.result(1) 越界（共 1 个）
   ```

   症状：`tools.result(1) 索引越界（共 1 个结果）`，**所有**两阶段用例同时失败。
   修法：`std::mem::take`（drain 语义，与 `take_` 命名相符）。

2. **两轮共用一个 `OutputSink`**，输出被追加两次
   第一轮 `results` 未就绪，其输出是「假的」（`tools.ok` 恒 false、
   `tools.result` 恒空串）。实测 `ok_reflects_tool_success` 得到
   `"FAILEDFUSED"`。修法：两轮各用独立 sink，只把**第二轮**输出交给模型。

> 这两个 bug 说明：**爆栈会掩盖下游所有缺陷**。修好崩溃后必须重跑全量，
> 否则会把「不崩了」误当「对了」。

### 三个必须知道的架构约束（现状复核）

1. **rhai 的 `Engine`/`Dynamic` 不是 `Send`**（内部用 `Rc` + 裸指针缓存）
   → 同步求值必须整段进 `spawn_blocking`；每轮新建 `Engine`。
   ✅ 本轮复核：这条**独立成立**，与爆栈无关。
2. **`execute` 存在类型递归** → 三个递归点必须 `Box::pin`。
   ✅ 保留，但**注释已更正**：boxing 是**类型递归的硬性要求**（不 boxing 编译不过），
   **不是**修栈溢出用的。别再把它当爆栈修复。
3. **`ToolExecutor::execute` 不使用调用方传入的 `context`**，而用 `self.context`
   （`executor.rs:1595`）。故 script 宿主拿到的 `context` 对被调工具无效 ——
   测试夹具必须把 `working_dir` 设到 `ToolExecutor::new` 的第二个参数上。

### 引入 rhai 的意外连带损伤：破坏既有测试编译（R13-DEP-001）

**这不是理论风险，是实测踩到并已修复的。**

引入 `rhai` 后，`sinocode-core` 的既有测试**编译失败**：

```text
error[E0277]: cannot add `&std::string::String` to `std::string::String`
   --> crates/sinocode-core/src/context.rs:7656
    |
7656 |  let content = "HEAD".to_string() + &"x".repeat(200) + "TAIL";
```

**传导链**：`sinocode-core` → 依赖 `sinocode-tools` → 本轮给 `sinocode-tools`
加了 `rhai` → `rhai` 依赖 `smartstring`，并在其公共 API 中
`impl<Mode> Add<SmartString<Mode>> for String` →
该 impl 参与了 `Add` 的候选解析，使 `String + &String` 不再匹配。

**验证方式**：新建**只依赖 `rhai`** 的最小 crate，一行代码即复现 E0277；
去掉 `rhai` 则编译通过。因果关系确定，非猜测。

> 教训：`git show HEAD:Cargo.lock | grep smartstring` 为空（原本不存在该 crate）
> —— 传递依赖会在**你没碰过的文件**里引发语法级破坏。
> 只测自己改的 crate 是不够的，必须全工作区验证。

**修复**：3 处改为显式取 `&str`（`.as_str()`），只影响测试数据构造：

| 文件 | 行 |
|---|---|
| `sinocode-core/src/context.rs` | 7656 |
| `sinocode-core/src/agent.rs` | 28531 / 28536 / 28538 / 28599 / 28605 |

> 注意：一处表达式里往往有**多个** `+ &"...".repeat(8)` 续行，
> 改第一行不够，会依次暴露下一行报错。

### 环境噪音（务必先排除再下结论）

本轮遇到多次 `the compiler unexpectedly panicked`（ICE），先后发生在
`sinocode-models` / `sinocode-plugins` / `sinocode-sandbox` / `sinocode-tools`，
报 `no entry found for key`（rmeta encoder）。
这是**已知的 rustc/增量缓存缺陷**，与代码无关：
`cargo test -p sinocode-tools --lib` 同期可正常跑完 397 个测试。

> **不要把 ICE 当成自己引入的回归**，也不要因此放弃验证 ——
> 换个 crate / 换 `cargo check` / 重跑通常能拿到结果。

### 方法论教训（值得固化）

1. **「计数器没打印」不能作为证据。** Rust 测试框架捕获 stdout，进程被爆栈
   直接杀死时缓冲全丢。上一轮据此断言「函数体都没进去」，是**假线索** ——
   用 `write + flush` 落盘后立刻看到真相。**任何用打印做插桩的排障，都必须落盘。**
2. **加大栈 / 加大线程都无效时，不要继续猜「栈」，去量 `size_of`。**
   3,664 字节这个数字一次性否定了「状态机太大」这个看起来最可信的假设。
3. **能抽出 40 行独立复现程序时，务必抽。** 它把「14,000 行执行器里的
   诡异爆栈」变成「20 行就能看到 depth 无限增长」。
4. **修安全问题时，自己的测试要先跑。** 我的「顺手收紧」被自己的回归测试打脸。
5. **新增传递依赖后，必须编译全工作区。** 见上面 R13-DEP-001。


### Phase 4 实施记录（第十轮，2026-10-04）

本轮收掉四项遗留。核对时**发现一个比原遗留更要紧的真漏洞**，故顺序调整为先修它。

#### R13-DEP-005：整次调用的总时间预算（**真漏洞，声明与实际不符**）

**现象**：`script` 声明 `timeout_ms`（默认 60s），但该预算**只覆盖脚本求值**。
`run_pending_calls` 夹在两轮 `run_pass` **之间**，完全不受它约束：

```text
模型写 N 个 tools.invoke("run_command", …)
  → 串行执行，每个工具自身默认超时 120s
  → 最坏 N × 120s；N=20 即 40 分钟
```

即「声明 60s、实际 40 分钟」，且模型等待时间完全不可预期。

**修法**：在 `execute_script_inner` 入口建立**覆盖全程**的 deadline，
两轮求值与工具批次都从它取剩余时间：

- `run_pass(…, window)` —— 预算由调用方传入，不再各自 `limits.timeout_ms`，
  否则每轮都拿满预算、总时长变成 `N轮 × 预算`。
  同时把 `ScriptEngine` 的 rhai deadline 一并收窄，避免内层熔断形同虚设。
- `run_pending_calls(…, budget)` —— 逐个调用前检查 deadline，
  单次执行再套一层 `tokio::time::timeout`（`executor.execute` 自带 120s 工具超时，
  但那可能远超剩余预算）。
- **超时语义 = 中止但保留成果**：已完成的结果照常回填，脚本仍能产出摘要；
  预算耗尽时给 500ms 收尾窗口做纯计算与输出。
  被跳过的调用**不占结果索引**，故额外用 metadata `budget_exhausted` 告知模型，
  避免它误以为看到的就是全部。

**一个反直觉的坑**：`Duration::ZERO` 传给 `tokio::time::timeout` 会立即超时，
而「刚好用完预算」与「预算早就不够」语义等价。故 `remaining()` 取下限 1ms，
让两者走同一条正常超时路径。

#### R13-DEP-006：真正的递归深度计数

原状态：`MAX_SCRIPT_NESTING = 0` 只靠白名单层一个 `call.name == "script"` 判断，
是**单点防护**。一旦被绕过（放宽白名单、或再出现一次 R13-DEP-004 那类
「代码写对了但插错函数」），递归防护整体失效 —— 而失效的后果是
**资源上限被逐层突破**（每层新建 Engine、各有一套预算，层数无界）。

修法：按**调用链**计数，超限即拒。

**#### 关键决策：为什么是 task-local 而不是全局 `AtomicU32`**

最初实现为进程级 `static SCRIPT_DEPTH: AtomicU32`（入口 +1、`Drop` -1）。
跑测试时 **16 个用例集体失败**，错误全是「嵌套深度超限（当前 1 层）」。

**这不是测试的缺陷，而是真实的生产风险**：`run_subagents_parallel`
让多个子代理共享同一个 `Arc<ToolExecutor>` 并发调工具，
两个**互不相干**的 script 调用会互相「看见」深度并被误拒。

> **深度是「调用链」的属性（谁调用了我），不是「进程」的属性。**
> 进程级计数把「并发」错当成了「嵌套」。

改用 `tokio::task_local!`：值随 task 传递。嵌套的 script 调用走
`run_pending_calls` → `executor.execute`，处于同一 task，故能看到深度；
而并发的顶层调用各在各的 task，互不干扰。

配套要点：

1. **深度判定必须在 `execute_script`（构造 future 之前）**，
   不能放进 `execute_script_inner`。否则嵌套调用的 future 会把外层的
   task-local scope 一并带进来，深度判断失去意义。
   超限时直接返回一个**已完成**的 `ToolExecutionResult`，不构造任何 future。
2. **超限条件是 `depth > MAX_SCRIPT_NESTING` 而非 `>=`**。
   常量 0 的含义是「不允许嵌套」，即顶层（depth=0）必须放行；
   用 `>=` 会把工具本身也禁掉。
3. **不需要 `Drop` 守卫**——task-local 的作用域由 `scope()` 的 future
   生命周期自然界定，不存在「某条 return 路径漏掉减一」的问题。
   （原基于 `AtomicU32` 的 RAII 方案已随之删除。）

**一个差点漏掉的问题**：改用 task-local 后，原先两个「深度计数归零」
测试变成了**空测试** —— 它们在测试函数作用域外读深度，恒为 0，
`assert_eq!(0, 0)` 永远通过。这类「测试全绿但什么都没验证」最危险。
已重写为验证**真实后果**：「多次调用（含失败路径）后 script 仍可用」
与「并发调用互不干扰」，并删掉零调用者的 `pub fn current_script_depth`。

#### `store` / `load` 跨调用持久化（设计 §4.5）

新增 `script/store.rs`。语义对齐 pi `packages/codemode` 的 **storeWrites 差量提交**：

```text
ScriptStore（**项目级**，挂在 ToolExecutor 上，跨调用共享；会话级隔离未实现，见 §4.5 更正）
  ↑ 仅在脚本成功时提交
ScriptStoreView（单次调用内的暂存区，脚本内可见）
```

**「仅成功时提交」的实现方式**：不用 success 标志位，而是**让控制流本身保证** ——
`execute_script_inner` 里每条提前 `return` 都是失败路径（编译错、运行错、
超时、空输出），commit 语句排在它们之后，天然不可达。

**挂在 `ToolExecutor` 的哪个构造点**是个真实决策。该类有三个克隆方法，
语义各不相同：

| 方法 | 语义 | store 应如何 |
|---|---|---|
| `new` / `new_with_policy` | 全新实例 | 新建空 store |
| `clone_isolated` | **重置所有可变状态**以隔离批量任务 | **仍共享** |
| `clone_shared_with_fresh_token` | 共享全部 Arc，仅换 cancellation token | 共享 |

`clone_isolated` 会重置 `undo_stack` / `recent_calls` / `result_cache`，
理由是「防止批量任务互相污染」。但 store 不属于这一类 ——
它是**脚本之间传数据的通道**，模型的意图就是「这次写、下次读」。
隔离它等于让 store 只在单个任务内有效，与工具描述承诺的「跨调用持久化」不符。
故三个构造点分别处理，并在字段注释里写明理由。

**值用 JSON 字符串而非 `Dynamic`**：延续 `bridge.rs` 的既有理由 ——
rhai 的 `Variant` 被 `private::Sealed` 封闭；且 `Dynamic` 非 `Send`，
无法跨 `spawn_blocking` 的线程边界。存 JSON 文本也让持久化数据本身可审计。

**API 命名**：`store.set(k, v)` 而非 `store(k, v)` ——
方法名与注入的常量名 `store` 冲突时，rhai 会去找自由函数并报
"Function not found"（与 `tools.call` → `tools.invoke` 同一类坑）。
`load` 缺失键返回 unit（`()`），脚本可用 `v == ()` 判断。

容量上限对齐 pi（`MAX_STORE_VALUE_CHARS` / `MAX_STORE_TOTAL_CHARS`），
另加键数与键长上限（pi 没有，但键数无界会让 HashMap 无限增长）。

#### 遗留项核对：工具描述**确实**已注入

原遗留写「尚需在 agent 侧确认是否真的注入到模型上下文」。**已确认**：

```
ToolRegistry::system_prompt_section()          registry.rs:144
  ← executor.registry().system_prompt_section() agent.rs:3373
  ← context.builder_mut().set_tools_prompt_section(...)
```

`Tool::new` 默认 `hidden_from_llm = false`，`system_prompt_section()`
按 `!hidden_from_llm` 过滤，故 `script` 会被纳入。

> 这条看似可以跳过，但 R13-DEP-004（`script` 压根没注册）恰好也是
> 「测试全绿 + 字段填了」的形态。**交付前必须从产品入口外部验证**，
> 不能靠「字段填了就等于生效」推断。

### 第十一轮补完（v1.0.424）：并发化 + store 落盘

#### R13-DEP-007：Doom Loop 误拦 script 批量调用（**新发现的真缺陷**）

核对并发化可行性时顺带发现的**更严重问题** —— 用探针实测确认：

```text
脚本对同一文件 read_file 3 次 → 第 3 次被拒
「检测到 Doom Loop：工具 'read_file' 以相同参数重复调用 3 次」
```

而「对同一工具调用多次」正是 `script` 工具**存在的全部理由**。
这不是误报，是**把工具的核心功能堵死**。

| | Doom Loop 的目标 | script 批量调用 |
|---|---|---|
| 行为来源 | Agent 反复选同一工具、参数也不变 | 模型**显式**在脚本里编排 N 次 |
| 是否有进展 | 无 —— 结果完全相同 | 有 —— 汇入 `tools.result(i)` 供筛选聚合 |
| 应当阻止吗 | 是（烧 token 空转） | 否（这正是本工具的用途） |

**修法**：`tokio::task_local!` 标记 + 豁免条件
`if !is_user_approved && !in_script_batch()`。

**为什么用 task-local 而非给 API 加豁免参数**：加参数会让「跳过 doom_loop」
成为可被外部调用的开关，一旦泄露就是真实绕过通道。task-local 天然限定在
`in_script_batch_scope(...)` 作用域内，只有 script 模块能设置，作用域退出即失效。

**这不是安全绕过**：豁免的只有「重复调用计数」，权限规则 / 审批流 / Plan Mode /
路径沙箱 / 命令白名单 / 文件串行队列全部照走。且脚本自身有 `max_operations`、
硬超时、总预算兜底，写不出「无限重复调用」。

**边界有测试钉死**：`doom_loop_still_applies_outside_script` 验证模型直调时
Doom Loop 仍然生效（豁免范围不得扩散）。

#### R13-DEP-008：批量调用并发化（**设计上改过两次**）

最终形态是**按连续同类段切分**：连续只读调用合成一段并发，任何有副作用的
调用自成一段，段内并发、段间保持登记顺序。

**第一版：全部并发** → 绕过了工具自己声明的约束。
`run_command` 标了 `parallelizable = false`（有副作用），并发跑等于
无视了「用户的 cd / 环境变量 / 端口占用都假定命令一个个来」。

**第二版：按 parallelizable 分成两堆** → **破坏了顺序，且完全静默**。
脚本写 `write a → read a → write b → read b` 时，
分堆让 2 个 read 全部先跑（并发段）、再跑 2 个 write（串行段），
`read a` 读到的是旧内容 —— **没有任何报错**，只是结果错了。
这是并发化最危险的一类缺陷。

**第三版：连续段**（最终）—— 保持脚本声明的先后。
`write a → read a → write b` 切成 `[S(write a), P(read a), S(write b)]`，
每个 P 段只有一个元素，实际就是严格按序执行；
而 `read a → read b → read c`（无副作用调用连续）才合成一段真正并发。

并发安全性是**逐条核实**的，不是假设：
- 同文件写仍串行：`lock_affected_files` 在**每个 execute 内部**取锁，
  且多把锁按规范化路径字典序 → AB-BA 死锁不可能。这套机制本就是为
  「并行子代理共享同一 executor」设计的。
- 索引不乱序：`join_all` 保序 + `slots` 预分配等长。
- 预算仍能中止：每个 future 各套 `timeout(剩余)`。
- 未知工具默认不可并发（安全优先，同既有 `execute_batch`）。

并发度上限 `MAX_CONCURRENT_CALLS = 8`：不做无界并发（模型可能写几百个
`invoke`，会瞬间占满连接池与文件句柄）。

#### R13-DEP-009：store 跨进程持久化

落盘到 `~/.sinocode/script_store/<项目指纹>.json`（**2026-11-12 更正**：原为全局
单文件 `script_store.json`，跨项目互相覆盖，见 §4.5 更正块；会话级隔离仍未实现）。
**不依赖 `sinocode-core`** —— 依赖方向必须保持 core → tools，反过来会循环。

三个必须做对的点：
1. **原子写**：写 `.tmp` + `flush` + `sync_all` + `rename`。
   只 write 到用户态缓冲的话，崩溃时会留下空文件。
2. **损坏降级**：解析失败退回空 store 并告警，**不让应用启动失败**。
3. **落盘必须显式启用**（`enable_script_store_persistence()`）——
   实测教训：初版在 `ToolExecutor::new` 里无条件落盘，结果
   **`cargo test` 污染了开发者真实的 `~/.sinocode/`**。
   `ToolExecutor::new` 有 100+ 调用点（含全部测试），
   **持久化是应用层决策，不该由库的构造函数替用户做**。

提交顺序：**先落盘、再更新内存**。若先改内存再落盘而落盘失败（磁盘满/只读），
会出现「本次读得到、下次启动读不到」的不一致 —— 比「本次写入直接失败」
更难排查。

#### ⚠️ 性能测试的可靠性（本轮又踩了一次「测试无效」）

并发化的性能断言先后失败 4 次：
1. `run_command` 睡眠 → 它是串行工具，测的是串行
2. `list_directory` × 同一目录 → 命中 `result_cache`，耗时 ≈ 单次
3. 固定阈值 2.2s → 变异测试时仍通过（判据太松）
4. `list_directory` × 4000 文件不同目录 → **造目录耗 73s，单次只 2.4ms**，
   本机 SSD 太快，差异淹没在噪声里

最终**删掉性能断言**，改为**确定性**的顺序验证（写-读配对）。
结论：本平台 I/O 太快，性能断言不可靠；顺序正确性才是并发化的核心风险，
且它可以用内容（而非耗时）判定。

> **测并发必须用互不相同的输入**，否则测的是缓存不是并发。
> **判据不要用墙钟** —— 全量并发跑时实测 8.8s、单跑 1.3s，必然随机变红。

### ⚠️ 本轮的三次「测试无效」事故（比任何修复都值得记录）

本轮新增的测试里有**三个曾经是无效的**，却都显示「全绿」。
它们是不同类型的失效，逐一记录：

| # | 无效原因 | 症状 | 如何发现 |
|---|---|---|---|
| 1 | **被测约束没机会被突破** | 预算测试用 4 个 `read_file`（毫秒级），**临时移除总预算后仍然通过** | 主动做「移除修复 → 看测试是否失败」的变异测试 |
| 2 | **空断言** | 深度计数测试在 task-local 作用域外读值恒为 0，`assert_eq!(0,0)` 永远真 | 意识到「task-local 在函数外不可见」后重读断言 |
| 3 | **测试根本没被编译** | `completed_results_survive_budget_exhaustion` 的 `#[tokio::test]` 属性在一次 Python 块替换中被吞，编译器警告 `never used`，但测试总数看着「正常」 | 跑 `-- --list` 让编译器给出权威清单 |

**共同教训**：

1. **变异测试是唯一可靠的验证手段。** 写完修复后，临时把修复改坏
   （本轮用了三种改法：恒超限 / 加 1 小时预算 / 换掉 store 提交），
   确认对应用例**真的变红**。全绿本身不说明任何问题。
2. **不要用文本替换改测试文件。** 本轮用 Python 按行号切块重写，
   吞掉了一个 `#[tokio::test]` 属性而毫无察觉。改测试优先用 Edit 工具
   （带上下文匹配），或改完立刻 `-- --list` 核对数量。
3. **rhai 字符串字面量里的 JSON 有三个坑**（都在 `invoke_run_command`
   的文档注释里固化了）：必须是 JSON 对象而非裸字符串、`"` 要转义、
   `{`/`}` **不要**转义（`format!` 的转义只对模板有效）。
   本轮在这上面绕了三轮才对。

### 第十二轮（2026-11-12）：对标 pi 的深度审计 S1–S8 全部落地

审计入口见 `docs/pi-benchmark-deep-dive-2026-10-24.md` 第五批。八项均已修，
本节只记**代码层面的落点**与**审计自身的两处更正**。

| 项 | 落点 | 验证 |
|---|---|---|
| S1 审批绕过 | `executor::approval_threshold` 成为唯一真相源，core 委托复用；`permission_decision` 在 `script_result_mode()` 下按宿主阈值 fail closed | 红测试先行实证（`script_nested_write_must_not_bypass_host_approval`） |
| S2 白名单共享写入 | `bridge::with_caller_allowlist` task-local 作用域快照，取代对共享 `ToolContext` 的写入 | 并发不串味 + 作用域外不泄漏两条测试 |
| S3 store 全局单文件 | `ScriptStore::with_project_persistence`，路径 `~/.sinocode/script_store/<项目指纹>.json` | 分隔符/大小写归一 + 项目隔离两条测试 |
| S4 看门狗只停等待 | `ScriptTools::with_deadline` 注入总 deadline，`grep_lines` 扫描回调逐行自查，新增 `timed_out` 返回值 | **变异测试**：把 `expired()` 改成恒 `false`，用例确实变红 |
| S5 持久化未接全入口 | headless（rpc 复用）+ server 补 `enable_script_store_persistence()` | 调用点核对；并行子代理入口**故意不接**（会互相清空） |
| S6 假承诺 + 死字段 | 截断文案改为「中间内容已丢弃」，删除 `CallOutcome.full_path` / `ScriptOutcome.full_path` | `omission_marker_does_not_promise_recoverable_content` |
| S7 额度被趟数放大 | `max_total_operations`（默认 800 万）+ `ops_used: Arc<AtomicU64>`（`Clone` 共享），`on_progress` 按增量累计 | 自校准用例：总预算设成「1.5 趟」，第一趟过、第二趟必挂 |
| S8 文档矛盾 + 死 API | 「编译期拒绝」→ 求值期；`tools.call`/`read_lines` 旧名统一；删 `into_engine` / `duration_ms` / `bridge_error` | `cargo check --workspace --all-targets` 无 unused 告警 |

**审计自身的两处更正（勿回退）**：

1. **`eval` / `validate` 不是零调用者**。审计初稿把它们列进待删清单，
   实测 `engine_tests.rs` 有 12 处 `.eval(` 与 2 处 `.validate(` ——
   它们是**测试专用**入口，删掉等于削掉沙箱封闭性与资源上限的覆盖。
   真正零调用者的只有 `into_engine` / `duration_ms` / `bridge_error` 三个。
   **教训**：「删死代码」前必须把测试目标一起 grep，否则会把测试当死代码。
2. **`ops_used` 不能设为私有字段**。Rust 的结构体更新语法
   （`ScriptLimits { timeout_ms, ..limits.clone() }`）要求**所有**字段可见，
   私有字段会让全仓 16 处字面量报 `E0451`。故该字段与其他字段一样 `pub`，
   并在文档里写明它是记账状态而非旋钮。

**S7 的一个实现细节**：rhai 每次求值把 ops 从 0 重新计数，故回调里用
`last.swap(ops)` 求增量，并在 `ops < prev` 时判定为「换了新的一趟」。
`on_progress` 要求 `Fn`（非 `FnMut`），所以 `last` 用 `AtomicU64` 而非 `Cell`。

## 十二、v1.0.574：结构化结果与脚本内工具检索

对标 Pi codemode 时剩下的两处编程模型差距（不是额度差距 —— `SCRIPT_FULL_RESULT`
早已让脚本可见 1MiB / 模型 50KB）。

### 交付

| API | 语义 | 实现 |
|---|---|---|
| `tools.result_json(i)` | 把第 `i` 个结果按 JSON 还原成 rhai Map/Array/标量，可 `r.total`、`r.items[0].name` | `bridge.rs::result_json` 复用 `store.rs::value_to_dynamic` |
| `tools.search(query, limit)` | 返回 `[{name, description, score}]`，按「名精确/包含 + 描述包含」加权排序，上限 50 | `bridge.rs::search` + `build_tool_catalog` |
| `tools.describe(name)` | 返回 `{name, description, parameters}`，可按字段点取参数 schema | `bridge.rs::describe` |

`tools.result(i)` **保留**：绝大多数内置工具返回纯文本，强行 JSON 化只会让
第一轮重放报错。非 JSON 结果传给 `result_json` 会明确报错并提示改用
`result(i)`；结果未就绪（第一轮重放）返回空 Map，脚本可用
`tools.result_count() > i` 守卫。

### 三个设计取舍

1. **不改动两阶段执行引擎**。Pi 是真实 JS `async/await`，本项目是「登记 →
   宿主执行 → 重放」的反向控制流。让 `result_json` 也守「未就绪软失败」语义，
   比为了对齐 API 而重写执行器安全得多。
2. **目录是值快照而非 registry 引用**。`ScriptTools::with_tool_catalog` 在
   `execute_script` 装配时拍一次快照；否则多趟重放期间若有 MCP 工具上线，
   同一段脚本在不同轮次会检索出不同结果，破坏确定性。
3. **检索口径与 `is_tool_allowed` 一致**。`build_tool_catalog` 复用
   `visible_to_llm()` + 调用方白名单过滤 —— 能查到却不能调，比查不到更糟。

### 接线与验证

- 接线点：`host.rs::execute_script_inner` 的 `ScriptTools::new()` 链，
  `host_tests::production_path_injects_tool_catalog` 钉死它（删注入会输出
  `NO_CATALOG` 并失败）。
- 工具描述（`build_tool()` 的 `code_desc` / `usage_guidelines`）同步补了新 API，
  否则模型不知道有这些能力 —— 这属于「接线」的一部分。
- `bridge_tests.rs` 新增 9 条用例覆盖：未就绪可安全取字段、嵌套对象/顶层数组、
  纯文本报错且给出替代 API、越界、检索排序/limit/空查询、未装配时明确报错、
  describe schema 点取。script 模块共 148 测试全绿。

### 与 §8 对照表的口径更正

§8 里「脚本内不能检索工具、结果只能当字符串切」已不成立；仍存在的差距是
**执行模型本身**（两阶段重放 vs `Promise.allSettled`）与脚本内**工具动态装载**
（deferred tools 仍是静态索引段，不是运行时检索后即时装载）。后者需要动
`ToolRegistry` 的装载路径，属下一轮。

